//! PowerToys-style Always On Top plugin (`sl-plugin-ontop`).
//!
//! Zero `gpui` dependency. Pins/unpins foreground windows via global hotkey
//! (`Win+Ctrl+T` by default) and draws a lightweight click-through Win32 layered
//! rounded highlight border that follows window moves/resizes and restores all
//! pinned windows to `HWND_NOTOPMOST` on unload or application shutdown.

pub mod border;
pub mod config;
pub mod service_win;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use sl_protocol::{
    PluginContext, PluginKind, PluginManifest, PluginTrigger, SearchAction, SearchItem,
    SearchItemKind, SettingField, SettingFieldKind, SlPlugin,
};

pub use crate::border::render_rounded_border_bgra;
pub use crate::config::{AlwaysOnTopConfig, parse_hotkey_spec};
use crate::service_win::OnTopServiceHandle;

/// Canonical plugin ID registered in `sl-plugin-host`.
pub const PLUGIN_ID_ONTOP: &str = "official.ontop";

/// Snapshot of a window currently pinned by `sl-plugin-ontop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedWindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub exe_name: String,
}

/// Shared handle exposed to SettingsView & LauncherView for live inspection and unpinning.
#[derive(Clone)]
pub struct AlwaysOnTopHandle {
    config: Arc<Mutex<AlwaysOnTopConfig>>,
    pinned_snapshot: Arc<Mutex<Vec<PinnedWindowInfo>>>,
    service: Arc<Mutex<Option<OnTopServiceHandle>>>,
}

impl AlwaysOnTopHandle {
    pub fn config(&self) -> AlwaysOnTopConfig {
        self.config.lock().expect("ontop config lock").clone()
    }

    pub fn pinned_windows(&self) -> Vec<PinnedWindowInfo> {
        self.pinned_snapshot
            .lock()
            .expect("pinned snapshot lock")
            .clone()
    }

    pub fn unpin_window(&self, hwnd: isize) {
        if let Some(svc) = self.service.lock().expect("ontop service lock").as_ref() {
            svc.notify_unpin_window(hwnd);
        }
    }

    pub fn toggle_foreground(&self) {
        if let Some(svc) = self.service.lock().expect("ontop service lock").as_ref() {
            svc.notify_toggle_foreground();
        }
    }
}

/// PowerToys-style Always On Top plugin implementing [`SlPlugin`].
pub struct AlwaysOnTopPlugin {
    config: Arc<Mutex<AlwaysOnTopConfig>>,
    pinned_snapshot: Arc<Mutex<Vec<PinnedWindowInfo>>>,
    service: Arc<Mutex<Option<OnTopServiceHandle>>>,
}

impl AlwaysOnTopPlugin {
    pub fn new() -> (Self, AlwaysOnTopHandle) {
        let config = Arc::new(Mutex::new(AlwaysOnTopConfig::default()));
        let pinned_snapshot = Arc::new(Mutex::new(Vec::new()));
        let service = Arc::new(Mutex::new(None));

        let handle = AlwaysOnTopHandle {
            config: Arc::clone(&config),
            pinned_snapshot: Arc::clone(&pinned_snapshot),
            service: Arc::clone(&service),
        };
        let plugin = Self {
            config,
            pinned_snapshot,
            service,
        };
        (plugin, handle)
    }
}

