//! Global `Win+V` interception engine.
//!
//! Runs `WH_KEYBOARD_LL` on its **own dedicated OS thread** so heavy UI work
//! (Direct3D/Direct2D initialization, WIC thumbnail decode, PNG encoding, or
//! clipboard retries) can never stall the hook past Windows' `LowLevelHooksTimeout`
//! (~300 ms) and cause Windows to silently detach the hook.
//!
//! Modifier state (`LWin` / `RWin` / `Ctrl` / `Alt` / `Shift`) is tracked
//! directly from the hook's own event stream (avoiding `GetAsyncKeyState` race
//! conditions on fast `Win+V` presses), and auto-repeat `WM_KEYDOWN` events are
//! swallowed cleanly so holding `Win+V` never double-toggles the popup.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread::{self, JoinHandle};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
    VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG,
    WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Message posted to the popup window when Win+V is pressed.
pub const WM_APP_TOGGLE_POPUP: u32 = WM_APP + 1;

/// Unassigned virtual key injected asynchronously to prevent the Start menu
/// from opening when the Win key is released after consuming `Win+V`.
const MASK_VK: u16 = 0xE8;
const LLKHF_INJECTED_FLAG: u32 = 0x10;
const WM_HOOK_SEND_MASK: u32 = WM_APP + 50;

static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOTKEY_PAUSED: AtomicBool = AtomicBool::new(false);
static SWALLOWED_V_KEY_UP: AtomicBool = AtomicBool::new(false);

// Direct modifier tracking updated synchronously inside the hook callback so
// rapid Win+V chords never race against `GetAsyncKeyState`.
static LWIN_DOWN: AtomicBool = AtomicBool::new(false);
static RWIN_DOWN: AtomicBool = AtomicBool::new(false);
static LAST_WIN_DOWN_TICK: AtomicU64 = AtomicU64::new(0);
const FAST_CHORD_GRACE_MS: u64 = 180;

