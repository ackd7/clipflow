//! Win32 clipboard capture and publishing.
//!
//! Capture order follows the formats most applications put on the clipboard:
//! `CF_HDROP` (files), registered `PNG`, `CF_DIBV5`, `CF_DIB`, then
//! `CF_UNICODETEXT`. Every Win32 handle is released by a small RAII guard.

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::CFSTR_PREFERREDDROPEFFECT;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::image_codec::{dib_to_png, png_dimensions, png_to_dib};

const CLIPBOARD_RETRY_ATTEMPTS: u32 = 14;

/// Sequence number of the last clipboard change made by this process. The
/// clipboard listener compares incoming sequence numbers with this value so a
/// paste-back write is never ingested as a fresh user copy.
static LAST_SELF_WRITE_SEQUENCE: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedClipboard {
    Text(String),
    Image {
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    Files(Vec<String>),
}

// ---------------------------------------------------------------------------
// RAII Win32 guards
// ---------------------------------------------------------------------------

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct OwnedHGlobal(HGLOBAL);

impl OwnedHGlobal {
    fn alloc(bytes: &[u8]) -> Result<Self, String> {
        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1))
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
            let owned = Self(hglobal);
            let ptr = GlobalLock(owned.0);
            if ptr.is_null() {
                return Err("GlobalLock failed while filling clipboard memory".into());
            }
            if !bytes.is_empty() {
                ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            }
            // A zero return can mean the final unlock succeeded; GetLastError
            // disambiguates, but there is no useful recovery either way.
            let _ = GlobalUnlock(owned.0);
            Ok(owned)
        }
    }
}

impl Drop for OwnedHGlobal {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = GlobalFree(self.0);
            }
        }
    }
}

struct GlobalLockGuard {
    hglobal: HGLOBAL,
    ptr: *const u8,
}

impl GlobalLockGuard {
    fn new(hglobal: HGLOBAL) -> Result<Self, String> {
        let ptr = unsafe { GlobalLock(hglobal) };
        if ptr.is_null() {
            return Err("GlobalLock failed while reading clipboard data".into());
        }
        Ok(Self {
            hglobal,
            ptr: ptr.cast::<u8>(),
        })
    }

    fn as_bytes(&self) -> &[u8] {
        let len = unsafe { GlobalSize(self.hglobal) };
        if len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, len) }
        }
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = GlobalUnlock(self.hglobal);
        }
    }
}

struct ProcessHandleGuard(HANDLE);

impl Drop for ProcessHandleGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Clipboard open / raw memory
// ---------------------------------------------------------------------------

fn open_clipboard_retry() -> Result<ClipboardGuard, String> {
    let mut last_error = String::new();
    for attempt in 0..CLIPBOARD_RETRY_ATTEMPTS {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => return Ok(ClipboardGuard),
            Err(e) => {
                last_error = e.to_string();
                if attempt + 1 < CLIPBOARD_RETRY_ATTEMPTS {
                    thread::sleep(Duration::from_millis(4 + u64::from(attempt)));
                }
            }
        }
    }
    Err(format!(
        "OpenClipboard failed after {CLIPBOARD_RETRY_ATTEMPTS} attempts: {last_error}"
    ))
}

/// Copy a clipboard format into owned bytes. The caller must hold the
/// clipboard open (see `open_clipboard_retry`).
unsafe fn read_clipboard_bytes(format: u32) -> Result<Vec<u8>, String> {
    let handle = GetClipboardData(format)
        .map_err(|e| format!("GetClipboardData(0x{format:04x}) failed: {e}"))?;
    let hglobal = HGLOBAL(handle.0);
    let locked = GlobalLockGuard::new(hglobal)?;
    Ok(locked.as_bytes().to_vec())
}

