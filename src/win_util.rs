//! Small native Windows utilities shared by the clipboard engine and the
//! future Direct2D UI:
//!
//! * shell integration (`ShellExecuteW` open URL / file / reveal in Explorer)
//! * per-user auto-start under `HKCU\...\Run`
//! * single-instance mutex
//! * theme + accent colour from the per-user registry
//! * cursor monitor work area for placing popups
//!
//! Every path or string handed to a Win32 API is converted to a NUL-terminated
//! UTF-16 buffer, so Chinese and other non-ASCII paths are preserved.

use std::ffi::OsStr;
use std::fmt;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{Error, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
    HANDLE, HWND, LPARAM, POINT, RECT, WIN32_ERROR, WPARAM,
};
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE,
    REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
    PostMessageW, GUITHREADINFO, SHOW_WINDOW_CMD, SW_SHOWNORMAL, WM_APP,
};

/// Registry key holding per-user startup entries.
pub const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name ClipFlow uses under [`RUN_KEY_PATH`].
pub const AUTOSTART_VALUE_NAME: &str = "ClipFlow";
/// Legacy value name cleaned up on upgrade.
const LEGACY_AUTOSTART_VALUE_NAME: &str = "WinVRs";
/// Default named mutex for the single-instance guard.
pub const DEFAULT_MUTEX_NAME: &str = "Local\\ClipFlow.SingleInstance";

const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const ACCENT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const DWM_ACCENT_KEY: &str = r"Software\Microsoft\Windows\DWM";
const EXPLORER_ADVANCED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
const CLIPBOARD_KEY: &str = r"Software\Microsoft\Clipboard";

/// Window class that ClipFlow's message window registers.
pub const MAIN_WINDOW_CLASS: &str = "ClipFlowMainWindow";
/// `WM_APP + 2`: wake the already-running instance and show its panel.
pub const WM_APP_WAKE_EXISTING: u32 = WM_APP + 2;

#[derive(Debug)]
pub enum WinUtilError {
    Win32(Error),
    Registry(u32),
    Io(std::io::Error),
    ShellExecute(isize),
    InvalidInput(String),
}

impl fmt::Display for WinUtilError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Win32(e) => write!(f, "Win32 error: {e}"),
            Self::Registry(code) => write!(f, "registry error (Win32 code {code})"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::ShellExecute(code) => {
                write!(f, "ShellExecuteW failed (return value {code})")
            }
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

impl std::error::Error for WinUtilError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Win32(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Registry(_) | Self::ShellExecute(_) | Self::InvalidInput(_) => None,
        }
    }
}

impl From<Error> for WinUtilError {
    fn from(e: Error) -> Self {
        Self::Win32(e)
    }
}

