#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! ClipFlow — pure-Rust native Windows 11 `Win+V` clipboard history manager.
//!
//! Features:
//! - Persistent SQLite (WAL) + on-disk PNG history that survives shutdown/reboot
//! - Native Windows 11 Fluent Acrylic UI rendered with DirectComposition + Direct2D + DirectWrite
//! - Full support for Text, Images, Files, and 1-click Hyperlink launching
//! - Kernel-level `RegisterHotKey` + dedicated-thread `Win+V` takeover, dark/light & Accent Color live sync

use clipflow::storage::Storage;
use clipflow::ui::window;
use clipflow::win_util::{self, SingleInstance, SingleInstanceError};

fn main() {
    // Installer / CLI maintenance flags (fast exit, no GUI).
    for arg in std::env::args().skip(1) {
        if arg == "--enable-replace-winv" {
            let _ = win_util::set_system_win_v_disabled(true);
            return;
        } else if arg == "--disable-replace-winv" {
            let _ = win_util::set_system_win_v_disabled(false);
            return;
        }
    }

    // Ensure only one background instance runs; launching again wakes the popup.
    let _instance = match SingleInstance::acquire_default() {
        Ok(guard) => guard,
        Err(SingleInstanceError::AlreadyRunning) => {
            win_util::wake_existing_instance();
            return;
        }
        Err(e) => {
            eprintln!("Failed to acquire single-instance mutex: {e}");
            return;
        }
    };

    let storage = match Storage::open_default() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to open clipboard history storage: {e}");
            return;
        }
    };

    if let Err(e) = window::run(storage) {
        eprintln!("ClipFlow exited with error: {e}");
    }
}
