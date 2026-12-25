//! Win32 system-tray icon for the WinV background process.
//!
//! The module is deliberately small and self-contained:
//!
//! * [`TrayIcon`] wraps `Shell_NotifyIconW` with add / tooltip / delete in
//!   the usual RAII fashion — `Drop` sends `NIM_DELETE` and destroys the
//!   `HICON` so the notification area never keeps a ghost icon.
//! * The 32 × 32 RGBA clipboard icon is drawn procedurally (no `.ico`
//!   resource): [`clipboard_icon_rgba`] returns the pixel buffer and
//!   [`create_clipboard_icon`] turns it into an `HICON` through
//!   `CreateDIBSection` + `CreateIconIndirect`.
//! * Right-clicking the icon shows the Win+V style menu built by
//!   [`build_tray_menu`] and `TrackPopupMenu`; the chosen command is mapped
//!   to the typed [`TrayAction`] enum.
//!
//! The notification callback message is [`WM_APP_TRAY`] (`WM_APP + 10`);
//! the hidden message window should pass `(wParam, lParam)` from it to the
//! main loop, which then calls [`TrayIcon::show_menu`] on the right-button
//! notification.

use std::fmt;
use std::mem::size_of;
use std::ptr;

use windows::core::{Error, PCWSTR};
use windows::Win32::Foundation::{BOOL, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BI_RGB, DIB_RGB_COLORS, HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    LoadImageW, PostMessageW, SetForegroundWindow, TrackPopupMenu, HICON, HMENU, ICONINFO,
    IMAGE_ICON, LR_DEFAULTCOLOR, MENU_ITEM_FLAGS, MF_CHECKED, MF_SEPARATOR, MF_STRING,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_NULL,
};

use crate::win_util::wide_null;

/// Notification-area callback message: `WM_APP + 10`.
pub const WM_APP_TRAY: u32 = WM_APP + 10;

/// `uID` used for our one and only notification icon.
pub const TRAY_ICON_ID: u32 = 1;

/// Tooltip shown when the pointer rests on the tray icon.
pub const TRAY_TOOLTIP: &str = "ClipFlow 剪贴板";

/// Edge length of the generated clipboard icon.
pub const ICON_SIZE: usize = 32;

/// Default accent for the procedural icon when the system theme is unknown.
const FALLBACK_ICON_ACCENT: (u8, u8, u8) = crate::ui::theme::DEFAULT_ACCENT_RGB;

// Menu command ids (also the values returned by TrackPopupMenu).
pub const MENU_ID_TOGGLE_AUTOSTART: u32 = 2;
pub const MENU_ID_TOGGLE_REPLACE_WIN_V: u32 = 6;
pub const MENU_ID_OPEN_HISTORY_DIR: u32 = 3;
pub const MENU_ID_CLEAR_UNPINNED: u32 = 4;
pub const MENU_ID_EXIT: u32 = 5;

/// What the user picked from the settings / tray context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayAction {
    /// 开机自动启动 — toggle the per-user Run entry.
    ToggleAutostart,
    /// 彻底替代系统原版 Win+V — toggle Explorer DisabledHotkeys + EnableClipboardHistory.
    ToggleReplaceSystemWinV,
    /// 打开历史数据目录
    OpenHistoryDir,
    /// 清空未置顶记录
    ClearUnpinned,
    /// 退出
    Exit,
    /// The menu was dismissed without a selection.
    None,
}

impl TrayAction {
    /// Map a `TrackPopupMenu(TPM_RETURNCMD)` command id to a [`TrayAction`].
    pub fn from_command(command: u32) -> Self {
        match command {
            MENU_ID_TOGGLE_AUTOSTART => TrayAction::ToggleAutostart,
            MENU_ID_TOGGLE_REPLACE_WIN_V => TrayAction::ToggleReplaceSystemWinV,
            MENU_ID_OPEN_HISTORY_DIR => TrayAction::OpenHistoryDir,
            MENU_ID_CLEAR_UNPINNED => TrayAction::ClearUnpinned,
            MENU_ID_EXIT => TrayAction::Exit,
            _ => TrayAction::None,
        }
    }
}

impl Default for TrayAction {
    fn default() -> Self {
        TrayAction::None
    }
}