static HOOK_THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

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
    (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

fn any_other_modifier_down() -> bool {
    [
        VK_CONTROL,
        VK_MENU,
        VK_SHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LMENU,
        VK_RMENU,
    ]
    .into_iter()
    .any(|vk| async_key_down(vk.0))
}

fn win_is_down() -> bool {
    if async_key_down(VK_LWIN.0) || async_key_down(VK_RWIN.0) {
        return true;
    }
    let tracked = LWIN_DOWN.load(Ordering::SeqCst) || RWIN_DOWN.load(Ordering::SeqCst);
    if tracked {
        let now = unsafe { GetTickCount64() };
        let last = LAST_WIN_DOWN_TICK.load(Ordering::SeqCst);
        if now.saturating_sub(last) <= FAST_CHORD_GRACE_MS {
            // Within the rapid-chord grace window: trust hook-tracked state even
            // if GetAsyncKeyState hasn't caught up yet.
            return true;
        }
        // Stale tracked state from a missed Win key-up (e.g. Win+L lock screen or UAC).
        LWIN_DOWN.store(false, Ordering::SeqCst);
        RWIN_DOWN.store(false, Ordering::SeqCst);
    }
    false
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
    if code >= 0 && lparam.0 != 0 {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let message = wparam.0 as u32;
        let vk_code = kb.vkCode;
        let injected = (kb.flags.0 & LLKHF_INJECTED_FLAG) != 0;
        let is_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        let is_up = message == WM_KEYUP || message == WM_SYSKEYUP;

        // Always keep Win modifier tracking accurate even when paused.
        if !injected {
            if vk_code == u32::from(VK_LWIN.0) {
                if is_down {
                    LWIN_DOWN.store(true, Ordering::SeqCst);
                    LAST_WIN_DOWN_TICK.store(GetTickCount64(), Ordering::SeqCst);
                } else if is_up {
                    LWIN_DOWN.store(false, Ordering::SeqCst);
                }
            } else if vk_code == u32::from(VK_RWIN.0) {
                if is_down {
                    RWIN_DOWN.store(true, Ordering::SeqCst);
                    LAST_WIN_DOWN_TICK.store(GetTickCount64(), Ordering::SeqCst);
                } else if is_up {
                    RWIN_DOWN.store(false, Ordering::SeqCst);
                }
            }
        }

        if !HOTKEY_PAUSED.load(Ordering::SeqCst) && vk_code == u32::from(VK_V.0) && !injected {
            if is_down {
                // Swallow auto-repeat V keydowns without double-toggling.
                if SWALLOWED_V_KEY_UP.load(Ordering::SeqCst) {
                    return LRESULT(1);
                }

                let win_down = win_is_down();

                if is_plain_win_v(vk_code, message, win_down, any_other_modifier_down()) {
                    SWALLOWED_V_KEY_UP.store(true, Ordering::SeqCst);

                    // Post mask-key injection to our own hook thread so this callback
                    // returns immediately (<0.05 ms) without calling SendInput inline.
                    let tid = HOOK_THREAD_ID.load(Ordering::SeqCst);
                    if tid != 0 {
                        let _ = PostThreadMessageW(tid, WM_HOOK_SEND_MASK, WPARAM(0), LPARAM(0));
                    }

                    let raw_target = TARGET_HWND.load(Ordering::SeqCst);
                    if raw_target != 0 {
                        let target = HWND(raw_target as *mut c_void);
                        let _ = PostMessageW(target, WM_APP_TOGGLE_POPUP, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }
            } else if is_up && SWALLOWED_V_KEY_UP.swap(false, Ordering::SeqCst) {
                return LRESULT(1);
            }
        }
    }

    let hook = HHOOK(HOOK_HANDLE.load(Ordering::SeqCst) as *mut c_void);
    CallNextHookEx(hook, code, wparam, lparam)
}

/// Install the process-wide `WH_KEYBOARD_LL` hook on a dedicated high-priority
/// message-loop thread so UI activity can never cause Windows to drop the hook.
pub fn install_hotkey_hook(target_hwnd: HWND) -> Result<(), String> {
    if target_hwnd.0.is_null() {
        return Err("install_hotkey_hook requires a non-null target HWND".into());
    }

    // Stop any existing hook thread cleanly before installing a new one.
    let _ = uninstall_hotkey_hook();

    TARGET_HWND.store(target_hwnd.0 as isize, Ordering::SeqCst);
    SWALLOWED_V_KEY_UP.store(false, Ordering::SeqCst);
    LWIN_DOWN.store(async_key_down(VK_LWIN.0), Ordering::SeqCst);
    RWIN_DOWN.store(async_key_down(VK_RWIN.0), Ordering::SeqCst);

    let (tx, rx) = mpsc::channel::<Result<(), String>>();

    let handle = thread::Builder::new()
        .name("winv-hotkey".to_string())
        .spawn(move || unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            let tid = GetCurrentThreadId();
            HOOK_THREAD_ID.store(tid, Ordering::SeqCst);

            let module = match GetModuleHandleW(None) {
                Ok(m) => m,
                Err(e) => {
                    let _ = tx.send(Err(format!("GetModuleHandleW failed: {e}")));
                    HOOK_THREAD_ID.store(0, Ordering::SeqCst);
                    return;
                }
            };

            let hook = match SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard_hook_proc),
                HINSTANCE(module.0),
                0,
            ) {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(format!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}")));
                    HOOK_THREAD_ID.store(0, Ordering::SeqCst);
                    return;
                }
            };

            HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
            let _ = tx.send(Ok(()));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_HOOK_SEND_MASK {
                    send_mask_key();
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let raw = HOOK_HANDLE.swap(0, Ordering::SeqCst);
            if raw != 0 {
                let _ = UnhookWindowsHookEx(HHOOK(raw as *mut c_void));
            }
            HOOK_THREAD_ID.store(0, Ordering::SeqCst);
        })
        .map_err(|e| format!("failed to spawn winv-hotkey thread: {e}"))?;

    match rx.recv() {
        Ok(Ok(())) => {
            if let Ok(mut guard) = HOOK_THREAD.lock() {
                *guard = Some(handle);
            }
            Ok(())
        }
        Ok(Err(e)) => {
            TARGET_HWND.store(0, Ordering::SeqCst);
            let _ = handle.join();
            Err(e)
        }
        Err(_) => {
            TARGET_HWND.store(0, Ordering::SeqCst);
            let _ = handle.join();
            Err("winv-hotkey thread exited unexpectedly before installing hook".into())
        }
    }
}

/// Remove the hook and stop its dedicated thread. Safe to call when no hook is
/// installed.
pub fn uninstall_hotkey_hook() -> Result<(), String> {
    TARGET_HWND.store(0, Ordering::SeqCst);
    SWALLOWED_V_KEY_UP.store(false, Ordering::SeqCst);
    LWIN_DOWN.store(false, Ordering::SeqCst);
    RWIN_DOWN.store(false, Ordering::SeqCst);

    let tid = HOOK_THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    if let Ok(mut guard) = HOOK_THREAD.lock() {
        if let Some(handle) = guard.take() {
            let _ = handle.join();
        }
    }

    let raw = HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe { UnhookWindowsHookEx(HHOOK(raw as *mut c_void)) }
            .map_err(|e| format!("UnhookWindowsHookEx failed: {e}"))?;
    }
    Ok(())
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
