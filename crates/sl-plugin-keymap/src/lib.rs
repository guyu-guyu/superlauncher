//! PowerToys-style Keyboard Manager plugin (`sl-plugin-keymap`).
//!
//! Zero `gpui` dependency. Installs a `THREAD_PRIORITY_HIGHEST` `WH_KEYBOARD_LL`
//! hook only while enabled, reads compiled rules lock-free via `ArcSwap`, supports
//! native `WH_KEYBOARD_LL` interactive key capture, and tears down the hook thread
//! immediately on unload.

pub mod capture;
pub mod engine;
pub mod hook_win;
pub mod model;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use arc_swap::ArcSwap;
use flume::Receiver;
use sl_protocol::{
    PluginContext, PluginKind, PluginManifest, PluginTrigger, SearchAction, SearchItem,
    SearchItemKind, SettingField, SettingFieldKind, SlPlugin,
};

pub use crate::capture::{CaptureUpdate, KeyCaptureSession, KeyCaptureState};
use crate::engine::CompiledKeymapTable;
use crate::hook_win::KeyboardHookHandle;
pub use crate::model::{
    KeyCombo, KeyModifiers, KeymapConfig, KeymapRule, ModifierSide, RuleScope,
    default_example_rules, global_hotkey_keycap_labels, keycap_labels_for_str,
    normalize_global_hotkey_label,
};

/// Canonical plugin ID registered in `sl-plugin-host`.
pub const PLUGIN_ID_KEYMAP: &str = "official.keymap";

/// Shared read-only / inspection & key-capture handle exposed to SettingsView.
#[derive(Clone)]
pub struct KeymapHandle {
    config: Arc<Mutex<KeymapConfig>>,
    table: Arc<ArcSwap<CompiledKeymapTable>>,
    capture_active: Arc<AtomicBool>,
    active_capture: Arc<Mutex<Option<KeyCaptureSession>>>,
}

impl KeymapHandle {
    pub fn config(&self) -> KeymapConfig {
        self.config.lock().expect("keymap config lock").clone()
    }

    pub fn active_rule_count(&self) -> usize {
        let t = self.table.load();
        t.combo_rules.len() + t.single_rules.len()
    }

    /// Start native `WH_KEYBOARD_LL` key capture, automatically pausing normal
    /// remapping until finalized or [`Self::cancel_key_capture`] is called.
    pub fn start_key_capture(&self) -> Result<Receiver<CaptureUpdate>> {
        self.cancel_key_capture();
        let (session, rx) = KeyCaptureSession::start(Arc::clone(&self.capture_active))?;
        *self.active_capture.lock().expect("capture session lock") = Some(session);
        Ok(rx)
    }

    /// Cancel any in-progress key capture and immediately restore normal keyboard behavior.
    pub fn cancel_key_capture(&self) {
        if let Some(mut session) = self
            .active_capture
            .lock()
            .expect("capture session lock")
            .take()
        {
            session.cancel();
        }
    }
}

/// PowerToys-style Keyboard Manager plugin implementing [`SlPlugin`].
pub struct KeymapPlugin {
    config: Arc<Mutex<KeymapConfig>>,
    table: Arc<ArcSwap<CompiledKeymapTable>>,
    capture_active: Arc<AtomicBool>,
    active_capture: Arc<Mutex<Option<KeyCaptureSession>>>,
    hook: Option<KeyboardHookHandle>,
}

impl KeymapPlugin {
    pub fn new() -> (Self, KeymapHandle) {
        let default_cfg = KeymapConfig::default();
        let compiled = CompiledKeymapTable::compile(&default_cfg);
        let config = Arc::new(Mutex::new(default_cfg));
        let table = Arc::new(ArcSwap::from_pointee(compiled));
        let capture_active = Arc::new(AtomicBool::new(false));
        let active_capture = Arc::new(Mutex::new(None));

        let handle = KeymapHandle {
            config: Arc::clone(&config),
            table: Arc::clone(&table),
            capture_active: Arc::clone(&capture_active),
            active_capture: Arc::clone(&active_capture),
        };
        let plugin = Self {
            config,
            table,
            capture_active,
            active_capture,
            hook: None,
        };
        (plugin, handle)
    }
}

