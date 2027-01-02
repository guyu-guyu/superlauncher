//! Persistent screenshot history ring buffer (`%AppData%\SuperLauncher\screenshot_history\`)
//! and last-selection persistence for instant repeat-region capture.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};

use crate::capture::{ScreenRect, decode_png_to_rgba, encode_rgba_to_png};

/// Maximum number of screenshot history items retained on disk.
pub const MAX_HISTORY_ITEMS: usize = 50;

const INDEX_FILE: &str = "index.json";
const LAST_SELECTION_FILE: &str = "last_selection.json";

static ENTRY_SEQ: AtomicU64 = AtomicU64::new(1);

/// Metadata for a single recorded screenshot in [`ScreenshotHistoryStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub created_ms: u64,
    pub file_path: String,
}

/// File-backed screenshot history store (`index.json` + `<id>.png`) and `last_selection.json`.
#[derive(Debug, Clone)]
pub struct ScreenshotHistoryStore {
    dir: PathBuf,
}

impl ScreenshotHistoryStore {
    /// Default history directory: `%AppData%\SuperLauncher\screenshot_history`.
    pub fn default_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("SuperLauncher")
                    .join("screenshot_history");
            }
        }
        if let Some(dirs) = BaseDirs::new() {
            return dirs
                .config_dir()
                .join("SuperLauncher")
                .join("screenshot_history");
        }
        PathBuf::from("SuperLauncher").join("screenshot_history")
    }

    /// Create a history store rooted at `dir`.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Persist an RGBA8 image into history, update `index.json`, and prune entries beyond
    /// [`MAX_HISTORY_ITEMS`] along with any orphaned PNG files.
    pub fn record_rgba(
        &self,
        kind: &str,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<HistoryEntry> {
        std::fs::create_dir_all(&self.dir).with_context(|| {
            format!("failed to create screenshot history dir {}", self.dir.display())
        })?;

        let png = encode_rgba_to_png(rgba, width, height)?;
        let created_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let seq = ENTRY_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{created_ms}_{seq}");

        let png_path = self.dir.join(format!("{id}.png"));
        std::fs::write(&png_path, &png)
            .with_context(|| format!("failed to write history image {}", png_path.display()))?;

        let entry = HistoryEntry {
            id,
            kind: kind.to_string(),
            width,
            height,
            created_ms,
            file_path: png_path.to_string_lossy().into_owned(),
        };

        let mut entries = self.read_index();
        entries.insert(0, entry.clone());

        if entries.len() > MAX_HISTORY_ITEMS {
            for removed in entries.drain(MAX_HISTORY_ITEMS..) {
                let _ = std::fs::remove_file(&removed.file_path);
                let fallback = self.dir.join(format!("{}.png", removed.id));
                let _ = std::fs::remove_file(fallback);
            }
        }

        self.write_index(&entries)?;
        self.prune_orphaned_pngs(&entries);

        Ok(entry)
    }

    /// Return up to `limit` most recent history entries (newest first).
    pub fn list_recent(&self, limit: usize) -> Vec<HistoryEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let mut entries = self.read_index();
        entries.truncate(limit);
        entries
    }

    /// Load and decode a stored history entry's PNG back into `(width, height, rgba8)`.
    pub fn load_rgba(&self, id: &str) -> Result<(u32, u32, Vec<u8>)> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("history entry id cannot be empty"));
        }

        let path = self
            .read_index()
            .into_iter()
            .find(|e| e.id == trimmed)
            .map(|e| PathBuf::from(e.file_path))
            .unwrap_or_else(|| self.dir.join(format!("{trimmed}.png")));

        let bytes = std::fs::read(&path)
            .with_context(|| format!("failed to read history image {}", path.display()))?;
        decode_png_to_rgba(&bytes)
    }

    /// Persist the last capture selection rectangle to `last_selection.json` as `[x, y, width, height]`.
    pub fn save_last_selection(&self, rect: ScreenRect) {
        if rect.is_empty() {
            return;
        }
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let arr: [i32; 4] = [rect.x, rect.y, rect.width, rect.height];
        if let Ok(json) = serde_json::to_vec(&arr) {
            let _ = std::fs::write(self.last_selection_path(), json);
        }
    }

    /// Load the previously saved capture selection rectangle, if present and valid.
    pub fn load_last_selection(&self) -> Option<ScreenRect> {
        let bytes = std::fs::read(self.last_selection_path()).ok()?;
        let arr: [i32; 4] = serde_json::from_slice(&bytes).ok()?;
        let rect = ScreenRect::new(arr[0], arr[1], arr[2], arr[3]);
        if rect.is_empty() { None } else { Some(rect) }
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    fn last_selection_path(&self) -> PathBuf {
        self.dir.join(LAST_SELECTION_FILE)
    }

    fn read_index(&self) -> Vec<HistoryEntry> {
        let Ok(bytes) = std::fs::read(self.index_path()) else {
            return Vec::new();
        };
        serde_json::from_slice::<Vec<HistoryEntry>>(&bytes).unwrap_or_default()
    }

    fn write_index(&self, entries: &[HistoryEntry]) -> Result<()> {
        let json = serde_json::to_vec_pretty(entries)
            .context("failed to serialize screenshot history index")?;
        std::fs::write(self.index_path(), json).with_context(|| {
            format!(
                "failed to write screenshot history index {}",
                self.index_path().display()
            )
        })
    }

    fn prune_orphaned_pngs(&self, active_entries: &[HistoryEntry]) {
        let keep_names: HashSet<String> = active_entries
            .iter()
            .flat_map(|e| {
                let mut names = vec![format!("{}.png", e.id)];
                if let Some(fname) = Path::new(&e.file_path).file_name().and_then(|n| n.to_str()) {
                    names.push(fname.to_string());
                }
                names
            })
            .collect();

        let Ok(read_dir) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            let is_png = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
            if !is_png {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !keep_names.contains(name) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{
        encode_rgba_to_format, format_filename_template, save_rgba_with_options,
    };
    use crate::config::{ExportFormat, ScreenshotConfig};

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = ENTRY_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "sl_screenshot_{label}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn sample_rgba(w: u32, h: u32, seed: u8) -> Vec<u8> {
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                out[idx] = seed.wrapping_add((x * 13) as u8);
                out[idx + 1] = seed.wrapping_add((y * 29) as u8);
                out[idx + 2] = seed.wrapping_add(((x + y) * 7) as u8);
                out[idx + 3] = 255;
            }
        }
        out
    }

    #[test]
    fn history_record_list_load_and_prune_beyond_max() {
        let dir = make_temp_dir("history_prune");
        let store = ScreenshotHistoryStore::new(dir.clone());

        // Drop an orphaned PNG to ensure pruning cleans it up too
        let orphan_path = dir.join("orphan_legacy.png");
        std::fs::write(&orphan_path, b"not_a_real_png").expect("write orphan");

        let total = MAX_HISTORY_ITEMS + 5;
        let mut recorded_ids = Vec::with_capacity(total);
        for i in 0..total {
            let rgba = sample_rgba(8, 6, i as u8);
            let entry = store
                .record_rgba("region", 8, 6, &rgba)
                .expect("record_rgba");
            recorded_ids.push(entry.id);
        }

        // Orphaned PNG should be gone
        assert!(!orphan_path.exists(), "orphan PNG should be pruned");

        // Exactly MAX_HISTORY_ITEMS retained, newest first
        let recent = store.list_recent(100);
        assert_eq!(recent.len(), MAX_HISTORY_ITEMS);
        assert_eq!(recent[0].id, *recorded_ids.last().unwrap());
        assert_eq!(
            recent[MAX_HISTORY_ITEMS - 1].id,
            recorded_ids[total - MAX_HISTORY_ITEMS]
        );

        // Limit parameter is respected
        assert_eq!(store.list_recent(5).len(), 5);
        assert!(store.list_recent(0).is_empty());

        // Oldest 5 PNGs were deleted from disk
        for evicted_id in &recorded_ids[..5] {
            assert!(
                !dir.join(format!("{evicted_id}.png")).exists(),
                "evicted entry {evicted_id} should be removed"
            );
        }

        // Latest entry loads back lossless RGBA
        let latest_id = &recent[0].id;
        let (lw, lh, lrgba) = store.load_rgba(latest_id).expect("load_rgba latest");
        assert_eq!((lw, lh), (8, 6));
        assert_eq!(lrgba, sample_rgba(8, 6, (total - 1) as u8));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn last_selection_roundtrip() {
        let dir = make_temp_dir("last_sel");
        let store = ScreenshotHistoryStore::new(dir.clone());

        assert_eq!(store.load_last_selection(), None);

        let rect = ScreenRect::new(120, 240, 640, 360);
        store.save_last_selection(rect);
        assert_eq!(store.load_last_selection(), Some(rect));

        // Saving an empty rect should not overwrite valid selection
        store.save_last_selection(ScreenRect::new(0, 0, 0, 0));
        assert_eq!(store.load_last_selection(), Some(rect));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filename_template_formatting_and_sanitization() {
        let name = format_filename_template(
            "Shot_{YYYYMMDD}_{HHmmss}_{YYYY}-{MM}-{DD}_{W}x{H}_{timestamp}",
            1920,
            1080,
        );
        assert!(name.starts_with("Shot_"));
        assert!(name.contains("_1920x1080_"));
        assert!(!name.contains('{'));
        assert!(!name.contains('}'));

        // Illegal Windows filename characters are sanitized
        let dirty = format_filename_template(r#"a\b/c:d*e?f"g<h>i|j_{W}"#, 320, 240);
        assert_eq!(dirty, "a_b_c_d_e_f_g_h_i_j_320");
        for bad in ['\\', '/', ':', '*', '?', '"', '<', '>', '|'] {
            assert!(!dirty.contains(bad));
        }

        // Empty template falls back cleanly
        let fallback = format_filename_template("   ", 100, 100);
        assert!(fallback.starts_with("SuperLauncher_"));
    }

    #[test]
    fn encode_and_save_png_jpg_webp_formats() {
        let rgba = sample_rgba(16, 12, 42);

        let png = encode_rgba_to_format(&rgba, 16, 12, ExportFormat::Png).expect("encode PNG");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));

        let jpg = encode_rgba_to_format(&rgba, 16, 12, ExportFormat::Jpg).expect("encode JPG");
        assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF]));

        let webp = encode_rgba_to_format(&rgba, 16, 12, ExportFormat::Webp).expect("encode WebP");
        assert!(webp.len() > 12);
        assert_eq!(&webp[0..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");

        // Verify save_rgba_with_options writes files with expected extensions
        let dir = make_temp_dir("save_formats");
        for fmt in [ExportFormat::Png, ExportFormat::Jpg, ExportFormat::Webp] {
            let path = save_rgba_with_options(&rgba, 16, 12, &dir, fmt, "Cap_{W}x{H}")
                .expect("save_rgba_with_options");
            assert!(path.exists());
            assert_eq!(
                path.extension().and_then(|e| e.to_str()),
                Some(fmt.extension())
            );
        }

        // Verify ExportFormat helpers & config defaults
        assert_eq!(ExportFormat::Png.label(), "PNG");
        assert_eq!(ExportFormat::Jpg.label(), "JPG");
        assert_eq!(ExportFormat::Webp.label(), "WebP");

        let cfg = ScreenshotConfig::default();
        assert_eq!(cfg.repeat_last_hotkey, "Alt+R");
        assert_eq!(cfg.export_format, ExportFormat::Png);
        assert_eq!(cfg.filename_template, "SuperLauncher_{YYYYMMDD}_{HHmmss}");
        assert_eq!(cfg.capture_delay_secs, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