impl From<std::io::Error> for WinUtilError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// UTF-16 with a trailing NUL, suitable for `PCWSTR`.
pub fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Convert an OS path to UTF-16 with a trailing NUL without lossy conversion.
pub fn wide_os_null(path: &Path) -> Vec<u16> {
    OsStr::new(path.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

// ---------------------------------------------------------------------------
// Shell integration
// ---------------------------------------------------------------------------

fn shell_execute_wide(
    verb: Option<&str>,
    file: &[u16],
    params: Option<&[u16]>,
    show: SHOW_WINDOW_CMD,
) -> Result<(), WinUtilError> {
    let verb_wide = verb.map(wide_null);
    let verb_ptr = verb_wide
        .as_deref()
        .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let params_ptr = params.map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    let hinstance = unsafe {
        ShellExecuteW(
            HWND::default(),
            verb_ptr,
            PCWSTR(file.as_ptr()),
            params_ptr,
            PCWSTR::null(),
            show,
        )
    };
    // Per ShellExecuteW documentation, a return value greater than 32 is
    // success; anything else is an error code.
    let code = hinstance.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(WinUtilError::ShellExecute(code))
    }
}

fn has_supported_url_scheme(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    for scheme in ["http://", "https://", "ftp://", "mailto:"] {
        if let Some(rest) = lower.strip_prefix(scheme) {
            return !rest.is_empty();
        }
    }
    false
}

/// Open an `http://`, `https://`, `ftp://` or `mailto:` hyperlink with the
/// user's default handler.
pub fn open_url(url: &str) -> Result<(), WinUtilError> {
    if url.is_empty() || url.chars().any(|c| c.is_control()) || !has_supported_url_scheme(url) {
        return Err(WinUtilError::InvalidInput(format!(
            "unsupported or malformed URL: {url:?}"
        )));
    }
    let file = wide_null(url);
    shell_execute_wide(Some("open"), &file, None, SW_SHOWNORMAL)
}

/// Open a file, folder or executable with its default shell handler.
pub fn open_path<P: AsRef<Path>>(path: P) -> Result<(), WinUtilError> {
    let path = path.as_ref();
    if path.as_os_str().is_empty() {
        return Err(WinUtilError::InvalidInput("empty path".to_string()));
    }
    let file = wide_os_null(path);
    shell_execute_wide(Some("open"), &file, None, SW_SHOWNORMAL)
}

/// Alias for [`open_path`], matching the "open file" wording of the model.
pub fn open_file<P: AsRef<Path>>(path: P) -> Result<(), WinUtilError> {
    open_path(path)
}

/// Open Explorer with the given file or folder selected (`/select,"<path>"`).
pub fn reveal_in_explorer<P: AsRef<Path>>(path: P) -> Result<(), WinUtilError> {
    let path = path.as_ref();
    if path.as_os_str().is_empty() {
        return Err(WinUtilError::InvalidInput("empty path".to_string()));
    }
    let explorer = wide_null("explorer.exe");
    // Build `/select,"<path>"` directly in UTF-16 so non-ASCII paths are not
    // routed through a lossy string conversion.
    let mut params: Vec<u16> = "/select,\"".encode_utf16().collect();
    params.extend(path.as_os_str().encode_wide());
    params.push(b'"' as u16);
    params.push(0);
    shell_execute_wide(Some("open"), &explorer, Some(&params), SW_SHOWNORMAL)
}

// ---------------------------------------------------------------------------
// Auto-start (HKCU\Software\Microsoft\Windows\CurrentVersion\Run)
// ---------------------------------------------------------------------------

fn registry_error(code: WIN32_ERROR) -> Result<(), WinUtilError> {
    if code.0 == ERROR_SUCCESS.0 {
        Ok(())
    } else {
        Err(WinUtilError::Registry(code.0))
    }
}

fn open_registry_key(subkey: &str, access: REG_SAM_FLAGS) -> Result<HKEY, WinUtilError> {
    let subkey_wide = wide_null(subkey);
    let mut hkey = HKEY(std::ptr::null_mut());
    let code = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            0,
            access,
            &mut hkey,
        )
    };
    registry_error(code)?;
    Ok(hkey)
}

/// Read a REG_DWORD value; `Ok(None)` when the key or value does not exist.
fn read_registry_dword(subkey: &str, value_name: &str) -> Result<Option<u32>, WinUtilError> {
    let hkey = match open_registry_key(subkey, KEY_QUERY_VALUE) {
        Ok(hkey) => hkey,
        Err(WinUtilError::Registry(code)) if code == ERROR_FILE_NOT_FOUND.0 => return Ok(None),
        Err(err) => return Err(err),
    };
    let value_wide = wide_null(value_name);
    let mut value_type = REG_VALUE_TYPE(0);
    let mut data: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let code = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if code.0 == ERROR_FILE_NOT_FOUND.0 {
        return Ok(None);
    }
    registry_error(code)?;
    if value_type != REG_DWORD || size < size_of::<u32>() as u32 {
        return Ok(None);
    }
    Ok(Some(data))
}

/// Command line written to the Run key: the current executable, quoted.
pub fn autostart_command() -> Result<String, WinUtilError> {
    let exe = std::env::current_exe()?;
    Ok(format!("\"{}\"", exe.display()))
}