/// Free-function form of [`TrayAction::from_command`].
pub fn action_from_command(command: u32) -> TrayAction {
    TrayAction::from_command(command)
}

/// Errors raised by the tray wrapper.
#[derive(Debug)]
pub enum TrayError {
    /// A Win32 call returned a `windows::core::Error`.
    Win32(Error),
    /// `Shell_NotifyIconW` returned FALSE.
    NotifyIcon(String),
    /// The icon bitmap could not be created.
    Icon(String),
}

impl fmt::Display for TrayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrayError::Win32(e) => write!(f, "Win32 error: {e}"),
            TrayError::NotifyIcon(m) => write!(f, "Shell_NotifyIconW failed: {m}"),
            TrayError::Icon(m) => write!(f, "tray icon creation failed: {m}"),
        }
    }
}

impl std::error::Error for TrayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TrayError::Win32(e) => Some(e),
            TrayError::NotifyIcon(_) | TrayError::Icon(_) => None,
        }
    }
}

impl From<Error> for TrayError {
    fn from(e: Error) -> Self {
        TrayError::Win32(e)
    }
}

// ---------------------------------------------------------------------------
// Procedural 32 × 32 clipboard icon
// ---------------------------------------------------------------------------

/// Point-in-rounded-rectangle test for pixel centres.
fn in_round_rect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, radius: f32) -> bool {
    if px < x || px >= x + w || py < y || py >= y + h {
        return false;
    }
    let r = radius.min(w / 2.0).min(h / 2.0);
    let cx = px.clamp(x + r, x + w - r);
    let cy = py.clamp(y + r, y + h - r);
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

#[inline]
fn put_px(buf: &mut [u8], index: usize, rgba: [u8; 4]) {
    buf[index] = rgba[0];
    buf[index + 1] = rgba[1];
    buf[index + 2] = rgba[2];
    buf[index + 3] = rgba[3];
}

/// Draw the 32 × 32 clipboard icon and return straight-alpha RGBA pixels.
///
/// Row-major, four bytes per pixel `(r, g, b, a)`, length `32 * 32 * 4`.
/// The board uses `accent_rgb`, the sheet is white, and the clip / ruled
/// lines reuse the accent. Transparent pixels surround the silhouette so
/// the icon sits cleanly on any taskbar colour.
pub fn clipboard_icon_rgba(accent_rgb: (u8, u8, u8)) -> Vec<u8> {
    let mut out = vec![0u8; ICON_SIZE * ICON_SIZE * 4];
    let accent = [accent_rgb.0, accent_rgb.1, accent_rgb.2, 255];
    let paper = [250u8, 251u8, 253u8, 255];
    let ink = [
        accent_rgb.0.saturating_sub(20),
        accent_rgb.1.saturating_sub(20),
        accent_rgb.2.saturating_sub(20),
        255,
    ];
    let hole = [27u8, 31u8, 38u8, 255];

    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;

            // Board silhouette: rounded rectangle, 22 × 26 starting at (5,4).
            let mut pixel = [0u8; 4];
            if in_round_rect(px, py, 5.0, 4.0, 22.0, 26.0, 4.0) {
                pixel = accent;
            }
            // Inner sheet.
            if in_round_rect(px, py, 8.5, 8.5, 15.0, 18.5, 2.0) {
                pixel = paper;
            }
            // Ruled text lines on the sheet.
            if in_round_rect(px, py, 11.5, 14.0, 9.0, 1.8, 0.9)
                || in_round_rect(px, py, 11.5, 18.0, 9.0, 1.8, 0.9)
                || in_round_rect(px, py, 11.5, 22.0, 6.5, 1.8, 0.9)
            {
                pixel = ink;
            }
            // Clip at the top (overlaps board and sheet edges).
            if in_round_rect(px, py, 11.0, 2.0, 10.0, 7.0, 2.5) {
                pixel = accent;
            }
            // The little dark slot in the clip.
            if in_round_rect(px, py, 14.2, 4.1, 3.6, 2.0, 1.0) {
                pixel = hole;
            }

            put_px(&mut out, (y * ICON_SIZE + x) * 4, pixel);
        }
    }
    out
}

