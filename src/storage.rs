//! SQLite + PNG-on-disk persistence layer.
//!
//! Layout of a data directory (default `%LOCALAPPDATA%\WinVRs`):
//!
//! ```text
//! <dir>/
//!   history.db          SQLite database (WAL mode)
//!   history.db-wal      write-ahead log (while open / not yet checkpointed)
//!   history.db-shm      WAL shared-memory index
//!   images/<sha256>.png cached clipboard images, content-addressed
//! ```
//!
//! Durability: the database runs in `journal_mode = WAL` with
//! `synchronous = NORMAL`. In WAL mode a committed transaction is a single
//! write to the WAL file, so a process crash never loses committed history;
//! `NORMAL` only skips the per-commit fsync (a power cut / OS crash can lose
//! the very last commit but never corrupts the database). Call
//! [`Storage::checkpoint`] on shutdown to fold the WAL back into `history.db`.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Row};
use sha2::{Digest, Sha256};

use crate::model::{ClipListItem, ClipboardItem, ItemKind};
use crate::url::extract_urls;

/// Maximum number of characters kept in `text_preview`.
const PREVIEW_MAX_CHARS: usize = 240;
/// Maximum number of lines kept in `text_preview`.
const PREVIEW_MAX_LINES: usize = 4;
/// Marker file next to `clipflow.exe` that activates portable mode.
pub const PORTABLE_MARKER_FILE: &str = "portable.flag";
/// Default retention period for unpinned history items (7 days).
pub const RETENTION_DAYS: i64 = 7;
/// Default retention duration in milliseconds (7 days).
pub const RETENTION_MS: i64 = RETENTION_DAYS * 86_400_000;

const ITEM_COLUMNS: &str = "id, kind, content_hash, text_preview, full_text, urls, \
     image_path, image_width, image_height, file_paths, pinned, created_at, updated_at, source_app";

/// Columns needed to render the history list (no full text / URL / file lists).
const LIST_COLUMNS: &str = "id, kind, content_hash, text_preview, image_path, \
     image_width, image_height, pinned, created_at, updated_at, source_app";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    kind          TEXT    NOT NULL CHECK (kind IN ('text', 'image', 'files')),
    content_hash  TEXT    NOT NULL,
    text_preview  TEXT    NOT NULL DEFAULT '',
    full_text     TEXT    NOT NULL DEFAULT '',
    urls          TEXT    NOT NULL DEFAULT '[]',
    image_path    TEXT,
    image_width   INTEGER NOT NULL DEFAULT 0,
    image_height  INTEGER NOT NULL DEFAULT 0,
    file_paths    TEXT    NOT NULL DEFAULT '[]',
    pinned        INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    source_app    TEXT,
    UNIQUE (kind, content_hash)
);
CREATE INDEX IF NOT EXISTS idx_items_order
    ON items (pinned DESC, updated_at DESC, id DESC);
"#;

/// Errors returned by the storage layer.
#[derive(Debug)]
pub enum StorageError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// No item with this id exists.
    NotFound(i64),
    /// The caller passed unusable input (e.g. an empty file list).
    InvalidInput(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            StorageError::Io(e) => write!(f, "io error: {e}"),
            StorageError::Json(e) => write!(f, "json error: {e}"),
            StorageError::NotFound(id) => write!(f, "clipboard item {id} not found"),
            StorageError::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StorageError::Sqlite(e) => Some(e),
            StorageError::Io(e) => Some(e),
            StorageError::Json(e) => Some(e),
            StorageError::NotFound(_) | StorageError::InvalidInput(_) => None,
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(e: rusqlite::Error) -> Self {
        StorageError::Sqlite(e)
    }
}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        StorageError::Io(e)
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(e: serde_json::Error) -> Self {
        StorageError::Json(e)
    }
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, StorageError>;

/// Handle to the clipboard history database and its image cache directory.
pub struct Storage {
    conn: Connection,
    dir: PathBuf,
}

impl Storage {
    /// Resolve the data directory given executable directory, portable flag,
    /// and `%LOCALAPPDATA%`. Extracted for deterministic unit testing.
    pub fn resolve_data_dir(
        exe_dir: Option<&Path>,
        portable: bool,
        local_app_data: Option<&Path>,
    ) -> PathBuf {
        if portable {
            if let Some(dir) = exe_dir {
                return dir.join("data");
            }
        }
        match local_app_data {
            Some(v) if !v.as_os_str().is_empty() => v.join("ClipFlow"),
            _ => std::env::temp_dir().join("ClipFlow"),
        }
    }