/// True when a value with this name exists under the Run key.
pub fn is_autostart_enabled_for(value_name: &str) -> Result<bool, WinUtilError> {
    let hkey = match open_registry_key(RUN_KEY_PATH, KEY_QUERY_VALUE) {
        Ok(hkey) => hkey,
        Err(WinUtilError::Registry(code)) if code == ERROR_FILE_NOT_FOUND.0 => return Ok(false),
        Err(err) => return Err(err),
    };
    let value_wide = wide_null(value_name);
    let mut value_type = REG_VALUE_TYPE(0);
    let mut size: u32 = 0;
    let code = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if code.0 == ERROR_FILE_NOT_FOUND.0 {
        Ok(false)
    } else if code.0 == ERROR_SUCCESS.0 {
        Ok(true)
    } else {
        Err(WinUtilError::Registry(code.0))
    }
}

/// Enable or disable auto-start for the current executable under `value_name`.
pub fn set_autostart_for(value_name: &str, enabled: bool) -> Result<(), WinUtilError> {
    if enabled {
        let command = autostart_command()?;
        let subkey_wide = wide_null(RUN_KEY_PATH);
        let mut hkey = HKEY(std::ptr::null_mut());
        let code = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_wide.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        registry_error(code)?;
        let value_wide = wide_null(value_name);
        let command_wide = wide_null(&command);
        let bytes = unsafe {
            std::slice::from_raw_parts(
                command_wide.as_ptr() as *const u8,
                command_wide.len() * size_of::<u16>(),
            )
        };
        let set_code =
            unsafe { RegSetValueExW(hkey, PCWSTR(value_wide.as_ptr()), 0, REG_SZ, Some(bytes)) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        registry_error(set_code)
    } else {
        let hkey = match open_registry_key(RUN_KEY_PATH, KEY_SET_VALUE) {
            Ok(hkey) => hkey,
            Err(WinUtilError::Registry(code)) if code == ERROR_FILE_NOT_FOUND.0 => return Ok(()),
            Err(err) => return Err(err),
        };
        let value_wide = wide_null(value_name);
        let code = unsafe { RegDeleteValueW(hkey, PCWSTR(value_wide.as_ptr())) };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if code.0 == ERROR_FILE_NOT_FOUND.0 {
            Ok(())
        } else {
            registry_error(code)
        }
    }
}

/// Query auto-start for the WinV-RS Run value.
pub fn is_autostart_enabled() -> Result<bool, WinUtilError> {
    is_autostart_enabled_for(AUTOSTART_VALUE_NAME)
}

/// Enable or disable auto-start for the ClipFlow Run value (and clean up any
/// legacy WinVRs Run entry so the app never launches twice).
pub fn set_autostart(enabled: bool) -> Result<(), WinUtilError> {
    let _ = set_autostart_for(LEGACY_AUTOSTART_VALUE_NAME, false);
    set_autostart_for(AUTOSTART_VALUE_NAME, enabled)
}

/// Toggle auto-start and return the new state.
pub fn toggle_autostart() -> Result<bool, WinUtilError> {
    let current = is_autostart_enabled()?;
    set_autostart(!current)?;
    Ok(!current)
}

// ---------------------------------------------------------------------------
// System built-in Win+V replacement (Explorer DisabledHotkeys + Clipboard)
// ---------------------------------------------------------------------------

fn read_registry_string(subkey: &str, value_name: &str) -> Result<Option<String>, WinUtilError> {
    let hkey = match open_registry_key(subkey, KEY_QUERY_VALUE) {
        Ok(hkey) => hkey,
        Err(WinUtilError::Registry(code)) if code == ERROR_FILE_NOT_FOUND.0 => return Ok(None),
        Err(err) => return Err(err),
    };
    let value_wide = wide_null(value_name);
    let mut value_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    let code = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut byte_len),
        )
    };
    if code.0 == ERROR_FILE_NOT_FOUND.0 {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return Ok(None);
    }
    if code.0 != ERROR_SUCCESS.0 {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return Err(WinUtilError::Registry(code.0));
    }
    if value_type != REG_SZ || byte_len < 2 {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return Ok(Some(String::new()));
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut size = (buf.len() * size_of::<u16>()) as u32;
    let code2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    registry_error(code2)?;
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    Ok(Some(String::from_utf16_lossy(&buf[..end])))
}

