//! Global low-level keyboard hook for the Win+V chord.
//!
//! The hook swallows the physical Win+V key-down (and its matching key-up)
//! and posts [`WM_APP_TOGGLE_POPUP`] to the application's popup window. A
//! synthetic unused "mask" key tells the shell that another key was pressed
//! while Win was held, preventing the Start menu from opening when Win is
//! released.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU,
    VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Message posted to the popup window when Win+V is pressed.
pub const WM_APP_TOGGLE_POPUP: u32 = WM_APP + 1;

/// Unassigned virtual key used only to suppress the shell's Win-key release
/// behaviour after we consume the chord.
const MASK_VK: u16 = 0xE8;
const LLKHF_INJECTED_FLAG: u32 = 0x10;

static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static HOTKEY_PAUSED: AtomicBool = AtomicBool::new(false);
static SWALLOWED_V_KEY_UP: AtomicBool = AtomicBool::new(false);

/// Temporarily pause chord interception while synthetic input is being sent.
/// Nested guards restore the previous pause state when dropped.
pub struct HotkeyPauseGuard {
    previous: bool,
}

impl HotkeyPauseGuard {
    pub fn new() -> Self {
        Self {
            previous: HOTKEY_PAUSED.swap(true, Ordering::SeqCst),
        }
    }
}

impl Default for HotkeyPauseGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HotkeyPauseGuard {
    fn drop(&mut self) {
        HOTKEY_PAUSED.store(self.previous, Ordering::SeqCst);
    }
}

/// Pause or resume chord interception. Used by the paste engine around
/// synthetic Ctrl+V so a still-held Win key cannot turn it into Win+V.
pub fn set_hotkey_hook_paused(paused: bool) {
    HOTKEY_PAUSED.store(paused, Ordering::SeqCst);
}

pub fn is_hotkey_hook_paused() -> bool {
    HOTKEY_PAUSED.load(Ordering::SeqCst)
}

pub fn pause_hotkey_hook() -> HotkeyPauseGuard {
    HotkeyPauseGuard::new()
}

