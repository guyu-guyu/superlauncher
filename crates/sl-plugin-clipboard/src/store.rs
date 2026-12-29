//! Local offline SQLite WAL + LZ4 clipboard history store (`sl-plugin-clipboard`).
//!
//! Default storage paths:
//! - Database: `%LocalAppData%\SuperLauncher\clipboard.db`
//! - Lossless PNG images: `%LocalAppData%\SuperLauncher\clipboard-images\<sha256>.png`

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use pinyin::ToPinyin;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

/// Semantic kind of a captured clipboard entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardKind {
    Text,
    Code,
    Url,
    RichText,
    Image,
    Files,
}

impl ClipboardKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Code => "code",
            Self::Url => "url",
            Self::RichText => "rich_text",
            Self::Image => "image",
            Self::Files => "files",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "code" => Self::Code,
            "url" => Self::Url,
            "rich_text" => Self::RichText,
            "image" => Self::Image,
            "files" => Self::Files,
            _ => Self::Text,
        }
    }

    /// Short uppercase badge shown on clipboard cards.
    pub fn badge_label(self) -> &'static str {
        match self {
            Self::Image => "PNG",
            Self::Code => "CODE",
            Self::Files => "FILE",
            Self::RichText => "HTML",
            Self::Url => "URL",
            Self::Text => "TEXT",
        }
    }

    /// Accent RGB hex color for the format badge.
    pub fn accent_color(self) -> u32 {
        match self {
            Self::Image => 0x4F8CFF,
            Self::Code => 0xF59E0B,
            Self::Files => 0x38BDF8,
            Self::RichText => 0xA855F7,
            Self::Url => 0x22C55E,
            Self::Text => 0x949BA8,
        }
    }

    pub fn format_label_zh(self) -> &'static str {
        match self {
            Self::Image => "PNG (RGBA)",
            Self::Code => "代码片段",
            Self::Files => "文件",
            Self::RichText => "富文本 (HTML/RTF)",
            Self::Url => "链接 (URL)",
            Self::Text => "纯文本",
        }
    }
}

/// CopyBox-aligned category filter tabs: `全部` / `文本` / `链接` / `图片` / `文件` / `代码` / `置顶`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardCategory {
    All,
    Text,
    Url,
    Image,
    Files,
    Code,
    Pinned,
}

impl ClipboardCategory {
    pub const ALL_TABS: [Self; 7] = [
        Self::All,
        Self::Text,
        Self::Url,
        Self::Image,
        Self::Files,
        Self::Code,
        Self::Pinned,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Text => "文本",
            Self::Url => "链接",
            Self::Image => "图片",
            Self::Files => "文件",
            Self::Code => "代码",
            Self::Pinned => "置顶",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Text,
            Self::Text => Self::Url,
            Self::Url => Self::Image,
            Self::Image => Self::Files,
            Self::Files => Self::Code,
            Self::Code => Self::Pinned,
            Self::Pinned => Self::All,
        }
    }
}

/// Persisted clipboard history entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub id: i64,
    pub kind: ClipboardKind,
    pub plain_text: String,
    pub rich_html_lz4: Option<Vec<u8>>,
    pub rich_rtf_lz4: Option<Vec<u8>>,
    pub image_path: Option<PathBuf>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub file_paths: Vec<String>,
    pub byte_size: usize,
    pub content_hash: String,
    pub source_app: String,
    pub pinned: bool,
    pub created_at_secs: u64,
    pub updated_at_secs: u64,
}

impl ClipboardEntry {
    /// Whether this entry carries compressed rich text (HTML or RTF).
    pub fn has_rich_payload(&self) -> bool {
        self.rich_html_lz4.is_some() || self.rich_rtf_lz4.is_some()
    }

