//! Snow-Shot style Screenshot, Smart Window Snap, Vector Annotation,
//! Desktop Pin-to-Screen, and Windows Native Offline OCR plugin (`sl-plugin-screenshot`).
//!
//! Strictly zero `gpui` dependency. Implements [`sl_protocol::SlPlugin`] with
//! `id = "official.screenshot"`.

pub mod ai_ocr;
pub mod annotate;
pub mod canvas_win;
pub mod capture;
pub mod config;
pub mod history;
pub mod image_tools;
pub mod ocr_win;
pub mod ocr_window_win;
pub mod overlay_win;
pub mod pin_win;
pub mod record_win;
pub mod scroll_win;
pub mod service_win;
pub mod window_detect;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use sl_protocol::{
    PluginContext, PluginKind, PluginManifest, PluginTrigger, SearchAction, SearchItem,
    SearchItemKind, SettingField, SettingFieldKind, SlPlugin,
};

pub use crate::ai_ocr::{AiConvertMode, run_ai_convert, run_paddle_ocr_http};
pub use crate::annotate::{
    Annotation, AnnotationStack, AnnotationStyle, AnnotationTool, DEFAULT_ANNOTATION_COLOR,
    DEFAULT_HIGHLIGHTER_ALPHA, DualToolbarLayout, PALETTE_COLORS, StrokeSize, ToolbarLayout,
    composite_annotations_bgra, composite_annotations_rgba, compute_dual_toolbar_layout,
    compute_loupe_rect, compute_toolbar_layout,
};
pub use crate::capture::{
    CapturedFrame, ScreenRect, capture_active_monitor_rect, capture_focused_window_rect,
    decode_png_to_rgba, dib_to_rgba, encode_rgba_to_format, encode_rgba_to_png,
    format_filename_template, read_image_from_clipboard, rgba_to_dibv5, save_rgba_png_to_dir,
    save_rgba_with_options, write_image_to_clipboard, write_text_to_clipboard,
};
pub use crate::config::{
    ExportFormat, OcrEngineKind, ScreenshotConfig, default_save_dir, parse_hotkey_spec,
};
pub use crate::history::{HistoryEntry, ScreenshotHistoryStore};
pub use crate::image_tools::{
    CollageLayout, CollageOptions, SplitMode, split_image_rgba, stitch_collage,
};
pub use crate::ocr_win::{
    OcrLineBox, OcrScanResult, QrCodeHit, decode_qr_codes_rgba, recognize_rgba_offline,
    recognize_rgba_structured,
};
pub use crate::record_win::{RecordFormat, RecordOptions};
pub use crate::scroll_win::{ScrollStitcher, StitchOutcome};
pub use crate::window_detect::{
    DetectedWindow, UiElementDetector, enumerate_ui_elements_for_top_windows,
    enumerate_visible_windows, hit_test_best_rect, hit_test_window,
};

use crate::pin_win::PinRequest;
use crate::service_win::ScreenshotServiceHandle;

/// Canonical plugin ID registered in `sl-plugin-host`.
pub const PLUGIN_ID_SCREENSHOT: &str = "official.screenshot";

/// Shared clonable handle exposed to `SettingsView` and `LauncherView`.
#[derive(Clone)]
pub struct ScreenshotHandle {
    config: Arc<Mutex<ScreenshotConfig>>,
    pin_count: Arc<AtomicUsize>,
    history: Arc<ScreenshotHistoryStore>,
    service: Arc<Mutex<Option<ScreenshotServiceHandle>>>,
}

impl ScreenshotHandle {
    pub fn config(&self) -> ScreenshotConfig {
        self.config.lock().expect("screenshot config lock").clone()
    }

    pub fn active_pin_count(&self) -> usize {
        self.pin_count.load(Ordering::SeqCst)
    }