impl SlPlugin for KeymapPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: PLUGIN_ID_KEYMAP.into(),
            name: "键盘改键".into(),
            version: "1.0.0".into(),
            kind: PluginKind::Headless,
            description: "自定义单键与组合键重映射，支持按应用作用域生效".into(),
            triggers: vec![PluginTrigger {
                keyword: Some("keymap".into()),
                hotkey: None,
                description: "打开键盘改键插件设置".into(),
            }],
        }
    }

    fn settings_schema(&self) -> Vec<SettingField> {
        vec![SettingField {
            key: "pause_in_fullscreen_games".into(),
            label: "全屏游戏时自动暂停映射".into(),
            description: Some("检测到全屏独占应用时自动直通原始按键".into()),
            kind: SettingFieldKind::Toggle {
                default_value: true,
            },
        }]
    }

    fn on_load(&mut self, _ctx: &PluginContext) -> Result<()> {
        if self.hook.is_none() {
            self.hook = Some(KeyboardHookHandle::spawn(
                Arc::clone(&self.table),
                Arc::clone(&self.capture_active),
            )?);
        }
        Ok(())
    }

    fn on_unload(&mut self) -> Result<()> {
        if let Some(mut session) = self
            .active_capture
            .lock()
            .expect("capture session lock")
            .take()
        {
            session.cancel();
        }
        if let Some(mut h) = self.hook.take() {
            h.stop();
        }
        Ok(())
    }

    fn on_config_changed(&mut self, cfg_table: &toml::Table) -> Result<()> {
        let parsed = KeymapConfig::from_toml_table(cfg_table);
        let compiled = CompiledKeymapTable::compile(&parsed);
        self.table.store(Arc::new(compiled));
        *self.config.lock().expect("keymap config lock") = parsed;
        Ok(())
    }

    fn search(&self, query: &str) -> Vec<SearchItem> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let matches = ["改键", "键盘", "keymap", "keyboard", "gj", "jp"]
            .iter()
            .any(|kw| kw.contains(&q) || q.contains(kw));
        if !matches {
            return Vec::new();
        }

        let active = self.table.load();
        let count = active.combo_rules.len() + active.single_rules.len();
        vec![SearchItem {
            id: "plugin.keymap.settings".into(),
            title: "键盘改键设置".into(),
            subtitle: Some(format!("已启用 {count} 条映射规则 · Enter 打开设置")),
            kind: SearchItemKind::Plugin {
                plugin_id: PLUGIN_ID_KEYMAP.into(),
            },
            score: 880,
            icon_path: None,
            badge_text: "键".into(),
            accent_color: 0x4F8CFF,
            action: SearchAction::TriggerPlugin {
                plugin_id: PLUGIN_ID_KEYMAP.into(),
                query: query.to_string(),
            },
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        CompiledKeymapTable, HookDecision, INJECTED_EXTRA_INFO, InjectedKey, KeymapEngineState,
        VK_DUMMY,
    };
    use crate::model::{
        VK_CAPITAL, VK_DOWN, VK_ESCAPE, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_RCONTROL,
        VK_RMENU,
    };

    #[test]
    fn parses_left_right_modifiers_and_formats_keycaps() {
        let caps = KeyCombo::parse("Caps Lock").unwrap();
        assert_eq!(caps.vk, VK_CAPITAL);
        assert_eq!(caps.keycap_labels(), vec!["Caps Lock"]);
        assert_eq!(caps.display_string(), "Caps Lock");

        let alt_l_h = KeyCombo::parse("Alt (Left) + H").unwrap();
        assert_eq!(alt_l_h.modifiers.alt, Some(ModifierSide::Left));
        assert_eq!(alt_l_h.vk, b'H' as u16);
        assert_eq!(alt_l_h.keycap_labels(), vec!["Alt (Left)", "H"]);
        assert_eq!(alt_l_h.display_string(), "Alt (Left) + H");

        let alt_r = KeyCombo::parse("Alt (Right)").unwrap();
        assert_eq!(alt_r.vk, VK_RMENU);
        assert!(!alt_r.modifiers.any());
        assert_eq!(alt_r.keycap_labels(), vec!["Alt (Right)"]);

        let ctrl_l = KeyCombo::parse("Ctrl (Left)").unwrap();
        assert_eq!(ctrl_l.vk, VK_LCONTROL);
        assert_eq!(ctrl_l.keycap_labels(), vec!["Ctrl (Left)"]);

        let ctrl_r = KeyCombo::parse("Ctrl (Right)").unwrap();
        assert_eq!(ctrl_r.vk, VK_RCONTROL);
        assert_eq!(ctrl_r.keycap_labels(), vec!["Ctrl (Right)"]);

        let f1_tgt = KeyCombo::parse("Alt (Left) + Shift (Left) + A").unwrap();
        assert_eq!(f1_tgt.modifiers.alt, Some(ModifierSide::Left));
        assert_eq!(f1_tgt.modifiers.shift, Some(ModifierSide::Left));
        assert_eq!(f1_tgt.vk, b'A' as u16);
        assert_eq!(
            f1_tgt.keycap_labels(),
            vec!["Alt (Left)", "Shift (Left)", "A"]
        );

        // Backward-compatible compact forms
        let legacy = KeyCombo::parse("Alt+J").unwrap();
        assert_eq!(legacy.modifiers.alt, Some(ModifierSide::Any));
        assert_eq!(legacy.vk, b'J' as u16);
        assert_eq!(legacy.keycap_labels(), vec!["Alt", "J"]);

        assert!(KeyCombo::parse("").is_err());
        assert!(KeyCombo::parse("FooKey+A").is_err());
    }

    #[test]
    fn scope_filtering_is_case_insensitive() {
        let global = RuleScope::Global;
        assert!(global.matches("notepad.exe"));
        assert!(global.matches(""));

        let scoped = RuleScope::OnlyApps(vec!["Code.exe".into(), "WindowsTerminal.exe".into()]);
        assert!(scoped.matches("code.exe"));
        assert!(scoped.matches("CODE.EXE"));
        assert!(scoped.matches("C:\\Program Files\\VSCode\\Code.exe"));
        assert!(scoped.matches("WindowsTerminal.exe"));
        assert!(!scoped.matches("chrome.exe"));
        assert!(!scoped.matches(""));
    }

    #[test]
    fn left_right_single_key_and_combo_remaps() {
        let cfg = KeymapConfig {
            pause_in_fullscreen_games: true,
            rules: vec![
                KeymapRule {
                    id: "r1".into(),
                    enabled: true,
                    from: "Alt (Right)".into(),
                    to: "Esc".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
                KeymapRule {
                    id: "r2".into(),
                    enabled: true,
                    from: "Caps Lock".into(),
                    to: "Ctrl (Left)".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
                KeymapRule {
                    id: "r3".into(),
                    enabled: true,
                    from: "Ctrl (Right)".into(),
                    to: "Caps Lock".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
                KeymapRule {
                    id: "r4".into(),
                    enabled: true,
                    from: "Alt (Left) + H".into(),
                    to: "Left".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
                KeymapRule {
                    id: "r5".into(),
                    enabled: true,
                    from: "F1".into(),
                    to: "Alt (Left) + Shift (Left) + A".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
            ],
        };
        let table = CompiledKeymapTable::compile(&cfg);
        let mut state = KeymapEngineState::new();

        // Alt (Right) -> Esc (does NOT stick ralt modifier)
        assert_eq!(
            state.process_key(VK_RMENU, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_ESCAPE,
                is_key_up: false,
            }])
        );
        assert_eq!(
            state.process_key(VK_RMENU, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_ESCAPE,
                is_key_up: true,
            }])
        );

        // Caps Lock -> Ctrl (Left)
        assert_eq!(
            state.process_key(VK_CAPITAL, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_LCONTROL,
                is_key_up: false,
            }])
        );
        assert_eq!(
            state.process_key(VK_CAPITAL, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_LCONTROL,
                is_key_up: true,
            }])
        );

        // Ctrl (Right) -> Caps Lock
        assert_eq!(
            state.process_key(VK_RCONTROL, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_CAPITAL,
                is_key_up: false,
            }])
        );
        assert_eq!(
            state.process_key(VK_RCONTROL, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_CAPITAL,
                is_key_up: true,
            }])
        );

        // Alt (Left) + H -> Left (with VK_DUMMY anti-menu-bar)
        assert_eq!(
            state.process_key(VK_LMENU, false, 0, "notepad.exe", false, &table),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.process_key(b'H' as u16, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![
                InjectedKey {
                    vk: VK_DUMMY,
                    is_key_up: false
                },
                InjectedKey {
                    vk: VK_DUMMY,
                    is_key_up: true
                },
                InjectedKey {
                    vk: VK_LMENU,
                    is_key_up: true
                },
                InjectedKey {
                    vk: VK_LEFT,
                    is_key_up: false
                },
            ])
        );
        assert_eq!(
            state.process_key(VK_LMENU, true, 0, "notepad.exe", false, &table),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.process_key(b'H' as u16, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_LEFT,
                is_key_up: true
            }])
        );

        // F1 -> Alt (Left) + Shift (Left) + A
        assert_eq!(
            state.process_key(0x70, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![
                InjectedKey {
                    vk: VK_LMENU,
                    is_key_up: false
                },
                InjectedKey {
                    vk: VK_LSHIFT,
                    is_key_up: false
                },
                InjectedKey {
                    vk: b'A' as u16,
                    is_key_up: false
                },
            ])
        );
        assert_eq!(
            state.process_key(0x70, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![
                InjectedKey {
                    vk: b'A' as u16,
                    is_key_up: true
                },
                InjectedKey {
                    vk: VK_LSHIFT,
                    is_key_up: true
                },
                InjectedKey {
                    vk: VK_LMENU,
                    is_key_up: true
                },
            ])
        );
    }

    #[test]
    fn capture_state_machine_handles_single_mod_single_key_and_combo() {
        // 1. Single modifier: Ctrl (Right) down -> up => finalized Ctrl (Right)
        let mut cap = KeyCaptureState::new();
        let u1 = cap.on_key_event(VK_RCONTROL, false).unwrap();
        assert_eq!(u1.keycaps, vec!["Ctrl (Right)"]);
        assert!(!u1.finalized);
        let u2 = cap.on_key_event(VK_RCONTROL, true).unwrap();
        assert_eq!(u2.combo, Some(KeyCombo::single(VK_RCONTROL)));
        assert!(u2.finalized);

        // 2. Single non-modifier: Caps Lock down -> up => finalized Caps Lock
        let mut cap2 = KeyCaptureState::new();
        let u3 = cap2.on_key_event(VK_CAPITAL, false).unwrap();
        assert_eq!(u3.keycaps, vec!["Caps Lock"]);
        assert!(!u3.finalized);
        let u4 = cap2.on_key_event(VK_CAPITAL, true).unwrap();
        assert_eq!(u4.combo, Some(KeyCombo::single(VK_CAPITAL)));
        assert!(u4.finalized);

        // 3. Combo: Alt (Left) + Shift (Left) + A => finalized only after all keys released
        let mut cap3 = KeyCaptureState::new();
        let c1 = cap3.on_key_event(VK_LMENU, false).unwrap();
        assert_eq!(c1.keycaps, vec!["Alt (Left)"]);
        assert!(!c1.finalized);
        let c2 = cap3.on_key_event(VK_LSHIFT, false).unwrap();
        assert_eq!(c2.keycaps, vec!["Alt (Left)", "Shift (Left)"]);
        assert!(!c2.finalized);
        let c3 = cap3.on_key_event(b'A' as u16, false).unwrap();
        assert_eq!(c3.keycaps, vec!["Alt (Left)", "Shift (Left)", "A"]);
        assert!(!c3.finalized);
        // Releasing A while modifiers still held -> not finalized yet
        assert!(cap3.on_key_event(b'A' as u16, true).is_none());
        assert!(cap3.on_key_event(VK_LSHIFT, true).is_none());
        // Releasing final modifier -> finalized!
        let c4 = cap3.on_key_event(VK_LMENU, true).unwrap();
        assert!(c4.finalized);
        assert_eq!(
            c4.combo.unwrap().display_string(),
            "Alt (Left) + Shift (Left) + A"
        );
    }

    #[test]
    fn in_place_rule_editing_and_anti_recursion_and_fullscreen_pause() {
        let mut cfg = KeymapConfig::default();
        assert_eq!(cfg.rules.len(), 2);
        let orig_id = cfg.rules[0].id.clone();

        let ok = cfg.update_rule_at(
            0,
            KeyCombo::parse("Alt (Left) + J").unwrap(),
            KeyCombo::parse("Down").unwrap(),
            RuleScope::OnlyApps(vec!["Code.exe".into()]),
        );
        assert!(ok);
        assert_eq!(cfg.rules[0].id, orig_id);
        assert_eq!(cfg.rules[0].from, "Alt (Left) + J");
        assert_eq!(cfg.rules[0].to, "Down");
        assert_eq!(
            cfg.rules[0].scope,
            RuleScope::OnlyApps(vec!["Code.exe".into()])
        );

        // Anti-recursion & fullscreen pause check
        cfg.rules[0].enabled = true;
        let table = CompiledKeymapTable::compile(&cfg);
        let mut state = KeymapEngineState::new();
        assert_eq!(
            state.process_key(
                VK_CAPITAL,
                false,
                INJECTED_EXTRA_INFO,
                "Code.exe",
                false,
                &table
            ),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.process_key(VK_LMENU, false, 0, "Code.exe", true, &table),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.process_key(b'J' as u16, false, 0, "Code.exe", true, &table),
            HookDecision::PassThrough
        );
        let _ = VK_DOWN;
    }

    #[test]
    fn parses_printscreen_pause_and_media_keys_roundtrip() {
        for name in [
            "PrintScreen",
            "Pause",
            "VolumeMute",
            "VolumeDown",
            "VolumeUp",
            "MediaPlayPause",
            "MediaNext",
            "MediaPrev",
        ] {
            let combo = KeyCombo::parse(name).expect("parse system/media key");
            assert_eq!(combo.display_string(), name);
            assert_eq!(combo.keycap_labels(), vec![name]);
        }

        let combo = KeyCombo::parse("Ctrl (Left) + Shift (Left) + Home").unwrap();
        assert_eq!(
            combo.keycap_labels(),
            vec!["Ctrl (Left)", "Shift (Left)", "Home"]
        );
        assert_eq!(combo.display_string(), "Ctrl (Left) + Shift (Left) + Home");
    }

    #[test]
    fn config_toml_roundtrip_and_default_rules_disabled() {
        let def = KeymapConfig::default();
        assert!(def.pause_in_fullscreen_games);
        assert_eq!(def.rules.len(), 2);
        assert!(def.rules.iter().all(|r| !r.enabled));

        let table = def.to_toml_table().expect("to_toml_table");
        let parsed = KeymapConfig::from_toml_table(&table);
        assert_eq!(def, parsed);
    }

    #[test]
    fn global_hotkey_normalization_strips_sides_and_orders_modifiers() {
        let alt_shift_a = KeyCombo::parse("Alt (Left) + Shift (Left) + A").unwrap();
        assert_eq!(
            alt_shift_a.to_global_hotkey_string().as_deref(),
            Some("Alt+Shift+A")
        );

        let win_ctrl_t = KeyCombo::parse("Win (Left) + Ctrl (Left) + T").unwrap();
        assert_eq!(
            win_ctrl_t.to_global_hotkey_string().as_deref(),
            Some("Win+Ctrl+T")
        );

        let right_alt_space = KeyCombo::parse("Alt (Right) + Space").unwrap();
        assert_eq!(
            right_alt_space.to_global_hotkey_string().as_deref(),
            Some("Alt+Space")
        );

        // Standalone F1~F12 are allowed as global hotkeys
        let f1 = KeyCombo::parse("F1").unwrap();
        assert_eq!(f1.to_global_hotkey_string().as_deref(), Some("F1"));
        let f12 = KeyCombo::parse("F12").unwrap();
        assert_eq!(f12.to_global_hotkey_string().as_deref(), Some("F12"));

        // Standalone non-F key or standalone modifier is rejected for global hotkeys
        assert_eq!(KeyCombo::parse("A").unwrap().to_global_hotkey_string(), None);
        assert_eq!(
            KeyCombo::parse("Ctrl (Left)").unwrap().to_global_hotkey_string(),
            None
        );

        assert_eq!(
            global_hotkey_keycap_labels("Win (Left) + Ctrl (Right) + T"),
            vec!["Win", "Ctrl", "T"]
        );
        assert_eq!(normalize_global_hotkey_label("Alt (Left)"), "Alt");
        assert_eq!(normalize_global_hotkey_label("Win (Right)"), "Win");
    }

    #[test]
    fn reconciles_stuck_win_modifier_after_lock_screen_while_preserving_lifted_alt() {
        use crate::model::VK_LWIN;

        let cfg = KeymapConfig {
            pause_in_fullscreen_games: false,
            rules: vec![
                KeymapRule {
                    id: "alt-h".into(),
                    enabled: true,
                    from: "Alt (Left) + H".into(),
                    to: "Left".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
                KeymapRule {
                    id: "alt-j".into(),
                    enabled: true,
                    from: "Alt (Left) + J".into(),
                    to: "Down".into(),
                    scope: RuleScope::Global,
                    label: String::new(),
                },
            ],
        };
        let table = CompiledKeymapTable::compile(&cfg);
        let mut state = KeymapEngineState::new();

        // Simulate Win + L locking the screen: LWin KEYDOWN and L KEYDOWN are seen,
        // but both KEYUPs are swallowed by the Winlogon secure desktop.
        assert_eq!(
            state.process_key(VK_LWIN, false, 0, "explorer.exe", false, &table),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.process_key(b'L' as u16, false, 0, "explorer.exe", false, &table),
            HookDecision::PassThrough
        );

        // After unlock, user presses Alt (Left) + H. OS reports LWin is UP and LAlt is DOWN.
        state.reconcile_modifiers(|vk| vk == VK_LMENU);
        assert_eq!(
            state.process_key(VK_LMENU, false, 0, "notepad.exe", false, &table),
            HookDecision::PassThrough
        );
        state.reconcile_modifiers(|vk| vk == VK_LMENU);
        assert_eq!(
            state.process_key(b'H' as u16, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![
                InjectedKey {
                    vk: VK_DUMMY,
                    is_key_up: false,
                },
                InjectedKey {
                    vk: VK_DUMMY,
                    is_key_up: true,
                },
                InjectedKey {
                    vk: VK_LMENU,
                    is_key_up: true,
                },
                InjectedKey {
                    vk: VK_LEFT,
                    is_key_up: false,
                },
            ])
        );
        assert_eq!(
            state.process_key(b'H' as u16, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_LEFT,
                is_key_up: true,
            }])
        );

        // While user keeps physically holding Alt (Left), OS async key state reports
        // VK_LMENU as UP because we synthetically lifted it above. Reconciling must NOT
        // clear lalt, so pressing J still remaps to Down!
        state.reconcile_modifiers(|_| false);
        assert_eq!(
            state.process_key(b'J' as u16, false, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![
                InjectedKey {
                    vk: VK_DUMMY,
                    is_key_up: false,
                },
                InjectedKey {
                    vk: VK_DUMMY,
                    is_key_up: true,
                },
                InjectedKey {
                    vk: VK_LMENU,
                    is_key_up: true,
                },
                InjectedKey {
                    vk: VK_DOWN,
                    is_key_up: false,
                },
            ])
        );
        assert_eq!(
            state.process_key(b'J' as u16, true, 0, "notepad.exe", false, &table),
            HookDecision::SuppressAndInject(vec![InjectedKey {
                vk: VK_DOWN,
                is_key_up: true,
            }])
        );

        // Releasing Alt (Left) clears both held and lifted state cleanly.
        assert_eq!(
            state.process_key(VK_LMENU, true, 0, "notepad.exe", false, &table),
            HookDecision::PassThrough
        );
        assert_eq!(
            state.process_key(b'H' as u16, false, 0, "notepad.exe", false, &table),
            HookDecision::PassThrough
        );
    }
}