    /// Compact summary lines for card display (`max_lines` controls preview height).
    pub fn card_summary_lines(&self, max_lines: usize, max_chars: usize) -> String {
        if self.kind == ClipboardKind::Image {
            if !self.plain_text.is_empty() {
                return self.plain_text.clone();
            }
            if let Some(p) = &self.image_path {
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    return name.to_string();
                }
            }
            return "剪贴板图片.png".to_string();
        }
        if self.kind == ClipboardKind::Files {
            if self.file_paths.is_empty() {
                return self.plain_text.clone();
            }
            let shown: Vec<String> = self
                .file_paths
                .iter()
                .take(max_lines.min(3))
                .map(|p| {
                    Path::new(p)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(p.as_str())
                        .to_string()
                })
                .collect();
            let mut out = shown.join("\n");
            if self.file_paths.len() > shown.len() {
                out.push_str(&format!("\n等 {} 个文件", self.file_paths.len()));
            }
            return out;
        }
        let lines: Vec<&str> = self
            .plain_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(max_lines)
            .collect();
        if lines.is_empty() {
            "(空白文本)".to_string()
        } else {
            let joined = lines.join("\n");
            truncate_chars(&joined, max_chars)
        }
    }

    /// Compact summary title for narrow/wide card lists.
    pub fn card_summary(&self) -> String {
        self.card_summary_lines(2, 110)
    }

    /// Secondary metadata line shown on cards.
    pub fn card_meta(&self) -> String {
        if self.kind == ClipboardKind::Image {
            let dims = match (self.image_width, self.image_height) {
                (Some(w), Some(h)) => format!("{w} × {h}"),
                _ => "图片".to_string(),
            };
            format!("{dims} · {}", format_byte_size(self.byte_size))
        } else if self.kind == ClipboardKind::Files {
            let count = self.file_paths.len().max(1);
            if self.byte_size > 0 {
                format!("{count} 个文件 · {}", format_byte_size(self.byte_size))
            } else {
                format!("{count} 个文件")
            }
        } else {
            let chars = self.plain_text.chars().count();
            let lines = self.plain_text.lines().count().max(1);
            if lines > 1 {
                format!("{chars} 字符 · {lines} 行")
            } else {
                format!("{chars} 字符")
            }
        }
    }
}

/// Payload used when inserting a newly captured clipboard item into [`ClipboardStore`].
#[derive(Debug, Clone)]
pub struct NewClipboardItem {
    pub kind: ClipboardKind,
    pub plain_text: String,
    pub rich_html_lz4: Option<Vec<u8>>,
    pub rich_rtf_lz4: Option<Vec<u8>>,
    pub image_path: Option<PathBuf>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub file_paths: Vec<String>,
    pub byte_size: usize,
    pub content_hash: String,
    pub source_app: String,
    pub timestamp_secs: u64,
}

/// Aggregate statistics for Settings UI and footer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClipboardStats {
    pub total_count: usize,
    pub pinned_count: usize,
    pub image_count: usize,
}

/// Thread-safe SQLite WAL store for clipboard history.
pub struct ClipboardStore {
    conn: Mutex<Connection>,
    db_path: PathBuf,
    images_dir: PathBuf,
}