    /// True when running in portable mode (`--portable` CLI flag or a
    /// `portable.flag` file beside `clipflow.exe`).
    pub fn is_portable() -> bool {
        if std::env::args_os().any(|a| a == "--portable") {
            return true;
        }
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(PORTABLE_MARKER_FILE).exists()))
            .unwrap_or(false)
    }

    /// Default data directory: `<exe_dir>\data` in portable mode, otherwise
    /// `%LOCALAPPDATA%\ClipFlow`.
    pub fn default_dir() -> PathBuf {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        Self::resolve_data_dir(exe_dir.as_deref(), Self::is_portable(), local.as_deref())
    }

    /// Open (creating if needed) the database in the default data directory.
    /// When upgrading from legacy `WinVRs`, seamlessly copies existing history
    /// into `%LOCALAPPDATA%\ClipFlow` if no ClipFlow database exists yet.
    pub fn open_default() -> Result<Self> {
        let target = Self::default_dir();
        if !Self::is_portable() && !target.join("history.db").exists() {
            if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                let legacy = local.join("WinVRs");
                if legacy.join("history.db").exists() {
                    let _ = migrate_legacy_dir(&legacy, &target);
                }
            }
        }
        let storage = Self::open_at(&target)?;
        let _ = storage.prune_expired();
        Ok(storage)
    }

    /// Open (creating if needed) the database in an explicit directory.
    ///
    /// Creates `<dir>/images/`, enables WAL + `synchronous = NORMAL`, and
    /// applies the schema.
    pub fn open_at(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir.join("images"))?;
        let conn = Connection::open(dir.join("history.db"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // `PRAGMA journal_mode` returns a row ("wal"), so it must be queried.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn,
            dir: dir.to_path_buf(),
        })
    }

    /// The data directory this handle was opened on.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Absolute path of an image item's PNG on disk.
    pub fn image_abs_path(&self, item: &ClipboardItem) -> Option<PathBuf> {
        item.image_path.as_ref().map(|rel| self.dir.join(rel))
    }

    /// Load an image's PNG bytes on demand from disk. Returns
    /// [`StorageError::InvalidInput`] when the item is not an image.
    pub fn load_image_png(&self, id: i64) -> Result<Vec<u8>> {
        let item = self.get_item(id)?.ok_or(StorageError::NotFound(id))?;
        let rel = item.image_path.ok_or_else(|| {
            StorageError::InvalidInput(format!("clipboard item {id} has no image payload"))
        })?;
        Ok(fs::read(self.dir.join(rel))?)
    }

    /// Fold the WAL back into the main database file. Safe to call at any time;
    /// intended for clean shutdown.
    pub fn checkpoint(&self) -> Result<()> {
        let _busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| r.get(0))?;
        Ok(())
    }

    // ------------------------------------------------------------------ upserts

    /// Insert or refresh a text entry (no source application recorded).
    pub fn upsert_text(&self, text: &str) -> Result<ClipboardItem> {
        self.upsert_text_with_source(text, None)
    }

    /// Insert or refresh a text entry.
    ///
    /// The same text always maps to the same row (same `content_hash`): the
    /// row keeps its `id`, `created_at` and `pinned` flag, while `updated_at`
    /// is bumped so the entry moves back to the top of the history.
    pub fn upsert_text_with_source(
        &self,
        text: &str,
        source_app: Option<&str>,
    ) -> Result<ClipboardItem> {
        let hash = sha256_hex(text.as_bytes());
        let urls = extract_urls(text);
        let urls_json = serde_json::to_string(&urls)?;
        let preview = make_preview(text);
        let now = now_millis();
        let id: i64 = self.conn.query_row(
            "INSERT INTO items
                 (kind, content_hash, text_preview, full_text, urls, pinned, created_at, updated_at, source_app)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6, ?7)
             ON CONFLICT(kind, content_hash) DO UPDATE SET
                 text_preview = excluded.text_preview,
                 full_text    = excluded.full_text,
                 urls         = excluded.urls,
                 source_app   = COALESCE(excluded.source_app, items.source_app),
                 updated_at   = MAX(excluded.updated_at, items.updated_at + 1)
             RETURNING id",
            params![
                ItemKind::Text.as_str(),
                hash,
                preview,
                text,
                urls_json,
                now,
                source_app
            ],
            |r| r.get(0),
        )?;
        self.get_item(id)?.ok_or(StorageError::NotFound(id))
    }

    /// Insert or refresh an image entry, storing the PNG at
    /// `<dir>/images/<sha256>.png`.
    pub fn upsert_image(&self, png_bytes: &[u8], width: u32, height: u32) -> Result<ClipboardItem> {
        self.upsert_image_with_source(png_bytes, width, height, None)
    }

    /// Like [`Storage::upsert_image`], also recording the source application.
    pub fn upsert_image_with_source(
        &self,
        png_bytes: &[u8],
        width: u32,
        height: u32,
        source_app: Option<&str>,
    ) -> Result<ClipboardItem> {
        if png_bytes.is_empty() {
            return Err(StorageError::InvalidInput("png_bytes is empty".into()));
        }
        let hash = sha256_hex(png_bytes);
        let file_name = format!("{hash}.png");
        let rel = format!("images/{file_name}");
        let abs = self.dir.join("images").join(&file_name);
        if !abs.exists() {
            fs::write(&abs, png_bytes)?;
        }
        let preview = format!("PNG {width}x{height}");
        let now = now_millis();
        let id: i64 = self.conn.query_row(
            "INSERT INTO items
                 (kind, content_hash, text_preview, image_path, image_width, image_height, pinned, created_at, updated_at, source_app)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?7, ?8)
             ON CONFLICT(kind, content_hash) DO UPDATE SET
                 text_preview = excluded.text_preview,
                 image_path   = excluded.image_path,
                 image_width  = excluded.image_width,
                 image_height = excluded.image_height,
                 source_app   = COALESCE(excluded.source_app, items.source_app),
                 updated_at   = MAX(excluded.updated_at, items.updated_at + 1)
             RETURNING id",
            params![
                ItemKind::Image.as_str(),
                hash,
                preview,
                rel,
                width as i64,
                height as i64,
                now,
                source_app
            ],
            |r| r.get(0),
        )?;
        self.get_item(id)?.ok_or(StorageError::NotFound(id))
    }

    /// Insert or refresh a copied-files entry (Explorer multi-selection).
    pub fn upsert_files<S: AsRef<str>>(&self, paths: &[S]) -> Result<ClipboardItem> {
        self.upsert_files_with_source(paths, None)
    }

    /// Like [`Storage::upsert_files`], also recording the source application.
    ///
    /// Paths are trimmed, empty entries dropped and exact duplicates removed
    /// (first-seen order kept). An empty effective list is rejected with
    /// [`StorageError::InvalidInput`].
    pub fn upsert_files_with_source<S: AsRef<str>>(
        &self,
        paths: &[S],
        source_app: Option<&str>,
    ) -> Result<ClipboardItem> {
        let mut cleaned: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for p in paths {
            let trimmed = p.as_ref().trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_string()) {
                cleaned.push(trimmed.to_string());
            }
        }
        if cleaned.is_empty() {
            return Err(StorageError::InvalidInput("file path list is empty".into()));
        }
        let hash_input = serde_json::to_vec(&cleaned)?;
        let hash = sha256_hex(&hash_input);
        let files_json = serde_json::to_string(&cleaned)?;
        let full_text = cleaned.join("\n");
        let preview = files_preview(&cleaned);
        let now = now_millis();
        let id: i64 = self.conn.query_row(
            "INSERT INTO items
                 (kind, content_hash, text_preview, full_text, file_paths, pinned, created_at, updated_at, source_app)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6, ?7)
             ON CONFLICT(kind, content_hash) DO UPDATE SET
                 text_preview = excluded.text_preview,
                 full_text    = excluded.full_text,
                 file_paths   = excluded.file_paths,
                 source_app   = COALESCE(excluded.source_app, items.source_app),
                 updated_at   = MAX(excluded.updated_at, items.updated_at + 1)
             RETURNING id",
            params![
                ItemKind::Files.as_str(),
                hash,
                preview,
                full_text,
                files_json,
                now,
                source_app
            ],
            |r| r.get(0),
        )?;
        self.get_item(id)?.ok_or(StorageError::NotFound(id))
    }

    // ------------------------------------------------------------------ queries

    /// List items: pinned first, then most recently updated first.
    ///
    /// `query` is split on whitespace into lower-cased terms; an item matches
    /// when every term is a substring of its text, preview, URLs, file paths,
    /// file names or source application (case-insensitive for Unicode too).
    /// An empty/whitespace-only query matches everything. `limit` caps the
    /// number of returned items (0 returns nothing).
    pub fn list_items(&self, query: &str, limit: usize) -> Result<Vec<ClipboardItem>> {
        self.list_items_filtered(query, None, false, limit)
    }

    /// List items with optional SQL-level kind / hyperlink filtering before
    /// applying `limit`, so older images/files/links are never hidden behind
    /// recent text entries and unfiltered queries avoid full-table scans.
    pub fn list_items_filtered(
        &self,
        query: &str,
        kind: Option<ItemKind>,
        links_only: bool,
        limit: usize,
    ) -> Result<Vec<ClipboardItem>> {
        self.list_items_with_filters(query, kind, links_only, (None, None), limit)
    }

    /// List items with SQL-level kind, hyperlink, and time-range (`start_ms <=
    /// updated_at < end_ms`) filtering before applying `limit`.
    pub fn list_items_with_filters(
        &self,
        query: &str,
        kind: Option<ItemKind>,
        links_only: bool,
        time_bounds: (Option<i64>, Option<i64>),
        limit: usize,
    ) -> Result<Vec<ClipboardItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let tokens: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
        let (start_ms, end_ms) = time_bounds;

        let mut clauses: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(k) = kind {
            values.push(rusqlite::types::Value::Text(k.as_str().to_string()));
            clauses.push(format!("kind = ?{}", values.len()));
        }
        if links_only {
            clauses.push("urls != '[]'".to_string());
        }
        if let Some(s) = start_ms {
            values.push(rusqlite::types::Value::Integer(s));
            clauses.push(format!("updated_at >= ?{}", values.len()));
        }
        if let Some(e) = end_ms {
            values.push(rusqlite::types::Value::Integer(e));
            clauses.push(format!("updated_at < ?{}", values.len()));
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let order_sql = " ORDER BY pinned DESC, updated_at DESC, id DESC";

        if tokens.is_empty() {
            values.push(rusqlite::types::Value::Integer(limit as i64));
            let sql = format!(
                "SELECT {ITEM_COLUMNS} FROM items{where_sql}{order_sql} LIMIT ?{}",
                values.len()
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(values), row_to_item)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            return Ok(out);
        }

        let sql = format!("SELECT {ITEM_COLUMNS} FROM items{where_sql}{order_sql}");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), row_to_item)?;
        let mut out = Vec::new();
        for row in rows {
            let item = row?;
            if item_matches(&item, &tokens) {
                out.push(item);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// List only the lightweight metadata needed for rendering (no full text,
    /// URLs or file list). Ordering and keyword filtering are identical to
    /// [`Storage::list_items`]. Image bytes are never loaded here; call
    /// [`Storage::load_image_png`] on demand for visible image rows.
    pub fn list_summaries(&self, query: &str, limit: usize) -> Result<Vec<ClipListItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let tokens: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
        let order = "ORDER BY pinned DESC, updated_at DESC, id DESC";
        if tokens.is_empty() {
            let sql = format!("SELECT {LIST_COLUMNS} FROM items {order} LIMIT ?1");
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params![limit as i64], row_to_list_item)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            return Ok(out);
        }

        let sql = format!("SELECT {LIST_COLUMNS}, full_text, urls, file_paths FROM items {order}");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            let summary = row_to_list_item(row)?;
            let full_text: String = row.get("full_text")?;
            let urls_raw: String = row.get("urls")?;
            let files_raw: String = row.get("file_paths")?;
            Ok((summary, full_text, urls_raw, files_raw))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (summary, full_text, urls_raw, files_raw) = row?;
            let urls: Vec<String> = serde_json::from_str(&urls_raw).unwrap_or_default();
            let files: Vec<String> = serde_json::from_str(&files_raw).unwrap_or_default();
            let mut hay = String::new();
            hay.push_str(&full_text);
            hay.push('\n');
            hay.push_str(&summary.text_preview);
            hay.push('\n');
            for u in &urls {
                hay.push_str(u);
                hay.push('\n');
            }
            for p in &files {
                hay.push_str(p);
                hay.push('\n');
            }
            if let Some(app) = &summary.source_app {
                hay.push_str(app);
                hay.push('\n');
            }
            let hay = hay.to_lowercase();
            if tokens.iter().all(|t| hay.contains(t.as_str())) {
                out.push(summary);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Fetch one item by id.
    pub fn get_item(&self, id: i64) -> Result<Option<ClipboardItem>> {
        let sql = format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1");
        let item = self
            .conn
            .query_row(&sql, params![id], row_to_item)
            .optional()?;
        Ok(item)
    }

    // ------------------------------------------------------------------ mutations

    /// Flip the `pinned` flag of an item and return the updated row.
    pub fn toggle_pin(&self, id: i64) -> Result<ClipboardItem> {
        let changed = self.conn.execute(
            "UPDATE items SET pinned = CASE pinned WHEN 0 THEN 1 ELSE 0 END WHERE id = ?1",
            params![id],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(id));
        }
        self.get_item(id)?.ok_or(StorageError::NotFound(id))
    }

    /// Delete an item. Returns `false` if no such id existed.
    ///
    /// If the item was an image and no remaining row references its PNG, the
    /// PNG file is removed from disk as well.
    pub fn delete_item(&self, id: i64) -> Result<bool> {
        let Some(item) = self.get_item(id)? else {
            return Ok(false);
        };
        self.conn
            .execute("DELETE FROM items WHERE id = ?1", params![id])?;
        if let Some(rel) = &item.image_path {
            let still_referenced: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM items WHERE image_path = ?1",
                params![rel],
                |r| r.get(0),
            )?;
            if still_referenced == 0 {
                remove_file_if_exists(&self.dir.join(rel))?;
            }
        }
        Ok(true)
    }

    /// Delete every unpinned item, keeping pinned ones. Returns how many items
    /// were deleted. Orphaned PNGs (no longer referenced by any remaining row)
    /// are removed from `images/`.
    pub fn clear_unpinned(&self) -> Result<usize> {
        let deleted = self
            .conn
            .execute("DELETE FROM items WHERE pinned = 0", [])?;
        self.cleanup_orphan_images()?;
        Ok(deleted)
    }

    /// Delete unpinned items older than the 7-day retention window relative to
    /// `now_ms`, cleaning up any orphaned PNGs. Pinned items are always kept.
    pub fn prune_expired_at(&self, now_ms: i64) -> Result<usize> {
        let cutoff = now_ms.saturating_sub(RETENTION_MS);
        let deleted = self.conn.execute(
            "DELETE FROM items WHERE pinned = 0 AND updated_at < ?1",
            params![cutoff],
        )?;
        if deleted > 0 {
            self.cleanup_orphan_images()?;
        }
        Ok(deleted)
    }

    /// Delete unpinned items older than 7 days using the current wall clock.
    pub fn prune_expired(&self) -> Result<usize> {
        self.prune_expired_at(now_millis())
    }

    /// Remove PNG files under `images/` that are not referenced by any row.
    /// Returns the number of files removed.
    pub fn cleanup_orphan_images(&self) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT image_path FROM items WHERE image_path IS NOT NULL")?;
        let referenced: HashSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);

        let images_dir = self.dir.join("images");
        let mut removed = 0usize;
        if images_dir.is_dir() {
            for entry in fs::read_dir(&images_dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let is_png = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("png"))
                    .unwrap_or(false);
                if !is_png {
                    continue;
                }
                let rel = format!("images/{}", entry.file_name().to_string_lossy());
                if !referenced.contains(&rel) && remove_file_if_exists(&path)? {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

// ---------------------------------------------------------------------- helpers

fn migrate_legacy_dir(legacy: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target.join("images"))?;
    for name in ["history.db", "history.db-wal", "history.db-shm"] {
        let src = legacy.join(name);
        if src.is_file() {
            let _ = fs::copy(&src, target.join(name));
        }
    }
    let legacy_imgs = legacy.join("images");
    if legacy_imgs.is_dir() {
        for entry in fs::read_dir(&legacy_imgs)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                let dst = target.join("images").join(entry.file_name());
                if !dst.exists() {
                    let _ = fs::copy(&path, &dst);
                }
            }
        }
    }
    Ok(())
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn remove_file_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Keep up to `PREVIEW_MAX_LINES` non-empty lines (preserving line breaks like
/// native Windows 11 Win+V) while collapsing redundant horizontal whitespace
/// and truncating to `PREVIEW_MAX_CHARS` characters.
fn make_preview(text: &str) -> String {
    let mut out = String::new();
    let mut char_count = 0usize;
    let mut line_count = 0usize;
    let mut truncated = false;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if line_count >= PREVIEW_MAX_LINES {
            truncated = true;
            break;
        }
        if line_count > 0 {
            if char_count >= PREVIEW_MAX_CHARS {
                truncated = true;
                break;
            }
            out.push('\n');
            char_count += 1;
        }
        line_count += 1;

        let mut last_was_space = false;
        for ch in trimmed.chars() {
            if ch.is_whitespace() {
                if last_was_space {
                    continue;
                }
                if char_count >= PREVIEW_MAX_CHARS {
                    truncated = true;
                    break;
                }
                last_was_space = true;
                out.push(' ');
                char_count += 1;
            } else {
                last_was_space = false;
                if char_count >= PREVIEW_MAX_CHARS {
                    truncated = true;
                    break;
                }
                out.push(ch);
                char_count += 1;
            }
        }
        if truncated {
            break;
        }
    }

    let trimmed = out.trim_end();
    if truncated {
        format!("{trimmed}…")
    } else {
        trimmed.to_string()
    }
}

