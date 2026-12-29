//! CopyBox-style Clipboard History plugin (`sl-plugin-clipboard`).
//!
//! Strictly zero `gpui` dependency.
//! - Local offline SQLite WAL store + LZ4 rich-text compression
//! - Lossless transparent PNG / `CF_DIBV5` image preservation + `CF_HDROP` files support
//! - Zero-polling `AddClipboardFormatListener` + configurable global hotkey (`Alt+V`)
//! - Optional lightweight `WH_KEYBOARD_LL` takeover of Windows native `Win + V`
//! - Password-manager sensitive format & excluded-app privacy filtering

pub mod clipboard_win;
pub mod config;
pub mod dib;
pub mod store;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use sl_protocol::{
    PluginContext, PluginKind, PluginManifest, PluginTrigger, SearchAction, SearchItem,
    SearchItemKind, SettingField, SettingFieldKind, SlPlugin,
};

pub use crate::clipboard_win::{
    ClipboardEvent, SelfWriteGuard, build_dropfiles_bytes, friendly_app_name,
    parse_dropfiles_bytes, send_ctrl_v_paste, write_entry_to_clipboard,
};
pub use crate::config::{ClipboardConfig, ClipboardLayoutMode, parse_hotkey_spec};
pub use crate::dib::{decode_png_to_rgba, dib_to_rgba, encode_rgba_to_png, rgba_to_dibv5};
pub use crate::store::{
    ClipboardCategory, ClipboardEntry, ClipboardKind, ClipboardStats, ClipboardStore,
    NewClipboardItem, classify_text, compress_lz4, decompress_lz4, format_byte_size,
    format_relative_time_zh, format_timestamp_display, sha256_hex, unix_now_secs,
};

use crate::clipboard_win::ClipboardServiceHandle;

/// Canonical plugin ID registered in `sl-plugin-host`.
pub const PLUGIN_ID_CLIPBOARD: &str = "official.clipboard";

/// Clonable handle exposed to `ClipboardWindowView` and `SettingsView` for live queries,
/// pasting, pinning, deleting, and event subscription.
#[derive(Clone)]
pub struct ClipboardHandle {
    config: Arc<Mutex<ClipboardConfig>>,
    store: Arc<ClipboardStore>,
    self_write: Arc<SelfWriteGuard>,
    event_tx: flume::Sender<ClipboardEvent>,
    event_rx: flume::Receiver<ClipboardEvent>,
}

impl ClipboardHandle {
    pub fn config(&self) -> ClipboardConfig {
        self.config.lock().expect("clipboard config lock").clone()
    }

    pub fn event_receiver(&self) -> flume::Receiver<ClipboardEvent> {
        self.event_rx.clone()
    }

    pub fn emit_open_panel(&self) {
        let _ = self.event_tx.send(ClipboardEvent::OpenPanel);
    }

    pub fn query(
        &self,
        keyword: &str,
        category: ClipboardCategory,
        limit: usize,
    ) -> Result<Vec<ClipboardEntry>> {
        self.store.query(keyword, category, limit)
    }

    pub fn stats(&self) -> ClipboardStats {
        self.store.stats().unwrap_or_default()
    }

    pub fn toggle_pin(&self, id: i64) -> Result<bool> {
        let pinned = self.store.toggle_pin(id)?;
        let _ = self.event_tx.send(ClipboardEvent::HistoryChanged);
        Ok(pinned)
    }

    pub fn delete_entry(&self, id: i64) -> Result<bool> {
        let deleted = self.store.delete_entry(id)?;
        if deleted {
            let _ = self.event_tx.send(ClipboardEvent::HistoryChanged);
        }
        Ok(deleted)
    }

    pub fn clear_unpinned(&self) -> Result<usize> {
        let count = self.store.clear_unpinned()?;
        let _ = self.event_tx.send(ClipboardEvent::HistoryChanged);
        Ok(count)
    }

    /// Write an entry back to the Windows clipboard and optionally trigger `Ctrl+V` auto-paste.
    pub fn paste_entry(&self, entry: &ClipboardEntry, plain_only: bool) -> Result<()> {
        write_entry_to_clipboard(entry, plain_only, &self.self_write)?;
        if self.config().auto_paste {
            send_ctrl_v_paste();
        }
        Ok(())
    }
}