impl ClipboardStore {
    /// Open the default local clipboard database (`%LocalAppData%\SuperLauncher\clipboard.db`).
    pub fn open_default() -> Result<Self> {
        let base = ProjectDirs::from("", "", "SuperLauncher")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".superlauncher-local"));
        let db_path = base.join("clipboard.db");
        let images_dir = base.join("clipboard-images");
        Self::open(&db_path, &images_dir)
    }

    /// Open a clipboard database at explicit paths (used by unit tests with temp dirs).
    pub fn open(db_path: &Path, images_dir: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        std::fs::create_dir_all(images_dir)
            .with_context(|| format!("failed to create {}", images_dir.display()))?;

        let conn = Connection::open(db_path)
            .with_context(|| format!("failed to open SQLite db {}", db_path.display()))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             CREATE TABLE IF NOT EXISTS clipboard_entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 kind TEXT NOT NULL,
                 plain_text TEXT NOT NULL,
                 rich_html_lz4 BLOB,
                 rich_rtf_lz4 BLOB,
                 image_path TEXT,
                 image_width INTEGER,
                 image_height INTEGER,
                 file_paths_json TEXT,
                 byte_size INTEGER NOT NULL,
                 content_hash TEXT NOT NULL UNIQUE,
                 source_app TEXT NOT NULL,
                 pinned INTEGER NOT NULL DEFAULT 0,
                 created_at_secs INTEGER NOT NULL,
                 updated_at_secs INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_clipboard_order
                 ON clipboard_entries (pinned DESC, updated_at_secs DESC);",
        )
        .context("failed to initialize clipboard_entries schema")?;

        // Seamless migration for databases created before `file_paths_json` existed
        let _ = conn.execute(
            "ALTER TABLE clipboard_entries ADD COLUMN file_paths_json TEXT",
            [],
        );

        Ok(Self {
            conn: Mutex::new(conn),
            db_path: db_path.to_path_buf(),
            images_dir: images_dir.to_path_buf(),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn images_dir(&self) -> &Path {
        &self.images_dir
    }

    /// Insert a new item or bump an existing item with the same `content_hash` to the top.
    /// Automatically prunes oldest unpinned entries beyond `max_items` and deletes their image files.
    pub fn insert_or_bump(
        &self,
        item: NewClipboardItem,
        max_items: usize,
    ) -> Result<ClipboardEntry> {
        let conn = self.conn.lock().expect("clipboard store lock");

        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM clipboard_entries WHERE content_hash = ?1",
                params![item.content_hash],
                |row| row.get(0),
            )
            .optional()?;

        let file_paths_json = if item.file_paths.is_empty() {
            None
        } else {
            serde_json::to_string(&item.file_paths).ok()
        };

        let entry_id = if let Some(id) = existing_id {
            conn.execute(
                "UPDATE clipboard_entries
                 SET updated_at_secs = ?1,
                     source_app = ?2,
                     rich_html_lz4 = COALESCE(?3, rich_html_lz4),
                     rich_rtf_lz4 = COALESCE(?4, rich_rtf_lz4),
                     file_paths_json = COALESCE(?5, file_paths_json)
                 WHERE id = ?6",
                params![
                    item.timestamp_secs as i64,
                    item.source_app,
                    item.rich_html_lz4,
                    item.rich_rtf_lz4,
                    file_paths_json,
                    id,
                ],
            )?;
            id
        } else {
            let img_path_str = item
                .image_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            conn.execute(
                "INSERT INTO clipboard_entries (
                     kind, plain_text, rich_html_lz4, rich_rtf_lz4,
                     image_path, image_width, image_height, file_paths_json,
                     byte_size, content_hash, source_app, pinned,
                     created_at_secs, updated_at_secs
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13)",
                params![
                    item.kind.as_str(),
                    item.plain_text,
                    item.rich_html_lz4,
                    item.rich_rtf_lz4,
                    img_path_str,
                    item.image_width.map(|v| v as i64),
                    item.image_height.map(|v| v as i64),
                    file_paths_json,
                    item.byte_size as i64,
                    item.content_hash,
                    item.source_app,
                    item.timestamp_secs as i64,
                    item.timestamp_secs as i64,
                ],
            )?;
            conn.last_insert_rowid()
        };

        // Prune oldest unpinned items if unpinned count exceeds `max_items`.
        let limit = max_items.max(1) as i64;
        let mut stale_stmt = conn.prepare(
            "SELECT id, image_path FROM clipboard_entries
             WHERE pinned = 0
             ORDER BY updated_at_secs DESC, id DESC
             LIMIT -1 OFFSET ?1",
        )?;
        let stale: Vec<(i64, Option<String>)> = stale_stmt
            .query_map(params![limit], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stale_stmt);

        for (stale_id, stale_img) in stale {
            conn.execute("DELETE FROM clipboard_entries WHERE id = ?1", params![stale_id])?;
            remove_image_file_if_present(stale_img.as_deref());
        }

        let entry = get_entry_inner(&conn, entry_id)?
            .ok_or_else(|| anyhow::anyhow!("inserted clipboard entry {entry_id} missing"))?;
        Ok(entry)
    }

    /// Fetch a single entry by ID.
    pub fn get_entry(&self, id: i64) -> Result<Option<ClipboardEntry>> {
        let conn = self.conn.lock().expect("clipboard store lock");
        get_entry_inner(&conn, id)
    }

    /// Query entries filtered by `category` and optional fuzzy/pinyin/`@app` `keyword`,
    /// ordered by `pinned DESC, updated_at_secs DESC`.
    pub fn query(
        &self,
        keyword: &str,
        category: ClipboardCategory,
        limit: usize,
    ) -> Result<Vec<ClipboardEntry>> {
        let conn = self.conn.lock().expect("clipboard store lock");
        let where_clause = match category {
            ClipboardCategory::All => "",
            ClipboardCategory::Text => "WHERE kind IN ('text', 'rich_text')",
            ClipboardCategory::Url => "WHERE kind = 'url'",
            ClipboardCategory::Image => "WHERE kind = 'image'",
            ClipboardCategory::Files => "WHERE kind = 'files'",
            ClipboardCategory::Code => "WHERE kind = 'code'",
            ClipboardCategory::Pinned => "WHERE pinned = 1",
        };
        let order_clause = if category == ClipboardCategory::Pinned {
            "ORDER BY updated_at_secs DESC, id DESC"
        } else {
            "ORDER BY pinned DESC, updated_at_secs DESC, id DESC"
        };
        let sql = format!(
            "SELECT id, kind, plain_text, rich_html_lz4, rich_rtf_lz4,
                    image_path, image_width, image_height, file_paths_json,
                    byte_size, content_hash, source_app, pinned,
                    created_at_secs, updated_at_secs
             FROM clipboard_entries
             {where_clause}
             {order_clause}"
        );

        let tokens: Vec<String> = keyword
            .split_whitespace()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_entry_row)?;
        let mut results = Vec::new();
        for row in rows {
            let entry = row?;
            if !tokens.is_empty() && !matches_tokens(&entry, &tokens) {
                continue;
            }
            results.push(entry);
            if results.len() >= limit {
                break;
            }
        }
        Ok(results)
    }

    /// Toggle the `pinned` flag on an entry and return the new pinned state.
    pub fn toggle_pin(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().expect("clipboard store lock");
        let current: Option<i64> = conn
            .query_row(
                "SELECT pinned FROM clipboard_entries WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(val) = current else {
            return Ok(false);
        };
        let next = if val == 0 { 1 } else { 0 };
        conn.execute(
            "UPDATE clipboard_entries SET pinned = ?1 WHERE id = ?2",
            params![next, id],
        )?;
        Ok(next != 0)
    }

    /// Delete a single entry by ID and remove its associated image file if any.
    pub fn delete_entry(&self, id: i64) -> Result<bool> {
        let conn = self.conn.lock().expect("clipboard store lock");
        let img_path: Option<String> = conn
            .query_row(
                "SELECT image_path FROM clipboard_entries WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let affected = conn.execute("DELETE FROM clipboard_entries WHERE id = ?1", params![id])?;
        if affected > 0 {
            remove_image_file_if_present(img_path.as_deref());
        }
        Ok(affected > 0)
    }

    /// Clear all non-pinned entries and delete their orphaned image files.
    pub fn clear_unpinned(&self) -> Result<usize> {
        let conn = self.conn.lock().expect("clipboard store lock");
        let mut stmt = conn.prepare(
            "SELECT image_path FROM clipboard_entries WHERE pinned = 0 AND image_path IS NOT NULL",
        )?;
        let imgs: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        let deleted = conn.execute("DELETE FROM clipboard_entries WHERE pinned = 0", [])?;
        for img in imgs {
            remove_image_file_if_present(Some(&img));
        }
        Ok(deleted)
    }

    /// Return aggregate entry counts.
    pub fn stats(&self) -> Result<ClipboardStats> {
        let conn = self.conn.lock().expect("clipboard store lock");
        let (total, pinned, images): (i64, i64, i64) = conn.query_row(
            "SELECT
                 COUNT(*),
                 COALESCE(SUM(CASE WHEN pinned = 1 THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN kind = 'image' THEN 1 ELSE 0 END), 0)
             FROM clipboard_entries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(ClipboardStats {
            total_count: total.max(0) as usize,
            pinned_count: pinned.max(0) as usize,
            image_count: images.max(0) as usize,
        })
    }
}

fn get_entry_inner(conn: &Connection, id: i64) -> Result<Option<ClipboardEntry>> {
    let entry = conn
        .query_row(
            "SELECT id, kind, plain_text, rich_html_lz4, rich_rtf_lz4,
                    image_path, image_width, image_height, file_paths_json,
                    byte_size, content_hash, source_app, pinned,
                    created_at_secs, updated_at_secs
             FROM clipboard_entries WHERE id = ?1",
            params![id],
            map_entry_row,
        )
        .optional()?;
    Ok(entry)
}

fn map_entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClipboardEntry> {
    let kind_str: String = row.get(1)?;
    let img_path: Option<String> = row.get(5)?;
    let img_w: Option<i64> = row.get(6)?;
    let img_h: Option<i64> = row.get(7)?;
    let files_json: Option<String> = row.get(8)?;
    let byte_size: i64 = row.get(9)?;
    let pinned_int: i64 = row.get(12)?;
    let created: i64 = row.get(13)?;
    let updated: i64 = row.get(14)?;

    let file_paths: Vec<String> = files_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    Ok(ClipboardEntry {
        id: row.get(0)?,
        kind: ClipboardKind::from_db_str(&kind_str),
        plain_text: row.get(2)?,
        rich_html_lz4: row.get(3)?,
        rich_rtf_lz4: row.get(4)?,
        image_path: img_path.map(PathBuf::from),
        image_width: img_w.map(|v| v.max(0) as u32),
        image_height: img_h.map(|v| v.max(0) as u32),
        file_paths,
        byte_size: byte_size.max(0) as usize,
        content_hash: row.get(10)?,
        source_app: row.get(11)?,
        pinned: pinned_int != 0,
        created_at_secs: created.max(0) as u64,
        updated_at_secs: updated.max(0) as u64,
    })
}

fn matches_tokens(entry: &ClipboardEntry, tokens: &[String]) -> bool {
    let text_lower = entry.plain_text.to_ascii_lowercase();
    let app_lower = entry.source_app.to_ascii_lowercase();
    let badge_lower = entry.kind.badge_label().to_ascii_lowercase();
    let kind_lower = entry.kind.as_str();
    let files_lower = if entry.file_paths.is_empty() {
        String::new()
    } else {
        entry.file_paths.join(" ").to_ascii_lowercase()
    };

    // Lazy pinyin cache for ASCII queries against Chinese text/app names
    let mut pinyin_cache: Option<(String, String)> = None;

    tokens.iter().all(|tok| {
        // `@app` filters strictly by source application name
        if let Some(app_tok) = tok.strip_prefix('@') {
            if app_tok.is_empty() {
                return true;
            }
            if app_lower.contains(app_tok) || is_subsequence(app_tok, &app_lower) {
                return true;
            }
            let (py_full, py_init) = pinyin_for_str(&entry.source_app);
            return py_full.contains(app_tok) || py_init.contains(app_tok);
        }

        if text_lower.contains(tok)
            || app_lower.contains(tok)
            || badge_lower.contains(tok)
            || kind_lower.contains(tok)
            || (!files_lower.is_empty() && files_lower.contains(tok))
            || is_subsequence(tok, &text_lower)
            || is_subsequence(tok, &app_lower)
        {
            return true;
        }

        if tok.is_ascii() {
            let (full, initials) = pinyin_cache.get_or_insert_with(|| {
                let sample: String = entry.plain_text.chars().take(120).collect();
                let combined = format!("{} {}", entry.source_app, sample);
                pinyin_for_str(&combined)
            });
            return full.contains(tok) || initials.contains(tok);
        }

        false
    })
}

fn pinyin_for_str(s: &str) -> (String, String) {
    let mut full = String::new();
    let mut initials = String::new();
    for ch in s.chars() {
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
        } else if ch.is_ascii_alphanumeric() {
            let lc = ch.to_ascii_lowercase();
            full.push(lc);
            initials.push(lc);
        }
    }
    (full, initials)
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.len() < 2 || needle.len() > 24 || haystack.len() > 512 {
        return false;
    }
    let mut chars = needle.chars();
    let mut current = match chars.next() {
        Some(c) => c,
        None => return true,
    };
    for h in haystack.chars() {
        if h == current {
            match chars.next() {
                Some(next) => current = next,
                None => return true,
            }
        }
    }
    false
}