/// Convert the RGBA icon to the premultiplied BGRA layout expected by a
/// 32-bit `CreateDIBSection` colour bitmap.
pub fn clipboard_icon_bgra(accent_rgb: (u8, u8, u8)) -> Vec<u8> {
    let rgba = clipboard_icon_rgba(accent_rgb);
    let mut out = vec![0u8; rgba.len()];
    for (src, dst) in rgba.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = src[3] as u32;
        dst[0] = ((src[2] as u32 * a + 127) / 255) as u8; // blue
        dst[1] = ((src[1] as u32 * a + 127) / 255) as u8; // green
        dst[2] = ((src[0] as u32 * a + 127) / 255) as u8; // red
        dst[3] = src[3];
    }
    out
}

/// Build an `HICON` for the procedurally drawn clipboard.
///
/// No `.ico` file is involved: a top-down 32-bpp DIBSection receives the
/// pixels, a 1-bpp mask is created with `CreateBitmap`, and
/// `CreateIconIndirect` combines them. The temporary bitmaps are deleted
/// after the icon exists; the caller owns the returned `HICON` and should
/// release it with `DestroyIcon` (or by dropping [`TrayIcon`]).
pub fn create_clipboard_icon(accent_rgb: (u8, u8, u8)) -> Result<HICON, TrayError> {
    let bgra = clipboard_icon_bgra(accent_rgb);
    unsafe {
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = ICON_SIZE as i32;
        bmi.bmiHeader.biHeight = -(ICON_SIZE as i32); // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let hbm_color = CreateDIBSection(
            HDC::default(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            HANDLE::default(),
            0,
        )
        .map_err(TrayError::from)?;

        if bits.is_null() {
            let _ = DeleteObject(hbm_color);
            return Err(TrayError::Icon("CreateDIBSection returned no pixel data".into()));
        }
        ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());

        let hbm_mask = CreateBitmap(ICON_SIZE as i32, ICON_SIZE as i32, 1, 1, None);
        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&info);

        let _ = DeleteObject(hbm_color);
        let _ = DeleteObject(hbm_mask);
        icon.map_err(TrayError::from)
    }
}

// ---------------------------------------------------------------------------
// NOTIFYICONDATAW helpers
// ---------------------------------------------------------------------------

