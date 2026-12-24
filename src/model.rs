//! Data model for clipboard history items.
//!
//! `ClipboardItem` is the single in-memory representation used by the storage
//! layer, the UI and (de)serialization. All timestamps are Unix epoch
//! milliseconds (UTC).

use serde::{Deserialize, Serialize};

/// The kind of payload a clipboard history entry holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    /// Plain text (may contain URLs).
    Text,
    /// A bitmap stored as PNG on disk.
    Image,
    /// One or more files copied from Explorer (CF_HDROP).
    Files,
}

impl ItemKind {
    /// Stable identifier used in SQLite and JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Text => "text",
            ItemKind::Image => "image",
            ItemKind::Files => "files",
        }
    }

    /// Parse the stable identifier back into an `ItemKind`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "text" => Some(ItemKind::Text),
            "image" => Some(ItemKind::Image),
            "files" => Some(ItemKind::Files),
            _ => None,
        }
    }
}

impl std::fmt::Display for ItemKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single clipboard history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardItem {
    /// SQLite row id (unique, monotonically increasing).
    pub id: i64,
    /// Payload kind.
    pub kind: ItemKind,
    /// SHA-256 (lower-case hex) of the payload; the dedupe key within a kind.
    pub content_hash: String,
    /// Short single-line preview for list rendering.
    pub text_preview: String,
    /// Full text for `Text` items; newline-joined paths for `Files`; empty for images.
    pub full_text: String,
    /// URLs extracted from `full_text` (first-seen order, de-duplicated).
    pub urls: Vec<String>,
    /// Relative path (under the data directory) of the PNG for `Image` items,
    /// e.g. `images/<sha256>.png`.
    pub image_path: Option<String>,
    /// Image width in pixels (0 for non-image items).
    pub image_width: u32,
    /// Image height in pixels (0 for non-image items).
    pub image_height: u32,
    /// Absolute file paths for `Files` items.
    pub file_paths: Vec<String>,
    /// Pinned items are protected from "clear unpinned" and sort first.
    pub pinned: bool,
    /// First insertion time (Unix millis); never changes on re-copy.
    pub created_at: i64,
    /// Last time this payload was seen/copied (Unix millis); bumped on re-copy.
    pub updated_at: i64,
    /// Foreground application that produced the copy, if known.
    pub source_app: Option<String>,
}

/// Lightweight metadata for list rendering. The full text, URL list and file
/// list are loaded on demand via [`crate::storage::Storage::get_item`], and
/// image bytes are loaded on demand from `image_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipListItem {
    pub id: i64,
    pub kind: ItemKind,
    pub content_hash: String,
    pub text_preview: String,
    pub image_path: Option<String>,
    pub image_width: u32,
    pub image_height: u32,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub source_app: Option<String>,
}

impl From<&ClipboardItem> for ClipListItem {
    fn from(item: &ClipboardItem) -> Self {
        Self {
            id: item.id,
            kind: item.kind,
            content_hash: item.content_hash.clone(),
            text_preview: item.text_preview.clone(),
            image_path: item.image_path.clone(),
            image_width: item.image_width,
            image_height: item.image_height,
            pinned: item.pinned,
            created_at: item.created_at,
            updated_at: item.updated_at,
            source_app: item.source_app.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_kind_round_trips() {
        for kind in [ItemKind::Text, ItemKind::Image, ItemKind::Files] {
            assert_eq!(ItemKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(ItemKind::parse("bogus"), None);
        assert_eq!(ItemKind::parse(""), None);
    }

    #[test]
    fn clipboard_item_serde_round_trip() {
        let item = ClipboardItem {
            id: 7,
            kind: ItemKind::Text,
            content_hash: "abc123".into(),
            text_preview: "hello".into(),
            full_text: "hello https://example.com".into(),
            urls: vec!["https://example.com".into()],
            image_path: None,
            image_width: 0,
            image_height: 0,
            file_paths: vec![],
            pinned: true,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_001_000,
            source_app: Some("notepad.exe".into()),
        };
        let json = serde_json::to_string(&item).unwrap();
        let back: ClipboardItem = serde_json::from_str(&json).unwrap();
        assert_eq!(item, back);
        // Kind is serialized as a plain lower-case string.
        assert!(json.contains("\"kind\":\"text\""));
    }
}