fn write_registry_string(subkey: &str, value_name: &str, value: &str) -> Result<(), WinUtilError> {
    let subkey_wide = wide_null(subkey);
    let mut hkey = HKEY(std::ptr::null_mut());
    let code = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    registry_error(code)?;
    let value_wide = wide_null(value_name);
    let data_wide = wide_null(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            data_wide.as_ptr() as *const u8,
            data_wide.len() * size_of::<u16>(),
        )
    };
    let set_code =
        unsafe { RegSetValueExW(hkey, PCWSTR(value_wide.as_ptr()), 0, REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    registry_error(set_code)
}

fn write_registry_dword(subkey: &str, value_name: &str, value: u32) -> Result<(), WinUtilError> {
    let subkey_wide = wide_null(subkey);
    let mut hkey = HKEY(std::ptr::null_mut());
    let code = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    registry_error(code)?;
    let value_wide = wide_null(value_name);
    let bytes = value.to_le_bytes();
    let set_code =
        unsafe { RegSetValueExW(hkey, PCWSTR(value_wide.as_ptr()), 0, REG_DWORD, Some(&bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    registry_error(set_code)
}

fn delete_registry_value(subkey: &str, value_name: &str) -> Result<(), WinUtilError> {
    let hkey = match open_registry_key(subkey, KEY_SET_VALUE) {
        Ok(hkey) => hkey,
        Err(WinUtilError::Registry(code)) if code == ERROR_FILE_NOT_FOUND.0 => return Ok(()),
        Err(err) => return Err(err),
    };
    let value_wide = wide_null(value_name);
    let code = unsafe { RegDeleteValueW(hkey, PCWSTR(value_wide.as_ptr())) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if code.0 == ERROR_FILE_NOT_FOUND.0 {
        Ok(())
    } else {
        registry_error(code)
    }
}

/// Add a single ASCII hotkey letter (e.g. `'V'`) to Explorer's `DisabledHotkeys`
/// string without duplicating or disturbing other letters.
pub fn add_disabled_hotkey_char(existing: &str, ch: char) -> String {
    let upper = ch.to_ascii_uppercase();
    if existing.chars().any(|c| c.to_ascii_uppercase() == upper) {
        existing.to_string()
    } else {
        let mut out = existing.to_string();
        out.push(upper);
        out
    }
}

/// Remove a single ASCII hotkey letter from Explorer's `DisabledHotkeys` string.
pub fn remove_disabled_hotkey_char(existing: &str, ch: char) -> String {
    let upper = ch.to_ascii_uppercase();
    existing
        .chars()
        .filter(|c| c.to_ascii_uppercase() != upper)
        .collect()
}

/// True when Explorer's `DisabledHotkeys` contains `'V'` (disabling Windows'
/// built-in `Win+V` so `RegisterHotKey` can take over at the kernel level).
pub fn is_system_win_v_disabled() -> Result<bool, WinUtilError> {
    let val = read_registry_string(EXPLORER_ADVANCED_KEY, "DisabledHotkeys")?
        .unwrap_or_default();
    Ok(val.chars().any(|c| c.eq_ignore_ascii_case(&'V')))
}

/// Enable or disable OS-level suppression of Windows' built-in `Win+V`
/// clipboard (`Explorer\Advanced\DisabledHotkeys` += `'V'` and
/// `Clipboard\EnableClipboardHistory = 0`).
pub fn set_system_win_v_disabled(disabled: bool) -> Result<(), WinUtilError> {
    let current = read_registry_string(EXPLORER_ADVANCED_KEY, "DisabledHotkeys")?
        .unwrap_or_default();
    if disabled {
        let updated = add_disabled_hotkey_char(&current, 'V');
        write_registry_string(EXPLORER_ADVANCED_KEY, "DisabledHotkeys", &updated)?;
        let _ = write_registry_dword(CLIPBOARD_KEY, "EnableClipboardHistory", 0);
    } else {
        let updated = remove_disabled_hotkey_char(&current, 'V');
        if updated.is_empty() {
            delete_registry_value(EXPLORER_ADVANCED_KEY, "DisabledHotkeys")?;
        } else {
            write_registry_string(EXPLORER_ADVANCED_KEY, "DisabledHotkeys", &updated)?;
        }
        let _ = write_registry_dword(CLIPBOARD_KEY, "EnableClipboardHistory", 1);
    }
    Ok(())
}

/// Unix-millisecond timestamp for today's local midnight (`00:00:00.000`).
pub fn local_today_start_ms(now_ms: i64) -> i64 {
    let st = unsafe { GetLocalTime() };
    let elapsed_ms = (i64::from(st.wHour) * 3_600
        + i64::from(st.wMinute) * 60
        + i64::from(st.wSecond))
        * 1_000
        + i64::from(st.wMilliseconds);
    now_ms.saturating_sub(elapsed_ms)
}

/// Restart Windows Explorer so `DisabledHotkeys` takes effect immediately
/// without logging out.
pub fn restart_explorer() {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "explorer.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    let _ = Command::new("explorer.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

// ---------------------------------------------------------------------------
// Single instance
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum SingleInstanceError {
    AlreadyRunning,
    Win32(Error),
}

impl fmt::Display for SingleInstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => write!(f, "another WinV-RS instance is already running"),
            Self::Win32(e) => write!(f, "CreateMutexW failed: {e}"),
        }
    }
}

impl std::error::Error for SingleInstanceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::AlreadyRunning => None,
            Self::Win32(e) => Some(e),
        }
    }
}