/// Official CopyBox-style Clipboard History plugin implementing [`SlPlugin`].
pub struct ClipboardPlugin {
    config: Arc<Mutex<ClipboardConfig>>,
    store: Arc<ClipboardStore>,
    self_write: Arc<SelfWriteGuard>,
    event_tx: flume::Sender<ClipboardEvent>,
    service: Arc<Mutex<Option<ClipboardServiceHandle>>>,
}

impl ClipboardPlugin {
    /// Create the plugin backed by the default `%LocalAppData%\SuperLauncher\clipboard.db` store.
    pub fn new() -> Result<(Self, ClipboardHandle)> {
        let store = Arc::new(ClipboardStore::open_default()?);
        Ok(Self::with_store(store))
    }

    /// Create the plugin with an explicit [`ClipboardStore`] (ideal for isolated unit tests).
    pub fn with_store(store: Arc<ClipboardStore>) -> (Self, ClipboardHandle) {
        let config = Arc::new(Mutex::new(ClipboardConfig::default()));
        let self_write = Arc::new(SelfWriteGuard::default());
        let (event_tx, event_rx) = flume::unbounded();
        let service = Arc::new(Mutex::new(None));

        let handle = ClipboardHandle {
            config: Arc::clone(&config),
            store: Arc::clone(&store),
            self_write: Arc::clone(&self_write),
            event_tx: event_tx.clone(),
            event_rx,
        };
        let plugin = Self {
            config,
            store,
            self_write,
            event_tx,
            service,
        };
        (plugin, handle)
    }
}