fn copy_wide_into<const N: usize>(dst: &mut [u16; N], text: &str) {
    let mut it = text.encode_utf16();
    for slot in dst.iter_mut() {
        *slot = it.next().unwrap_or(0);
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

fn base_nid(hwnd: HWND, uid: u32) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW::default();
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = uid;
    nid
}

// ---------------------------------------------------------------------------
// TrayIcon
// ---------------------------------------------------------------------------

/// Owns one notification-area icon and its `HICON`.
///
/// Create with [`TrayIcon::new`] (or [`TrayIcon::with_accent`] when the
/// caller already knows the accent), then forward matching callback messages
/// to [`TrayIcon::show_menu`]. Dropping the value performs both
/// `Shell_NotifyIconW(NIM_DELETE)` and `DestroyIcon`.
pub struct TrayIcon {
    hwnd: HWND,
    uid: u32,
    hicon: Option<HICON>,
    added: bool,
}

impl TrayIcon {
    /// Add the tray icon using the live Windows accent colour.
    pub fn new(hwnd: HWND) -> Result<Self, TrayError> {
        let accent = crate::win_util::theme_info()
            .map(|t| t.accent_rgb)
            .unwrap_or(FALLBACK_ICON_ACCENT);
        Self::with_accent(hwnd, accent)
    }

    /// Add the tray icon with an explicit accent colour for the fallback
    /// clipboard bitmap. Prefers the embedded app icon resource (ID 1).
    pub fn with_accent(hwnd: HWND, accent_rgb: (u8, u8, u8)) -> Result<Self, TrayError> {
        let hicon = load_embedded_icon(32)
            .or_else(|| create_clipboard_icon(accent_rgb).ok())
            .ok_or_else(|| TrayError::Icon("failed to create tray icon".to_string()))?;

        let mut nid = base_nid(hwnd, TRAY_ICON_ID);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = hicon;
        copy_wide_into(&mut nid.szTip, TRAY_TOOLTIP);

        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if !added {
            unsafe {
                let _ = DestroyIcon(hicon);
            }
            return Err(TrayError::NotifyIcon(
                "NIM_ADD returned FALSE".to_string(),
            ));
        }

        // Opt into the modern notification message layout (best effort).
        let mut version = base_nid(hwnd, TRAY_ICON_ID);
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &version) };

        Ok(Self {
            hwnd,
            uid: TRAY_ICON_ID,
            hicon: Some(hicon),
            added: true,
        })
    }

    /// The window that receives [`WM_APP_TRAY`] callbacks.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// The notification icon id (`uID`).
    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// Update the hover tooltip (`NIM_MODIFY` + `NIF_TIP`).
    pub fn set_tooltip(&self, tooltip: &str) -> Result<(), TrayError> {
        let mut nid = base_nid(self.hwnd, self.uid);
        nid.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_wide_into(&mut nid.szTip, tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool();
        if ok {
            Ok(())
        } else {
            Err(TrayError::NotifyIcon(
                "NIM_MODIFY returned FALSE".to_string(),
            ))
        }
    }

    /// Pop up the right-click menu at the cursor and return the chosen action.
    /// Any Win32 failure is reported as [`TrayAction::None`] by this
    /// convenience wrapper; use [`TrayIcon::try_show_menu`] for the details.
    pub fn show_menu(&self, autostart_enabled: bool, system_win_v_disabled: bool) -> TrayAction {
        match self.try_show_menu(autostart_enabled, system_win_v_disabled) {
            Ok(action) => action,
            Err(_) => TrayAction::None,
        }
    }

    /// Fallible form of [`TrayIcon::show_menu`].
    pub fn try_show_menu(
        &self,
        autostart_enabled: bool,
        system_win_v_disabled: bool,
    ) -> Result<TrayAction, TrayError> {
        let menu = build_tray_menu(autostart_enabled, system_win_v_disabled)?;
        unsafe {
            let mut pt = POINT::default();
            if let Err(e) = GetCursorPos(&mut pt) {
                let _ = DestroyMenu(menu);
                return Err(TrayError::from(e));
            }
            let _ = SetForegroundWindow(self.hwnd);
            let command = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            )
            .0 as u32;
            // Required by TrackPopupMenu docs so the menu dismisses properly.
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            Ok(action_from_command(command))
        }
    }

    /// Explicitly remove the icon and destroy its `HICON`. Idempotent.
    pub fn destroy(&mut self) {
        if self.added {
            let nid = base_nid(self.hwnd, self.uid);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if let Some(icon) = self.hicon.take() {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.destroy();
    }
}

// ---------------------------------------------------------------------------
// Context menu
// ---------------------------------------------------------------------------

unsafe fn append_item(
    menu: HMENU,
    flags: MENU_ITEM_FLAGS,
    id: u32,
    text: &str,
) -> Result<(), TrayError> {
    let wide = wide_null(text);
    AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr())).map_err(TrayError::from)
}

/// Load the embedded Windows `.ico` resource (ID 1) at the requested square size.
pub fn load_embedded_icon(size: i32) -> Option<HICON> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let handle = LoadImageW(
            module,
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        if handle.0.is_null() {
            None
        } else {
            Some(HICON(handle.0))
        }
    }
}

