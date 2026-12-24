//! WinV-RS stage 1 core library.
//!
//! This crate is the pure-Rust, native-Windows core behind the Win+V clipboard
//! panel. Stage 2's Direct2D/DirectWrite UI builds on these modules:
//!
//! * [`model`] — clipboard item data model and lightweight list metadata
//! * [`url`] — precise hyperlink extraction from arbitrary text
//! * [`storage`] — SQLite history + on-disk PNG image store
//! * [`image_codec`] — lossless PNG and DIB/DIBV5 conversion
//! * [`clipboard`] — Win32 clipboard read/write, privacy formats, self-write guard
//! * [`hotkey`] — low-level Win+V interception hook
//! * [`paste`] — foreground-window restore + SendInput Ctrl+V
//! * [`win_util`] — shell open/reveal, auto-start, single instance, theme,
//!   accent colour and cursor monitor work area
//! * [`ui`] — Fluent theme palette, pure layout / hit testing and tray icon

pub mod clipboard;
pub mod hotkey;
pub mod image_codec;
pub mod model;
pub mod paste;
pub mod storage;
pub mod ui;
pub mod url;
pub mod win_util;

pub use model::{ClipListItem, ClipboardItem, ItemKind};
pub use storage::Storage;