    pub fn close_all_pins(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_close_all_pins();
        }
    }

    pub fn trigger_capture(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_capture();
        }
    }

    pub fn trigger_ocr_capture(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_ocr_capture();
        }
    }

    pub fn trigger_pin_clipboard(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_pin_clipboard();
        }
    }

    pub fn trigger_repeat_last(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_repeat_last();
        }
    }

    pub fn trigger_scroll_capture(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_scroll_capture();
        }
    }

    pub fn trigger_edit_clipboard(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_edit_clipboard();
        }
    }

    pub fn trigger_record_capture(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_record_capture();
        }
    }

    pub fn trigger_global_canvas(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_global_canvas();
        }
    }

    pub fn open_collage_tool(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_open_collage();
        }
    }

    pub fn open_split_clipboard(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_open_split_clipboard();
        }
    }

    pub fn open_split_history_item(&self, id: &str) {
        match self.history.load_rgba(id) {
            Ok((width, height, rgba)) => {
                let cfg = self.config();
                crate::image_tools::spawn_split_window(
                    width,
                    height,
                    rgba,
                    cfg.resolved_save_dir(),
                    cfg.export_format,
                );
            }
            Err(err) => {
                log::warn!("Failed to load history item '{id}' for split: {err}");
            }
        }
    }

    pub fn trigger_focused_window(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_focused_window();
        }
    }

    pub fn trigger_active_monitor(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_active_monitor();
        }
    }

    pub fn trigger_delayed_capture(&self, secs: u8) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_delayed_capture(secs);
        }
    }

    pub fn restore_last_pin(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_restore_last_pin();
        }
    }

    pub fn disable_all_click_through(&self) {
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_disable_click_through();
        }
    }

    pub fn recent_history(&self, limit: usize) -> Vec<HistoryEntry> {
        self.history.list_recent(limit)
    }

    pub fn reedit_history_item(&self, id: &str) {
        match self.history.load_rgba(id) {
            Ok((width, height, rgba)) => {
                if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
                    svc.notify_edit_image(width, height, rgba);
                }
            }
            Err(err) => {
                log::warn!("Failed to load history item '{id}' for re-edit: {err}");
            }
        }
    }

    pub fn pin_history_item(&self, id: &str) {
        match self.history.load_rgba(id) {
            Ok((width, height, rgba)) => {
                let cfg = self.config();
                if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
                    svc.notify_create_pin(PinRequest {
                        width,
                        height,
                        rgba,
                        screen_x: None,
                        screen_y: None,
                        save_dir: cfg.resolved_save_dir(),
                        auto_copy_on_save: cfg.auto_copy_on_save,
                    });
                }
            }
            Err(err) => {
                log::warn!("Failed to load history item '{id}' for pin: {err}");
            }
        }
    }

    pub fn copy_history_item(&self, id: &str) -> Result<()> {
        let (width, height, rgba) = self.history.load_rgba(id)?;
        write_image_to_clipboard(&rgba, width, height)
    }
}

/// Official Snow-Shot style Screenshot & Pin plugin implementing [`SlPlugin`].
pub struct ScreenshotPlugin {
    config: Arc<Mutex<ScreenshotConfig>>,
    pin_count: Arc<AtomicUsize>,
    history: Arc<ScreenshotHistoryStore>,
    service: Arc<Mutex<Option<ScreenshotServiceHandle>>>,
}

impl ScreenshotPlugin {
    pub fn new() -> (Self, ScreenshotHandle) {
        let config = Arc::new(Mutex::new(ScreenshotConfig::default()));
        let pin_count = Arc::new(AtomicUsize::new(0));
        let history = Arc::new(ScreenshotHistoryStore::new(
            ScreenshotHistoryStore::default_dir(),
        ));
        let service = Arc::new(Mutex::new(None));

        let handle = ScreenshotHandle {
            config: Arc::clone(&config),
            pin_count: Arc::clone(&pin_count),
            history: Arc::clone(&history),
            service: Arc::clone(&service),
        };
        let plugin = Self {
            config,
            pin_count,
            history,
            service,
        };
        (plugin, handle)
    }
}