impl From<Error> for SingleInstanceError {
    fn from(e: Error) -> Self {
        Self::Win32(e)
    }
}

/// RAII guard for the named single-instance mutex. The mutex is released when
/// the guard (and its last handle) is closed on process exit.
pub struct SingleInstance {
    handle: HANDLE,
}

impl SingleInstance {
    /// Create/open `name`; returns [`SingleInstanceError::AlreadyRunning`] when
    /// the named mutex already existed.
    pub fn acquire(name: &str) -> Result<Self, SingleInstanceError> {
        let name_wide = wide_null(name);
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(name_wide.as_ptr()))? };
        let last_error = unsafe { GetLastError() };
        if last_error.0 == ERROR_ALREADY_EXISTS.0 {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(SingleInstanceError::AlreadyRunning);
        }
        Ok(Self { handle })
    }

    /// Acquire the default WinV-RS mutex.
    pub fn acquire_default() -> Result<Self, SingleInstanceError> {
        Self::acquire(DEFAULT_MUTEX_NAME)
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Alias with the guard-style name used in the stage 1 contract.
pub type SingleInstanceGuard = SingleInstance;

/// Find the hidden message window of an already-running WinV-RS instance.
pub fn find_existing_instance_window() -> Option<HWND> {
    let class = wide_null(MAIN_WINDOW_CLASS);
    unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR::null()) }
        .ok()
        .filter(|hwnd| !hwnd.0.is_null())
}

/// Ask the already-running instance to show its panel. Returns false when no
/// window exists or the message could not be posted.
pub fn wake_existing_instance_window() -> bool {
    match find_existing_instance_window() {
        Some(hwnd) => unsafe {
            PostMessageW(hwnd, WM_APP_WAKE_EXISTING, WPARAM(0), LPARAM(0)).is_ok()
        },
        None => false,
    }
}

/// Short alias for [`wake_existing_instance_window`].
pub fn wake_existing_instance() -> bool {
    wake_existing_instance_window()
}

// ---------------------------------------------------------------------------
// Theme / accent colour
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTheme {
    Light,
    Dark,
}