impl SlPlugin for AlwaysOnTopPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: PLUGIN_ID_ONTOP.into(),
            name: "窗口置顶".into(),
            version: "1.0.0".into(),
            kind: PluginKind::NativeOverlay,
            description: "一键置顶前景窗口并绘制彩色圆角高亮描边".into(),
            triggers: vec![PluginTrigger {
                keyword: Some("ontop".into()),
                hotkey: Some("Win+Ctrl+T".into()),
                description: "置顶 / 取消置顶当前前景窗口".into(),
            }],
        }
    }

    fn settings_schema(&self) -> Vec<SettingField> {
        vec![
            SettingField {
                key: "hotkey".into(),
                label: "触发热键".into(),
                description: Some("全局切换当前前景窗口置顶状态".into()),
                kind: SettingFieldKind::Hotkey {
                    default_value: "Win+Ctrl+T".into(),
                },
            },
            SettingField {
                key: "show_border".into(),
                label: "显示高亮边框".into(),
                description: Some("为已置顶窗口绘制鼠标穿透的彩色圆角描边".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: true,
                },
            },
            SettingField {
                key: "border_color".into(),
                label: "边框颜色".into(),
                description: None,
                kind: SettingFieldKind::ColorPicker {
                    default_hex: "#4F8CFF".into(),
                },
            },
            SettingField {
                key: "border_thickness".into(),
                label: "边框粗细".into(),
                description: None,
                kind: SettingFieldKind::Number {
                    default_value: 2,
                    min: 1,
                    max: 6,
                },
            },
            SettingField {
                key: "play_sound".into(),
                label: "置顶提示音".into(),
                description: Some("切换置顶状态时播放轻柔系统提示音".into()),
                kind: SettingFieldKind::Toggle {
                    default_value: false,
                },
            },
        ]
    }

    fn on_load(&mut self, _ctx: &PluginContext) -> Result<()> {
        let mut guard = self.service.lock().expect("ontop service lock");
        if guard.is_none() {
            let svc = OnTopServiceHandle::spawn(
                Arc::clone(&self.config),
                Arc::clone(&self.pinned_snapshot),
            )?;
            *guard = Some(svc);
        }
        Ok(())
    }

    fn on_unload(&mut self) -> Result<()> {
        let mut guard = self.service.lock().expect("ontop service lock");
        if let Some(mut svc) = guard.take() {
            svc.stop();
        }
        self.pinned_snapshot
            .lock()
            .expect("pinned snapshot lock")
            .clear();
        Ok(())
    }

    fn on_config_changed(&mut self, cfg_table: &toml::Table) -> Result<()> {
        let parsed = AlwaysOnTopConfig::from_toml_table(cfg_table);
        *self.config.lock().expect("ontop config lock") = parsed;
        if let Some(svc) = self.service.lock().expect("ontop service lock").as_ref() {
            svc.notify_reload_config();
        }
        Ok(())
    }

    fn on_hotkey(&mut self, _hotkey_id: &str) -> Result<()> {
        if let Some(svc) = self.service.lock().expect("ontop service lock").as_ref() {
            svc.notify_toggle_foreground();
        }
        Ok(())
    }

    fn search(&self, query: &str) -> Vec<SearchItem> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let matches = ["置顶", "窗口置顶", "ontop", "always", "pin", "zd"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        if !matches {
            return Vec::new();
        }

        let hk = self.config.lock().expect("ontop config lock").hotkey.clone();
        vec![SearchItem {
            id: "plugin.ontop.toggle".into(),
            title: "置顶 / 取消置顶当前窗口".into(),
            subtitle: Some(format!("快捷键 {hk} · Enter 立即切换前景窗口置顶")),
            kind: SearchItemKind::Plugin {
                plugin_id: PLUGIN_ID_ONTOP.into(),
            },
            score: 890,
            icon_path: None,
            badge_text: "顶".into(),
            accent_color: 0x22C55E,
            action: SearchAction::TriggerPlugin {
                plugin_id: PLUGIN_ID_ONTOP.into(),
                query: query.to_string(),
            },
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_WIN};

    #[test]
    fn config_toml_roundtrip_and_thickness_clamping() {
        let mut cfg = AlwaysOnTopConfig::default();
        assert_eq!(cfg.hotkey, "Win+Ctrl+T");
        assert!(cfg.show_border);
        assert_eq!(cfg.border_color, 0x4F8CFF);
        assert_eq!(cfg.border_thickness, 2);
        assert!(!cfg.play_sound);

        cfg.border_thickness = 99;
        cfg.border_color = 0x22C55E;
        cfg.excluded_apps = vec!["game.exe".into(), "Valorant.exe".into()];
        let tbl = cfg.to_toml_table().expect("to_toml_table");
        let parsed = AlwaysOnTopConfig::from_toml_table(&tbl);
        assert_eq!(parsed.border_thickness, 6);
        assert_eq!(parsed.border_color, 0x22C55E);
        assert_eq!(parsed.excluded_apps.len(), 2);
    }

    #[test]
    fn hotkey_parser_supports_modifiers_and_keys() {
        let (mods, vk) = parse_hotkey_spec("Win+Ctrl+T").unwrap();
        assert_eq!(mods, MOD_NOREPEAT | MOD_WIN | MOD_CONTROL);
        assert_eq!(vk, b'T' as u32);

        let (mods2, vk2) = parse_hotkey_spec("alt + f4").unwrap();
        assert_eq!(mods2, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(vk2, 0x73);

        assert!(parse_hotkey_spec("T").is_err());
        assert!(parse_hotkey_spec("BadMod+T").is_err());
    }

    #[test]
    fn excluded_apps_matching_is_case_insensitive() {
        let cfg = AlwaysOnTopConfig {
            excluded_apps: vec!["Game.exe".into(), "obs64".into()],
            ..Default::default()
        };
        assert!(cfg.is_excluded("game.exe"));
        assert!(cfg.is_excluded("C:\\Games\\GAME.EXE"));
        assert!(cfg.is_excluded("obs64.exe"));
        assert!(!cfg.is_excluded("notepad.exe"));
    }

    #[test]
    fn rounded_border_bgra_has_transparent_center_and_colored_edge() {
        let w = 100u32;
        let h = 60u32;
        let thickness = 3u32;
        let radius = 10u32;
        let color = 0x4F8CFF; // R=0x4F, G=0x8C, B=0xFF
        let buf = render_rounded_border_bgra(w, h, thickness, radius, color);
        assert_eq!(buf.len(), (w * h * 4) as usize);

        // Center pixel must be completely transparent
        let center_idx = ((h / 2) * w + (w / 2)) as usize * 4;
        assert_eq!(&buf[center_idx..center_idx + 4], &[0, 0, 0, 0]);

        // Top-left extreme corner (0, 0) is outside the rounded corner -> transparent
        assert_eq!(&buf[0..4], &[0, 0, 0, 0]);

        // Top-middle edge pixel (w/2, 1) must be opaque with exact BGRA color
        let top_edge_idx = (1 * w + (w / 2)) as usize * 4;
        assert_eq!(buf[top_edge_idx + 3], 255); // Alpha
        assert_eq!(buf[top_edge_idx], 0xFF); // B
        assert_eq!(buf[top_edge_idx + 1], 0x8C); // G
        assert_eq!(buf[top_edge_idx + 2], 0x4F); // R

        // Left-middle edge pixel (1, h/2) must also be opaque
        let left_edge_idx = ((h / 2) * w + 1) as usize * 4;
        assert_eq!(buf[left_edge_idx + 3], 255);
    }
}