impl SlPlugin for ClipboardPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: PLUGIN_ID_CLIPBOARD.into(),
            name: "剪贴板历史".into(),
            version: "1.0.0".into(),
            kind: PluginKind::DeclarativeUi,
            description: "CopyBox 风格独立剪贴板弹窗，无损保留透明 PNG/DIBV5、文件与 LZ4 富文本"
                .into(),
            triggers: vec![PluginTrigger {
                keyword: Some("cb".into()),
                hotkey: Some("Alt+V".into()),
                description: "在鼠标位置打开剪贴板历史弹窗".into(),
            }],
        }
    }

    fn settings_schema(&self) -> Vec<SettingField> {
        vec![
            SettingField {
                key: "hotkey".into(),
                label: "触发热键".into(),
                description: Some("全局在鼠标位置唤起剪贴板历史弹窗".into()),
                kind: SettingFieldKind::Hotkey {
                    default_value: "Alt+V".into(),
                },
            },
            SettingField {
                key: "takeover_win_v".into(),
                label: "接管系统剪贴板 Win + V".into(),
                description: Some("开启后按 Win + V 直接弹出本插件剪贴板，关闭即归还系统原生".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: false,
                },
            },
            SettingField {
                key: "max_items".into(),
                label: "最大保留条数".into(),
                description: Some("超出上限时自动清理最旧的未置顶记录".into()),
                kind: SettingFieldKind::Number {
                    default_value: 500,
                    min: 50,
                    max: 5000,
                },
            },
            SettingField {
                key: "auto_paste".into(),
                label: "选中后自动模拟粘贴".into(),
                description: Some("回车写回剪贴板后自动向目标窗口发送 Ctrl+V".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: true,
                },
            },
            SettingField {
                key: "ignore_sensitive".into(),
                label: "自动忽略密码管理器敏感内容".into(),
                description: Some("跳过含敏感标记或排除列表应用的剪贴板更新".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: true,
                },
            },
        ]
    }

    fn on_load(&mut self, _ctx: &PluginContext) -> Result<()> {
        let mut guard = self.service.lock().expect("clipboard service lock");
        if guard.is_none() {
            let svc = ClipboardServiceHandle::spawn(
                Arc::clone(&self.config),
                Arc::clone(&self.store),
                Arc::clone(&self.self_write),
                self.event_tx.clone(),
            )?;
            *guard = Some(svc);
        }
        Ok(())
    }

    fn on_unload(&mut self) -> Result<()> {
        let mut guard = self.service.lock().expect("clipboard service lock");
        if let Some(mut svc) = guard.take() {
            svc.stop();
        }
        Ok(())
    }

    fn on_config_changed(&mut self, cfg_table: &toml::Table) -> Result<()> {
        let parsed = ClipboardConfig::from_toml_table(cfg_table);
        *self.config.lock().expect("clipboard config lock") = parsed;
        if let Some(svc) = self.service.lock().expect("clipboard service lock").as_ref() {
            svc.notify_reload_config();
        }
        Ok(())
    }

    fn on_hotkey(&mut self, _hotkey_id: &str) -> Result<()> {
        let _ = self.event_tx.send(ClipboardEvent::OpenPanel);
        Ok(())
    }

    fn search(&self, query: &str) -> Vec<SearchItem> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let matches = ["cb", "jtb", "剪贴板", "剪贴板历史", "clipboard", "copybox"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        if !matches {
            return Vec::new();
        }

        let hk = self.config.lock().expect("clipboard config lock").hotkey.clone();
        vec![SearchItem {
            id: "plugin.clipboard.open".into(),
            title: "剪贴板历史".into(),
            subtitle: Some(format!("快捷键 {hk} · 独立弹窗查看文本、代码、文件与透明截图")),
            kind: SearchItemKind::Plugin {
                plugin_id: PLUGIN_ID_CLIPBOARD.into(),
            },
            score: 910,
            icon_path: None,
            badge_text: "剪".into(),
            accent_color: 0xF59E0B,
            action: SearchAction::TriggerPlugin {
                plugin_id: PLUGIN_ID_CLIPBOARD.into(),
                query: query.to_string(),
            },
        }]
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::config::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};

    fn temp_store_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("sl-clipboard-test-{tag}-{nanos}"))
    }

    #[test]
    fn sqlite_wal_dedup_lz4_and_pruning_preserve_pinned() {
        let dir = temp_store_dir("store");
        let db = dir.join("clipboard.db");
        let imgs = dir.join("images");
        let store = ClipboardStore::open(&db, &imgs).expect("open store");

        let html = b"Version:0.9\r\n<html><body><b>Hello CopyBox</b></body></html>";
        let compressed = compress_lz4(html);
        let restored = decompress_lz4(&compressed).expect("decompress lz4");
        assert_eq!(restored.as_slice(), html);

        let e1 = store
            .insert_or_bump(
                NewClipboardItem {
                    kind: ClipboardKind::RichText,
                    plain_text: "Hello CopyBox".into(),
                    rich_html_lz4: Some(compressed.clone()),
                    rich_rtf_lz4: None,
                    image_path: None,
                    image_width: None,
                    image_height: None,
                    file_paths: Vec::new(),
                    byte_size: html.len(),
                    content_hash: sha256_hex(b"item-1"),
                    source_app: "Notion".into(),
                    timestamp_secs: 100,
                },
                3,
            )
            .expect("insert e1");

        assert!(store.toggle_pin(e1.id).expect("pin e1"));

        let e1_dup = store
            .insert_or_bump(
                NewClipboardItem {
                    kind: ClipboardKind::RichText,
                    plain_text: "Hello CopyBox".into(),
                    rich_html_lz4: None,
                    rich_rtf_lz4: None,
                    image_path: None,
                    image_width: None,
                    image_height: None,
                    file_paths: Vec::new(),
                    byte_size: html.len(),
                    content_hash: sha256_hex(b"item-1"),
                    source_app: "Chrome".into(),
                    timestamp_secs: 150,
                },
                3,
            )
            .expect("bump e1");
        assert_eq!(e1_dup.id, e1.id);
        assert_eq!(e1_dup.updated_at_secs, 150);
        assert!(e1_dup.rich_html_lz4.is_some());

        let old_img_path = imgs.join("old.png");
        std::fs::write(&old_img_path, b"fake-png-bytes").unwrap();
        let _img_entry = store
            .insert_or_bump(
                NewClipboardItem {
                    kind: ClipboardKind::Image,
                    plain_text: "old.png".into(),
                    rich_html_lz4: None,
                    rich_rtf_lz4: None,
                    image_path: Some(old_img_path.clone()),
                    image_width: Some(100),
                    image_height: Some(80),
                    file_paths: Vec::new(),
                    byte_size: 14,
                    content_hash: sha256_hex(b"img-old"),
                    source_app: "Snow-Shot".into(),
                    timestamp_secs: 200,
                },
                2,
            )
            .expect("insert img");

        for i in 0..2 {
            store
                .insert_or_bump(
                    NewClipboardItem {
                        kind: ClipboardKind::Text,
                        plain_text: format!("unpinned-{i}"),
                        rich_html_lz4: None,
                        rich_rtf_lz4: None,
                        image_path: None,
                        image_width: None,
                        image_height: None,
                        file_paths: Vec::new(),
                        byte_size: 10,
                        content_hash: sha256_hex(format!("u-{i}").as_bytes()),
                        source_app: "VS Code".into(),
                        timestamp_secs: 300 + i,
                    },
                    2,
                )
                .expect("insert unpinned");
        }

        assert!(!old_img_path.exists());
        let stats = store.stats().expect("stats");
        assert_eq!(stats.pinned_count, 1);
        assert_eq!(stats.total_count, 3);

        let cleared = store.clear_unpinned().expect("clear unpinned");
        assert_eq!(cleared, 2);
        assert_eq!(store.stats().unwrap().total_count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hdrop_files_storage_dedup_and_dropfiles_roundtrip() {
        let paths = vec![
            r"F:\Projects\superlauncher\README.md".to_string(),
            r"C:\Users\demo\中文文档.xlsx".to_string(),
        ];
        let raw = build_dropfiles_bytes(&paths);
        let parsed = parse_dropfiles_bytes(&raw).expect("parse DROPFILES");
        assert_eq!(parsed, paths);

        let dir = temp_store_dir("files");
        let store = ClipboardStore::open(&dir.join("cb.db"), &dir.join("imgs")).unwrap();
        let entry = store
            .insert_or_bump(
                NewClipboardItem {
                    kind: ClipboardKind::Files,
                    plain_text: "README.md\n中文文档.xlsx".into(),
                    rich_html_lz4: None,
                    rich_rtf_lz4: None,
                    image_path: None,
                    image_width: None,
                    image_height: None,
                    file_paths: paths.clone(),
                    byte_size: 4096,
                    content_hash: sha256_hex(b"files-hash"),
                    source_app: "Explorer".into(),
                    timestamp_secs: 500,
                },
                50,
            )
            .expect("insert files entry");

        assert_eq!(entry.kind, ClipboardKind::Files);
        assert_eq!(entry.file_paths, paths);

        // Deduplicates cleanly on same hash
        let bumped = store
            .insert_or_bump(
                NewClipboardItem {
                    kind: ClipboardKind::Files,
                    plain_text: "README.md\n中文文档.xlsx".into(),
                    rich_html_lz4: None,
                    rich_rtf_lz4: None,
                    image_path: None,
                    image_width: None,
                    image_height: None,
                    file_paths: paths.clone(),
                    byte_size: 4096,
                    content_hash: sha256_hex(b"files-hash"),
                    source_app: "Explorer".into(),
                    timestamp_secs: 600,
                },
                50,
            )
            .expect("bump files entry");
        assert_eq!(bumped.id, entry.id);

        // Query by Files category and by pinyin / @app
        assert_eq!(
            store.query("", ClipboardCategory::Files, 20).unwrap().len(),
            1
        );
        assert_eq!(
            store
                .query("@explorer zw", ClipboardCategory::All, 20)
                .unwrap()
                .len(),
            1
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copybox_code_classification_handles_lua_ue_json_rust_and_chinese_prose() {
        // 1. URL
        assert_eq!(
            classify_text("https://github.com/1Than499/CopyBox", false, "Chrome"),
            ClipboardKind::Url
        );
        // 2. Rust code
        assert_eq!(
            classify_text(
                "pub fn main() {\n    let x = ArcSwap::new();\n}",
                false,
                "VS Code"
            ),
            ClipboardKind::Code
        );
        // 3. Lua code
        assert_eq!(
            classify_text(
                "local function init(self)\n    if self.ready ~= nil then\n        return true\n    end\nend",
                false,
                "VS Code"
            ),
            ClipboardKind::Code
        );
        // 4. Unreal Engine crash assertion
        assert_eq!(
            classify_text(
                "Assertion failed: IsInRenderingThread() [File:F:\\trunk\\Engine\\Source\\Runtime\\RenderCore\\Private\\RenderingThread.cpp] [Line: 1124]",
                false,
                "Terminal"
            ),
            ClipboardKind::Code
        );
        // 5. ASCII comment divider line
        assert_eq!(
            classify_text("----框架层函数----", false, "VS Code"),
            ClipboardKind::Code
        );
        // 6. JSON
        assert_eq!(
            classify_text("{\"name\": \"superlauncher\", \"version\": \"1.0\"}", false, "Chrome"),
            ClipboardKind::Code
        );
        // 7. Rich text
        assert_eq!(
            classify_text("Q4 季度产品里程碑评审纪要", true, "Notion"),
            ClipboardKind::RichText
        );
        // 8. Normal Chinese paragraph must NOT be misclassified as Code
        assert_eq!(
            classify_text(
                "今天下午三点开会讨论下周的发布计划，请大家提前准备好测试报告和性能数据（包含内存占用与启动耗时）。",
                false,
                "微信"
            ),
            ClipboardKind::Text
        );
    }

    #[test]
    fn dibv5_rgba_png_roundtrip_preserves_alpha_channel() {
        let w = 4u32;
        let h = 2u32;
        let rgba: Vec<u8> = vec![
            0, 0, 0, 0,
            79, 140, 255, 128,
            34, 197, 94, 255,
            245, 158, 11, 64,
            255, 255, 255, 200,
            10, 20, 30, 1,
            200, 100, 50, 255,
            0, 0, 0, 0,
        ];

        let dibv5 = rgba_to_dibv5(&rgba, w, h).expect("rgba -> dibv5");
        let (dw, dh, decoded_rgba) = dib_to_rgba(&dibv5).expect("dibv5 -> rgba");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded_rgba, rgba);

        let png = encode_rgba_to_png(&decoded_rgba, dw, dh).expect("rgba -> png");
        let (pw, ph, png_rgba) = decode_png_to_rgba(&png).expect("png -> rgba");
        assert_eq!((pw, ph), (w, h));
        assert_eq!(png_rgba, rgba);
    }

    #[test]
    fn config_toml_roundtrip_layout_mode_takeover_win_v_and_hot_reload() {
        let (mods, vk) = parse_hotkey_spec("Alt+V").unwrap();
        assert_eq!(mods, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(vk, b'V' as u32);

        let (mods2, vk2) = parse_hotkey_spec("Ctrl+Shift+V").unwrap();
        assert_eq!(mods2, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);
        assert_eq!(vk2, b'V' as u32);
        assert!(parse_hotkey_spec("V").is_err());

        let mut cfg = ClipboardConfig::default();
        assert_eq!(cfg.layout_mode, ClipboardLayoutMode::Compact);
        assert!(!cfg.takeover_win_v);

        cfg.hotkey = "Ctrl+Shift+V".into();
        cfg.takeover_win_v = true;
        cfg.layout_mode = ClipboardLayoutMode::Split;
        cfg.max_items = 99_999;
        cfg.auto_paste = false;
        cfg.ignore_sensitive = false;

        let tbl = cfg.to_toml_table().expect("to_toml_table");
        let parsed = ClipboardConfig::from_toml_table(&tbl);
        assert_eq!(parsed.hotkey, "Ctrl+Shift+V");
        assert!(parsed.takeover_win_v);
        assert_eq!(parsed.layout_mode, ClipboardLayoutMode::Split);
        assert_eq!(parsed.max_items, 5000);
        assert!(!parsed.auto_paste);
        assert!(!parsed.ignore_sensitive);

        let dir = temp_store_dir("plugin-reload");
        let store = Arc::new(ClipboardStore::open(&dir.join("cb.db"), &dir.join("imgs")).unwrap());
        let (mut plugin, handle) = ClipboardPlugin::with_store(store);
        plugin.on_config_changed(&tbl).expect("hot reload config");
        assert_eq!(handle.config().hotkey, "Ctrl+Shift+V");
        assert!(handle.config().takeover_win_v);
        assert_eq!(handle.config().layout_mode, ClipboardLayoutMode::Split);

        assert_eq!(plugin.search("cb").len(), 1);
        assert_eq!(plugin.search("剪贴板").len(), 1);
        assert_eq!(plugin.search("jtb").len(), 1);
        assert!(plugin.search("unrelated").is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