impl AppTheme {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// `AppsUseLightTheme` (DWORD, non-zero = light). Missing value defaults to
/// the Windows default, light.
pub fn apps_use_light_theme() -> Result<bool, WinUtilError> {
    Ok(read_registry_dword(PERSONALIZE_KEY, "AppsUseLightTheme")?
        .map(|value| value != 0)
        .unwrap_or(true))
}

/// Windows 11 application theme from per-user settings.
pub fn system_theme() -> Result<AppTheme, WinUtilError> {
    Ok(if apps_use_light_theme()? {
        AppTheme::Light
    } else {
        AppTheme::Dark
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl AccentColor {
    /// Windows' default accent (#0078D7) used when no registry value exists.
    pub const DEFAULT: Self = Self {
        r: 0x00,
        g: 0x78,
        b: 0xD7,
    };

    /// The Explorer `AccentColor` DWORD is laid out as `0xAABBGGRR`.
    pub fn from_registry_dword(value: u32) -> Self {
        Self {
            r: (value & 0xFF) as u8,
            g: ((value >> 8) & 0xFF) as u8,
            b: ((value >> 16) & 0xFF) as u8,
        }
    }

    pub fn to_rgb(self) -> (u8, u8, u8) {
        (self.r, self.g, self.b)
    }

    /// GDI `COLORREF` (`0x00BBGGRR`).
    pub fn to_colorref(self) -> u32 {
        (self.r as u32) | ((self.g as u32) << 8) | ((self.b as u32) << 16)
    }
}

/// Decode the 32-bit `0xAARRGGBB` value returned by `DwmGetColorizationColor`.
pub fn accent_from_dwm_colorization_color(value: u32) -> (u8, u8, u8) {
    (
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    )
}

/// Live DWM colorization colour (`0xAARRGGBB`), if DWM answers.
pub fn dwm_colorization_color() -> Option<u32> {
    let mut color = 0u32;
    let mut opaque_blend = BOOL(0);
    unsafe { DwmGetColorizationColor(&mut color, &mut opaque_blend) }
        .ok()
        .map(|_| color)
}

/// Current Windows accent colour, falling back to [`AccentColor::DEFAULT`]
/// when the registry value is absent.
pub fn system_accent_color() -> Result<AccentColor, WinUtilError> {
    if let Some(value) = read_registry_dword(DWM_ACCENT_KEY, "AccentColor")? {
        return Ok(AccentColor::from_registry_dword(value));
    }
    if let Some(value) = read_registry_dword(ACCENT_KEY, "AccentColor")? {
        return Ok(AccentColor::from_registry_dword(value));
    }
    if let Some(value) = read_registry_dword(ACCENT_KEY, "AccentColorMenu")? {
        return Ok(AccentColor::from_registry_dword(value));
    }
    if let Some(value) = dwm_colorization_color() {
        let (r, g, b) = accent_from_dwm_colorization_color(value);
        return Ok(AccentColor { r, g, b });
    }
    Ok(AccentColor::DEFAULT)
}

/// Snapshot of the live personalisation state: app theme plus accent colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeInfo {
    pub is_dark: bool,
    pub accent_rgb: (u8, u8, u8),
}

impl ThemeInfo {
    /// Read the current theme from the per-user registry. DWM's live
    /// colorization colour is the final accent fallback.
    pub fn load() -> Result<Self, WinUtilError> {
        let is_dark = !apps_use_light_theme()?;
        let accent_rgb = match system_accent_color() {
            Ok(color) => color.to_rgb(),
            Err(_) => AccentColor::DEFAULT.to_rgb(),
        };
        Ok(Self {
            is_dark,
            accent_rgb,
        })
    }

    /// Alias for [`ThemeInfo::load`], for callers that ask for "current".
    pub fn current() -> Result<Self, WinUtilError> {
        Self::load()
    }

    /// Re-read the registry in place (call on `WM_SETTINGCHANGE`).
    pub fn refresh(&mut self) -> Result<(), WinUtilError> {
        *self = Self::load()?;
        Ok(())
    }
}

/// Function form of [`ThemeInfo::load`].
pub fn theme_info() -> Result<ThemeInfo, WinUtilError> {
    ThemeInfo::load()
}

/// Refresh a previously loaded [`ThemeInfo`] in place.
pub fn refresh_theme_info(info: &mut ThemeInfo) -> Result<(), WinUtilError> {
    info.refresh()
}

// ---------------------------------------------------------------------------
// Cursor and monitor work area
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WorkArea {
    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn to_rect(&self) -> RECT {
        RECT {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// Clamp the top-left corner of a `width x height` popup so it stays fully
    /// inside this work area (taskbar excluded).
    pub fn clamp_rect(&self, width: i32, height: i32, x: i32, y: i32) -> (i32, i32) {
        let max_x = (self.right - width).max(self.left);
        let max_y = (self.bottom - height).max(self.top);
        (x.clamp(self.left, max_x), y.clamp(self.top, max_y))
    }
}

impl From<RECT> for WorkArea {
    fn from(rect: RECT) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }
}

/// Current mouse cursor position in virtual-screen coordinates.
pub fn cursor_position() -> Result<(i32, i32), WinUtilError> {
    let mut point = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut point)? };
    Ok((point.x, point.y))
}

/// Work area (monitor minus taskbar/docked appbars) of the monitor nearest to
/// `(x, y)`, using `MONITOR_DEFAULTTONEAREST`.
pub fn monitor_work_area_at(x: i32, y: i32) -> Result<WorkArea, WinUtilError> {
    let monitor: HMONITOR = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    if monitor.0.is_null() {
        return Err(WinUtilError::InvalidInput(
            "MonitorFromPoint returned a null monitor".to_string(),
        ));
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok: BOOL = unsafe { GetMonitorInfoW(monitor, &mut info) };
    if !ok.as_bool() {
        return Err(WinUtilError::Win32(Error::from_win32()));
    }
    Ok(WorkArea::from(info.rcWork))
}

/// Work area of the monitor currently containing the mouse cursor. Stage 2
/// uses this to position the Win+V panel on the correct display.
pub fn cursor_work_area() -> Result<WorkArea, WinUtilError> {
    let (x, y) = cursor_position()?;
    monitor_work_area_at(x, y)
}

/// Clamp a `width x height` popup whose desired top-left is `(x, y)` inside
/// `area`. A popup larger than the work area is pinned to its top-left.
pub fn clamp_popup_to_work_area(
    area: &WorkArea,
    width_px: i32,
    height_px: i32,
    x: i32,
    y: i32,
) -> (i32, i32) {
    area.clamp_rect(width_px.max(0), height_px.max(0), x, y)
}

/// Best anchor for a popup: the foreground window's input caret when Windows
/// exposes one via `GetGUIThreadInfo`, otherwise the mouse cursor.
fn popup_anchor_point() -> Option<(i32, i32)> {
    unsafe {
        let foreground = GetForegroundWindow();
        if !foreground.0.is_null() {
            let thread_id = GetWindowThreadProcessId(foreground, None);
            if thread_id != 0 {
                let mut info = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if GetGUIThreadInfo(thread_id, &mut info).is_ok()
                    && !info.hwndCaret.0.is_null()
                    && (info.rcCaret.right > info.rcCaret.left
                        || info.rcCaret.bottom > info.rcCaret.top)
                {
                    let mut point = POINT {
                        x: info.rcCaret.left,
                        y: info.rcCaret.bottom,
                    };
                    if ClientToScreen(info.hwndCaret, &mut point).as_bool() {
                        return Some((point.x, point.y));
                    }
                }
            }
        }
    }
    cursor_position().ok()
}

/// Where to place the Win+V popup (`width_px` x `height_px`): next to the text
/// caret of the foreground window's focused control when available, else at
/// the mouse cursor. The point is clamped to that monitor's work area so the
/// popup never leaves the screen or hides under the taskbar.
pub fn compute_popup_position(width_px: i32, height_px: i32) -> (i32, i32) {
    let width = width_px.max(0);
    let height = height_px.max(0);
    let anchor = popup_anchor_point().unwrap_or((0, 0));

    let area = match monitor_work_area_at(anchor.0, anchor.1) {
        Ok(area) => area,
        Err(_) => cursor_work_area().unwrap_or(WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080 - 48,
        }),
    };
    let inset = WorkArea {
        left: area.left + 12,
        top: area.top + 12,
        right: (area.right - 12).max(area.left + 12),
        bottom: (area.bottom - 12).max(area.top + 12),
    };
    let clamp_area = if inset.width() >= width && inset.height() >= height {
        inset
    } else {
        area
    };
    clamp_popup_to_work_area(&clamp_area, width, height, anchor.0, anchor.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_color_decodes_abgr_registry_layout() {
        // Windows default accent #0078D7 is stored as 0xFFD77800.
        let accent = AccentColor::from_registry_dword(0xFFD7_7800);
        assert_eq!(accent.to_rgb(), (0x00, 0x78, 0xD7));
        assert_eq!(accent.to_colorref(), 0x00D7_7800);
    }

    #[test]
    fn dwm_colorization_color_decodes_argb() {
        assert_eq!(
            accent_from_dwm_colorization_color(0xC40078D7),
            (0x00, 0x78, 0xD7)
        );
        assert_eq!(
            accent_from_dwm_colorization_color(0xFF123456),
            (0x12, 0x34, 0x56)
        );
    }

    #[test]
    fn work_area_geometry_and_clamp() {
        let area = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(area.width(), 1920);
        assert_eq!(area.height(), 1040);
        assert!(area.contains(100, 100));
        assert!(!area.contains(1920, 100));
        assert_eq!(area.clamp_rect(400, 300, 1800, 1000), (1520, 740));
        assert_eq!(area.clamp_rect(400, 300, -50, -10), (0, 0));
        // A negative-coordinate secondary monitor to the left of the primary.
        let left = WorkArea {
            left: -1280,
            top: 0,
            right: 0,
            bottom: 984,
        };
        assert!(left.contains(-1280, 0));
        assert_eq!(left.clamp_rect(300, 200, 100, 100), (-300, 100));
        assert_eq!(
            clamp_popup_to_work_area(&area, 400, 300, 1800, 1000),
            (1520, 740)
        );
        assert_eq!(clamp_popup_to_work_area(&area, 4000, 3000, 10, 10), (0, 0));
    }

    #[test]
    fn url_scheme_validation_is_case_insensitive_and_strict() {
        assert!(has_supported_url_scheme("https://example.com"));
        assert!(has_supported_url_scheme("HTTP://EXAMPLE.COM"));
        assert!(has_supported_url_scheme("ftp://example.com/file"));
        assert!(has_supported_url_scheme("mailto:user@example.com"));
        assert!(!has_supported_url_scheme("mailto:"));
        assert!(!has_supported_url_scheme("file:///C:/Windows/win.ini"));
        assert!(!has_supported_url_scheme("javascript:alert(1)"));
        assert!(!has_supported_url_scheme("example.com"));
    }

    #[test]
    fn wide_conversions_terminate_and_preserve_chinese() {
        let wide = wide_null("中文路径");
        assert_eq!(wide.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            "中文路径"
        );
        let os = wide_os_null(Path::new(r"C:\用户\文档.txt"));
        assert_eq!(os.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&os[..os.len() - 1]).unwrap(),
            r"C:\用户\文档.txt"
        );
    }

    #[test]
    fn disabled_hotkey_char_helpers_preserve_other_keys() {
        assert_eq!(add_disabled_hotkey_char("", 'V'), "V");
        assert_eq!(add_disabled_hotkey_char("LS", 'v'), "LSV");
        assert_eq!(add_disabled_hotkey_char("LvS", 'V'), "LvS");
        assert_eq!(remove_disabled_hotkey_char("LSV", 'V'), "LS");
        assert_eq!(remove_disabled_hotkey_char("V", 'v'), "");
        assert_eq!(remove_disabled_hotkey_char("LS", 'V'), "LS");
    }
}