fn async_key_down(vk: u16) -> bool {
    // High bit set means the key is currently down.
    (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

fn any_other_modifier_down() -> bool {
    [
        VK_CONTROL,
        VK_MENU,
        VK_SHIFT,
        VIRTUAL_KEY(0xA2), // VK_LCONTROL
        VIRTUAL_KEY(0xA3), // VK_RCONTROL
        VIRTUAL_KEY(0xA0), // VK_LSHIFT
        VIRTUAL_KEY(0xA1), // VK_RSHIFT
        VIRTUAL_KEY(0xA4), // VK_LMENU
        VIRTUAL_KEY(0xA5), // VK_RMENU
    ]
    .into_iter()
    .any(|vk| async_key_down(vk.0))
}

/// Pure chord classification, kept separate so it can be unit tested without
/// injecting keyboard input.
fn is_plain_win_v(vk_code: u32, message: u32, win_down: bool, other_modifier_down: bool) -> bool {
    vk_code == u32::from(VK_V.0)
        && (message == WM_KEYDOWN || message == WM_SYSKEYDOWN)
        && win_down
        && !other_modifier_down
}

fn key_input(vk: u16, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) as u16 };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Send a harmless down/up pair for the unassigned mask key.
fn send_mask_key() {
    let inputs = [key_input(MASK_VK, false), key_input(MASK_VK, true)];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

unsafe extern "system" fn keyboard_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && !HOTKEY_PAUSED.load(Ordering::SeqCst) && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let message = wparam.0 as u32;
        let vk_code = kb.vkCode;
        let injected = (kb.flags.0 & LLKHF_INJECTED_FLAG) != 0;

        if vk_code == u32::from(VK_V.0) && !injected {
            let is_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            let is_up = message == WM_KEYUP || message == WM_SYSKEYUP;

            if is_down {
                let win_down = async_key_down(VK_LWIN.0) || async_key_down(VK_RWIN.0);
                if is_plain_win_v(vk_code, message, win_down, any_other_modifier_down()) {
                    SWALLOWED_V_KEY_UP.store(true, Ordering::SeqCst);
                    // Must run before returning, while Win is still logically
                    // held, so the shell never sees a bare Win release.
                    send_mask_key();
                    let raw_target = TARGET_HWND.load(Ordering::SeqCst);
                    if raw_target != 0 {
                        let target = HWND(raw_target as *mut c_void);
                        let _ = PostMessageW(target, WM_APP_TOGGLE_POPUP, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }
            } else if is_up && SWALLOWED_V_KEY_UP.swap(false, Ordering::SeqCst) {
                // Swallow the matching release even if Win was released first.
                return LRESULT(1);
            }
        }
    }

    let hook = HHOOK(HOOK_HANDLE.load(Ordering::SeqCst) as *mut c_void);
    CallNextHookEx(hook, code, wparam, lparam)
}

/// Install the process-wide WH_KEYBOARD_LL hook. The calling thread must pump
/// messages for the hook callback to run. Installing again replaces the old
/// hook and target.
pub fn install_hotkey_hook(target_hwnd: HWND) -> Result<(), String> {
    if target_hwnd.0.is_null() {
        return Err("install_hotkey_hook requires a non-null target HWND".into());
    }

    let previous = HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if previous != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(previous as *mut c_void));
        }
    }

    TARGET_HWND.store(target_hwnd.0 as isize, Ordering::SeqCst);
    SWALLOWED_V_KEY_UP.store(false, Ordering::SeqCst);

    let module =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    match unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook_proc),
            HINSTANCE(module.0),
            0,
        )
    } {
        Ok(hook) => {
            HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
            Ok(())
        }
        Err(e) => {
            TARGET_HWND.store(0, Ordering::SeqCst);
            Err(format!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"))
        }
    }
}

/// Remove the hook and clear the target. Safe to call when no hook is
/// installed; should normally be called on the installing/UI thread.
pub fn uninstall_hotkey_hook() -> Result<(), String> {
    let raw = HOOK_HANDLE.swap(0, Ordering::SeqCst);
    TARGET_HWND.store(0, Ordering::SeqCst);
    SWALLOWED_V_KEY_UP.store(false, Ordering::SeqCst);
    if raw == 0 {
        return Ok(());
    }
    unsafe { UnhookWindowsHookEx(HHOOK(raw as *mut c_void)) }
        .map_err(|e| format!("UnhookWindowsHookEx failed: {e}"))
}

/// Current target HWND, or null when no hook is installed.
pub fn hotkey_target() -> HWND {
    HWND(TARGET_HWND.load(Ordering::SeqCst) as *mut c_void)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_win_v_predicate_requires_win_v_without_other_modifiers() {
        let v = u32::from(VK_V.0);
        assert!(is_plain_win_v(v, WM_KEYDOWN, true, false));
        assert!(is_plain_win_v(v, WM_SYSKEYDOWN, true, false));
        assert!(!is_plain_win_v(v, WM_KEYDOWN, false, false));
        assert!(!is_plain_win_v(v, WM_KEYDOWN, true, true));
        assert!(!is_plain_win_v(v, WM_KEYUP, true, false));
        assert!(!is_plain_win_v(
            u32::from(VK_CONTROL.0),
            WM_KEYDOWN,
            true,
            false
        ));
    }

    #[test]
    fn pause_guard_is_nested_and_restores_previous_state() {
        set_hotkey_hook_paused(false);
        assert!(!is_hotkey_hook_paused());
        {
            let _outer = pause_hotkey_hook();
            assert!(is_hotkey_hook_paused());
            {
                let _inner = pause_hotkey_hook();
                assert!(is_hotkey_hook_paused());
            }
            assert!(is_hotkey_hook_paused());
        }
        assert!(!is_hotkey_hook_paused());
    }
}