/// Hand an HGLOBAL to the clipboard. On success the clipboard owns the
/// memory; on failure our `OwnedHGlobal` drop still frees it.
unsafe fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<(), String> {
    let owned = OwnedHGlobal::alloc(bytes)?;
    let raw = HANDLE(owned.0 .0);
    match SetClipboardData(format, raw) {
        Ok(_) => {
            // Ownership has transferred to the clipboard.
            let _ = ManuallyDrop::new(owned);
            Ok(())
        }
        Err(e) => Err(format!("SetClipboardData(0x{format:04x}) failed: {e}")),
    }
}

fn registered_png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

// ---------------------------------------------------------------------------
// Privacy formats and self-write suppression
// ---------------------------------------------------------------------------

/// `CanIncludeInClipboardHistory == 0` asks clipboard managers to skip an
/// entry. Any non-zero value permits normal history capture.
pub fn is_clipboard_history_value_blocked(value: u32) -> bool {
    value == 0
}

fn is_private_clipboard_open() -> bool {
    unsafe {
        // Password managers and similar apps mark secret payloads with this
        // registered format (presence alone is the signal).
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if exclude != 0 && IsClipboardFormatAvailable(exclude).is_ok() {
            return true;
        }

        let can_include = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if can_include != 0 && IsClipboardFormatAvailable(can_include).is_ok() {
            match read_clipboard_bytes(can_include) {
                Ok(bytes) if bytes.len() >= 4 => {
                    let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    if is_clipboard_history_value_blocked(value) {
                        return true;
                    }
                }
                // Present but unreadable/malformed: fail closed for privacy.
                _ => return true,
            }
        }
    }
    false
}

fn is_own_sequence(current: u32, remembered: u32) -> bool {
    remembered != 0 && current == remembered
}

/// True when `sequence` is the clipboard change caused by our own last write.
pub fn should_ignore_clipboard_sequence(sequence: u32) -> bool {
    is_own_sequence(sequence, LAST_SELF_WRITE_SEQUENCE.load(Ordering::SeqCst))
}