impl SlPlugin for ScreenshotPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: PLUGIN_ID_SCREENSHOT.into(),
            name: "区域截图".into(),
            version: "1.0.0".into(),
            kind: PluginKind::NativeOverlay,
            description: "Snow-Shot 风格极速多屏截图、智能窗口选区、标注工具栏、桌面贴图与离线 OCR"
                .into(),
            triggers: vec![
                PluginTrigger {
                    keyword: Some("shot".into()),
                    hotkey: Some("Alt+A".into()),
                    description: "启动区域截图与标注".into(),
                },
                PluginTrigger {
                    keyword: Some("pin".into()),
                    hotkey: Some("Alt+S".into()),
                    description: "将剪贴板图片贴图置顶到桌面".into(),
                },
                PluginTrigger {
                    keyword: Some("ocr".into()),
                    hotkey: Some("Alt+O".into()),
                    description: "选区截图并直接执行本地离线 OCR 识字".into(),
                },
                PluginTrigger {
                    keyword: Some("scroll".into()),
                    hotkey: Some("Alt+L".into()),
                    description: "框选区域后启动滚动长截图自动拼接".into(),
                },
            ],
        }
    }

    fn settings_schema(&self) -> Vec<SettingField> {
        vec![
            SettingField {
                key: "capture_hotkey".into(),
                label: "区域截图热键".into(),
                description: Some("毫秒级冻结多屏画面并启动智能选区与标注".into()),
                kind: SettingFieldKind::Hotkey {
                    default_value: "Alt+A".into(),
                },
            },
            SettingField {
                key: "pin_hotkey".into(),
                label: "快速贴图热键".into(),
                description: Some("将当前剪贴板中的图片直接置顶贴图到桌面".into()),
                kind: SettingFieldKind::Hotkey {
                    default_value: "Alt+S".into(),
                },
            },
            SettingField {
                key: "ocr_hotkey".into(),
                label: "截图 OCR 热键".into(),
                description: Some("框选屏幕区域后直接调用 Windows 原生离线 OCR 并复制文本".into()),
                kind: SettingFieldKind::Hotkey {
                    default_value: "Alt+O".into(),
                },
            },
            SettingField {
                key: "scroll_hotkey".into(),
                label: "滚动长截图热键".into(),
                description: Some("框选滚动区域后自动或手动滚轮拼接超长截图".into()),
                kind: SettingFieldKind::Hotkey {
                    default_value: "Alt+L".into(),
                },
            },
            SettingField {
                key: "smart_window_detect".into(),
                label: "智能窗口选区吸附".into(),
                description: Some("拖拽前移动鼠标自动识别并吸附桌面窗口边界，单击即选定".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: true,
                },
            },
            SettingField {
                key: "auto_copy_on_save".into(),
                label: "保存时自动复制到剪贴板".into(),
                description: Some("保存截图 PNG 到磁盘的同时写入系统剪贴板".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: true,
                },
            },
        ]
    }

    fn on_load(&mut self, _ctx: &PluginContext) -> Result<()> {
        let mut guard = self.service.lock().expect("screenshot service lock");
        if guard.is_none() {
            let svc = ScreenshotServiceHandle::spawn(
                Arc::clone(&self.config),
                Arc::clone(&self.pin_count),
                Arc::clone(&self.history),
            )?;
            *guard = Some(svc);
        }
        Ok(())
    }

    fn on_unload(&mut self) -> Result<()> {
        let mut guard = self.service.lock().expect("screenshot service lock");
        if let Some(mut svc) = guard.take() {
            svc.stop();
        }
        self.pin_count.store(0, Ordering::SeqCst);
        Ok(())
    }

    fn on_config_changed(&mut self, cfg_table: &toml::Table) -> Result<()> {
        let parsed = ScreenshotConfig::from_toml_table(cfg_table);
        *self.config.lock().expect("screenshot config lock") = parsed;
        if let Some(svc) = self.service.lock().expect("screenshot service lock").as_ref() {
            svc.notify_reload_config();
        }
        Ok(())
    }

    fn on_hotkey(&mut self, hotkey_id: &str) -> Result<()> {
        let guard = self.service.lock().expect("screenshot service lock");
        if let Some(svc) = guard.as_ref() {
            match hotkey_id.trim().to_ascii_lowercase().as_str() {
                "ocr" => svc.notify_ocr_capture(),
                "pin" | "tietu" => svc.notify_pin_clipboard(),
                "close_pins" => svc.notify_close_all_pins(),
                "repeat" | "repeat_last" => svc.notify_repeat_last(),
                "window" | "focused_window" => svc.notify_focused_window(),
                "monitor" | "active_monitor" => svc.notify_active_monitor(),
                "delay3" => svc.notify_delayed_capture(3),
                "delay5" => svc.notify_delayed_capture(5),
                "restore_pin" => svc.notify_restore_last_pin(),
                "unghost_pins" => svc.notify_disable_click_through(),
                "scroll" | "long" | "scroll_capture" => svc.notify_scroll_capture(),
                "edit_clipboard" => svc.notify_edit_clipboard(),
                "record" | "gif" | "video" => svc.notify_record_capture(),
                "canvas" | "draw" => svc.notify_global_canvas(),
                "collage" | "pinjie" | "pintu" => svc.notify_open_collage(),
                "split" | "qietu" => svc.notify_open_split_clipboard(),
                _ => svc.notify_capture(),
            }
        }
        Ok(())
    }

    fn search(&self, query: &str) -> Vec<SearchItem> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let cfg = self.config.lock().expect("screenshot config lock").clone();
        let mut out = Vec::new();

        let match_capture = ["jt", "jietu", "截图", "区域截图", "shot", "screenshot"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_ocr = ["ocr", "识字", "文字识别", "shizi"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_pin = ["贴图", "tietu", "tt", "pin"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_repeat = ["repeat", "上次", "重截", "重复上次"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_window = ["window", "窗口截图", "当前窗口"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_monitor = ["monitor", "screen", "全屏截图", "当前屏幕"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_delay = ["delay", "延时", "倒计时"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_restore = ["restore", "恢复贴图"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_scroll = ["scroll", "长截图", "滚动截图", "changjietu", "gundong", "cjt"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_edit_clipboard = ["edit", "编辑图片", "标注图片", "bianji"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_record = ["record", "录屏", "gif", "luping", "lp", "video"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_canvas = ["canvas", "画布", "涂鸦", "huabu", "draw"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_collage = ["collage", "拼图", "拼接", "pintu", "pinjie"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        let match_split = ["split", "切图", "九宫格", "qietu", "分割"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));

        if match_capture {
            out.push(SearchItem {
                id: "plugin.screenshot.capture".into(),
                title: "区域截图".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 智能窗口选区、标注、贴图与复制",
                    cfg.capture_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 920,
                icon_path: None,
                badge_text: "截".into(),
                accent_color: 0x4F8CFF,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "capture".into(),
                },
            });
        }
        if match_ocr {
            out.push(SearchItem {
                id: "plugin.screenshot.ocr".into(),
                title: "截图 OCR 识字".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 框选屏幕区域离线识别文字并复制",
                    cfg.ocr_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 915,
                icon_path: None,
                badge_text: "识".into(),
                accent_color: 0xA855F7,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "ocr".into(),
                },
            });
        }
        if match_pin {
            out.push(SearchItem {
                id: "plugin.screenshot.pin".into(),
                title: "剪贴板图片贴图".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 将剪贴板图片悬浮置顶到桌面",
                    cfg.pin_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 905,
                icon_path: None,
                badge_text: "贴".into(),
                accent_color: 0x22C55E,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "pin".into(),
                },
            });
        }
        if match_repeat {
            out.push(SearchItem {
                id: "plugin.screenshot.repeat".into(),
                title: "重复上次选区".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 按上一次截图区域快速重新截取",
                    cfg.repeat_last_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 900,
                icon_path: None,
                badge_text: "重".into(),
                accent_color: 0x38BDF8,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "repeat".into(),
                },
            });
        }
        if match_window {
            out.push(SearchItem {
                id: "plugin.screenshot.window".into(),
                title: "截取当前窗口".into(),
                subtitle: Some("自动框选当前活动窗口边界进入标注/导出".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 895,
                icon_path: None,
                badge_text: "窗".into(),
                accent_color: 0x4F8CFF,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "window".into(),
                },
            });
        }
        if match_monitor {
            out.push(SearchItem {
                id: "plugin.screenshot.monitor".into(),
                title: "截取当前显示器".into(),
                subtitle: Some("一键框选鼠标所在整个显示器屏幕".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 890,
                icon_path: None,
                badge_text: "屏".into(),
                accent_color: 0x4F8CFF,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "monitor".into(),
                },
            });
        }
        if match_delay {
            out.push(SearchItem {
                id: "plugin.screenshot.delay3".into(),
                title: "延时 3 秒截图".into(),
                subtitle: Some("倒计时 3 秒后冻结画面，适合捕获右键菜单与悬停提示".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 885,
                icon_path: None,
                badge_text: "时".into(),
                accent_color: 0xF59E0B,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "delay3".into(),
                },
            });
        }
        if match_scroll {
            out.push(SearchItem {
                id: "plugin.screenshot.scroll".into(),
                title: "滚动长截图".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 框选区域后自动或手动滚轮拼接超长截图",
                    cfg.scroll_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 910,
                icon_path: None,
                badge_text: "长".into(),
                accent_color: 0x38BDF8,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "scroll".into(),
                },
            });
        }
        if match_edit_clipboard {
            out.push(SearchItem {
                id: "plugin.screenshot.edit_clipboard".into(),
                title: "编辑剪贴板图片".into(),
                subtitle: Some("将剪贴板中的图片直接载入标注画板进行编辑与导出".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 882,
                icon_path: None,
                badge_text: "编".into(),
                accent_color: 0xF59E0B,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "edit_clipboard".into(),
                },
            });
        }
        if match_restore {
            out.push(SearchItem {
                id: "plugin.screenshot.restore_pin".into(),
                title: "恢复上次关闭的贴图".into(),
                subtitle: Some("重新打开最近关闭的桌面悬浮贴图窗口".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 880,
                icon_path: None,
                badge_text: "复".into(),
                accent_color: 0x22C55E,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "restore_pin".into(),
                },
            });
        }
        if match_record {
            out.push(SearchItem {
                id: "plugin.screenshot.record".into(),
                title: "区域录屏 / GIF".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 框选屏幕区域录制 GIF 或 MP4 动图",
                    cfg.record_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 912,
                icon_path: None,
                badge_text: "录".into(),
                accent_color: 0xEF4444,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "record".into(),
                },
            });
        }
        if match_canvas {
            out.push(SearchItem {
                id: "plugin.screenshot.canvas".into(),
                title: "全屏透明画布".into(),
                subtitle: Some(format!(
                    "快捷键 {} · 不冻结屏幕，直接在实时桌面上涂鸦标注与演示",
                    cfg.canvas_hotkey
                )),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 908,
                icon_path: None,
                badge_text: "画".into(),
                accent_color: 0xA855F7,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "canvas".into(),
                },
            });
        }
        if match_collage {
            out.push(SearchItem {
                id: "plugin.screenshot.collage".into(),
                title: "多图拼接 (Collage)".into(),
                subtitle: Some("从截图历史或剪贴板选择多张图片纵向/横向/网格拼接导出".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 888,
                icon_path: None,
                badge_text: "拼".into(),
                accent_color: 0x38BDF8,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "collage".into(),
                },
            });
        }
        if match_split {
            out.push(SearchItem {
                id: "plugin.screenshot.split".into(),
                title: "图片切图 (Split)".into(),
                subtitle: Some("将剪贴板图片按九宫格或定高切片批量导出".into()),
                kind: SearchItemKind::Plugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                },
                score: 886,
                icon_path: None,
                badge_text: "切".into(),
                accent_color: 0xF59E0B,
                action: SearchAction::TriggerPlugin {
                    plugin_id: PLUGIN_ID_SCREENSHOT.into(),
                    query: "split".into(),
                },
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};

    #[test]
    fn config_toml_roundtrip_and_hotkey_parsing() {
        let mut cfg = ScreenshotConfig::default();
        assert_eq!(cfg.capture_hotkey, "Alt+A");
        assert_eq!(cfg.pin_hotkey, "Alt+S");
        assert_eq!(cfg.ocr_hotkey, "Alt+O");
        assert!(cfg.smart_window_detect);
        assert!(cfg.auto_copy_on_save);

        cfg.capture_hotkey = "Ctrl+Shift+A".into();
        cfg.pin_hotkey = "Alt+P".into();
        cfg.ocr_hotkey = "Ctrl+Alt+O".into();
        cfg.smart_window_detect = false;
        cfg.auto_copy_on_save = false;
        cfg.save_dir = r"D:\Shots".into();

        let table = cfg.to_toml_table().expect("to_toml_table");
        let parsed = ScreenshotConfig::from_toml_table(&table);
        assert_eq!(parsed, cfg);

        let (m1, vk1) = parse_hotkey_spec("Alt+A").unwrap();
        assert_eq!(m1, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(vk1, b'A' as u32);

        let (m2, vk2) = parse_hotkey_spec("Ctrl+Shift+A").unwrap();
        assert_eq!(m2, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);
        assert_eq!(vk2, b'A' as u32);

        assert!(parse_hotkey_spec("A").is_err());
        assert!(parse_hotkey_spec("InvalidMod+A").is_err());
    }

    #[test]
    fn vector_annotations_composite_and_undo_restore_canvas() {
        let w = 80u32;
        let h = 60u32;
        // Build a patterned base RGBA image (checkerboard) so mosaic clearly alters pixels.
        let mut base = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let v = if ((x + y) % 2) == 0 { 20u8 } else { 220u8 };
                base[idx] = v;
                base[idx + 1] = v;
                base[idx + 2] = v;
                base[idx + 3] = 255;
            }
        }

        let mut stack = AnnotationStack::new();
        assert_eq!(stack.next_step_number(), 1);

        // 1. Rect
        stack.push(Annotation::Rect {
            x0: 4,
            y0: 4,
            x1: 24,
            y1: 20,
            color: 0xEF4444,
            thickness: 2,
            filled: false,
            dashed: false,
            corner_radius: 0,
        });
        // 2. Arrow
        stack.push(Annotation::Arrow {
            x0: 10,
            y0: 30,
            x1: 45,
            y1: 30,
            color: 0x4F8CFF,
            thickness: 3,
        });
        // 3. Pen
        stack.push(Annotation::Pen {
            points: vec![(5, 50), (15, 52), (25, 48)],
            color: 0x22C55E,
            thickness: 3,
        });
        // 4. Mosaic
        stack.push(Annotation::Mosaic {
            points: vec![(60, 45)],
            brush_radius: 10,
            block_size: 6,
        });
        // 5. StepBadge (auto-incrementing 1, 2)
        let n1 = stack.next_step_number();
        assert_eq!(n1, 1);
        stack.push(Annotation::StepBadge {
            x: 60,
            y: 18,
            number: n1,
            radius: 10,
            bg_color: 0xEF4444,
        });
        assert_eq!(stack.next_step_number(), 2);

        let mut canvas = base.clone();
        composite_annotations_rgba(&mut canvas, w, h, stack.items(), 0, 0);

        // Verify Rect top-left border pixel is red (#EF4444)
        let rect_idx = ((4 * w + 4) * 4) as usize;
        assert_eq!(&canvas[rect_idx..rect_idx + 4], &[0xEF, 0x44, 0x44, 255]);

        // Verify Arrow shaft at (20, 30) and arrowhead at (40, 30) are blue (#4F8CFF)
        let shaft_idx = ((30 * w + 20) * 4) as usize;
        assert_eq!(&canvas[shaft_idx..shaft_idx + 4], &[0x4F, 0x8C, 0xFF, 255]);
        let arrow_idx = ((30 * w + 40) * 4) as usize;
        assert_eq!(&canvas[arrow_idx..arrow_idx + 4], &[0x4F, 0x8C, 0xFF, 255]);

        // Verify Pen pixel at (15, 52) is emerald (#22C55E)
        let pen_idx = ((52 * w + 15) * 4) as usize;
        assert_eq!(&canvas[pen_idx..pen_idx + 4], &[0x22, 0xC5, 0x5E, 255]);

        // Verify Mosaic homogenized the checkerboard block around (60, 45)
        let m_idx = ((45 * w + 60) * 4) as usize;
        assert_ne!(canvas[m_idx], 20);
        assert_ne!(canvas[m_idx], 220);

        // Verify StepBadge center has white/red pixels distinct from checkerboard
        let badge_idx = ((18 * w + 60) * 4) as usize;
        assert!(
            &canvas[badge_idx..badge_idx + 3] == &[0xFF, 0xFF, 0xFF]
                || &canvas[badge_idx..badge_idx + 3] == &[0xEF, 0x44, 0x44]
        );

        // Undo everything -> re-compositing produces the exact original base image
        while stack.undo().is_some() {}
        assert!(stack.is_empty());
        assert_eq!(stack.next_step_number(), 1);

        let mut restored = base.clone();
        composite_annotations_rgba(&mut restored, w, h, stack.items(), 0, 0);
        assert_eq!(restored, base);
    }

    #[test]
    fn selection_cropping_and_toolbar_anti_overflow_layout() {
        // Test clamping & cropping on a synthetic 10x10 BGRA frame
        let mut bgra = vec![0u8; 10 * 10 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 0x33; // B
            px[1] = 0x66; // G
            px[2] = 0x99; // R
            px[3] = 255;
        }
        let frame = CapturedFrame {
            origin_x: -1920,
            origin_y: 0,
            width: 10,
            height: 10,
            bgra,
        };
        assert_eq!(frame.pixel_hex(2, 2), "#996633");
        let (cw, ch, rgba) = frame
            .crop_rgba(ScreenRect::new(-5, 2, 12, 20))
            .expect("crop clamped");
        assert_eq!((cw, ch), (7, 8));
        assert_eq!(&rgba[0..4], &[0x99, 0x66, 0x33, 255]);

        // Normal toolbar placement below selection
        let normal = compute_toolbar_layout(ScreenRect::new(200, 150, 460, 260), 1920, 1080, 500, 38);
        assert!(!normal.placed_above);
        assert_eq!(normal.y, 150 + 260 + 10);
        assert!(normal.x >= 8 && normal.x + normal.width <= 1920 - 8);

        // Near bottom edge -> automatically flips ABOVE selection!
        let flipped = compute_toolbar_layout(ScreenRect::new(300, 820, 460, 240), 1920, 1080, 500, 38);
        assert!(flipped.placed_above);
        assert_eq!(flipped.y, 820 - 10 - 38);

        // Near right edge -> clamped horizontally inside screen
        let clamped_right =
            compute_toolbar_layout(ScreenRect::new(1600, 200, 310, 200), 1920, 1080, 500, 38);
        assert!(clamped_right.x + clamped_right.width <= 1920 - 8);
    }

    #[test]
    fn smart_window_hit_test_respects_z_order() {
        let windows = vec![
            DetectedWindow {
                rect: ScreenRect::new(100, 100, 300, 200),
                title: "Front".into(),
            },
            DetectedWindow {
                rect: ScreenRect::new(50, 50, 800, 600),
                title: "Back".into(),
            },
        ];

        // Point inside both returns Front (higher Z-order)
        assert_eq!(
            hit_test_window(&windows, 150, 150),
            Some(ScreenRect::new(100, 100, 300, 200))
        );
        // Point only inside Back returns Back
        assert_eq!(
            hit_test_window(&windows, 600, 400),
            Some(ScreenRect::new(50, 50, 800, 600))
        );
        // Point outside all windows returns None
        assert_eq!(hit_test_window(&windows, 10, 10), None);
    }

    #[test]
    fn plugin_search_matches_chinese_pinyin_and_english_keywords() {
        let (plugin, _handle) = ScreenshotPlugin::new();
        assert!(!plugin.search("jt").is_empty());
        assert!(!plugin.search("jietu").is_empty());
        assert!(!plugin.search("截图").is_empty());
        assert!(!plugin.search("shot").is_empty());
        assert!(!plugin.search("ocr").is_empty());
        assert!(!plugin.search("贴图").is_empty());
        assert!(!plugin.search("scroll").is_empty());
        assert!(!plugin.search("长截图").is_empty());
        assert!(!plugin.search("cjt").is_empty());
        assert!(!plugin.search("edit").is_empty());
        assert!(!plugin.search("编辑图片").is_empty());
        assert!(plugin.search("unrelated_xyz").is_empty());
    }

    #[test]
    fn ellipse_highlighter_text_and_undo_redo_stack() {
        let w = 140u32;
        let h = 100u32;
        // Neutral dark-gray base image so both alpha blending and colored strokes are unambiguous.
        let mut base = vec![0u8; (w * h * 4) as usize];
        for px in base.chunks_exact_mut(4) {
            px[0] = 40;
            px[1] = 40;
            px[2] = 40;
            px[3] = 255;
        }

        let mut stack = AnnotationStack::new();
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());

        // 1. Hollow Ellipse centered at (30, 30), size 40x30
        stack.push(Annotation::Ellipse {
            x0: 10,
            y0: 15,
            x1: 50,
            y1: 45,
            color: 0xEF4444,
            thickness: 4,
            filled: false,
            dashed: false,
        });

        // 2. Translucent Highlighter horizontal stroke across y = 70 (overlapping path)
        stack.push(Annotation::Highlighter {
            points: vec![(15, 70), (65, 70), (35, 70)],
            color: 0xEAB308,
            thickness: 14,
            alpha: DEFAULT_HIGHLIGHTER_ALPHA,
        });

        // 3. Text annotation rendered onto canvas
        stack.push(Annotation::Text {
            x: 68,
            y: 16,
            text: "Hello 123".into(),
            color: 0x4F8CFF,
            font_size: 20,
        });

        assert_eq!(stack.len(), 3);
        assert!(stack.can_undo());
        assert!(!stack.can_redo());

        let mut canvas = base.clone();
        composite_annotations_rgba(&mut canvas, w, h, stack.items(), 0, 0);

        // Ellipse: top edge around (30, 17) must be strongly tinted red; exact center (30, 30) untouched
        let edge_idx = ((17 * w + 30) * 4) as usize;
        assert!(canvas[edge_idx] > 180, "ellipse edge should be red");
        let center_idx = ((30 * w + 30) * 4) as usize;
        assert_eq!(
            &canvas[center_idx..center_idx + 4],
            &[40, 40, 40, 255],
            "ellipse interior must remain hollow"
        );

        // Highlighter: pixel at (40, 70) must be alpha-blended between base (40,40,40) and #EAB308 (234,179,8)
        let hl_idx = ((70 * w + 40) * 4) as usize;
        let hl_r = canvas[hl_idx];
        let hl_g = canvas[hl_idx + 1];
        let hl_b = canvas[hl_idx + 2];
        assert!(hl_r > 70 && hl_r < 220, "highlighter R should be translucent, got {hl_r}");
        assert!(hl_g > 60 && hl_g < 170, "highlighter G should be translucent, got {hl_g}");
        assert!(hl_b > 10 && hl_b < 40, "highlighter B should be blended, got {hl_b}");
        // Verify overlapping segment did not double-blend (pixel at x=55 single-pass equals x=40 double-pass)
        let hl_single_idx = ((70 * w + 55) * 4) as usize;
        assert_eq!(&canvas[hl_idx..hl_idx + 3], &canvas[hl_single_idx..hl_single_idx + 3]);

        // Text: region [68..135, 16..48] must contain blue-tinted rendered glyph pixels
        let mut blue_glyph_pixels = 0usize;
        for y in 16..48 {
            for x in 68..135 {
                let idx = ((y * w + x) * 4) as usize;
                if canvas[idx + 2] > 100 && canvas[idx + 2] > canvas[idx] {
                    blue_glyph_pixels += 1;
                }
            }
        }
        assert!(
            blue_glyph_pixels >= 10,
            "expected rendered text pixels, found {blue_glyph_pixels}"
        );

        // Undo & Redo stack semantics
        let undone_text = stack.undo().expect("undo text");
        assert!(matches!(undone_text, Annotation::Text { .. }));
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.redo_len(), 1);
        assert!(stack.can_redo());

        let undone_hl = stack.undo().expect("undo highlighter");
        assert!(matches!(undone_hl, Annotation::Highlighter { .. }));
        assert_eq!(stack.len(), 1);
        assert_eq!(stack.redo_len(), 2);

        let redone_hl = stack.redo().expect("redo highlighter");
        assert!(matches!(redone_hl, Annotation::Highlighter { .. }));
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.redo_len(), 1);

        // Pushing a new annotation must clear redo_stack
        stack.push(Annotation::Rect {
            x0: 2,
            y0: 2,
            x1: 12,
            y1: 12,
            color: 0x22C55E,
            thickness: 2,
            filled: false,
            dashed: false,
            corner_radius: 0,
        });
        assert!(!stack.can_redo());
        assert_eq!(stack.redo_len(), 0);
        assert!(stack.redo().is_none());
    }

    #[test]
    fn object_editing_undo_redo_and_blur_spotlight_line_compositing() {
        let w = 100u32;
        let h = 80u32;
        // High-contrast vertical stripes so Blur visibly averages neighbors and Spotlight dims outside.
        let mut base = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let v = if x % 2 == 0 { 240u8 } else { 20u8 };
                base[idx] = v;
                base[idx + 1] = v;
                base[idx + 2] = v;
                base[idx + 3] = 255;
            }
        }

        let mut stack = AnnotationStack::new();
        stack.push(Annotation::Line {
            x0: 10,
            y0: 10,
            x1: 50,
            y1: 10,
            color: 0x22C55E,
            thickness: 3,
            dashed: false,
        });
        stack.push(Annotation::Blur {
            x0: 10,
            y0: 25,
            x1: 40,
            y1: 55,
            radius: 4,
        });
        stack.push(Annotation::Spotlight {
            x0: 55,
            y0: 20,
            x1: 85,
            y1: 60,
        });

        // Composite and verify Line, Blur, and Spotlight effects
        let mut canvas = base.clone();
        composite_annotations_rgba(&mut canvas, w, h, stack.items(), 0, 0);

        // Inside spotlight (70, 40) stays bright (close to original 240)
        let inside_spot_idx = ((40 * w + 70) * 4) as usize;
        assert!(canvas[inside_spot_idx] >= 220);

        // Outside spotlight (2, 70) is dimmed by spotlight overlay
        let outside_spot_idx = ((70 * w + 2) * 4) as usize;
        assert!(canvas[outside_spot_idx] < 160);

        // Blur inside (25, 40) blends adjacent 240/20 stripes into mid-tone (then dimmed by spotlight)
        let blur_even_idx = ((40 * w + 24) * 4) as usize;
        let blur_odd_idx = ((40 * w + 25) * 4) as usize;
        let diff = (canvas[blur_even_idx] as i32 - canvas[blur_odd_idx] as i32).abs();
        assert!(diff < 25, "blur should smooth adjacent stripe contrast, diff={diff}");

        // Object-level selection, translate, delete, undo, redo
        let hit = stack.select_at(30, 10);
        assert_eq!(hit, Some(0));
        stack.begin_mutation();
        stack.selected_mut().unwrap().translate(5, 8);
        assert_eq!(
            stack.items()[0],
            Annotation::Line {
                x0: 15,
                y0: 18,
                x1: 55,
                y1: 18,
                color: 0x22C55E,
                thickness: 3,
                dashed: false,
            }
        );

        // Delete selected item
        assert!(stack.delete_selected());
        assert_eq!(stack.len(), 2);

        // Undo delete -> restores translated Line
        assert!(stack.undo().is_some());
        assert_eq!(stack.len(), 3);
        assert_eq!(
            stack.items()[0],
            Annotation::Line {
                x0: 15,
                y0: 18,
                x1: 55,
                y1: 18,
                color: 0x22C55E,
                thickness: 3,
                dashed: false,
            }
        );

        // Undo translate -> restores original Line at (10, 10) -> (50, 10)
        assert!(stack.undo().is_some());
        assert_eq!(
            stack.items()[0],
            Annotation::Line {
                x0: 10,
                y0: 10,
                x1: 50,
                y1: 10,
                color: 0x22C55E,
                thickness: 3,
                dashed: false,
            }
        );

        // Redo translate -> back to (15, 18) -> (55, 18)
        assert!(stack.redo().is_some());
        assert_eq!(
            stack.items()[0],
            Annotation::Line {
                x0: 15,
                y0: 18,
                x1: 55,
                y1: 18,
                color: 0x22C55E,
                thickness: 3,
                dashed: false,
            }
        );
    }

    #[test]
    fn annotation_style_color_and_size_switching() {
        let mut style = AnnotationStyle::default();
        assert_eq!(style.color, DEFAULT_ANNOTATION_COLOR);
        assert_eq!(style.size, StrokeSize::Medium);
        assert_eq!(PALETTE_COLORS.len(), 8);
        assert_eq!(PALETTE_COLORS[0], 0xEF4444);
        assert_eq!(PALETTE_COLORS[7], 0x111827);

        // Verify 3-tier stroke/font/mosaic mappings
        assert_eq!(StrokeSize::Small.stroke_thickness(), 2);
        assert_eq!(StrokeSize::Medium.stroke_thickness(), 4);
        assert_eq!(StrokeSize::Large.stroke_thickness(), 7);
        assert_eq!(StrokeSize::Small.mosaic_block_size(), 8);
        assert_eq!(StrokeSize::Medium.mosaic_block_size(), 14);
        assert_eq!(StrokeSize::Large.mosaic_block_size(), 22);
        assert!(StrokeSize::Small.font_size() < StrokeSize::Medium.font_size());
        assert!(StrokeSize::Medium.font_size() < StrokeSize::Large.font_size());

        style.set_color(0xA855F7);
        style.set_size(StrokeSize::Large);
        assert_eq!(style.color, 0xA855F7);
        assert_eq!(style.size, StrokeSize::Large);
        assert!(AnnotationTool::Highlighter.is_drawing_tool());
        assert!(AnnotationTool::Text.is_drawing_tool());
        assert!(!AnnotationTool::None.is_drawing_tool());
    }

    #[test]
    fn dual_toolbar_and_loupe_anti_overflow_layout() {
        // 1. Normal placement: both primary (48px) and secondary (38px) fit below selection
        let normal = compute_dual_toolbar_layout(
            ScreenRect::new(200, 120, 500, 300),
            1920,
            1080,
            658,
            48,
            Some((342, 38)),
        );
        assert!(!normal.primary.placed_above);
        assert!(!normal.secondary_above_primary);
        assert_eq!(normal.primary.y, 120 + 300 + 10);
        let sec = normal.secondary.expect("secondary present");
        assert_eq!(sec.y, normal.primary.y + 48 + 6);
        assert!(sec.bottom() <= 1080 - 8);

        // 2. Near bottom edge: primary + secondary both flip ABOVE selection without colliding
        let flipped = compute_dual_toolbar_layout(
            ScreenRect::new(300, 760, 500, 260),
            1920,
            1080,
            658,
            48,
            Some((342, 38)),
        );
        assert!(flipped.primary.placed_above);
        assert!(flipped.secondary_above_primary);
        assert_eq!(flipped.primary.y, 760 - 10 - 48);
        let sec_above = flipped.secondary.expect("secondary above");
        assert_eq!(sec_above.bottom() + 6, flipped.primary.y);
        assert!(sec_above.y >= 8);

        // 3. Fullscreen selection: stacked inside bottom bounds, never overlapping or overflowing
        let full = compute_dual_toolbar_layout(
            ScreenRect::new(0, 0, 1920, 1080),
            1920,
            1080,
            658,
            48,
            Some((342, 38)),
        );
        let sec_full = full.secondary.expect("secondary full");
        assert!(full.primary.y >= 8);
        assert!(sec_full.bottom() <= 1080 - 8);
        assert!(full.primary.y + full.primary.height < sec_full.y);

        // 4. Loupe anti-overflow near bottom-right corner
        let loupe_normal = compute_loupe_rect(100, 100, 1920, 1080, 128, 174);
        assert_eq!(loupe_normal.x, 120);
        assert_eq!(loupe_normal.y, 120);

        let loupe_corner = compute_loupe_rect(1880, 1040, 1920, 1080, 128, 174);
        assert!(loupe_corner.right() <= 1920 - 8);
        assert!(loupe_corner.bottom() <= 1080 - 8);
        assert!(loupe_corner.x < 1880);
        assert!(loupe_corner.y < 1040);
    }
}