fn remove_image_file_if_present(path: Option<&str>) {
    if let Some(p) = path {
        let _ = std::fs::remove_file(p);
    }
}

/// Compress rich text (HTML / RTF) using LZ4 with prepended uncompressed size.
pub fn compress_lz4(raw: &[u8]) -> Vec<u8> {
    lz4_flex::compress_prepend_size(raw)
}

/// Decompress LZ4 payload previously created by [`compress_lz4`].
pub fn decompress_lz4(compressed: &[u8]) -> Result<Vec<u8>> {
    lz4_flex::decompress_size_prepended(compressed)
        .map_err(|e| anyhow::anyhow!("LZ4 decompression failed: {e}"))
}

/// Compute lowercase hex SHA-256 digest for content deduplication.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Smartly classify captured text into `Url` / `Code` / `RichText` / `Text`
/// using CopyBox-aligned heuristics (including developer source-app weighting,
/// Lua/C++/UE crash assertions, ASCII dividers, and Chinese prose safeguards).
pub fn classify_text(plain: &str, has_rich: bool, source_app: &str) -> ClipboardKind {
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        return if has_rich {
            ClipboardKind::RichText
        } else {
            ClipboardKind::Text
        };
    }

    // 1. Single-line URL
    if !trimmed.contains('\n') && !trimmed.contains(char::is_whitespace) {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("https://")
            || lower.starts_with("http://")
            || lower.starts_with("ftp://")
            || lower.starts_with("file://")
        {
            return ClipboardKind::Url;
        }
    }

    // 2. Enhanced CopyBox-style Code heuristics
    if looks_like_code(trimmed, source_app) {
        return ClipboardKind::Code;
    }

    // 3. Rich text (HTML or RTF)
    if has_rich {
        return ClipboardKind::RichText;
    }

    ClipboardKind::Text
}