/// Build the settings / tray right-click menu.
pub fn build_tray_menu(
    autostart_enabled: bool,
    system_win_v_disabled: bool,
) -> Result<HMENU, TrayError> {
    unsafe {
        let menu = CreatePopupMenu().map_err(TrayError::from)?;

        let auto_flags = if autostart_enabled {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let replace_flags = if system_win_v_disabled {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        append_item(menu, auto_flags, MENU_ID_TOGGLE_AUTOSTART, "开机自动启动")?;
        append_item(
            menu,
            replace_flags,
            MENU_ID_TOGGLE_REPLACE_WIN_V,
            "彻底替代系统原版 Win+V",
        )?;
        append_item(menu, MF_STRING, MENU_ID_OPEN_HISTORY_DIR, "打开历史数据目录")?;
        append_item(menu, MF_STRING, MENU_ID_CLEAR_UNPINNED, "清空未置顶记录")?;
        AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()).map_err(TrayError::from)?;
        append_item(menu, MF_STRING, MENU_ID_EXIT, "退出")?;

        Ok(menu)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wm_app_tray_is_wm_app_plus_ten() {
        assert_eq!(WM_APP_TRAY, WM_APP + 10);
        assert_eq!(WM_APP_TRAY, 32778);
        assert_eq!(TRAY_ICON_ID, 1);
        assert_eq!(TRAY_TOOLTIP, "ClipFlow 剪贴板");
    }

    #[test]
    fn clipboard_icon_is_32_by_32_rgba_with_a_silhouette() {
        let px = clipboard_icon_rgba((0, 120, 215));
        assert_eq!(px.len(), ICON_SIZE * ICON_SIZE * 4);
        assert_eq!(px.len(), 4096);

        let alpha_at = |x: usize, y: usize| px[(y * ICON_SIZE + x) * 4 + 3];
        // Corners are fully transparent (rounded silhouette).
        assert_eq!(alpha_at(0, 0), 0);
        assert_eq!(alpha_at(31, 0), 0);
        assert_eq!(alpha_at(0, 31), 0);
        assert_eq!(alpha_at(31, 31), 0);
        // Centre of the sheet is opaque.
        assert_eq!(alpha_at(16, 16), 255);
        // The board edge is the accent colour.
        let centre = &px[(16 * ICON_SIZE + 16) * 4..(16 * ICON_SIZE + 16) * 4 + 4];
        assert_eq!(centre[3], 255);

        let opaque = px.chunks_exact(4).filter(|p| p[3] == 255).count();
        assert!(opaque > 200, "expected a visible icon, got {opaque} opaque pixels");
        assert!(opaque < ICON_SIZE * ICON_SIZE);
    }

    #[test]
    fn bgra_buffer_is_premultiplied_and_same_length() {
        let rgba = clipboard_icon_rgba((200, 30, 60));
        let bgra = clipboard_icon_bgra((200, 30, 60));
        assert_eq!(bgra.len(), rgba.len());
        for (i, (r, b)) in rgba.chunks_exact(4).zip(bgra.chunks_exact(4)).enumerate() {
            if r[3] == 0 {
                assert_eq!(b, [0, 0, 0, 0], "transparent pixel {i} must be zeroed");
            } else if r[3] == 255 {
                assert_eq!(b[0], r[2]);
                assert_eq!(b[1], r[1]);
                assert_eq!(b[2], r[0]);
                assert_eq!(b[3], 255);
            }
        }
    }

    #[test]
    fn tray_actions_map_all_menu_commands() {
        assert_eq!(action_from_command(MENU_ID_TOGGLE_AUTOSTART), TrayAction::ToggleAutostart);
        assert_eq!(action_from_command(MENU_ID_TOGGLE_REPLACE_WIN_V), TrayAction::ToggleReplaceSystemWinV);
        assert_eq!(action_from_command(MENU_ID_OPEN_HISTORY_DIR), TrayAction::OpenHistoryDir);
        assert_eq!(action_from_command(MENU_ID_CLEAR_UNPINNED), TrayAction::ClearUnpinned);
        assert_eq!(action_from_command(MENU_ID_EXIT), TrayAction::Exit);
        assert_eq!(action_from_command(0), TrayAction::None);
        assert_eq!(action_from_command(999), TrayAction::None);
        assert_eq!(TrayAction::default(), TrayAction::None);
    }

    #[test]
    fn menu_command_ids_are_distinct() {
        let ids = [
            MENU_ID_TOGGLE_AUTOSTART,
            MENU_ID_TOGGLE_REPLACE_WIN_V,
            MENU_ID_OPEN_HISTORY_DIR,
            MENU_ID_CLEAR_UNPINNED,
            MENU_ID_EXIT,
        ];
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
    }

    #[test]
    fn tray_menu_can_be_built_and_destroyed() {
        let menu = build_tray_menu(false, false).expect("CreatePopupMenu should succeed");
        assert!(!menu.is_invalid());
        unsafe {
            let _ = DestroyMenu(menu);
        }
        let menu2 = build_tray_menu(true, true).expect("checked menu should build");
        unsafe {
            let _ = DestroyMenu(menu2);
        }
    }

    #[test]
    fn clipboard_icon_can_be_created_and_destroyed() {
        let icon = create_clipboard_icon((0, 120, 215)).expect("CreateIconIndirect should work");
        assert!(!icon.is_invalid());
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
}