fn remember_own_clipboard_sequence(sequence: u32) {
    if sequence != 0 {
        LAST_SELF_WRITE_SEQUENCE.store(sequence, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// CF_HDROP (DROPFILES) pure codec
// ---------------------------------------------------------------------------

const DROPFILES_HEADER_BYTES: usize = 20;

/// Build a Unicode DROPFILES payload (`fWide = TRUE`, 20-byte header followed
/// by NUL-terminated UTF-16LE paths and a final extra NUL).
pub fn build_dropfiles_bytes<P: AsRef<str>>(paths: &[P]) -> Vec<u8> {
    let total_units: usize = paths
        .iter()
        .map(|p| p.as_ref().encode_utf16().count() + 1)
        .sum::<usize>()
        + 1;
    let mut out = Vec::with_capacity(DROPFILES_HEADER_BYTES + total_units * 2);
    out.extend_from_slice(&(DROPFILES_HEADER_BYTES as u32).to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC = FALSE
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE
    for path in paths {
        for unit in path.as_ref().encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    // Empty string terminator: the list ends with two consecutive NUL units.
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Parse a DROPFILES payload into file paths. The Unicode (`fWide != 0`)
/// representation is the normal CF_HDROP form; a legacy byte list is decoded
/// lossily as UTF-8 when encountered.
pub fn parse_dropfiles_bytes(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.len() < DROPFILES_HEADER_BYTES {
        return Err(format!(
            "DROPFILES payload is {} bytes, shorter than the 20-byte header",
            bytes.len()
        ));
    }
    let offset = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if offset < DROPFILES_HEADER_BYTES || offset > bytes.len() {
        return Err(format!(
            "DROPFILES pFiles offset {offset} is outside the payload ({} bytes)",
            bytes.len()
        ));
    }
    let wide = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) != 0;

    let mut out = Vec::new();
    let mut i = offset;
    if wide {
        if (bytes.len() - offset) % 2 != 0 {
            // GlobalSize may include one byte of allocator padding; only the
            // path data itself must be UTF-16 aligned.
            // An odd tail after a complete double-NUL is harmless.
        }
        'wide_entries: loop {
            let mut units: Vec<u16> = Vec::new();
            loop {
                if i + 2 > bytes.len() {
                    if units.is_empty() {
                        break 'wide_entries;
                    }
                    return Err("DROPFILES path is missing its UTF-16 terminator".into());
                }
                let unit = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
                i += 2;
                if unit == 0 {
                    break;
                }
                units.push(unit);
            }
            if units.is_empty() {
                break;
            }
            let path = String::from_utf16(&units)
                .map_err(|_| "DROPFILES path contains invalid UTF-16".to_string())?;
            out.push(path);
        }
    } else {
        'narrow_entries: loop {
            let mut entry: Vec<u8> = Vec::new();
            loop {
                if i >= bytes.len() {
                    if entry.is_empty() {
                        break 'narrow_entries;
                    }
                    return Err("DROPFILES path is missing its ANSI terminator".into());
                }
                let byte = bytes[i];
                i += 1;
                if byte == 0 {
                    break;
                }
                entry.push(byte);
            }
            if entry.is_empty() {
                break;
            }
            out.push(String::from_utf8_lossy(&entry).into_owned());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

fn decode_wide_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Read the clipboard. Returns `Ok(None)` when it is empty, private, or was
/// last written by this process (the self-write guard).
///
/// Priority: `CF_HDROP` -> registered `PNG` -> `CF_DIBV5` -> `CF_DIB` ->
/// `CF_UNICODETEXT`.
pub fn read_clipboard() -> Result<Option<CapturedClipboard>, String> {
    let _clipboard = open_clipboard_retry()?;

    // Check the sequence number after opening: the clipboard is locked now,
    // so the value cannot race with another writer while we inspect formats.
    let sequence = unsafe { GetClipboardSequenceNumber() };
    if should_ignore_clipboard_sequence(sequence) {
        return Ok(None);
    }

    if is_private_clipboard_open() {
        return Ok(None);
    }

    let mut last_error: Option<String> = None;

    // 1. Files (CF_HDROP).
    let hdrop_format = CF_HDROP.0 as u32;
    if unsafe { IsClipboardFormatAvailable(hdrop_format) }.is_ok() {
        match unsafe { read_clipboard_bytes(hdrop_format) }
            .and_then(|bytes| parse_dropfiles_bytes(&bytes))
        {
            Ok(paths) if !paths.is_empty() => return Ok(Some(CapturedClipboard::Files(paths))),
            Ok(_) => {}
            Err(e) => last_error = Some(format!("CF_HDROP: {e}")),
        }
    }

    // 2. PNG registered format (keeps alpha; preferred image representation).
    let png_format = registered_png_format();
    if png_format != 0 && unsafe { IsClipboardFormatAvailable(png_format) }.is_ok() {
        match unsafe { read_clipboard_bytes(png_format) }.and_then(|png_bytes| {
            let (width, height) = png_dimensions(&png_bytes)?;
            Ok((png_bytes, width, height))
        }) {
            Ok((png_bytes, width, height)) => {
                return Ok(Some(CapturedClipboard::Image {
                    png_bytes,
                    width,
                    height,
                }))
            }
            Err(e) => last_error = Some(format!("PNG clipboard format: {e}")),
        }
    }

    // 3. CF_DIBV5, then CF_DIB, normalized to PNG for storage.
    for (name, format) in [("CF_DIBV5", CF_DIBV5.0 as u32), ("CF_DIB", CF_DIB.0 as u32)] {
        if unsafe { IsClipboardFormatAvailable(format) }.is_ok() {
            match unsafe { read_clipboard_bytes(format) }.and_then(|dib| dib_to_png(&dib)) {
                Ok((png_bytes, width, height)) => {
                    return Ok(Some(CapturedClipboard::Image {
                        png_bytes,
                        width,
                        height,
                    }))
                }
                Err(e) => last_error = Some(format!("{name}: {e}")),
            }
        }
    }

    // 4. Unicode text.
    let text_format = CF_UNICODETEXT.0 as u32;
    if unsafe { IsClipboardFormatAvailable(text_format) }.is_ok() {
        match unsafe { read_clipboard_bytes(text_format) } {
            Ok(bytes) => {
                let text = decode_wide_text(&bytes);
                if !text.is_empty() {
                    return Ok(Some(CapturedClipboard::Text(text)));
                }
            }
            Err(e) => last_error = Some(format!("CF_UNICODETEXT: {e}")),
        }
    }

    match last_error {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn write_clipboard<F>(fill: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    let clipboard = open_clipboard_retry()?;
    let before = unsafe { GetClipboardSequenceNumber() };
    let result = (|| {
        unsafe { EmptyClipboard() }.map_err(|e| format!("EmptyClipboard failed: {e}"))?;
        fill()
    })();
    let after = unsafe { GetClipboardSequenceNumber() };
    drop(clipboard);

    // Mark our write even if only some formats were published: a partial
    // write is still ours and must not be ingested as a user copy.
    if result.is_ok() || after != before {
        let sequence = if after != before {
            after
        } else {
            unsafe { GetClipboardSequenceNumber() }
        };
        remember_own_clipboard_sequence(sequence);
    }
    result
}

/// Publish Unicode text as `CF_UNICODETEXT`.
pub fn write_text(text: &str) -> Result<(), String> {
    let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16().chain(std::iter::once(0)) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let format = CF_UNICODETEXT.0 as u32;
    write_clipboard(|| unsafe { set_clipboard_bytes(format, &bytes) })
}

/// Publish an image in two formats at once: registered `PNG` (lossless RGBA)
/// and classic `CF_DIB` (32bpp BGRA, bottom-up BITMAPINFOHEADER).
pub fn write_image(png_bytes: &[u8]) -> Result<(), String> {
    let (dib, _width, _height) = png_to_dib(png_bytes)?;
    let png_format = registered_png_format();
    if png_format == 0 {
        return Err("RegisterClipboardFormatW(PNG) failed".into());
    }
    let dib_format = CF_DIB.0 as u32;
    write_clipboard(|| unsafe {
        set_clipboard_bytes(png_format, png_bytes)?;
        set_clipboard_bytes(dib_format, &dib)
    })
}

/// Publish file paths as `CF_HDROP` plus `Preferred DropEffect = DROPEFFECT_COPY`.
pub fn write_files<P: AsRef<str>>(paths: &[P]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("write_files requires at least one path".into());
    }
    if paths.iter().any(|p| {
        let p = p.as_ref();
        p.is_empty() || p.contains('\0')
    }) {
        return Err("file paths must be non-empty and contain no NUL".into());
    }
    let dropfiles = build_dropfiles_bytes(paths);
    let hdrop_format = CF_HDROP.0 as u32;
    let effect_format = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
    if effect_format == 0 {
        return Err("RegisterClipboardFormatW(Preferred DropEffect) failed".into());
    }
    let effect = DROPEFFECT_COPY.0.to_le_bytes();
    write_clipboard(|| unsafe {
        set_clipboard_bytes(hdrop_format, &dropfiles)?;
        set_clipboard_bytes(effect_format, &effect)
    })
}

// ---------------------------------------------------------------------------
// Source application
// ---------------------------------------------------------------------------

fn process_name_for_window(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _process_guard = ProcessHandleGuard(process);

    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    }
    .ok()?;
    if length == 0 || length as usize > buffer.len() {
        return None;
    }
    let full_path = String::from_utf16_lossy(&buffer[..length as usize]);
    std::path::Path::new(&full_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Executable file name (for example `chrome.exe`) of the clipboard owner,
/// falling back to the current foreground window's process.
pub fn get_clipboard_source_app() -> Option<String> {
    if let Ok(owner) = unsafe { GetClipboardOwner() } {
        if let Some(name) = process_name_for_window(owner) {
            return Some(name);
        }
    }
    let foreground = unsafe { GetForegroundWindow() };
    process_name_for_window(foreground)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_round_trip_multiple_files() {
        let paths = vec![
            "C:\\Users\\alice\\one.txt".to_string(),
            "D:\\archive\\two.bin".to_string(),
            "E:\\photos\\three.png".to_string(),
        ];
        let bytes = build_dropfiles_bytes(&paths);
        assert_eq!(&bytes[0..4], &20u32.to_le_bytes());
        assert_eq!(i32::from_le_bytes(bytes[16..20].try_into().unwrap()), 1);
        assert_eq!(parse_dropfiles_bytes(&bytes).unwrap(), paths);
    }

    #[test]
    fn dropfiles_round_trip_chinese_paths() {
        let paths = vec![
            "C:\\用户\\张三\\文档\\季度报告.docx".to_string(),
            "D:\\资料\\项目一\\会议纪要.txt".to_string(),
        ];
        let bytes = build_dropfiles_bytes(&paths);
        assert_eq!(parse_dropfiles_bytes(&bytes).unwrap(), paths);
    }

    #[test]
    fn dropfiles_round_trip_spaces_in_paths() {
        let paths = vec![
            "C:\\Users\\Alice Smith\\My Documents\\annual report 2026.pdf".to_string(),
            "D:\\shared folder\\with spaces\\final draft (v2).docx".to_string(),
        ];
        let bytes = build_dropfiles_bytes(&paths);
        assert_eq!(parse_dropfiles_bytes(&bytes).unwrap(), paths);
    }

    #[test]
    fn dropfiles_accepts_str_slices_and_has_double_nul_terminator() {
        let bytes = build_dropfiles_bytes(&["C:\\a b\\c.txt", "C:\\d.txt"]);
        assert_eq!(
            parse_dropfiles_bytes(&bytes).unwrap(),
            vec!["C:\\a b\\c.txt", "C:\\d.txt"]
        );
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    }

    #[test]
    fn dropfiles_rejects_truncated_or_invalid_headers() {
        assert!(parse_dropfiles_bytes(&[0u8; 19]).is_err());
        let mut bytes = build_dropfiles_bytes(&["C:\\x.txt"]);
        bytes[0..4].copy_from_slice(&8u32.to_le_bytes());
        assert!(parse_dropfiles_bytes(&bytes).is_err());
        let mut bytes = build_dropfiles_bytes(&["C:\\x.txt"]);
        bytes[0..4].copy_from_slice(&999u32.to_le_bytes());
        assert!(parse_dropfiles_bytes(&bytes).is_err());
        // Truncate in the middle of the UTF-16 path text.
        let bytes = build_dropfiles_bytes(&["C:\\abcdef.txt"]);
        assert!(parse_dropfiles_bytes(&bytes[..30]).is_err());
    }

    #[test]
    fn privacy_history_value_zero_blocks_and_nonzero_allows() {
        assert!(is_clipboard_history_value_blocked(0));
        assert!(!is_clipboard_history_value_blocked(1));
        assert!(!is_clipboard_history_value_blocked(u32::MAX));
    }

    #[test]
    fn own_sequence_matches_only_the_remembered_nonzero_value() {
        assert!(is_own_sequence(42, 42));
        assert!(!is_own_sequence(43, 42));
        assert!(!is_own_sequence(0, 0));
        assert!(!is_own_sequence(1, 0));
    }

    #[test]
    fn wide_text_decode_stops_at_nul() {
        let mut bytes = Vec::new();
        for u in "hello 世界\0ignored".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_wide_text(&bytes), "hello 世界");
    }
}