fn files_preview(paths: &[String]) -> String {
    let first = paths
        .first()
        .map(|p| {
            Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| p.clone())
        })
        .unwrap_or_default();
    if paths.len() > 1 {
        format!("{first} (+{})", paths.len() - 1)
    } else {
        first
    }
}

fn row_to_item(row: &Row<'_>) -> rusqlite::Result<ClipboardItem> {
    let kind_raw: String = row.get("kind")?;
    let urls_raw: String = row.get("urls")?;
    let files_raw: String = row.get("file_paths")?;
    Ok(ClipboardItem {
        id: row.get("id")?,
        kind: ItemKind::parse(&kind_raw).unwrap_or(ItemKind::Text),
        content_hash: row.get("content_hash")?,
        text_preview: row.get("text_preview")?,
        full_text: row.get("full_text")?,
        urls: serde_json::from_str(&urls_raw).unwrap_or_default(),
        image_path: row.get("image_path")?,
        image_width: row.get::<_, i64>("image_width")? as u32,
        image_height: row.get::<_, i64>("image_height")? as u32,
        file_paths: serde_json::from_str(&files_raw).unwrap_or_default(),
        pinned: row.get::<_, i64>("pinned")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        source_app: row.get("source_app")?,
    })
}

fn row_to_list_item(row: &Row<'_>) -> rusqlite::Result<ClipListItem> {
    let kind_raw: String = row.get("kind")?;
    Ok(ClipListItem {
        id: row.get("id")?,
        kind: ItemKind::parse(&kind_raw).unwrap_or(ItemKind::Text),
        content_hash: row.get("content_hash")?,
        text_preview: row.get("text_preview")?,
        image_path: row.get("image_path")?,
        image_width: row.get::<_, i64>("image_width")? as u32,
        image_height: row.get::<_, i64>("image_height")? as u32,
        pinned: row.get::<_, i64>("pinned")? != 0,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        source_app: row.get("source_app")?,
    })
}

