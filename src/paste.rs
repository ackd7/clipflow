//! Delayed paste-back engine.
//!
//! After the popup hides, its owner calls [`trigger_paste`] with the window
//! that had focus before the popup opened. A worker thread waits briefly for
//! that window to become foreground again, clears any Win/Shift modifiers
//! that are still logically held, and injects Ctrl+V.

use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY, VK_CONTROL, VK_LSHIFT, VK_LWIN, VK_RSHIFT,
    VK_RWIN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SetForegroundWindow,
    ShowWindow, SW_RESTORE,
};

use crate::hotkey::pause_hotkey_hook;

const INITIAL_DELAY_MS: u64 = 60;
const FOREGROUND_TIMEOUT_MS: u64 = 400;
const FOREGROUND_POLL_MS: u64 = 10;
const FOCUS_SETTLE_MS: u64 = 20;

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

/// Synthetic key-up events for modifiers that may still be held when the
/// popup closes: both Win keys and both Shift keys.
fn modifier_release_inputs() -> [INPUT; 4] {
    [
        key_input(VK_LWIN.0, true),
        key_input(VK_RWIN.0, true),
        key_input(VK_LSHIFT.0, true),
        key_input(VK_RSHIFT.0, true),
    ]
}

/// Ctrl down, V down, V up, Ctrl up.
fn ctrl_v_inputs() -> [INPUT; 4] {
    [
        key_input(VK_CONTROL.0, false),
        key_input(VK_V.0, false),
        key_input(VK_V.0, true),
        key_input(VK_CONTROL.0, true),
    ]
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), String> {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(format!(
            "SendInput injected {sent} of {} keyboard events",
            inputs.len()
        ));
    }
    Ok(())
}

/// Wait until `target` is the foreground window continuously for the focus
/// settle interval (or the timeout expires).
fn wait_for_stable_foreground(target: HWND) -> bool {
    let deadline = Instant::now() + Duration::from_millis(FOREGROUND_TIMEOUT_MS);
    let mut stable_since: Option<Instant> = None;

    loop {
        let foreground = unsafe { GetForegroundWindow() };
        if foreground == target {
            let since = *stable_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(FOCUS_SETTLE_MS) {
                return true;
            }
        } else {
            stable_since = None;
        }

        if Instant::now() >= deadline {
            return foreground == target;
        }
        thread::sleep(Duration::from_millis(FOREGROUND_POLL_MS));
    }
}

fn try_attach_and_focus(target: HWND) {
    unsafe {
        let foreground = GetForegroundWindow();
        let foreground_tid = GetWindowThreadProcessId(foreground, None);
        let current_tid = GetCurrentThreadId();
        let mut attached = false;
        if foreground_tid != 0 && foreground_tid != current_tid {
            attached = AttachThreadInput(current_tid, foreground_tid, true).as_bool();
        }
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
        if attached {
            let _ = AttachThreadInput(current_tid, foreground_tid, false);
        }
    }
}

/// Synchronous paste core. Waits for the popup to disappear, focuses the
/// target, then injects Ctrl+V. Returns an error (without injecting anything)
/// if the target never became foreground, so keystrokes cannot land in an
/// unrelated window.
pub fn perform_paste(target_hwnd: HWND) -> Result<(), String> {
    if target_hwnd.0.is_null() {
        return Err("perform_paste requires a non-null target HWND".into());
    }

    thread::sleep(Duration::from_millis(INITIAL_DELAY_MS));

    unsafe {
        if IsIconic(target_hwnd).as_bool() {
            let _ = ShowWindow(target_hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(target_hwnd);
    }

    if !wait_for_stable_foreground(target_hwnd) {
        try_attach_and_focus(target_hwnd);
        if !wait_for_stable_foreground(target_hwnd) {
            return Err("target window did not become foreground; paste cancelled".into());
        }
    }

    // Keep our low-level hook out of the way while synthetic keys travel.
    let _pause = pause_hotkey_hook();

    // The physical Win key may still be down right after Win+V; a lingering
    // Shift would turn Ctrl+V into Ctrl+Shift+V. Release both sides first.
    send_inputs(&modifier_release_inputs())?;
    thread::sleep(Duration::from_millis(6));
    send_inputs(&ctrl_v_inputs())?;
    Ok(())
}

/// Fire-and-forget paste on a dedicated worker thread. The caller should
/// hide/deactivate its popup first and pass the previously foreground HWND.
pub fn trigger_paste(target_hwnd: HWND) {
    if target_hwnd.0.is_null() {
        return;
    }
    let target_raw = target_hwnd.0 as isize;
    let _ = thread::Builder::new()
        .name("winv-paste".to_string())
        .spawn(move || {
            let _ = perform_paste(HWND(target_raw as *mut core::ffi::c_void));
        });
}

// Keep LPARAM referenced on older windows-rs releases where some message
// helpers are re-exported from the Foundation module; this is a no-op type
// assertion and has no runtime cost.
#[allow(dead_code)]
fn _message_types_compile(_: LPARAM) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn vk_of(input: &INPUT) -> u16 {
        // SAFETY: every INPUT built in this module uses INPUT_KEYBOARD.
        unsafe { input.Anonymous.ki.wVk.0 }
    }

    fn is_key_up(input: &INPUT) -> bool {
        // SAFETY: every INPUT built in this module uses INPUT_KEYBOARD.
        unsafe { (input.Anonymous.ki.dwFlags.0 & KEYEVENTF_KEYUP.0) != 0 }
    }

    #[test]
    fn ctrl_v_sequence_is_ctrl_down_v_down_v_up_ctrl_up() {
        let inputs = ctrl_v_inputs();
        let expected = [
            (VK_CONTROL.0, false),
            (VK_V.0, false),
            (VK_V.0, true),
            (VK_CONTROL.0, true),
        ];
        for (input, (vk, up)) in inputs.iter().zip(expected) {
            assert_eq!(vk_of(input), vk);
            assert_eq!(is_key_up(input), up);
        }
    }

    #[test]
    fn modifier_release_clears_both_win_and_shift_keys() {
        let inputs = modifier_release_inputs();
        let vks: Vec<u16> = inputs.iter().map(vk_of).collect();
        assert_eq!(vks, vec![VK_LWIN.0, VK_RWIN.0, VK_LSHIFT.0, VK_RSHIFT.0]);
        assert!(inputs.iter().all(is_key_up));
    }
}