fn is_developer_app(source_app: &str) -> bool {
    let lower = source_app.trim().to_ascii_lowercase();
    let base = lower
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&lower)
        .strip_suffix(".exe")
        .unwrap_or(&lower);
    matches!(
        base,
        "code"
            | "vs code"
            | "windowsterminal"
            | "terminal"
            | "wt"
            | "herdr"
            | "devenv"
            | "rider64"
            | "clion64"
            | "cursor"
            | "antigravity"
            | "powershell"
            | "pwsh"
            | "cmd"
            | "unreal_editor"
            | "unrealeditor"
    )
}

fn looks_like_code(s: &str, source_app: &str) -> bool {
    let mut score = 0i32;
    let mut has_strong_code_signal = false;

    let lines: Vec<&str> = s.lines().collect();
    let line_count = lines.len();

    // Strong immediate crash/assertion/stacktrace patterns (UE / C++ / Rust)
    let crash_markers = [
        "Assertion failed:",
        "[File:",
        "[Line:",
        "Fatal error:",
        "stack backtrace:",
        "Unhandled exception",
        "Check failed:",
    ];
    let crash_hits = crash_markers.iter().filter(|m| s.contains(*m)).count();
    if crash_hits >= 1 {
        score += 3 * crash_hits as i32;
        has_strong_code_signal = true;
    }

    // Strong language line prefixes (Rust, JS/TS, Python, C/C++, UE, Lua, SQL, Shell)
    let strong_prefixes = [
        "fn ",
        "pub fn ",
        "pub struct ",
        "pub enum ",
        "impl ",
        "use ",
        "let ",
        "const ",
        "function ",
        "async function ",
        "export ",
        "import ",
        "class ",
        "def ",
        "package ",
        "local ",
        "elseif ",
        "return ",
        "#include",
        "#define",
        "#pragma",
        "namespace ",
        "template<",
        "UCLASS",
        "UFUNCTION",
        "UPROPERTY",
        "SELECT ",
        "CREATE TABLE",
        "INSERT INTO",
        "#!/",
        "--[[",
    ];
    let mut prefix_hits = 0i32;
    let mut indented_lines = 0usize;
    let mut has_divider_line = false;
    let mut has_lua_end = false;

    for line in lines.iter().take(24) {
        let t = line.trim_start();
        if line.len() > t.len() && (line.starts_with("  ") || line.starts_with('\t')) && !t.is_empty() {
            indented_lines += 1;
        }
        if strong_prefixes.iter().any(|p| t.starts_with(p)) {
            prefix_hits += 1;
        }
        if t == "end" || t == "end)" || t == "end," || t.starts_with("-- ") {
            has_lua_end = true;
        }
        if t.contains("----") || t.contains("====") || t.contains("____") || t.starts_with("////") {
            has_divider_line = true;
        }
    }

    if prefix_hits > 0 {
        score += (prefix_hits * 2).min(6);
        has_strong_code_signal = true;
    }
    if has_lua_end && (prefix_hits > 0 || s.contains("function") || s.contains("nil") || s.contains("~=")) {
        score += 2;
        has_strong_code_signal = true;
    }
    if has_divider_line {
        score += 3;
        has_strong_code_signal = true;
    }

    // Code operator tokens
    if s.contains("::") || s.contains("->") || s.contains("=>") || s.contains("~=") {
        score += 2;
        has_strong_code_signal = true;
    }
    if s.contains('{') && s.contains('}') {
        score += 1;
        has_strong_code_signal = true;
    }
    if s.contains("();") || s.contains(");") || s.contains("</") || s.contains("()") {
        score += 2;
        has_strong_code_signal = true;
    }

    // JSON / TOML / YAML / XML structured blocks
    if ((s.starts_with('{') && s.ends_with('}')) || (s.starts_with('[') && s.ends_with(']')))
        && s.contains("\":")
    {
        score += 3;
        has_strong_code_signal = true;
    }
    if line_count >= 2 && lines.iter().take(12).filter(|l| {
        let t = l.trim();
        (t.starts_with('[') && t.ends_with(']') && !t.contains(' '))
            || (t.contains(" = ") && !t.contains('。'))
    }).count() >= 2 {
        score += 3;
        has_strong_code_signal = true;
    }

    // Multi-line indentation + code symbol density
    let total_chars = s.chars().count().max(1);
    let code_symbols = s
        .chars()
        .filter(|c| matches!(c, '{' | '}' | '[' | ']' | '(' | ')' | ';' | '=' | '<' | '>' | ':'))
        .count();
    let symbol_ratio = (code_symbols as f32) / (total_chars as f32);
    if line_count >= 2 && indented_lines >= 1 && symbol_ratio >= 0.06 {
        score += 2;
    } else if symbol_ratio >= 0.14 && total_chars >= 12 {
        score += 2;
    }

    // Safeguard: ordinary Chinese prose without strong code signals must NOT be misclassified as Code
    let cjk_count = s.chars().filter(|c| is_cjk(*c)).count();
    let cjk_ratio = (cjk_count as f32) / (total_chars as f32);
    if cjk_ratio > 0.35 && !has_strong_code_signal {
        return false;
    }
    if cjk_ratio > 0.55 && !has_divider_line && prefix_hits == 0 && crash_hits == 0 {
        score -= 2;
    }

    let threshold = if is_developer_app(source_app) && has_strong_code_signal {
        2
    } else {
        3
    };

    score >= threshold
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

/// Current Unix timestamp in seconds.
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format byte sizes cleanly (`B` / `KB` / `MB`).
pub fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb >= 100.0 {
            format!("{:.0} KB", kb)
        } else {
            format!("{:.1} KB", kb)
        }
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Format relative elapsed time in Chinese (`刚刚`, `3 分钟前`, `2 小时前`, `5 天前`).
pub fn format_relative_time_zh(timestamp_secs: u64, now_secs: u64) -> String {
    let diff = now_secs.saturating_sub(timestamp_secs);
    if diff < 45 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86400)
    }
}

/// Format a Unix timestamp as `YYYY-MM-DD HH:MM:SS` (UTC+8 local display).
pub fn format_timestamp_display(timestamp_secs: u64) -> String {
    let local_secs = (timestamp_secs as i64) + local_utc_offset_secs();
    let days = local_secs.div_euclid(86_400);
    let secs_of_day = local_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}")
}

fn local_utc_offset_secs() -> i64 {
    #[cfg(target_os = "windows")]
    {
        8 * 3600
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let out: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{out}…")
    } else {
        out
    }
}