fn item_matches(item: &ClipboardItem, lower_tokens: &[String]) -> bool {
    let mut hay = String::new();
    hay.push_str(&item.full_text);
    hay.push('\n');
    hay.push_str(&item.text_preview);
    hay.push('\n');
    for u in &item.urls {
        hay.push_str(u);
        hay.push('\n');
    }
    for p in &item.file_paths {
        hay.push_str(p);
        hay.push('\n');
    }
    if let Some(app) = &item.source_app {
        hay.push_str(app);
        hay.push('\n');
    }
    let hay = hay.to_lowercase();
    lower_tokens.iter().all(|t| hay.contains(t.as_str()))
}

// ----------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Self-cleaning temporary directory (no external dev-dependencies).
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "winv-rs-test-{tag}-{}-{nanos}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn s(v: &str) -> String {
        v.to_string()
    }

    fn texts(items: &[ClipboardItem]) -> Vec<&str> {
        items.iter().map(|i| i.full_text.as_str()).collect()
    }

    #[test]
    fn data_survives_reopen() {
        let tmp = TempDir::new("persist");
        let png: Vec<u8> = b"\x89PNG\r\n\x1a\npersist-image-A".to_vec();
        let text_id: i64;
        let image_id: i64;
        let files_id: i64;
        let text_created: i64;

        {
            let st = Storage::open_at(&tmp.path).unwrap();

            let t = st
                .upsert_text_with_source(
                    "会议纪要：详见 https://example.com/doc 。",
                    Some("notepad.exe"),
                )
                .unwrap();
            assert_eq!(t.kind, ItemKind::Text);
            assert_eq!(t.full_text, "会议纪要：详见 https://example.com/doc 。");
            assert_eq!(t.urls, vec![s("https://example.com/doc")]);
            assert!(!t.text_preview.is_empty());
            assert_eq!(t.source_app.as_deref(), Some("notepad.exe"));
            assert!(!t.pinned);
            assert!(t.created_at > 0);
            assert_eq!(t.created_at, t.updated_at);
            assert!(t.image_path.is_none());
            assert!(t.file_paths.is_empty());

            let i = st.upsert_image(&png, 64, 32).unwrap();
            assert_eq!(i.kind, ItemKind::Image);
            assert_eq!((i.image_width, i.image_height), (64, 32));
            let rel = i.image_path.clone().unwrap();
            assert_eq!(rel, format!("images/{}.png", i.content_hash));
            assert_eq!(fs::read(tmp.path.join(&rel)).unwrap(), png);
            assert_eq!(i.full_text, "");

            let f = st
                .upsert_files(&[s("C:\\docs\\a.pdf"), s("D:\\pics\\b.png")])
                .unwrap();
            assert_eq!(f.kind, ItemKind::Files);
            assert_eq!(
                f.file_paths,
                vec![s("C:\\docs\\a.pdf"), s("D:\\pics\\b.png")]
            );
            assert_eq!(f.text_preview, "a.pdf (+1)");
            assert!(f.image_path.is_none());

            let t = st.toggle_pin(t.id).unwrap();
            assert!(t.pinned);

            text_id = t.id;
            image_id = i.id;
            files_id = f.id;
            text_created = t.created_at;

            assert_eq!(st.list_items("", 10).unwrap().len(), 3);
        } // Storage dropped here: connection closed.

        // Rebuild the connection from disk.
        let st = Storage::open_at(&tmp.path).unwrap();
        let items = st.list_items("", 10).unwrap();
        assert_eq!(items.len(), 3);
        // Pinned item sorts first even though it is the oldest.
        assert_eq!(items[0].id, text_id);
        assert!(items[0].pinned);
        assert_eq!(
            items[0].full_text,
            "会议纪要：详见 https://example.com/doc 。"
        );
        assert_eq!(items[0].urls, vec![s("https://example.com/doc")]);
        assert_eq!(items[0].created_at, text_created);
        assert_eq!(items[0].source_app.as_deref(), Some("notepad.exe"));

        let img = st.get_item(image_id).unwrap().unwrap();
        assert_eq!(img.kind, ItemKind::Image);
        assert_eq!((img.image_width, img.image_height), (64, 32));
        assert_eq!(img.content_hash.len(), 64);
        let abs = st.image_abs_path(&img).unwrap();
        assert!(abs.exists());
        assert_eq!(fs::read(&abs).unwrap(), png);

        let files = st.get_item(files_id).unwrap().unwrap();
        assert_eq!(files.kind, ItemKind::Files);
        assert_eq!(files.file_paths.len(), 2);
        assert_eq!(files.text_preview, "a.pdf (+1)");
        assert!(!files.pinned);

        assert!(st.get_item(999_999).unwrap().is_none());
    }

    #[test]
    fn uses_wal_and_normal_synchronous() {
        let tmp = TempDir::new("pragma");
        let st = Storage::open_at(&tmp.path).unwrap();
        let mode: String = st
            .conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");
        let sync: i64 = st
            .conn
            .query_row("PRAGMA synchronous;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sync, 1, "synchronous should be NORMAL (1)");
        assert!(tmp.path.join("history.db").exists());
        assert!(tmp.path.join("images").is_dir());
        st.checkpoint().unwrap();
    }

    #[test]
    fn duplicate_hash_bumps_updated_at_without_duplicating() {
        let tmp = TempDir::new("dedupe");
        let st = Storage::open_at(&tmp.path).unwrap();

        let a1 = st.upsert_text("alpha").unwrap();
        let _b = st.upsert_text("beta").unwrap();
        let _c = st.upsert_text("gamma").unwrap();
        assert_eq!(
            texts(&st.list_items("", 10).unwrap()),
            vec!["gamma", "beta", "alpha"]
        );

        std::thread::sleep(Duration::from_millis(5));
        let a2 = st.upsert_text("alpha").unwrap();
        assert_eq!(a1.id, a2.id, "same text must reuse the row");
        assert_eq!(a1.created_at, a2.created_at, "created_at is preserved");
        assert!(a2.updated_at > a1.updated_at, "updated_at is bumped");
        assert_eq!(a1.content_hash, a2.content_hash);
        let all = st.list_items("", 10).unwrap();
        assert_eq!(all.len(), 3, "no duplicate row");
        assert_eq!(
            texts(&all),
            vec!["alpha", "gamma", "beta"],
            "re-copied item back on top"
        );

        // Images dedupe on the PNG bytes hash.
        let img1 = st.upsert_image(b"img-bytes-1", 10, 10).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let img2 = st.upsert_image(b"img-bytes-1", 20, 30).unwrap();
        assert_eq!(img1.id, img2.id);
        assert!(img2.updated_at > img1.updated_at);
        assert_eq!((img2.image_width, img2.image_height), (20, 30));
        assert_eq!(
            st.list_items("", 100)
                .unwrap()
                .iter()
                .filter(|i| i.kind == ItemKind::Image)
                .count(),
            1
        );

        // Files dedupe on the ordered path list.
        let f1 = st.upsert_files(&[s("C:\\a.txt"), s("C:\\b.txt")]).unwrap();
        let f2 = st.upsert_files(&[s("C:\\a.txt"), s("C:\\b.txt")]).unwrap();
        assert_eq!(f1.id, f2.id);
        assert!(f2.updated_at > f1.updated_at);
        assert_eq!(
            st.list_items("", 100)
                .unwrap()
                .iter()
                .filter(|i| i.kind == ItemKind::Files)
                .count(),
            1
        );

        // Pinned state survives a re-copy of the same payload.
        st.toggle_pin(a1.id).unwrap();
        let a3 = st.upsert_text("alpha").unwrap();
        assert!(a3.pinned);
        assert_eq!(a3.created_at, a1.created_at);
    }

    #[test]
    fn toggle_pin_controls_order_and_persists() {
        let tmp = TempDir::new("pin");
        let a_id: i64;
        let b_id: i64;
        {
            let st = Storage::open_at(&tmp.path).unwrap();
            let a = st.upsert_text("first").unwrap();
            let b = st.upsert_text("second").unwrap();
            assert_eq!(
                texts(&st.list_items("", 10).unwrap()),
                vec!["second", "first"]
            );

            let a = st.toggle_pin(a.id).unwrap();
            assert!(a.pinned);
            let items = st.list_items("", 10).unwrap();
            assert_eq!(items[0].id, a.id, "pinned older item sorts first");
            a_id = a.id;
            b_id = b.id;
        }
        // Reopen: pinned flag and ordering persisted.
        let st = Storage::open_at(&tmp.path).unwrap();
        let items = st.list_items("", 10).unwrap();
        assert_eq!(items[0].id, a_id);
        assert!(items[0].pinned);
        assert!(!items[1].pinned);

        // Toggle back off: natural recency order returns.
        let a = st.toggle_pin(a_id).unwrap();
        assert!(!a.pinned);
        let items = st.list_items("", 10).unwrap();
        assert_eq!(items[0].id, b_id);
        assert_eq!(items[1].id, a_id);

        assert!(matches!(
            st.toggle_pin(424_242),
            Err(StorageError::NotFound(424_242))
        ));
    }

    #[test]
    fn clear_unpinned_keeps_pinned_and_removes_orphan_pngs() {
        let tmp = TempDir::new("clear");
        let st = Storage::open_at(&tmp.path).unwrap();

        let ip = st.upsert_image(b"png-pinned-image", 8, 8).unwrap();
        let il = st.upsert_image(b"png-unpinned-image", 4, 4).unwrap();
        let t_keep = st.upsert_text("keep pinned").unwrap();
        let t_drop = st.upsert_text("drop me").unwrap();
        let f_drop = st.upsert_files(&[s("C:\\tmp\\drop.bin")]).unwrap();

        st.toggle_pin(ip.id).unwrap();
        st.toggle_pin(t_keep.id).unwrap();

        let pinned_abs = st.image_abs_path(&ip).unwrap();
        let loose_abs = st.image_abs_path(&il).unwrap();
        assert!(pinned_abs.exists());
        assert!(loose_abs.exists());

        let removed = st.clear_unpinned().unwrap();
        assert_eq!(removed, 3);

        let left = st.list_items("", 10).unwrap();
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|i| i.pinned));
        assert!(left.iter().any(|i| i.id == ip.id));
        assert!(left.iter().any(|i| i.id == t_keep.id));

        assert!(st.get_item(il.id).unwrap().is_none());
        assert!(st.get_item(t_drop.id).unwrap().is_none());
        assert!(st.get_item(f_drop.id).unwrap().is_none());
        assert!(st.get_item(ip.id).unwrap().is_some());
        assert!(st.get_item(t_keep.id).unwrap().is_some());

        assert!(pinned_abs.exists(), "pinned image PNG must be kept");
        assert!(!loose_abs.exists(), "unpinned image PNG must be deleted");

        let pngs: Vec<String> = fs::read_dir(tmp.path.join("images"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(pngs.len(), 1);
        assert_eq!(pngs[0], format!("{}.png", ip.content_hash));

        // Nothing left to clear; pinned items still intact.
        assert_eq!(st.clear_unpinned().unwrap(), 0);
        assert_eq!(st.list_items("", 10).unwrap().len(), 2);
    }

    #[test]
    fn delete_item_removes_row_and_png_when_unreferenced() {
        let tmp = TempDir::new("delete");
        let st = Storage::open_at(&tmp.path).unwrap();

        let img = st.upsert_image(b"delete-me-png", 2, 2).unwrap();
        let abs = st.image_abs_path(&img).unwrap();
        assert!(abs.exists());

        assert!(st.delete_item(img.id).unwrap());
        assert!(st.get_item(img.id).unwrap().is_none());
        assert!(!abs.exists(), "unreferenced PNG must be removed");
        assert!(!st.delete_item(img.id).unwrap(), "second delete is a no-op");

        // Deleting a text item never touches image files.
        let img2 = st.upsert_image(b"keep-me-png", 2, 2).unwrap();
        let t = st.upsert_text("just text").unwrap();
        assert!(st.delete_item(t.id).unwrap());
        assert!(st.image_abs_path(&img2).unwrap().exists());

        // Re-copying a previously deleted image recreates the PNG and a new row.
        let again = st.upsert_image(b"delete-me-png", 2, 2).unwrap();
        assert_ne!(again.id, img.id);
        assert!(st.image_abs_path(&again).unwrap().exists());
    }

    #[test]
    fn list_items_filters_by_text_url_and_filename() {
        let tmp = TempDir::new("search");
        let st = Storage::open_at(&tmp.path).unwrap();

        let t1 = st
            .upsert_text("Rust 剪贴板工具 发布 https://github.com/rust-lang/rust/releases")
            .unwrap();
        let t2 = st.upsert_text("今天的会议纪要：讨论下周排期").unwrap();
        let f = st
            .upsert_files(&[
                s("C:\\Users\\me\\Documents\\Report_2024_Q3.pdf"),
                s("C:\\tmp\\notes.txt"),
            ])
            .unwrap();
        let img = st.upsert_image(b"searchable-image", 10, 20).unwrap();

        // Text search (Chinese substring).
        let r = st.list_items("会议纪要", 10).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, t2.id);

        // Multiple terms are AND-ed.
        assert_eq!(st.list_items("下周 排期", 10).unwrap().len(), 1);
        assert_eq!(st.list_items("下周 不存在", 10).unwrap().len(), 0);

        // URL search, case-insensitive.
        let r = st.list_items("GITHUB.COM/RUST-LANG", 10).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, t1.id);
        assert_eq!(
            st.list_items("rust-lang/rust/releases", 10).unwrap().len(),
            1
        );

        // File-name search, case-insensitive.
        let r = st.list_items("report_2024_q3", 10).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, f.id);
        assert_eq!(st.list_items("NOTES.TXT", 10).unwrap()[0].id, f.id);
        // Directory component of the path is searchable too.
        assert_eq!(st.list_items("Documents", 10).unwrap().len(), 1);

        // No match.
        assert!(st.list_items("zzz-nothing-zzz", 10).unwrap().is_empty());

        // Empty query returns everything, newest first, limit respected.
        let all = st.list_items("", 100).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].id, img.id);
        assert_eq!(st.list_items("", 2).unwrap().len(), 2);
        assert!(st.list_items("", 0).unwrap().is_empty());

        // Pinned items sort first, including in filtered results.
        st.toggle_pin(t2.id).unwrap();
        let r = st.list_items("", 10).unwrap();
        assert_eq!(r[0].id, t2.id);
        let r = st.list_items("https", 10).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].id, t1.id);
    }

    #[test]
    fn upsert_files_rejects_empty_and_normalises_paths() {
        let tmp = TempDir::new("files");
        let st = Storage::open_at(&tmp.path).unwrap();

        let empty: [String; 0] = [];
        assert!(matches!(
            st.upsert_files(&empty),
            Err(StorageError::InvalidInput(_))
        ));
        assert!(matches!(
            st.upsert_files(&["   ", ""]),
            Err(StorageError::InvalidInput(_))
        ));

        let f = st
            .upsert_files(&[
                " C:\\x\\one.txt ",
                "C:\\x\\one.txt",
                "   ",
                "C:\\x\\two.txt",
            ])
            .unwrap();
        assert_eq!(f.file_paths, vec![s("C:\\x\\one.txt"), s("C:\\x\\two.txt")]);
        assert_eq!(f.text_preview, "one.txt (+1)");
        assert!(f.urls.is_empty());
        assert_eq!(f.full_text, "C:\\x\\one.txt\nC:\\x\\two.txt");
    }

    #[test]
    fn preview_collapses_whitespace_and_truncates() {
        assert_eq!(
            make_preview("  hello   world\n\tagain  "),
            "hello world\nagain"
        );
        let long = "a".repeat(PREVIEW_MAX_CHARS + 50);
        let p = make_preview(&long);
        assert_eq!(p.chars().count(), PREVIEW_MAX_CHARS + 1);
        assert!(p.ends_with('…'));
    }

    #[test]
    fn portable_mode_resolves_to_exe_data_directory() {
        let exe_dir = Path::new("D:\\Portable\\ClipFlow");
        let local = Path::new("C:\\Users\\demo\\AppData\\Local");
        assert_eq!(
            Storage::resolve_data_dir(Some(exe_dir), true, Some(local)),
            PathBuf::from("D:\\Portable\\ClipFlow\\data")
        );
        assert_eq!(
            Storage::resolve_data_dir(Some(exe_dir), false, Some(local)),
            PathBuf::from("C:\\Users\\demo\\AppData\\Local\\ClipFlow")
        );
    }

    #[test]
    fn list_items_filtered_finds_older_kinds_and_links_past_limit() {
        let tmp = TempDir::new("filtered");
        let st = Storage::open_at(&tmp.path).unwrap();
        let png = b"\x89PNG\r\n\x1a\nold-image".to_vec();

        let img = st.upsert_image(&png, 10, 10).unwrap();
        let link = st.upsert_text("docs: https://rust-lang.org").unwrap();
        let file = st.upsert_files(&["C:\\work\\spec.pdf"]).unwrap();
        for i in 0..10 {
            st.upsert_text(&format!("plain note {i}")).unwrap();
        }

        // Unfiltered limit=5 would only see the newest plain notes.
        let top5 = st.list_items("", 5).unwrap();
        assert_eq!(top5.len(), 5);
        assert!(top5.iter().all(|it| it.kind == ItemKind::Text && it.urls.is_empty()));

        // SQL-level filtered queries still find the older image, link, and file.
        let imgs = st.list_items_filtered("", Some(ItemKind::Image), false, 5).unwrap();
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].id, img.id);

        let links = st.list_items_filtered("", None, true, 5).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].id, link.id);

        let files = st.list_items_filtered("spec", Some(ItemKind::Files), false, 5).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].id, file.id);
    }

    #[test]
    fn prune_expired_keeps_7_days_and_pinned_and_filters_by_time_bounds() {
        let tmp = TempDir::new("retention_and_time");
        let st = Storage::open_at(&tmp.path).unwrap();

        let day_ms = 86_400_000i64;
        let hour_ms = 3_600_000i64;
        let today = 1_700_000_000_000i64;
        let now = today + 14 * hour_ms;

        let recent = st.upsert_text("within 1 hour").unwrap();
        let day2 = st.upsert_text("from yesterday").unwrap();
        let day3 = st.upsert_text("from 2 days ago").unwrap();
        let old_unpinned = st
            .upsert_image(b"\x89PNG\r\n\x1a\nold-unpinned", 16, 16)
            .unwrap();
        let old_pinned = st
            .upsert_image(b"\x89PNG\r\n\x1a\nold-pinned", 16, 16)
            .unwrap();
        st.toggle_pin(old_pinned.id).unwrap();

        // Set deterministic timestamps.
        st.conn
            .execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![now - 10 * 60_000, recent.id],
            )
            .unwrap();
        st.conn
            .execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![today - 5 * hour_ms, day2.id],
            )
            .unwrap();
        st.conn
            .execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![today - day_ms - 5 * hour_ms, day3.id],
            )
            .unwrap();
        st.conn
            .execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![now - 8 * day_ms, old_unpinned.id],
            )
            .unwrap();
        st.conn
            .execute(
                "UPDATE items SET updated_at = ?1 WHERE id = ?2",
                params![now - 10 * day_ms, old_pinned.id],
            )
            .unwrap();

        // Prune expired (> 7 days): removes old_unpinned + its PNG, preserves old_pinned.
        let pruned = st.prune_expired_at(now).unwrap();
        assert_eq!(pruned, 1);
        assert!(st.get_item(old_unpinned.id).unwrap().is_none());
        assert!(!st.image_abs_path(&old_unpinned).unwrap().exists());
        assert!(st.get_item(old_pinned.id).unwrap().is_some());
        assert!(st.image_abs_path(&old_pinned).unwrap().exists());

        // Time-range filtering: 1 hour, day 2 (yesterday), day 3.
        let h1 = st
            .list_items_with_filters("", None, false, (Some(now - hour_ms), None), 50)
            .unwrap();
        assert_eq!(h1.len(), 1);
        assert_eq!(h1[0].id, recent.id);

        let d2 = st
            .list_items_with_filters("", None, false, (Some(today - day_ms), Some(today)), 50)
            .unwrap();
        assert_eq!(d2.len(), 1);
        assert_eq!(d2[0].id, day2.id);

        let d3 = st
            .list_items_with_filters(
                "",
                None,
                false,
                (Some(today - 2 * day_ms), Some(today - day_ms)),
                50,
            )
            .unwrap();
        assert_eq!(d3.len(), 1);
        assert_eq!(d3[0].id, day3.id);
    }
}
