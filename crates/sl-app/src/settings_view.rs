//! Settings window + config-driven Agent Hook one-click installer UI
//! (920×620 minimalist two-column layout, draggable titlebar, single top-right `×` close button).

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    ClipboardItem, Context, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    SharedString, Window, div, prelude::*, px, relative, rgb,
};
use sl_agent_monitor::{
    AgentHookDef, AgentHookStatus, InstallerKind, default_registry_path, inspect_status,
    install_agent_hook, load_or_init_hook_registry, reset_hook_registry_to_default,
    uninstall_agent_hook,
};
use sl_core::{AppConfig, TextInputState, ThemeMode};
use sl_platform_win::autostart::{is_admin_autostart_enabled, set_admin_autostart};
use sl_platform_win::hotkey::parse_hotkey_spec as parse_main_hotkey_spec;
use sl_platform_win::launcher::{launch_app, relaunch_as_admin};
use sl_platform_win::window::{begin_window_drag, hide_window};
use sl_plugin_clipboard::{
    ClipboardConfig, ClipboardHandle, ClipboardLayoutMode, PLUGIN_ID_CLIPBOARD,
    parse_hotkey_spec as parse_clipboard_hotkey_spec,
};
use sl_plugin_host::{DEMO_WASM_PLUGIN_ID, PluginHost, PluginSource, PluginStatus};
use sl_plugin_keymap::{
    KeyCombo, KeyModifiers, KeymapConfig, KeymapHandle, KeymapRule, ModifierSide, PLUGIN_ID_KEYMAP,
    RuleScope, global_hotkey_keycap_labels, keycap_labels_for_str, normalize_global_hotkey_label,
};
use sl_plugin_keymap::model::{
    VK_BACK, VK_CAPITAL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_INSERT, VK_LCONTROL,
    VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MEDIA_PLAY_PAUSE, VK_NEXT, VK_PAUSE, VK_PRIOR,
    VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SNAPSHOT, VK_TAB, VK_UP,
    VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP, is_modifier_vk,
};
use sl_plugin_ontop::{
    AlwaysOnTopConfig, AlwaysOnTopHandle, PLUGIN_ID_ONTOP, parse_hotkey_spec,
};
use sl_plugin_screenshot::{
    ExportFormat, OcrEngineKind, PLUGIN_ID_SCREENSHOT, ScreenshotConfig, ScreenshotHandle,
    parse_hotkey_spec as parse_screenshot_hotkey_spec,
};
use crate::icons::{IconName, icon};
use sl_search_file::{FileSearchService, format_file_size, is_elevated};
use sl_terminal::{ShellKind, TerminalManager};

use crate::launcher_view::AppCommand;
use crate::theme;

pub const SETTINGS_WINDOW_WIDTH: f32 = 920.0;
pub const SETTINGS_WINDOW_HEIGHT: f32 = 620.0;
const SIDEBAR_WIDTH: f32 = 210.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginStub {
    Keymap,
    AlwaysOnTop,
    Clipboard,
    Screenshot,
}

impl PluginStub {
    fn title(self) -> &'static str {
        match self {
            Self::Keymap => "键盘改键",
            Self::AlwaysOnTop => "窗口置顶",
            Self::Clipboard => "剪贴板历史",
            Self::Screenshot => "区域截图",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    FileIndex,
    Shell,
    AgentHooks,
    About,
    Plugin(PluginStub),
    ExternalPluginsManager,
    ExternalPlugin(String),
}

impl SettingsTab {
    fn breadcrumb(&self) -> String {
        match self {
            Self::General => "常规与快捷键".into(),
            Self::FileIndex => "文件索引".into(),
            Self::Shell => "Shell 与终端".into(),
            Self::AgentHooks => "Agent Hook".into(),
            Self::About => "关于".into(),
            Self::Plugin(stub) => stub.title().into(),
            Self::ExternalPluginsManager => "外部插件管理".into(),
            Self::ExternalPlugin(id) => format!("第三方插件 · {id}"),
        }
    }
}

#[derive(Debug, Clone)]
struct AgentHookRow {
    def: AgentHookDef,
    status: AgentHookStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrefixEditTarget {
    Shell,
    FileSearch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginFieldEdit {
    KeymapModalScope,
    OntopExcluded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlobalHotkeySlot {
    MainPanel,
    OntopToggle,
    ClipboardOpen,
    ScreenshotCapture,
    ScreenshotPin,
    ScreenshotOcr,
    ScreenshotScroll,
    ScreenshotRepeatLast,
    ScreenshotRecord,
    ScreenshotCanvas,
}

impl GlobalHotkeySlot {
    pub fn default_hotkey(self) -> &'static str {
        match self {
            Self::MainPanel => "Alt+Space",
            Self::OntopToggle => "Win+Ctrl+T",
            Self::ClipboardOpen => "Alt+V",
            Self::ScreenshotCapture => "Alt+A",
            Self::ScreenshotPin => "Alt+S",
            Self::ScreenshotOcr => "Alt+O",
            Self::ScreenshotScroll => "Alt+L",
            Self::ScreenshotRepeatLast => "Alt+R",
            Self::ScreenshotRecord => "Alt+V",
            Self::ScreenshotCanvas => "Alt+D",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::MainPanel => "唤起 / 隐藏主面板",
            Self::OntopToggle => "窗口置顶 / 取消置顶",
            Self::ClipboardOpen => "打开剪贴板历史",
            Self::ScreenshotCapture => "区域截图",
            Self::ScreenshotPin => "剪贴板快速贴图",
            Self::ScreenshotOcr => "截图 OCR 识字",
            Self::ScreenshotScroll => "滚动长截图",
            Self::ScreenshotRepeatLast => "重复上次选区",
            Self::ScreenshotRecord => "区域录屏 / GIF",
            Self::ScreenshotCanvas => "全屏透明画布",
        }
    }
}

/// Normalize a global hotkey string for case-insensitive, modifier-order-independent comparison.
/// Returns `None` for empty / unbound hotkeys so unbound slots never trigger conflicts.
pub fn normalize_hotkey_for_compare(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(combo) = KeyCombo::parse(trimmed) {
        if let Some(norm) = combo.to_global_hotkey_string() {
            return Some(norm.to_ascii_lowercase());
        }
    }
    let fallback: Vec<String> = trimmed
        .split('+')
        .map(|s| normalize_global_hotkey_label(s).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if fallback.is_empty() {
        None
    } else {
        Some(fallback.join("+"))
    }
}

/// Detect all hotkey slots that share an identical normalized non-empty hotkey
/// with at least one other slot (case-insensitive & modifier-order normalized).
pub fn detect_hotkey_conflicts<K: Copy + Eq + Hash>(bindings: &[(K, &str)]) -> HashSet<K> {
    let mut groups: HashMap<String, Vec<K>> = HashMap::new();
    for &(slot, spec) in bindings {
        if let Some(norm) = normalize_hotkey_for_compare(spec) {
            groups.entry(norm).or_default().push(slot);
        }
    }
    let mut conflicts = HashSet::new();
    for slots in groups.into_values() {
        if slots.len() >= 2 {
            conflicts.extend(slots);
        }
    }
    conflicts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureTarget {
    From,
    To,
}

#[derive(Debug, Clone)]
struct KeymapModalState {
    /// `None` = adding a new rule, `Some(idx)` = editing existing rule at `idx`.
    editing_index: Option<usize>,
    from_combo: Option<KeyCombo>,
    to_combo: Option<KeyCombo>,
    /// Live keycaps displayed while actively capturing (e.g. `["Alt (Left)", "Shift (Left)"]`).
    live_keycaps: Vec<String>,
    capture_target: Option<CaptureTarget>,
    capture_gen: u64,
    only_specific_apps: bool,
    scope_input: TextInputState,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct FeedbackBanner {
    text: String,
    is_error: bool,
}

pub struct SettingsView {
    focus_handle: FocusHandle,
    hwnd: Option<isize>,
    active_tab: SettingsTab,

    config: AppConfig,
    config_path: PathBuf,
    indexed_app_count: usize,
    terminal_mgr: Arc<TerminalManager>,
    file_search: Arc<FileSearchService>,
    plugin_host: Arc<PluginHost>,
    keymap_handle: KeymapHandle,
    ontop_handle: AlwaysOnTopHandle,
    clipboard_handle: Option<ClipboardHandle>,
    screenshot_handle: ScreenshotHandle,
    app_cmd_tx: flume::Sender<AppCommand>,

    editing_prefix: Option<PrefixEditTarget>,
    prefix_draft: String,

    // Plugin Settings UI state (M5/M6/M7)
    keymap_modal: Option<KeymapModalState>,
    ontop_excluded_draft: String,
    active_plugin_field: Option<PluginFieldEdit>,

    // Unified global hotkey click-to-capture state
    hotkey_capture_slot: Option<GlobalHotkeySlot>,
    hotkey_capture_live_keycaps: Vec<String>,
    hotkey_capture_gen: u64,

    exe_path: PathBuf,
    registry_path: PathBuf,
    hook_rows: Vec<AgentHookRow>,
    autostart_enabled: bool,
    feedback: Option<FeedbackBanner>,
}

impl SettingsView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: AppConfig,
        config_path: PathBuf,
        indexed_app_count: usize,
        terminal_mgr: Arc<TerminalManager>,
        file_search: Arc<FileSearchService>,
        plugin_host: Arc<PluginHost>,
        keymap_handle: KeymapHandle,
        ontop_handle: AlwaysOnTopHandle,
        clipboard_handle: Option<ClipboardHandle>,
        screenshot_handle: ScreenshotHandle,
        app_cmd_tx: flume::Sender<AppCommand>,
        hwnd: Option<isize>,
        cx: &mut Context<Self>,
    ) -> Self {
        let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("superlauncher.exe"));
        let ontop_cfg = ontop_handle.config();
        let ontop_excluded_draft = ontop_cfg.excluded_apps.join(", ");
        let mut view = Self {
            focus_handle: cx.focus_handle(),
            hwnd,
            active_tab: SettingsTab::AgentHooks,
            config,
            config_path,
            indexed_app_count,
            terminal_mgr,
            file_search,
            plugin_host,
            keymap_handle,
            ontop_handle,
            clipboard_handle,
            screenshot_handle,
            app_cmd_tx,
            editing_prefix: None,
            prefix_draft: String::new(),
            keymap_modal: None,
            ontop_excluded_draft,
            active_plugin_field: None,
            hotkey_capture_slot: None,
            hotkey_capture_live_keycaps: Vec::new(),
            hotkey_capture_gen: 0,
            exe_path,
            registry_path: default_registry_path(),
            hook_rows: Vec::new(),
            autostart_enabled: is_admin_autostart_enabled(),
            feedback: None,
        };
        view.reload_registry(false);
        view
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.hwnd
    }

    pub fn focus_view(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn prepare_show(&mut self, tab: Option<SettingsTab>, cx: &mut Context<Self>) -> Option<isize> {
        self.stop_key_capture();
        if let Some(target) = tab {
            self.active_tab = target;
        }
        self.reload_registry(false);
        cx.notify();
        self.hwnd
    }

    /// Refresh UI when the background file index finishes scanning or rebuilding.
    pub fn on_file_index_updated(&mut self, cx: &mut Context<Self>) {
        if self.active_tab == SettingsTab::FileIndex {
            cx.notify();
        }
    }

    /// Refresh live entry statistics when clipboard history changes.
    pub fn on_clipboard_history_changed(&mut self, cx: &mut Context<Self>) {
        if self.active_tab == SettingsTab::Plugin(PluginStub::Clipboard) {
            cx.notify();
        }
    }

    fn handle_rebuild_file_index(&mut self, cx: &mut Context<Self>) {
        if self.file_search.rebuild_index() {
            self.set_feedback("已在后台启动全盘文件索引重建，完成后将自动刷新明细", false);
        } else {
            self.set_feedback("文件索引正在扫描中，请稍候...", false);
        }
        cx.notify();
    }

    fn handle_restart_as_admin(&mut self, cx: &mut Context<Self>) {
        match relaunch_as_admin() {
            Ok(()) => {
                self.set_feedback("正在以管理员身份重启 SuperLauncher...", false);
                let _ = self.app_cmd_tx.send(AppCommand::QuitApp);
            }
            Err(err) => {
                self.set_feedback(
                    format!("以管理员身份重启失败（可能已取消 UAC 授权）: {err}"),
                    true,
                );
            }
        }
        cx.notify();
    }

    fn handle_toggle_autostart(&mut self, cx: &mut Context<Self>) {
        let target = !self.autostart_enabled;
        match set_admin_autostart(target) {
            Ok(()) => {
                self.autostart_enabled = target;
                if target {
                    self.set_feedback(
                        "已开启开机以管理员身份自启动（通过 Windows 任务计划程序生效）",
                        false,
                    );
                } else {
                    self.set_feedback("已关闭开机自启动", false);
                }
            }
            Err(err) => {
                self.autostart_enabled = is_admin_autostart_enabled();
                self.set_feedback(format!("设置开机自启动失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn close_window(&mut self) {
        self.stop_key_capture();
        self.keymap_modal = None;
        self.active_plugin_field = None;
        if let Some(hwnd) = self.hwnd {
            hide_window(hwnd);
        }
    }

    fn set_feedback(&mut self, text: impl Into<String>, is_error: bool) {
        self.feedback = Some(FeedbackBanner {
            text: text.into(),
            is_error,
        });
    }

    fn reload_registry(&mut self, show_toast: bool) {
        match load_or_init_hook_registry() {
            Ok((path, registry)) => {
                self.registry_path = path;
                self.hook_rows = registry
                    .agents
                    .into_iter()
                    .map(|def| {
                        let status = inspect_status(&def, &self.exe_path);
                        AgentHookRow { def, status }
                    })
                    .collect();
                if show_toast {
                    self.set_feedback(
                        format!(
                            "已重新加载 {} 个 Agent Hook 模板（{}）",
                            self.hook_rows.len(),
                            self.registry_path.display()
                        ),
                        false,
                    );
                }
            }
            Err(err) => {
                self.set_feedback(format!("加载 agent_hooks.toml 失败: {err}"), true);
            }
        }
    }

    fn refresh_statuses_only(&mut self) {
        for row in &mut self.hook_rows {
            row.status = inspect_status(&row.def, &self.exe_path);
        }
    }

    fn handle_install(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(def) = self.hook_rows.get(idx).map(|r| r.def.clone()) else {
            return;
        };
        match install_agent_hook(&def, &self.exe_path) {
            Ok(outcome) => {
                dev_log!("Installed agent hook '{}': {}", def.id, outcome.message);
                self.refresh_statuses_only();
                self.set_feedback(outcome.message, false);
            }
            Err(err) => {
                log::warn!("Install agent hook '{}' failed: {err}", def.id);
                self.set_feedback(format!("安装 {} 失败: {err}", def.name), true);
            }
        }
        cx.notify();
    }

    fn handle_uninstall(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(def) = self.hook_rows.get(idx).map(|r| r.def.clone()) else {
            return;
        };
        match uninstall_agent_hook(&def) {
            Ok(outcome) => {
                dev_log!("Uninstalled agent hook '{}': {}", def.id, outcome.message);
                self.refresh_statuses_only();
                self.set_feedback(outcome.message, false);
            }
            Err(err) => {
                log::warn!("Uninstall agent hook '{}' failed: {err}", def.id);
                self.set_feedback(format!("卸载 {} 失败: {err}", def.name), true);
            }
        }
        cx.notify();
    }

    fn handle_copy_snippet(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(row) = self.hook_rows.get(idx) else {
            return;
        };
        let snippet = row.status.rendered_snippet.clone();
        let name = row.def.name.clone();
        cx.write_to_clipboard(ClipboardItem::new_string(snippet));
        self.set_feedback(format!("已复制 {} 的 Hook 配置片段到剪贴板", name), false);
        cx.notify();
    }

    fn handle_reset_default_registry(&mut self, cx: &mut Context<Self>) {
        match reset_hook_registry_to_default(&self.registry_path) {
            Ok((backup, registry)) => {
                self.hook_rows = registry
                    .agents
                    .into_iter()
                    .map(|def| {
                        let status = inspect_status(&def, &self.exe_path);
                        AgentHookRow { def, status }
                    })
                    .collect();
                let msg = match backup {
                    Some(bak) => format!(
                        "已重置默认模板（原配置已备份至 {}），请对已安装项重新卸载并安装以生效",
                        bak.display()
                    ),
                    None => "已重置默认 agent_hooks.toml 模板".into(),
                };
                self.set_feedback(msg, false);
            }
            Err(err) => {
                self.set_feedback(format!("重置默认模板失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn handle_open_registry_file(&mut self, cx: &mut Context<Self>) {
        if !self.registry_path.exists() {
            let _ = load_or_init_hook_registry();
        }
        match launch_app(&self.registry_path, None, None, None) {
            Ok(()) => {
                self.set_feedback(
                    format!("已打开配置文件: {}", self.registry_path.display()),
                    false,
                );
            }
            Err(err) => {
                self.set_feedback(format!("打开配置文件失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn handle_open_app_config_file(&mut self, cx: &mut Context<Self>) {
        if !self.config_path.exists() {
            let _ = self.config.save(&self.config_path);
        }
        match launch_app(&self.config_path, None, None, None) {
            Ok(()) => {
                self.set_feedback(
                    format!("已打开配置: {}", self.config_path.display()),
                    false,
                );
            }
            Err(err) => {
                self.set_feedback(format!("打开 config.toml 失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn handle_select_theme(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        self.config.theme = mode;
        let is_dark = theme::resolve_is_dark(mode);
        theme::set_dark_mode(is_dark);

        let _ = self
            .app_cmd_tx
            .send(AppCommand::ConfigUpdated(self.config.clone()));

        let label = match mode {
            ThemeMode::Light => "亮色",
            ThemeMode::Dark => "暗色",
            ThemeMode::System => "跟随系统",
        };
        match self.config.save(&self.config_path) {
            Ok(()) => {
                self.set_feedback(
                    format!("已切换外观主题为「{label}」并实时生效"),
                    false,
                );
            }
            Err(err) => {
                self.set_feedback(
                    format!("已切换外观主题为「{label}」，但保存 config.toml 失败: {err}"),
                    true,
                );
            }
        }
        cx.notify();
    }

    fn apply_prefix_change(
        &mut self,
        target: PrefixEditTarget,
        value: String,
        cx: &mut Context<Self>,
    ) {
        let label = match target {
            PrefixEditTarget::Shell => {
                self.config.shell_prefix = value.clone();
                "快捷命令前缀"
            }
            PrefixEditTarget::FileSearch => {
                self.config.file_search_prefix = value.clone();
                "文件搜索前缀"
            }
        };
        self.editing_prefix = None;
        self.prefix_draft.clear();

        let _ = self
            .app_cmd_tx
            .send(AppCommand::ConfigUpdated(self.config.clone()));

        let display_val = if value.is_empty() {
            "已禁用（仅通过图标入口进入）".to_string()
        } else {
            format!("“{value}”")
        };

        match self.config.save(&self.config_path) {
            Ok(()) => {
                self.set_feedback(
                    format!("已更新{label}为 {display_val} 并实时生效"),
                    false,
                );
            }
            Err(err) => {
                self.set_feedback(
                    format!("已热更新{label}，但保存 config.toml 失败: {err}"),
                    true,
                );
            }
        }
        cx.notify();
    }

    fn begin_prefix_edit(&mut self, target: PrefixEditTarget, cx: &mut Context<Self>) {
        self.editing_prefix = Some(target);
        self.prefix_draft = match target {
            PrefixEditTarget::Shell => self.config.shell_prefix.clone(),
            PrefixEditTarget::FileSearch => self.config.file_search_prefix.clone(),
        };
        cx.notify();
    }

    fn handle_select_shell(&mut self, kind: ShellKind, cx: &mut Context<Self>) {
        self.terminal_mgr.set_default_shell(kind);
        self.config.default_shell = kind.config_key().into();
        let _ = self
            .app_cmd_tx
            .send(AppCommand::ConfigUpdated(self.config.clone()));
        match self.config.save(&self.config_path) {
            Ok(()) => {
                self.set_feedback(
                    format!(
                        "已切换默认 Shell 为 {} 并保存至 config.toml",
                        kind.display_name()
                    ),
                    false,
                );
            }
            Err(err) => {
                self.set_feedback(
                    format!("已切换运行时 Shell，但保存 config.toml 失败: {err}"),
                    true,
                );
            }
        }
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // While native WH_KEYBOARD_LL key capture is active, let the capture hook own all keys.
        if self.hotkey_capture_slot.is_some()
            || self
                .keymap_modal
                .as_ref()
                .is_some_and(|m| m.capture_target.is_some())
        {
            return;
        }

        // Modal scope TextInputState editing (supports cursor, left/right/home/end, paste)
        if self.active_plugin_field == Some(PluginFieldEdit::KeymapModalScope) {
            if let Some(modal) = self.keymap_modal.as_mut() {
                match key {
                    "escape" => {
                        self.active_plugin_field = None;
                        cx.notify();
                    }
                    "enter" => {
                        self.active_plugin_field = None;
                        self.handle_save_keymap_modal(cx);
                    }
                    "backspace" => {
                        if modal.scope_input.backspace() {
                            cx.notify();
                        }
                    }
                    "delete" => {
                        if modal.scope_input.delete_forward() {
                            cx.notify();
                        }
                    }
                    "left" => {
                        if modal.scope_input.move_left() {
                            cx.notify();
                        }
                    }
                    "right" => {
                        if modal.scope_input.move_right() {
                            cx.notify();
                        }
                    }
                    "home" => {
                        if modal.scope_input.move_home() {
                            cx.notify();
                        }
                    }
                    "end" => {
                        if modal.scope_input.move_end() {
                            cx.notify();
                        }
                    }
                    "v" if mods.control => {
                        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                            let clean = text.replace(['\r', '\n'], " ");
                            modal.scope_input.insert_str(clean.trim());
                            cx.notify();
                        }
                    }
                    _ => {
                        if !mods.control && !mods.alt && !mods.platform {
                            if let Some(ch) = &event.keystroke.key_char {
                                if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                                    modal.scope_input.insert_str(ch);
                                    cx.notify();
                                }
                            }
                        }
                    }
                }
                return;
            }
        }

        if let Some(field) = self.active_plugin_field {
            match key {
                "escape" => {
                    self.active_plugin_field = None;
                    cx.notify();
                }
                "enter" => match field {
                    PluginFieldEdit::KeymapModalScope => {}
                    PluginFieldEdit::OntopExcluded => {
                        self.active_plugin_field = None;
                        self.handle_ontop_save_excluded(cx);
                    }
                },
                "backspace" => {
                    self.plugin_field_draft_mut(field).pop();
                    cx.notify();
                }
                _ => {
                    if !mods.control && !mods.alt && !mods.platform {
                        if let Some(ch) = &event.keystroke.key_char {
                            if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                                let draft = self.plugin_field_draft_mut(field);
                                if draft.chars().count() < 64 {
                                    draft.push_str(ch);
                                    cx.notify();
                                }
                            }
                        }
                    }
                }
            }
            return;
        }

        // If modal is open (and not capturing), Escape closes modal cleanly
        if self.keymap_modal.is_some() && key == "escape" {
            self.close_keymap_modal(cx);
            return;
        }

        if let Some(target) = self.editing_prefix {
            match key {
                "escape" => {
                    self.editing_prefix = None;
                    self.prefix_draft.clear();
                    cx.notify();
                }
                "enter" => {
                    let val = self.prefix_draft.clone();
                    self.apply_prefix_change(target, val, cx);
                }
                "backspace" => {
                    self.prefix_draft.pop();
                    cx.notify();
                }
                _ => {
                    if !mods.control && !mods.alt && !mods.platform {
                        if let Some(ch) = &event.keystroke.key_char {
                            if !ch.is_empty()
                                && !ch.chars().all(|c| c.is_control())
                                && self.prefix_draft.chars().count() < 4
                            {
                                self.prefix_draft.push_str(ch);
                                cx.notify();
                            }
                        }
                    }
                }
            }
            return;
        }

        if key == "escape" {
            self.close_window();
        }
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let breadcrumb = self.active_tab.breadcrumb();
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(44.0))
            .px(px(14.0))
            .bg(theme::panel_bg())
            .border_b_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .id("settings-titlebar-drag")
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .h_full()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            if let Some(hwnd) = this.hwnd {
                                begin_window_drag(hwnd);
                            }
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.0))
                            .rounded(px(6.0))
                            .bg(theme::pill_blue_bg())
                            .border_1()
                            .border_color(theme::border_accent())
                            .child(icon(IconName::Settings, 13.0, theme::accent_blue())),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_primary())
                            .child("设置"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme::text_muted())
                            .child("/"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(theme::text_secondary())
                            .child(breadcrumb),
                    ),
            )
            .child(
                div()
                    .id("settings-close-btn")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.0))
                    .rounded(px(6.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::selected_bg()))
                    .child(icon(IconName::X, 13.0, theme::text_secondary()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.close_window();
                        }),
                    ),
            )
    }

    fn render_sidebar_item(
        &self,
        id: impl Into<SharedString>,
        icon_name: IconName,
        label: impl Into<SharedString>,
        tab: SettingsTab,
        dot: Option<bool>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.active_tab == tab;
        let tab_for_click = tab.clone();
        let icon_color = if active {
            theme::accent_blue()
        } else {
            theme::text_muted()
        };
        div()
            .id(id.into())
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .cursor_pointer()
            .when(active, |el| {
                el.bg(theme::selected_bg())
                    .border_1()
                    .border_color(theme::border_accent())
                    .text_color(theme::text_primary())
            })
            .when(!active, |el| {
                el.border_1()
                    .border_color(gpui::transparent_black())
                    .text_color(theme::text_secondary())
                    .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.stop_key_capture();
                    this.keymap_modal = None;
                    this.active_plugin_field = None;
                    this.active_tab = tab_for_click.clone();
                    if tab_for_click == SettingsTab::AgentHooks {
                        this.refresh_statuses_only();
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.0))
                    .child(icon(icon_name, 14.0, icon_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(if active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(label.into()),
                    ),
            )
            .when_some(dot, |el, enabled| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .ml(px(6.0))
                        .size(px(6.0))
                        .rounded_full()
                        .bg(if enabled {
                            theme::accent_emerald()
                        } else {
                            theme::text_muted()
                        }),
                )
            })
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let installed_any = self.hook_rows.iter().any(|r| r.status.installed);
        let external_plugins = self.plugin_host.list_external_plugins();
        let ext_count = external_plugins.len();

        let mut ext_items = Vec::with_capacity(ext_count);
        for ext in external_plugins {
            let item_id = format!("nav-ext-plugin-{}", ext.id);
            let label = ext.manifest.name.clone();
            let tab = SettingsTab::ExternalPlugin(ext.id.clone());
            ext_items.push(
                self.render_sidebar_item(item_id, IconName::Puzzle, label, tab, Some(ext.enabled), cx)
                    .into_any_element(),
            );
        }

        div()
            .id("settings-sidebar")
            .flex()
            .flex_col()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .px(px(10.0))
            .py(px(12.0))
            .gap(px(4.0))
            .bg(theme::sidebar_bg())
            .border_r_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .px(px(8.0))
                    .pb(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_muted())
                    .child("通用"),
            )
            .child(self.render_sidebar_item(
                "nav-general",
                IconName::Sliders,
                "常规与快捷键",
                SettingsTab::General,
                None,
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-file-index",
                IconName::FolderSearch,
                "文件索引",
                SettingsTab::FileIndex,
                Some(!self.file_search.stats().indexing),
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-shell",
                IconName::Terminal,
                "Shell 与终端",
                SettingsTab::Shell,
                None,
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-agent-hooks",
                IconName::Bot,
                "Agent Hook",
                SettingsTab::AgentHooks,
                Some(installed_any),
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-about",
                IconName::Sparkles,
                "关于",
                SettingsTab::About,
                None,
                cx,
            ))
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(14.0))
                    .pb(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_muted())
                    .child("插件 (4)"),
            )
            .child(self.render_sidebar_item(
                "nav-plugin-keymap",
                IconName::Keyboard,
                "键盘改键",
                SettingsTab::Plugin(PluginStub::Keymap),
                Some(self.plugin_host.is_enabled(PLUGIN_ID_KEYMAP)),
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-plugin-ontop",
                IconName::Pin,
                "窗口置顶",
                SettingsTab::Plugin(PluginStub::AlwaysOnTop),
                Some(self.plugin_host.is_enabled(PLUGIN_ID_ONTOP)),
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-plugin-clipboard",
                IconName::Clipboard,
                "剪贴板历史",
                SettingsTab::Plugin(PluginStub::Clipboard),
                Some(self.plugin_host.is_enabled(PLUGIN_ID_CLIPBOARD)),
                cx,
            ))
            .child(self.render_sidebar_item(
                "nav-plugin-screenshot",
                IconName::Scissors,
                "区域截图",
                SettingsTab::Plugin(PluginStub::Screenshot),
                Some(self.plugin_host.is_enabled(PLUGIN_ID_SCREENSHOT)),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(8.0))
                    .pt(px(14.0))
                    .pb(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_muted())
                            .child(format!("第三方插件 ({ext_count})")),
                    )
                    .child(
                        div()
                            .id("nav-ext-add-btn")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(18.0))
                            .rounded(px(4.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .cursor_pointer()
                            .hover(|s| {
                                s.bg(theme::selected_bg())
                                    .border_color(theme::border_accent())
                            })
                            .child(icon(IconName::Plus, 11.0, theme::text_secondary()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.stop_key_capture();
                                    this.keymap_modal = None;
                                    this.active_plugin_field = None;
                                    this.active_tab = SettingsTab::ExternalPluginsManager;
                                    cx.notify();
                                }),
                            ),
                    ),
            )
            .child(self.render_sidebar_item(
                "nav-ext-manager",
                IconName::Plus,
                "外部插件管理",
                SettingsTab::ExternalPluginsManager,
                None,
                cx,
            ))
            .children(ext_items)
    }

    fn render_agent_hooks_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut cards = Vec::with_capacity(self.hook_rows.len());
        for (idx, row) in self.hook_rows.iter().enumerate() {
            cards.push(self.render_agent_card(idx, row, cx).into_any_element());
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(12.0))
            // Top action bar
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_primary())
                                    .child("Agent Hook 监控"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme::text_muted())
                                    .child("由 agent_hooks.toml 驱动，一键无损写入或卸载"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("btn-reset-hooks-toml")
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(theme::card_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                                    .text_size(px(11.5))
                                    .text_color(theme::text_secondary())
                                    .child("重置默认")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_reset_default_registry(cx);
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-open-hooks-toml")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(theme::card_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                                    .text_size(px(11.5))
                                    .text_color(theme::text_secondary())
                                    .child(icon(IconName::FolderOpen, 12.0, theme::text_secondary()))
                                    .child("打开配置文件")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_open_registry_file(cx);
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-refresh-hooks")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(theme::card_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                                    .text_size(px(11.5))
                                    .text_color(theme::text_secondary())
                                    .child(icon(IconName::Refresh, 12.0, theme::text_secondary()))
                                    .child("刷新")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.reload_registry(true);
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    ),
            )
            // Scrollable Agent Cards
            .child(
                div()
                    .id("agent-hooks-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(8.0))
                    .pr(px(2.0))
                    .children(cards),
            )
    }

    fn render_agent_card(
        &self,
        idx: usize,
        row: &AgentHookRow,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let installed = row.status.installed;
        let config_exists = row.status.config_exists;
        let is_snippet = row.def.installer_kind == InstallerKind::Snippet;
        let path_display = row.status.resolved_path.display().to_string();

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .w_full()
            .px(px(14.0))
            .py(px(11.0))
            .rounded(px(8.0))
            .bg(theme::card_bg())
            .border_1()
            .border_color(if installed {
                theme::pill_emerald_border()
            } else {
                theme::border_subtle()
            })
            // Left: Name + description + resolved path
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_primary())
                                    .child(SharedString::from(row.def.name.clone())),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(theme::keycap_bg())
                                    .text_size(px(10.0))
                                    .text_color(if config_exists {
                                        theme::accent_cyan()
                                    } else {
                                        theme::text_muted()
                                    })
                                    .child(if config_exists {
                                        "已检测到配置"
                                    } else {
                                        "未创建"
                                    }),
                            ),
                    )
                    .when(!row.def.description.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme::text_secondary())
                                .child(SharedString::from(row.def.description.clone())),
                        )
                    })
                    .when(!path_display.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::text_muted())
                                .truncate()
                                .child(SharedString::from(path_display)),
                        )
                    }),
            )
            // Right: Status badge + primary action + copy button
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(5.0))
                            .border_1()
                            .when(installed, |el| {
                                el.bg(theme::pill_emerald_bg())
                                    .border_color(theme::pill_emerald_border())
                                    .text_color(theme::accent_emerald())
                            })
                            .when(!installed, |el| {
                                el.bg(theme::keycap_bg())
                                    .border_color(theme::border_subtle())
                                    .text_color(theme::text_muted())
                            })
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .child(if installed { "已安装" } else { "未安装" }),
                    )
                    .when(!is_snippet && !installed, |el| {
                        el.child(
                            div()
                                .id(("agent-install-btn", idx))
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(theme::accent_blue())
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::on_accent_text())
                                .child("一键安装")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.handle_install(idx, cx);
                                    }),
                                ),
                        )
                    })
                    .when(!is_snippet && installed, |el| {
                        el.child(
                            div()
                                .id(("agent-uninstall-btn", idx))
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .bg(theme::keycap_bg())
                                .border_1()
                                .border_color(theme::border_subtle())
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(theme::danger_hover_bg())
                                        .text_color(theme::accent_red())
                                })
                                .text_size(px(11.5))
                                .text_color(theme::text_secondary())
                                .child("一键卸载")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.handle_uninstall(idx, cx);
                                    }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id(("agent-copy-btn", idx))
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme::keycap_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                            .text_size(px(11.5))
                            .text_color(theme::text_secondary())
                            .child("复制配置")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.handle_copy_snippet(idx, cx);
                                }),
                            ),
                    ),
            )
    }

    fn render_shell_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.terminal_mgr.default_shell();
        let shells = [
            (ShellKind::PowerShell, "Windows PowerShell 5.1", "powershell.exe"),
            (ShellKind::Pwsh, "PowerShell 7 (pwsh)", "pwsh.exe"),
            (ShellKind::Cmd, "命令提示符 (CMD)", "cmd.exe"),
            (ShellKind::Wsl, "Windows Subsystem for Linux", "wsl.exe"),
        ];

        div()
            .flex()
            .flex_col()
            .flex_1()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child("Shell 与终端"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme::text_muted())
                            .child("配置主面板 '>' 快速命令与内置简易终端的默认 Shell 后端"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(14.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_primary())
                            .child("默认 Shell 后端"),
                    )
                    .children(shells.into_iter().enumerate().map(|(i, (kind, label, bin))| {
                        let selected = current == kind;
                        div()
                            .id(("shell-opt", i))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(7.0))
                            .cursor_pointer()
                            .border_1()
                            .when(selected, |el| {
                                el.bg(theme::selected_bg())
                                    .border_color(theme::border_accent())
                            })
                            .when(!selected, |el| {
                                el.bg(theme::panel_bg())
                                    .border_color(theme::border_subtle())
                                    .hover(|s| s.bg(theme::hover_bg()))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.handle_select_shell(kind, cx);
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(theme::pill_blue_bg())
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(gpui::rgb(kind.accent_color()))
                                            .child(kind.badge()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(theme::text_primary())
                                            .child(label),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .child(bin),
                                    )
                                    .when(selected, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.5))
                                                .rounded(px(4.0))
                                                .bg(theme::pill_emerald_bg())
                                                .border_1()
                                                .border_color(theme::pill_emerald_border())
                                                .text_size(px(10.0))
                                                .text_color(theme::accent_emerald())
                                                .child("当前"),
                                        )
                                    }),
                            )
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(theme::text_primary())
                                    .child("内置终端字体"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme::text_muted())
                                    .child("可在 config.toml 中设置 terminal_font_family 覆盖自动检测"),
                            ),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(theme::keycap_bg())
                            .text_size(px(11.0))
                            .text_color(theme::text_secondary())
                            .child(SharedString::from(
                                self.config
                                    .terminal_font_family
                                    .clone()
                                    .unwrap_or_else(|| "自动检测 Nerd Font".into()),
                            )),
                    ),
            )
    }

    fn render_prefix_row(
        &self,
        id_prefix: &'static str,
        title: &'static str,
        subtitle: &'static str,
        target: PrefixEditTarget,
        current_value: &str,
        presets: &[(&'static str, &'static str)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_editing = self.editing_prefix == Some(target);
        let display_current = if is_editing {
            format!("{}|", self.prefix_draft.replace(' ', "␣"))
        } else if current_value.is_empty() {
            "禁用".to_string()
        } else {
            current_value.replace(' ', "␣")
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(14.0))
            .py(px(11.0))
            .rounded(px(8.0))
            .bg(theme::card_bg())
            .border_1()
            .border_color(if is_editing {
                theme::border_accent()
            } else {
                theme::border_subtle()
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text_primary())
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme::text_muted())
                                    .child(if is_editing {
                                        "直接键入新前缀后按 Enter 保存，Esc 取消（留空即禁用）"
                                    } else {
                                        subtitle
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id((id_prefix, 99usize))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .border_1()
                            .when(is_editing, |el| {
                                el.bg(theme::pill_blue_bg())
                                    .border_color(theme::accent_blue())
                                    .text_color(theme::accent_blue())
                            })
                            .when(!is_editing, |el| {
                                el.bg(theme::keycap_bg())
                                    .border_color(theme::border_subtle())
                                    .text_color(theme::text_primary())
                                    .hover(|s| s.border_color(theme::border_accent()))
                            })
                            .font_family("Consolas")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(display_current))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.begin_prefix_edit(target, cx);
                                }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_muted())
                            .child("快捷预设:"),
                    )
                    .children(presets.iter().enumerate().map(|(i, (label, val))| {
                        let active = !is_editing && current_value == *val;
                        let val_owned = (*val).to_string();
                        div()
                            .id((id_prefix, i))
                            .px(px(8.0))
                            .py(px(2.5))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .border_1()
                            .when(active, |el| {
                                el.bg(theme::pill_blue_bg())
                                    .border_color(theme::border_accent())
                                    .text_color(theme::accent_blue())
                            })
                            .when(!active, |el| {
                                el.bg(theme::panel_bg())
                                    .border_color(theme::border_subtle())
                                    .text_color(theme::text_secondary())
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                            })
                            .text_size(px(11.0))
                            .child(*label)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.apply_prefix_change(target, val_owned.clone(), cx);
                                }),
                            )
                    })),
            )
    }

    fn render_general_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ontop_enabled = self.plugin_host.is_enabled(PLUGIN_ID_ONTOP);
        let clip_enabled = self.plugin_host.is_enabled(PLUGIN_ID_CLIPBOARD);
        let shot_enabled = self.plugin_host.is_enabled(PLUGIN_ID_SCREENSHOT);

        let ontop_cfg = self.ontop_handle.config();
        let clip_cfg = self
            .clipboard_handle
            .as_ref()
            .map(|h| h.config())
            .unwrap_or_default();
        let shot_cfg = self.screenshot_handle.config();

        let conflicts = self.all_global_hotkey_conflicts();
        let conflict_count = conflicts.len();

        let render_hk_row = |id_prefix: &'static str,
                             slot: GlobalHotkeySlot,
                             current: &str,
                             status_tag: Option<(&'static str, bool)>,
                             is_first: bool,
                             cx: &mut Context<Self>| {
            let has_conflict = conflicts.contains(&slot);
            let is_default = current.eq_ignore_ascii_case(slot.default_hotkey());
            let default_hk = slot.default_hotkey().to_string();

            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .py(px(7.0))
                .when(!is_first, |el| {
                    el.border_t_1().border_color(theme::border_subtle())
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_primary())
                                .truncate()
                                .child(slot.label()),
                        )
                        .when_some(status_tag, |el, (tag_text, highlight)| {
                            el.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .when(highlight, |b| {
                                        b.bg(theme::pill_emerald_bg())
                                            .border_color(theme::pill_emerald_border())
                                            .text_color(theme::accent_emerald())
                                    })
                                    .when(!highlight, |b| {
                                        b.bg(theme::keycap_bg())
                                            .border_color(theme::border_subtle())
                                            .text_color(theme::text_muted())
                                    })
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .flex_shrink_0()
                                    .child(tag_text),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(self.render_hotkey_capture_capsule(
                            id_prefix,
                            slot,
                            current,
                            has_conflict,
                            cx,
                        ))
                        .when(!is_default, |el| {
                            el.child(
                                div()
                                    .id((id_prefix, 99usize))
                                    .px(px(6.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .bg(theme::keycap_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::hover_bg())
                                            .text_color(theme::text_primary())
                                    })
                                    .text_size(px(10.0))
                                    .text_color(theme::text_muted())
                                    .child("默认")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.stop_key_capture();
                                            this.apply_global_hotkey(
                                                slot,
                                                default_hk.clone(),
                                                cx,
                                            );
                                        }),
                                    ),
                            )
                        }),
                )
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child("常规与快捷键"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme::text_muted())
                            .child("一站式管理全部全局快捷键与触发前缀，点击胶囊即可按键盘录制并即时生效"),
                    ),
            )
            .child(
                div()
                    .id("general-settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(10.0))
                    .pr(px(2.0))
                    // 0. Appearance / Theme Card
                    .child({
                        let current_theme = self.config.theme;
                        let resolved_label = if theme::is_dark_mode() { "暗色" } else { "亮色" };
                        let theme_desc = match current_theme {
                            ThemeMode::Light => "当前使用精致现代亮色（Light Glass）主题".to_string(),
                            ThemeMode::Dark => "当前使用深邃磨砂暗色（Dark Glass）主题".to_string(),
                            ThemeMode::System => {
                                format!("跟随 Windows 系统深浅色设置（当前：{resolved_label}）")
                            }
                        };

                        let render_theme_seg = |id: &'static str,
                                                mode: ThemeMode,
                                                label: &'static str,
                                                cx: &mut Context<Self>| {
                            let active = current_theme == mode;
                            div()
                                .id(id)
                                .px(px(14.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .font_weight(if active {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .when(active, |el| {
                                    el.bg(theme::accent_blue())
                                        .text_color(theme::on_accent_text())
                                })
                                .when(!active, |el| {
                                    el.text_color(theme::text_secondary())
                                        .hover(|s| {
                                            s.bg(theme::hover_bg())
                                                .text_color(theme::text_primary())
                                        })
                                })
                                .child(label)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.handle_select_theme(mode, cx);
                                    }),
                                )
                        };

                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .px(px(14.0))
                            .py(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_primary())
                                            .child("外观主题"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .truncate()
                                            .child(theme_desc),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(3.0))
                                    .p(px(3.0))
                                    .rounded(px(8.0))
                                    .bg(theme::sidebar_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .flex_shrink_0()
                                    .child(render_theme_seg("theme-seg-light", ThemeMode::Light, "亮色", cx))
                                    .child(render_theme_seg("theme-seg-dark", ThemeMode::Dark, "暗色", cx))
                                    .child(render_theme_seg("theme-seg-system", ThemeMode::System, "跟随系统", cx)),
                            )
                    })
                    // 0.5. Launch at Startup (Admin) Card
                    .child({
                        let enabled = self.autostart_enabled;
                        let desc = if enabled {
                            "已通过 Windows 任务计划程序配置开机自动以管理员身份启动（免 UAC 弹窗）"
                        } else {
                            "开启后将在登录 Windows 时自动以管理员身份启动，支持 NTFS MFT 秒级全盘索引"
                        };

                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .px(px(14.0))
                            .py(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme::text_primary())
                                                    .child("开机自启动"),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.0))
                                                    .rounded(px(4.0))
                                                    .bg(theme::pill_blue_bg())
                                                    .text_size(px(9.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::accent_blue())
                                                    .child("管理员权限"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .truncate()
                                            .child(desc),
                                    ),
                            )
                            .child(
                                render_toggle_switch("general-autostart-toggle", enabled, true)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_toggle_autostart(cx);
                                        }),
                                    ),
                            )
                    })
                    // 1. Global Hotkeys Hub Card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .pb(px(6.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme::text_primary())
                                                    .child("全局快捷键"),
                                            )
                                            .when(conflict_count > 0, |el| {
                                                el.child(
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .gap(px(4.0))
                                                        .px(px(6.0))
                                                        .py(px(1.5))
                                                        .rounded(px(4.0))
                                                        .bg(theme::agent_amber_pill_bg())
                                                        .border_1()
                                                        .border_color(theme::agent_amber_border())
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(theme::accent_amber())
                                                        .child(icon(
                                                            IconName::AlertTriangle,
                                                            10.5,
                                                            theme::accent_amber(),
                                                        ))
                                                        .child(SharedString::from(format!(
                                                            "{conflict_count} 项冲突"
                                                        ))),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(theme::text_muted())
                                            .child("点击录制 · Esc 取消 · Backspace 清除"),
                                    ),
                            )
                            .child(render_hk_row(
                                "ghk-main-panel",
                                GlobalHotkeySlot::MainPanel,
                                &self.config.hotkey,
                                None,
                                true,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-ontop",
                                GlobalHotkeySlot::OntopToggle,
                                &ontop_cfg.hotkey,
                                if ontop_enabled {
                                    None
                                } else {
                                    Some(("未启用", false))
                                },
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-clipboard",
                                GlobalHotkeySlot::ClipboardOpen,
                                &clip_cfg.hotkey,
                                if clip_cfg.takeover_win_v {
                                    Some(("Win+V 接管中", true))
                                } else if !clip_enabled {
                                    Some(("未启用", false))
                                } else {
                                    None
                                },
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-capture",
                                GlobalHotkeySlot::ScreenshotCapture,
                                &shot_cfg.capture_hotkey,
                                if shot_enabled {
                                    None
                                } else {
                                    Some(("未启用", false))
                                },
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-pin",
                                GlobalHotkeySlot::ScreenshotPin,
                                &shot_cfg.pin_hotkey,
                                None,
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-ocr",
                                GlobalHotkeySlot::ScreenshotOcr,
                                &shot_cfg.ocr_hotkey,
                                None,
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-scroll",
                                GlobalHotkeySlot::ScreenshotScroll,
                                &shot_cfg.scroll_hotkey,
                                None,
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-repeat",
                                GlobalHotkeySlot::ScreenshotRepeatLast,
                                &shot_cfg.repeat_last_hotkey,
                                None,
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-record",
                                GlobalHotkeySlot::ScreenshotRecord,
                                &shot_cfg.record_hotkey,
                                None,
                                false,
                                cx,
                            ))
                            .child(render_hk_row(
                                "ghk-shot-canvas",
                                GlobalHotkeySlot::ScreenshotCanvas,
                                &shot_cfg.canvas_hotkey,
                                None,
                                false,
                                cx,
                            )),
                    )
                    // 2. Prefix & General settings
                    .child(self.render_prefix_row(
                        "shell-prefix",
                        "快捷命令触发前缀",
                        "在主搜索框输入此前缀原地进入 Shell 命令模式（点击右侧键帽可自定义）",
                        PrefixEditTarget::Shell,
                        &self.config.shell_prefix,
                        &[(">", ">"), (":", ":"), ("$", "$"), ("禁用", "")],
                        cx,
                    ))
                    .child(self.render_prefix_row(
                        "file-prefix",
                        "文件搜索触发前缀",
                        "在主搜索框输入此前缀原地进入全盘文件搜索（点击右侧键帽可自定义）",
                        PrefixEditTarget::FileSearch,
                        &self.config.file_search_prefix,
                        &[("@", "@"), ("/", "/"), ("f␣", "f "), ("禁用", "")],
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("主配置文件 (config.toml)"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(theme::text_muted())
                                            .truncate()
                                            .child(SharedString::from(format!(
                                                "已索引 {} 个应用 · 隐藏 {}s 自动回收内存 · {}",
                                                self.indexed_app_count,
                                                self.config.idle_trim_secs,
                                                self.config_path.display()
                                            ))),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-open-config-toml")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(theme::keycap_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::hover_bg())
                                            .text_color(theme::text_primary())
                                    })
                                    .text_size(px(11.5))
                                    .text_color(theme::text_secondary())
                                    .flex_shrink_0()
                                    .child(icon(IconName::FolderOpen, 12.0, theme::text_secondary()))
                                    .child("打开 config.toml")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_open_app_config_file(cx);
                                        }),
                                    ),
                            ),
                    ),
            )
    }

    fn render_file_index_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let stats = self.file_search.stats();
        let elevated = is_elevated();
        let status_label = if stats.indexing { "扫描中..." } else { "就绪" };
        let displayed_entries = if stats.indexing && stats.total_entries == 0 {
            stats
                .progress
                .as_ref()
                .map(|p| p.scanned_entries)
                .unwrap_or(0)
        } else {
            stats.total_entries
        };
        let duration_ms = if stats.indexing && stats.last_scan_duration_ms == 0 {
            stats.progress.as_ref().map(|p| p.elapsed_ms).unwrap_or(0)
        } else {
            stats.last_scan_duration_ms
        };
        let duration_label = if duration_ms >= 1000 {
            format!("{:.1} s", duration_ms as f64 / 1000.0)
        } else {
            format!("{} ms", duration_ms)
        };
        let mem_label = format_file_size(stats.approx_memory_bytes as u64);

        let mut list = div()
            .id("settings-volumes-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(6.0));

        if stats.volumes.is_empty() {
            list = list.child(
                div()
                    .py(px(28.0))
                    .text_center()
                    .text_size(px(12.0))
                    .text_color(theme::text_muted())
                    .child(if stats.indexing {
                        "正在扫描各盘符与目录，完成后将展示明细..."
                    } else {
                        "暂无盘符索引明细"
                    }),
            );
        } else {
            for (idx, vol) in stats.volumes.iter().enumerate() {
                let is_ok = vol.status == "就绪";
                let is_fail = vol.status.starts_with("失败");
                let status_color = if is_ok {
                    theme::accent_emerald()
                } else if is_fail {
                    theme::accent_red()
                } else {
                    theme::text_muted()
                };

                list = list.child(
                    div()
                        .id(("vol-row", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(7.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme::text_primary())
                                                .truncate()
                                                .child(SharedString::from(vol.root.clone())),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(4.0))
                                                .bg(theme::pill_blue_bg())
                                                .text_size(px(10.0))
                                                .text_color(theme::accent_blue())
                                                .flex_shrink_0()
                                                .child(SharedString::from(vol.backend.clone())),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(status_color)
                                        .truncate()
                                        .child(SharedString::from(vol.status.clone())),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_end()
                                .flex_shrink_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text_primary())
                                        .child(SharedString::from(format!("{} 项", vol.entries))),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(theme::text_muted())
                                        .child(SharedString::from(format!("{} ms", vol.duration_ms))),
                                ),
                        ),
                );
            }
        }

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_primary())
                                    .child("文件索引"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme::text_muted())
                                    .child("查看各盘符/根目录索引状态与覆盖范围"),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-rebuild-file-index")
                            .px(px(11.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme::pill_blue_bg())
                            .border_1()
                            .border_color(theme::border_accent())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::selected_bg()))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::accent_blue())
                            .child(if stats.indexing {
                                "扫描中..."
                            } else {
                                "立即重建索引"
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.handle_rebuild_file_index(cx);
                                }),
                            ),
                    ),
            );

        if !elevated {
            root = root.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .bg(theme::agent_amber_bg())
                    .border_1()
                    .border_color(theme::pill_amber_border())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(9.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .child(icon(IconName::AlertTriangle, 15.0, theme::accent_amber())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::accent_amber())
                                            .child("当前未以管理员身份启动"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(theme::text_secondary())
                                            .child("普通权限仅使用目录遍历（速度较慢且仅覆盖常用目录），以管理员身份重启可启用 NTFS MFT 秒级全盘索引。"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("btn-restart-as-admin")
                            .flex_shrink_0()
                            .px(px(11.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(theme::agent_amber_pill_bg())
                            .border_1()
                            .border_color(theme::agent_amber_border())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::agent_amber_hover_bg()))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::accent_amber())
                            .child("以管理员身份重启")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.handle_restart_as_admin(cx);
                                }),
                            ),
                    ),
            );
        }

        root = root.child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(index_stat_card("索引状态", status_label, !stats.indexing))
                .child(index_stat_card("索引引擎", stats.backend.label(), false))
                .child(index_stat_card(
                    "总条目数",
                    &format!("{displayed_entries}"),
                    false,
                ))
                .child(index_stat_card(
                    "上次耗时 / 内存",
                    &format!("{duration_label} · {mem_label}"),
                    false,
                )),
        );

        if stats.indexing {
            let progress = stats.progress.clone().unwrap_or_default();
            let ratio = if progress.total_targets > 0 {
                (progress.completed_targets as f32 / progress.total_targets as f32).clamp(0.05, 1.0)
            } else {
                0.08
            };
            let pct = if progress.total_targets > 0 {
                ((progress.completed_targets * 100) / progress.total_targets).min(100)
            } else {
                0
            };
            let target_text = if progress.current_target.is_empty() {
                "正在准备扫描...".to_string()
            } else {
                format!("当前: {}", progress.current_target)
            };
            let elapsed_text = if progress.elapsed_ms >= 1000 {
                format!("{:.1} s", progress.elapsed_ms as f64 / 1000.0)
            } else {
                format!("{} ms", progress.elapsed_ms)
            };
            let right_meta = if progress.total_targets > 0 {
                format!(
                    "{}/{} ({}%) · 已扫描 {} 项 · {}",
                    progress.completed_targets,
                    progress.total_targets,
                    pct,
                    progress.scanned_entries,
                    elapsed_text
                )
            } else {
                format!("已扫描 {} 项 · {}", progress.scanned_entries, elapsed_text)
            };

            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_accent())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text_primary())
                                    .truncate()
                                    .child(SharedString::from(target_text)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(10.5))
                                    .text_color(theme::accent_blue())
                                    .child(SharedString::from(right_meta)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded(px(999.0))
                            .bg(theme::keycap_bg())
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(ratio))
                                    .rounded(px(999.0))
                                    .bg(theme::accent_blue()),
                            ),
                    ),
            );
        }

        root.child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_secondary())
                .child(SharedString::from(format!(
                    "各盘符 / 根目录明细 ({})",
                    stats.volumes.len()
                ))),
        )
        .child(list)
    }

    // -----------------------------------------------------------------------
    // M5 Plugin Settings Handlers & Panes (Artboard 04)
    // -----------------------------------------------------------------------

    fn plugin_field_draft_mut(&mut self, field: PluginFieldEdit) -> &mut String {
        match field {
            PluginFieldEdit::KeymapModalScope => unreachable!("handled via TextInputState"),
            PluginFieldEdit::OntopExcluded => &mut self.ontop_excluded_draft,
        }
    }

    fn stop_key_capture(&mut self) {
        self.keymap_handle.cancel_key_capture();
        self.hotkey_capture_slot = None;
        self.hotkey_capture_live_keycaps.clear();
        self.hotkey_capture_gen = self.hotkey_capture_gen.wrapping_add(1);
        if let Some(modal) = self.keymap_modal.as_mut() {
            modal.capture_target = None;
            modal.live_keycaps.clear();
            modal.capture_gen = modal.capture_gen.wrapping_add(1);
        }
    }

    fn all_global_hotkey_conflicts(&self) -> HashSet<GlobalHotkeySlot> {
        let ontop_hk = self.ontop_handle.config().hotkey;
        let clip_hk = self
            .clipboard_handle
            .as_ref()
            .map(|h| h.config().hotkey)
            .unwrap_or_default();
        let shot_cfg = self.screenshot_handle.config();

        detect_hotkey_conflicts(&[
            (GlobalHotkeySlot::MainPanel, self.config.hotkey.as_str()),
            (GlobalHotkeySlot::OntopToggle, ontop_hk.as_str()),
            (GlobalHotkeySlot::ClipboardOpen, clip_hk.as_str()),
            (
                GlobalHotkeySlot::ScreenshotCapture,
                shot_cfg.capture_hotkey.as_str(),
            ),
            (GlobalHotkeySlot::ScreenshotPin, shot_cfg.pin_hotkey.as_str()),
            (GlobalHotkeySlot::ScreenshotOcr, shot_cfg.ocr_hotkey.as_str()),
            (
                GlobalHotkeySlot::ScreenshotScroll,
                shot_cfg.scroll_hotkey.as_str(),
            ),
            (
                GlobalHotkeySlot::ScreenshotRepeatLast,
                shot_cfg.repeat_last_hotkey.as_str(),
            ),
            (
                GlobalHotkeySlot::ScreenshotRecord,
                shot_cfg.record_hotkey.as_str(),
            ),
            (
                GlobalHotkeySlot::ScreenshotCanvas,
                shot_cfg.canvas_hotkey.as_str(),
            ),
        ])
    }

    fn start_global_hotkey_capture(&mut self, slot: GlobalHotkeySlot, cx: &mut Context<Self>) {
        // Clicking the already-capturing capsule toggles capture off cleanly.
        if self.hotkey_capture_slot == Some(slot) {
            self.stop_key_capture();
            cx.notify();
            return;
        }
        self.stop_key_capture();
        self.active_plugin_field = None;
        self.editing_prefix = None;
        self.hotkey_capture_slot = Some(slot);
        self.hotkey_capture_live_keycaps.clear();
        self.hotkey_capture_gen = self.hotkey_capture_gen.wrapping_add(1);
        let capture_gen = self.hotkey_capture_gen;

        match self.keymap_handle.start_key_capture() {
            Ok(rx) => {
                cx.spawn(async move |this, cx| {
                    while let Ok(update) = rx.recv_async().await {
                        let keep_going = this
                            .update(cx, |view, cx| {
                                if view.hotkey_capture_gen != capture_gen
                                    || view.hotkey_capture_slot != Some(slot)
                                {
                                    return false;
                                }
                                view.hotkey_capture_live_keycaps = update
                                    .keycaps
                                    .iter()
                                    .map(|k| normalize_global_hotkey_label(k))
                                    .collect();

                                if update.finalized {
                                    view.hotkey_capture_slot = None;
                                    view.hotkey_capture_live_keycaps.clear();
                                    view.keymap_handle.cancel_key_capture();

                                    match update.combo {
                                        Some(combo)
                                            if !combo.modifiers.any()
                                                && combo.vk == VK_ESCAPE =>
                                        {
                                            view.set_feedback("已取消快捷键录制", false);
                                            cx.notify();
                                        }
                                        Some(combo)
                                            if !combo.modifiers.any()
                                                && (combo.vk == VK_BACK
                                                    || combo.vk == VK_DELETE) =>
                                        {
                                            view.apply_global_hotkey(slot, String::new(), cx);
                                        }
                                        Some(combo) => {
                                            if let Some(hk) = combo.to_global_hotkey_string() {
                                                view.apply_global_hotkey(slot, hk, cx);
                                            } else {
                                                view.set_feedback(
                                                    "请按下包含修饰键的组合键（如 Ctrl+Shift+A）或功能键 F1~F12",
                                                    true,
                                                );
                                                cx.notify();
                                            }
                                        }
                                        None => {
                                            cx.notify();
                                        }
                                    }
                                    return false;
                                }
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(err) => {
                self.hotkey_capture_slot = None;
                self.set_feedback(format!("启动快捷键捕获失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn apply_global_hotkey(
        &mut self,
        slot: GlobalHotkeySlot,
        hotkey: String,
        cx: &mut Context<Self>,
    ) {
        match slot {
            GlobalHotkeySlot::MainPanel => self.handle_main_panel_set_hotkey(hotkey, cx),
            GlobalHotkeySlot::OntopToggle => self.handle_ontop_set_hotkey(hotkey, cx),
            GlobalHotkeySlot::ClipboardOpen => self.handle_clipboard_set_hotkey(hotkey, cx),
            GlobalHotkeySlot::ScreenshotCapture => {
                self.handle_screenshot_set_capture_hotkey(hotkey, cx)
            }
            GlobalHotkeySlot::ScreenshotPin => self.handle_screenshot_set_pin_hotkey(hotkey, cx),
            GlobalHotkeySlot::ScreenshotOcr => self.handle_screenshot_set_ocr_hotkey(hotkey, cx),
            GlobalHotkeySlot::ScreenshotScroll => {
                self.handle_screenshot_set_scroll_hotkey(hotkey, cx)
            }
            GlobalHotkeySlot::ScreenshotRepeatLast => {
                self.handle_screenshot_set_repeat_last_hotkey(hotkey, cx)
            }
            GlobalHotkeySlot::ScreenshotRecord => {
                self.handle_screenshot_set_record_hotkey(hotkey, cx)
            }
            GlobalHotkeySlot::ScreenshotCanvas => {
                self.handle_screenshot_set_canvas_hotkey(hotkey, cx)
            }
        }
    }

    fn handle_main_panel_set_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_main_hotkey_spec(&trimmed) {
                self.set_feedback(format!("主面板热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        self.config.hotkey = trimmed.clone();
        let _ = self
            .app_cmd_tx
            .send(AppCommand::ConfigUpdated(self.config.clone()));
        let ok_msg = if trimmed.is_empty() {
            "已清除主面板全局热键（即时生效）".to_string()
        } else {
            format!("已更新主面板热键为 {trimmed} 并实时生效")
        };
        match self.config.save(&self.config_path) {
            Ok(()) => self.set_feedback(ok_msg, false),
            Err(err) => self.set_feedback(format!("已热更新主面板热键，但保存 config.toml 失败: {err}"), true),
        }
        cx.notify();
    }

    fn render_hotkey_capture_capsule(
        &self,
        id_prefix: &'static str,
        slot: GlobalHotkeySlot,
        current_hotkey: &str,
        has_conflict: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_capturing = self.hotkey_capture_slot == Some(slot);
        let is_empty = current_hotkey.trim().is_empty();

        let mut capsule_content = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0));

        if is_capturing {
            if self.hotkey_capture_live_keycaps.is_empty() {
                capsule_content = capsule_content.child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::accent_blue())
                        .child("请按下快捷键..."),
                );
            } else {
                for (i, label) in self.hotkey_capture_live_keycaps.iter().enumerate() {
                    if i > 0 {
                        capsule_content = capsule_content.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(theme::text_muted())
                                .child("+"),
                        );
                    }
                    capsule_content = capsule_content.child(
                        div()
                            .font_family("Consolas")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::accent_blue())
                            .child(SharedString::from(label.clone())),
                    );
                }
            }
        } else if is_empty {
            capsule_content = capsule_content.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme::text_muted())
                    .child("未设置 · 点击录制"),
            );
        } else {
            let labels = global_hotkey_keycap_labels(current_hotkey);
            for (i, label) in labels.iter().enumerate() {
                if i > 0 {
                    capsule_content = capsule_content.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme::text_muted())
                            .child("+"),
                    );
                }
                capsule_content = capsule_content.child(
                    div()
                        .font_family("Consolas")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_primary())
                        .child(SharedString::from(label.clone())),
                );
            }
        }

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .when(has_conflict && !is_capturing, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(3.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(theme::agent_amber_pill_bg())
                        .border_1()
                        .border_color(theme::agent_amber_border())
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::accent_amber())
                        .child(icon(IconName::AlertTriangle, 10.5, theme::accent_amber()))
                        .child("冲突"),
                )
            })
            .child(
                div()
                    .id(id_prefix)
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .min_w(px(112.0))
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .cursor_pointer()
                    .when(is_capturing, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::accent_blue())
                    })
                    .when(!is_capturing && has_conflict, |el| {
                        el.bg(theme::terminal_bg())
                            .border_color(theme::agent_amber_border())
                            .hover(|s| s.border_color(theme::accent_blue()))
                    })
                    .when(!is_capturing && !has_conflict, |el| {
                        el.bg(theme::terminal_bg())
                            .border_color(theme::border_subtle())
                            .hover(|s| {
                                s.bg(theme::hover_bg())
                                    .border_color(theme::border_accent())
                            })
                    })
                    .child(capsule_content)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.start_global_hotkey_capture(slot, cx);
                        }),
                    ),
            )
            .when(!is_capturing && !is_empty, |el| {
                el.child(
                    div()
                        .id((id_prefix, 1usize))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::danger_hover_bg()))
                        .child(icon(IconName::X, 11.0, theme::text_muted()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.stop_key_capture();
                                this.apply_global_hotkey(slot, String::new(), cx);
                            }),
                        ),
                )
            })
    }

    fn open_keymap_modal_new(&mut self, cx: &mut Context<Self>) {
        self.stop_key_capture();
        self.active_plugin_field = None;
        self.keymap_modal = Some(KeymapModalState {
            editing_index: None,
            from_combo: None,
            to_combo: None,
            live_keycaps: Vec::new(),
            capture_target: None,
            capture_gen: 0,
            only_specific_apps: false,
            scope_input: TextInputState::new(),
            error: None,
        });
        cx.notify();
    }

    fn open_keymap_modal_edit(&mut self, idx: usize, cx: &mut Context<Self>) {
        let cfg = self.keymap_handle.config();
        let Some(rule) = cfg.rules.get(idx) else {
            return;
        };
        self.stop_key_capture();
        self.active_plugin_field = None;
        let only_specific_apps = matches!(rule.scope, RuleScope::OnlyApps(ref a) if !a.is_empty());
        let mut scope_input = TextInputState::new();
        scope_input.set_text(rule.scope.apps_input_string());
        self.keymap_modal = Some(KeymapModalState {
            editing_index: Some(idx),
            from_combo: KeyCombo::parse(&rule.from).ok(),
            to_combo: KeyCombo::parse(&rule.to).ok(),
            live_keycaps: Vec::new(),
            capture_target: None,
            capture_gen: 0,
            only_specific_apps,
            scope_input,
            error: None,
        });
        cx.notify();
    }

    fn close_keymap_modal(&mut self, cx: &mut Context<Self>) {
        self.stop_key_capture();
        self.keymap_modal = None;
        self.active_plugin_field = None;
        cx.notify();
    }

    fn start_key_capture(&mut self, target: CaptureTarget, cx: &mut Context<Self>) {
        self.stop_key_capture();
        self.active_plugin_field = None;
        let capture_gen = {
            let Some(modal) = self.keymap_modal.as_mut() else {
                return;
            };
            modal.capture_gen = modal.capture_gen.wrapping_add(1);
            modal.capture_target = Some(target);
            modal.live_keycaps.clear();
            modal.error = None;
            modal.capture_gen
        };

        match self.keymap_handle.start_key_capture() {
            Ok(rx) => {
                cx.spawn(async move |this, cx| {
                    while let Ok(update) = rx.recv_async().await {
                        let keep_going = this
                            .update(cx, |view, cx| {
                                let Some(modal) = view.keymap_modal.as_mut() else {
                                    return false;
                                };
                                if modal.capture_gen != capture_gen
                                    || modal.capture_target != Some(target)
                                {
                                    return false;
                                }
                                modal.live_keycaps = update.keycaps.clone();
                                if let Some(combo) = update.combo {
                                    match target {
                                        CaptureTarget::From => modal.from_combo = Some(combo),
                                        CaptureTarget::To => modal.to_combo = Some(combo),
                                    }
                                }
                                if update.finalized {
                                    modal.capture_target = None;
                                    modal.live_keycaps.clear();
                                    view.keymap_handle.cancel_key_capture();
                                    cx.notify();
                                    return false;
                                }
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(err) => {
                if let Some(modal) = self.keymap_modal.as_mut() {
                    modal.capture_target = None;
                    modal.error = Some(format!("启动按键捕获失败: {err}"));
                }
            }
        }
        cx.notify();
    }

    fn handle_modal_toggle_target_modifier(&mut self, mod_vk: u16, cx: &mut Context<Self>) {
        self.stop_key_capture();
        self.active_plugin_field = None;
        let Some(modal) = self.keymap_modal.as_mut() else {
            return;
        };
        modal.error = None;

        // Extract current modifiers + optional non-modifier primary key.
        let (mut mods, primary_vk) = match modal.to_combo {
            None => (KeyModifiers::NONE, None),
            Some(c) if !c.modifiers.any() && is_modifier_vk(c.vk) => {
                // Currently a pure single-modifier target (e.g. Ctrl (Left)):
                // clicking the same modifier clears it; clicking another adds to modifiers.
                if c.vk == mod_vk {
                    modal.to_combo = None;
                    cx.notify();
                    return;
                }
                let mut m = KeyModifiers::NONE;
                apply_vk_to_modifiers(&mut m, c.vk, true);
                (m, None)
            }
            Some(c) => (c.modifiers, Some(c.vk)),
        };

        let already_set = modifier_is_set(mods, mod_vk);
        apply_vk_to_modifiers(&mut mods, mod_vk, !already_set);

        modal.to_combo = if let Some(pk) = primary_vk {
            Some(KeyCombo::combo(mods, pk))
        } else {
            // Pure modifier(s) without primary key: if exactly one modifier is active,
            // represent it as a valid single-key modifier target (e.g. Caps Lock -> Ctrl (Left))!
            first_modifier_vk(mods).map(KeyCombo::single)
        };
        cx.notify();
    }

    fn handle_modal_pick_target_key(&mut self, vk: u16, cx: &mut Context<Self>) {
        self.stop_key_capture();
        self.active_plugin_field = None;
        let Some(modal) = self.keymap_modal.as_mut() else {
            return;
        };
        modal.error = None;

        let mods = match modal.to_combo {
            None => KeyModifiers::NONE,
            Some(c) if !c.modifiers.any() && is_modifier_vk(c.vk) => {
                // Promote pure modifier target (e.g. Ctrl (Left)) to combo modifier!
                let mut m = KeyModifiers::NONE;
                apply_vk_to_modifiers(&mut m, c.vk, true);
                m
            }
            Some(c) => c.modifiers,
        };
        modal.to_combo = Some(KeyCombo::combo(mods, vk));
        cx.notify();
    }

    fn handle_modal_clear_target_primary(&mut self, cx: &mut Context<Self>) {
        self.stop_key_capture();
        self.active_plugin_field = None;
        let Some(modal) = self.keymap_modal.as_mut() else {
            return;
        };
        modal.error = None;
        modal.to_combo = match modal.to_combo {
            Some(c) if c.modifiers.any() => first_modifier_vk(c.modifiers).map(KeyCombo::single),
            _ => None,
        };
        cx.notify();
    }

    fn handle_save_keymap_modal(&mut self, cx: &mut Context<Self>) {
        self.stop_key_capture();
        let Some(modal) = self.keymap_modal.as_mut() else {
            return;
        };
        let Some(from_combo) = modal.from_combo else {
            modal.error = Some("请先点击左侧捕获框录入源按键".into());
            cx.notify();
            return;
        };
        let Some(to_combo) = modal.to_combo else {
            modal.error = Some("请先点击右侧捕获框录入目标按键".into());
            cx.notify();
            return;
        };

        let scope = if modal.only_specific_apps {
            RuleScope::from_input(modal.scope_input.as_str())
        } else {
            RuleScope::Global
        };
        let editing_index = modal.editing_index;

        let mut cfg = self.keymap_handle.config();
        let from_str = from_combo.display_string();
        let to_str = to_combo.display_string();
        let msg = if let Some(idx) = editing_index {
            if cfg.update_rule_at(idx, from_combo, to_combo, scope) {
                format!("已更新映射规则 {from_str} → {to_str} 并热重载生效")
            } else {
                "规则索引已变更，请重试".into()
            }
        } else {
            let id = format!(
                "rule-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            );
            cfg.rules.push(KeymapRule {
                id,
                enabled: true,
                from: from_str.clone(),
                to: to_str.clone(),
                scope,
                label: format!("{from_str} → {to_str}"),
            });
            format!("已新增映射 {from_str} → {to_str} 并热重载生效")
        };

        self.keymap_modal = None;
        self.active_plugin_field = None;
        self.persist_keymap_config(cfg, &msg, cx);
    }

    fn handle_toggle_plugin(&mut self, plugin_id: &str, name: &str, cx: &mut Context<Self>) {
        let next = !self.plugin_host.is_enabled(plugin_id);
        match self.plugin_host.set_enabled(plugin_id, next) {
            Ok(()) => {
                let state = if next { "已启用并加载" } else { "已禁用并卸载钩子" };
                self.set_feedback(format!("{name} {state}"), false);
            }
            Err(err) => {
                self.set_feedback(format!("切换 {name} 状态失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn persist_keymap_config(&mut self, cfg: KeymapConfig, msg: &str, cx: &mut Context<Self>) {
        match cfg
            .to_toml_table()
            .and_then(|tbl| self.plugin_host.update_config(PLUGIN_ID_KEYMAP, tbl))
        {
            Ok(()) => self.set_feedback(msg, false),
            Err(err) => self.set_feedback(format!("保存键盘改键配置失败: {err}"), true),
        }
        cx.notify();
    }

    fn handle_keymap_toggle_rule(&mut self, idx: usize, cx: &mut Context<Self>) {
        let mut cfg = self.keymap_handle.config();
        let Some(rule) = cfg.rules.get_mut(idx) else {
            return;
        };
        rule.enabled = !rule.enabled;
        let msg = format!(
            "规则 {} → {} {}",
            rule.from,
            rule.to,
            if rule.enabled { "已开启" } else { "已暂停" }
        );
        self.persist_keymap_config(cfg, &msg, cx);
    }

    fn handle_keymap_delete_rule(&mut self, idx: usize, cx: &mut Context<Self>) {
        let mut cfg = self.keymap_handle.config();
        if idx >= cfg.rules.len() {
            return;
        }
        let removed = cfg.rules.remove(idx);
        let msg = format!("已删除映射规则 {} → {}", removed.from, removed.to);
        self.persist_keymap_config(cfg, &msg, cx);
    }

    fn handle_keymap_toggle_fullscreen_pause(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.keymap_handle.config();
        cfg.pause_in_fullscreen_games = !cfg.pause_in_fullscreen_games;
        let msg = if cfg.pause_in_fullscreen_games {
            "已开启全屏游戏自动暂停映射"
        } else {
            "已关闭全屏游戏自动暂停映射"
        };
        self.persist_keymap_config(cfg, msg, cx);
    }

    fn persist_ontop_config(&mut self, cfg: AlwaysOnTopConfig, msg: &str, cx: &mut Context<Self>) {
        match cfg
            .to_toml_table()
            .and_then(|tbl| self.plugin_host.update_config(PLUGIN_ID_ONTOP, tbl))
        {
            Ok(()) => {
                self.ontop_excluded_draft = cfg.excluded_apps.join(", ");
                self.set_feedback(msg, false);
            }
            Err(err) => self.set_feedback(format!("保存窗口置顶配置失败: {err}"), true),
        }
        cx.notify();
    }

    fn handle_ontop_set_hotkey(&mut self, hotkey: String, cx: &mut Context<Self>) {
        let trimmed = hotkey.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_hotkey_spec(&trimmed) {
                self.set_feedback(format!("热键格式无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.ontop_handle.config();
        cfg.hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除窗口置顶快捷键（即时生效）".to_string()
        } else {
            format!("已更新置顶热键为 {trimmed} 并实时生效")
        };
        self.persist_ontop_config(cfg, &msg, cx);
    }

    fn handle_ontop_toggle_border(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.ontop_handle.config();
        cfg.show_border = !cfg.show_border;
        let msg = if cfg.show_border {
            "已开启置顶高亮边框"
        } else {
            "已隐藏置顶高亮边框"
        };
        self.persist_ontop_config(cfg, msg, cx);
    }

    fn handle_ontop_set_color(&mut self, color: u32, cx: &mut Context<Self>) {
        let mut cfg = self.ontop_handle.config();
        cfg.border_color = color;
        self.persist_ontop_config(cfg, &format!("已更新边框颜色 #{color:06X}"), cx);
    }

    fn handle_ontop_set_thickness(&mut self, thickness: u32, cx: &mut Context<Self>) {
        let mut cfg = self.ontop_handle.config();
        cfg.border_thickness = thickness.clamp(1, 6);
        self.persist_ontop_config(cfg, &format!("已更新边框粗细为 {thickness}px"), cx);
    }

    fn handle_ontop_toggle_sound(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.ontop_handle.config();
        cfg.play_sound = !cfg.play_sound;
        let msg = if cfg.play_sound {
            "已开启置顶提示音"
        } else {
            "已关闭置顶提示音"
        };
        self.persist_ontop_config(cfg, msg, cx);
    }

    fn handle_ontop_save_excluded(&mut self, cx: &mut Context<Self>) {
        let apps: Vec<String> = self
            .ontop_excluded_draft
            .split([',', '，', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let mut cfg = self.ontop_handle.config();
        cfg.excluded_apps = apps;
        self.persist_ontop_config(cfg, "已更新窗口置顶排除应用列表", cx);
    }

    fn handle_ontop_unpin(&mut self, hwnd: isize, title: String, cx: &mut Context<Self>) {
        self.ontop_handle.unpin_window(hwnd);
        self.set_feedback(format!("已取消置顶窗口: {title}"), false);
        cx.notify();
    }

    fn persist_clipboard_config(
        &mut self,
        cfg: ClipboardConfig,
        msg: &str,
        cx: &mut Context<Self>,
    ) {
        match cfg
            .to_toml_table()
            .and_then(|tbl| self.plugin_host.update_config(PLUGIN_ID_CLIPBOARD, tbl))
        {
            Ok(()) => {
                self.set_feedback(msg, false);
            }
            Err(err) => self.set_feedback(format!("保存剪贴板配置失败: {err}"), true),
        }
        cx.notify();
    }

    fn handle_clipboard_set_hotkey(&mut self, hotkey: String, cx: &mut Context<Self>) {
        let trimmed = hotkey.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_clipboard_hotkey_spec(&trimmed) {
                self.set_feedback(format!("热键格式无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        let mut cfg = handle.config();
        cfg.hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除剪贴板快捷键（即时生效）".to_string()
        } else {
            format!("已更新剪贴板热键为 {trimmed} 并实时生效")
        };
        self.persist_clipboard_config(cfg, &msg, cx);
    }

    fn handle_clipboard_set_max_items(&mut self, max_items: usize, cx: &mut Context<Self>) {
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        let mut cfg = handle.config();
        cfg.max_items = max_items;
        self.persist_clipboard_config(
            cfg,
            &format!("已设置最大保留条数为 {max_items} 条"),
            cx,
        );
    }

    fn handle_clipboard_toggle_auto_paste(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        let mut cfg = handle.config();
        cfg.auto_paste = !cfg.auto_paste;
        let msg = if cfg.auto_paste {
            "已开启选中后自动模拟粘贴 (Ctrl+V)"
        } else {
            "已关闭自动模拟粘贴（仅写回系统剪贴板）"
        };
        self.persist_clipboard_config(cfg, msg, cx);
    }

    fn handle_clipboard_toggle_ignore_sensitive(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        let mut cfg = handle.config();
        cfg.ignore_sensitive = !cfg.ignore_sensitive;
        let msg = if cfg.ignore_sensitive {
            "已开启自动忽略密码管理器敏感内容"
        } else {
            "已关闭敏感内容自动过滤"
        };
        self.persist_clipboard_config(cfg, msg, cx);
    }

    fn handle_clipboard_toggle_takeover_win_v(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        let mut cfg = handle.config();
        cfg.takeover_win_v = !cfg.takeover_win_v;
        let msg = if cfg.takeover_win_v {
            "已接管系统剪贴板快捷键 Win + V（实时生效）"
        } else {
            "已取消接管 Win + V，归还给 Windows 原生剪贴板"
        };
        self.persist_clipboard_config(cfg, msg, cx);
    }

    fn handle_clipboard_set_layout_mode(
        &mut self,
        mode: ClipboardLayoutMode,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        let mut cfg = handle.config();
        cfg.layout_mode = mode;
        self.persist_clipboard_config(
            cfg,
            &format!("已切换剪贴板默认布局为「{}」", mode.label_zh()),
            cx,
        );
    }

    fn handle_clipboard_clear_unpinned(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = &self.clipboard_handle else {
            return;
        };
        match handle.clear_unpinned() {
            Ok(count) => {
                self.set_feedback(format!("已清空 {count} 条未置顶剪贴板记录"), false);
            }
            Err(err) => {
                self.set_feedback(format!("清空未置顶记录失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn render_clipboard_plugin_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.plugin_host.is_enabled(PLUGIN_ID_CLIPBOARD);
        let cfg = self
            .clipboard_handle
            .as_ref()
            .map(|h| h.config())
            .unwrap_or_default();
        let stats = self
            .clipboard_handle
            .as_ref()
            .map(|h| h.stats())
            .unwrap_or_default();
        let conflicts = self.all_global_hotkey_conflicts();
        let clip_conflict = conflicts.contains(&GlobalHotkeySlot::ClipboardOpen);

        let presets = ["Alt+V", "Ctrl+Shift+V"];
        let mut hotkey_pills = div().flex().flex_row().items_center().gap(px(6.0));
        for (idx, preset) in presets.iter().enumerate() {
            let active = cfg.hotkey.eq_ignore_ascii_case(preset);
            let preset_str = (*preset).to_string();
            hotkey_pills = hotkey_pills.child(
                div()
                    .id(("clip-hk-preset", idx))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .cursor_pointer()
                    .font_family("Consolas")
                    .text_size(px(11.0))
                    .when(active, |el| {
                        el.bg(theme::agent_amber_pill_bg())
                            .border_color(theme::agent_amber_border())
                            .text_color(theme::accent_amber())
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                    })
                    .child(*preset)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.active_plugin_field = None;
                            this.handle_clipboard_set_hotkey(preset_str.clone(), cx);
                        }),
                    ),
            );
        }

        let max_options = [200usize, 500, 1000];
        let mut max_pills = div().flex().flex_row().items_center().gap(px(6.0));
        for (idx, count) in max_options.iter().enumerate() {
            let active = cfg.max_items == *count;
            let count_val = *count;
            max_pills = max_pills.child(
                div()
                    .id(("clip-max-opt", idx))
                    .px(px(10.0))
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .when(active, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::border_accent())
                            .text_color(theme::accent_blue())
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                    })
                    .child(SharedString::from(format!("{count} 条")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.handle_clipboard_set_max_items(count_val, cx);
                        }),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            // Header row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(34.0))
                                    .rounded(px(8.0))
                                    .bg(theme::agent_amber_pill_bg())
                                    .border_1()
                                    .border_color(theme::agent_amber_border())
                                    .flex_shrink_0()
                                    .child(icon(IconName::Clipboard, 17.0, theme::accent_amber())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(15.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme::text_primary())
                                                    .child("剪贴板历史"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_muted())
                                                    .child("v1.0.0"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .truncate()
                                            .child("CopyBox 风格离线剪贴板，无损保留透明 PNG/DIBV5 与 LZ4 富文本"),
                                    ),
                            ),
                    )
                    .child(
                        render_toggle_switch("clip-master-toggle", enabled, true).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.handle_toggle_plugin(PLUGIN_ID_CLIPBOARD, "剪贴板历史", cx);
                            }),
                        ),
                    ),
            )
            // Scrollable settings body
            .child(
                div()
                    .id("clipboard-settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(8.0))
                    // 1. Trigger hotkey card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("触发热键"),
                                    )
                                    .child(hotkey_pills),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(self.render_hotkey_capture_capsule(
                                                "clip-hotkey-capsule",
                                                GlobalHotkeySlot::ClipboardOpen,
                                                &cfg.hotkey,
                                                clip_conflict,
                                                cx,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("点击直接按键盘录制"),
                                            ),
                                    )
                                    .when(!cfg.hotkey.eq_ignore_ascii_case("Alt+V"), |el| {
                                        el.child(
                                            div()
                                                .id("btn-clip-reset-hk")
                                                .px(px(8.0))
                                                .py(px(3.5))
                                                .rounded(px(5.0))
                                                .bg(theme::keycap_bg())
                                                .border_1()
                                                .border_color(theme::border_subtle())
                                                .cursor_pointer()
                                                .hover(|s| {
                                                    s.bg(theme::hover_bg())
                                                        .text_color(theme::text_primary())
                                                })
                                                .text_size(px(10.5))
                                                .text_color(theme::text_secondary())
                                                .child("恢复默认")
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.stop_key_capture();
                                                        this.handle_clipboard_set_hotkey(
                                                            "Alt+V".into(),
                                                            cx,
                                                        );
                                                    }),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    // 2. Takeover Win + V + Default Layout card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("接管系统剪贴板 Win + V"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("按 Win + V 直接在鼠标位置弹出本剪贴板，关闭即归还系统原生"),
                                            ),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "clip-winv-toggle",
                                            cfg.takeover_win_v,
                                            true,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_clipboard_toggle_takeover_win_v(cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(div().h(px(1.0)).w_full().bg(theme::border_subtle()))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("默认界面布局"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("窄版支持列表内直接看图，弹窗顶部亦可一键切换"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id("clip-layout-compact")
                                                    .px(px(9.0))
                                                    .py(px(3.5))
                                                    .rounded(px(5.0))
                                                    .border_1()
                                                    .cursor_pointer()
                                                    .text_size(px(11.0))
                                                    .when(
                                                        cfg.layout_mode
                                                            == ClipboardLayoutMode::Compact,
                                                        |el| {
                                                            el.bg(theme::agent_amber_pill_bg())
                                                                .border_color(
                                                                    theme::agent_amber_border(),
                                                                )
                                                                .text_color(theme::accent_amber())
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                        },
                                                    )
                                                    .when(
                                                        cfg.layout_mode
                                                            != ClipboardLayoutMode::Compact,
                                                        |el| {
                                                            el.bg(theme::keycap_bg())
                                                                .border_color(
                                                                    theme::border_subtle(),
                                                                )
                                                                .text_color(theme::text_secondary())
                                                                .hover(|s| {
                                                                    s.bg(theme::hover_bg())
                                                                        .text_color(
                                                                            theme::text_primary(),
                                                                        )
                                                                })
                                                        },
                                                    )
                                                    .child("窄版单栏")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.handle_clipboard_set_layout_mode(
                                                                ClipboardLayoutMode::Compact,
                                                                cx,
                                                            );
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("clip-layout-split")
                                                    .px(px(9.0))
                                                    .py(px(3.5))
                                                    .rounded(px(5.0))
                                                    .border_1()
                                                    .cursor_pointer()
                                                    .text_size(px(11.0))
                                                    .when(
                                                        cfg.layout_mode
                                                            == ClipboardLayoutMode::Split,
                                                        |el| {
                                                            el.bg(theme::pill_blue_bg())
                                                                .border_color(
                                                                    theme::border_accent(),
                                                                )
                                                                .text_color(theme::accent_blue())
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                        },
                                                    )
                                                    .when(
                                                        cfg.layout_mode
                                                            != ClipboardLayoutMode::Split,
                                                        |el| {
                                                            el.bg(theme::keycap_bg())
                                                                .border_color(
                                                                    theme::border_subtle(),
                                                                )
                                                                .text_color(theme::text_secondary())
                                                                .hover(|s| {
                                                                    s.bg(theme::hover_bg())
                                                                        .text_color(
                                                                            theme::text_primary(),
                                                                        )
                                                                })
                                                        },
                                                    )
                                                    .child("宽版双栏")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.handle_clipboard_set_layout_mode(
                                                                ClipboardLayoutMode::Split,
                                                                cx,
                                                            );
                                                        }),
                                                    ),
                                            ),
                                    ),
                            ),
                    )
                    // 3. Max items card
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("最大保留条数"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(theme::text_muted())
                                            .child("超出上限时自动清理最旧未置顶记录与对应图片"),
                                    ),
                            )
                            .child(max_pills),
                    )
                    // 3. Auto-paste + Ignore-sensitive toggles card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("选中后自动模拟粘贴"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("写回剪贴板后自动向原窗口发送 Ctrl+V"),
                                            ),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "clip-autopaste-toggle",
                                            cfg.auto_paste,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_clipboard_toggle_auto_paste(cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(div().h(px(1.0)).w_full().bg(theme::border_subtle()))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("自动忽略密码管理器敏感内容"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("识别敏感剪贴板标记及 1Password / Bitwarden / KeePass"),
                                            ),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "clip-sensitive-toggle",
                                            cfg.ignore_sensitive,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_clipboard_toggle_ignore_sensitive(cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    // 4. Live stats + Clear unpinned history card
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child(SharedString::from(format!(
                                                "当前已收录 {} 条记录",
                                                stats.total_count
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(theme::text_muted())
                                            .child(SharedString::from(format!(
                                                "已置顶 {} 条 · 图片 {} 张 · SQLite WAL 本地离线存储",
                                                stats.pinned_count, stats.image_count
                                            ))),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-clip-clear-unpinned")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(11.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(theme::danger_hover_bg())
                                    .border_1()
                                    .border_color(theme::agent_red_border())
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::danger_strong_hover_bg()))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::accent_red())
                                    .child(icon(IconName::Trash, 12.0, theme::accent_red()))
                                    .child("清空未置顶历史")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_clipboard_clear_unpinned(cx);
                                        }),
                                    ),
                            ),
                    ),
            )
    }

    fn render_keymap_plugin_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.plugin_host.is_enabled(PLUGIN_ID_KEYMAP);
        let cfg = self.keymap_handle.config();

        let mut rules_list = div()
            .id("keymap-rules-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(8.0));

        if cfg.rules.is_empty() {
            rules_list = rules_list.child(
                div()
                    .py(px(28.0))
                    .text_center()
                    .text_size(px(12.0))
                    .text_color(theme::text_muted())
                    .child("暂无改键规则，点击右上角「+ 新增映射」添加"),
            );
        } else {
            for (idx, rule) in cfg.rules.iter().enumerate() {
                let scope_label = rule.scope.display_label();
                let rule_enabled = rule.enabled;
                let from_caps = keycap_labels_for_str(&rule.from);
                let to_caps = keycap_labels_for_str(&rule.to);

                let mut from_group = div().flex().flex_row().items_center().gap(px(4.0));
                for cap in from_caps {
                    from_group = from_group.child(keycap_badge(&cap, false));
                }

                let mut to_group = div().flex().flex_row().items_center().gap(px(4.0));
                for cap in to_caps {
                    to_group = to_group.child(keycap_badge(&cap, true));
                }

                rules_list = rules_list.child(
                    div()
                        .id(("keymap-rule-row", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .px(px(14.0))
                        .py(px(10.0))
                        .rounded(px(8.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .hover(|s| s.border_color(theme::border_accent()))
                        .child(
                            div()
                                .id(("keymap-rule-body", idx))
                                .flex()
                                .flex_row()
                                .items_center()
                                .flex_1()
                                .min_w_0()
                                .gap(px(8.0))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_keymap_modal_edit(idx, cx);
                                    }),
                                )
                                .child(from_group)
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme::text_muted())
                                        .child("→"),
                                )
                                .child(to_group)
                                .child(
                                    div()
                                        .ml(px(4.0))
                                        .text_size(px(11.5))
                                        .text_color(theme::text_secondary())
                                        .truncate()
                                        .child(SharedString::from(scope_label)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .flex_shrink_0()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id(("keymap-rule-edit", idx))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(5.0))
                                        .bg(theme::keycap_bg())
                                        .border_1()
                                        .border_color(theme::border_subtle())
                                        .cursor_pointer()
                                        .hover(|s| {
                                            s.bg(theme::hover_bg())
                                                .border_color(theme::border_accent())
                                                .text_color(theme::text_primary())
                                        })
                                        .text_size(px(11.0))
                                        .text_color(theme::text_secondary())
                                        .child(icon(IconName::Pencil, 11.0, theme::text_secondary()))
                                        .child("编辑")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.open_keymap_modal_edit(idx, cx);
                                            }),
                                        ),
                                )
                                .child(
                                    render_toggle_switch(
                                        ("keymap-rule-toggle", idx),
                                        rule_enabled,
                                        false,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.handle_keymap_toggle_rule(idx, cx);
                                        }),
                                    ),
                                )
                                .child(
                                    div()
                                        .id(("keymap-rule-del", idx))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(22.0))
                                        .rounded(px(5.0))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme::danger_hover_bg()))
                                        .child(icon(IconName::Trash, 12.0, theme::text_muted()))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.handle_keymap_delete_rule(idx, cx);
                                            }),
                                        ),
                                ),
                        ),
                );
            }
        }

        let root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            // Header row (matching Artboard 04)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(34.0))
                                    .rounded(px(8.0))
                                    .bg(theme::pill_blue_bg())
                                    .border_1()
                                    .border_color(theme::border_accent())
                                    .flex_shrink_0()
                                    .child(icon(IconName::Keyboard, 17.0, theme::accent_blue())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(15.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme::text_primary())
                                                    .child("键盘改键"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_muted())
                                                    .child("v1.0.0"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .truncate()
                                            .child("自定义单键与组合键重映射，支持按应用作用域生效"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_shrink_0()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .id("btn-keymap-add-rule")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(theme::accent_blue())
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::on_accent_text())
                                    .child(icon(IconName::Plus, 12.0, theme::on_accent_text()))
                                    .child("新增映射")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.open_keymap_modal_new(cx);
                                        }),
                                    ),
                            )
                            .child(
                                render_toggle_switch("keymap-master-toggle", enabled, true)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_toggle_plugin(
                                                PLUGIN_ID_KEYMAP,
                                                "键盘改键",
                                                cx,
                                            );
                                        }),
                                    ),
                            ),
                    ),
            )
            .child(rules_list)
            .child(
            // Bottom card: Fullscreen game auto-pause toggle (Artboard 04)
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(8.0))
                .bg(theme::card_bg())
                .border_1()
                .border_color(theme::border_subtle())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_primary())
                                .child("全屏游戏时自动暂停映射"),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::text_muted())
                                .child("检测到全屏独占应用时自动直通原始按键"),
                        ),
                )
                .child(
                    render_toggle_switch(
                        "keymap-fullscreen-pause-toggle",
                        cfg.pause_in_fullscreen_games,
                        false,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.handle_keymap_toggle_fullscreen_pause(cx);
                        }),
                    ),
                ),
        );

        root
    }

    fn render_keymap_modal(
        &self,
        modal: &KeymapModalState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let title = if modal.editing_index.is_some() {
            "编辑重映射"
        } else {
            "新增重映射"
        };

        let capturing_from = modal.capture_target == Some(CaptureTarget::From);
        let capturing_to = modal.capture_target == Some(CaptureTarget::To);

        let from_caps: Vec<String> = if capturing_from && !modal.live_keycaps.is_empty() {
            modal.live_keycaps.clone()
        } else if let Some(c) = modal.from_combo {
            c.keycap_labels()
        } else {
            Vec::new()
        };

        let to_caps: Vec<String> = if capturing_to && !modal.live_keycaps.is_empty() {
            modal.live_keycaps.clone()
        } else if let Some(c) = modal.to_combo {
            c.keycap_labels()
        } else {
            Vec::new()
        };

        let scope_editing = self.active_plugin_field == Some(PluginFieldEdit::KeymapModalScope);
        let scope_segs = modal.scope_input.split_for_display();

        // Active target modifiers & primary VK for highlighting picker buttons
        let (target_mods, target_primary_vk) = match modal.to_combo {
            None => (KeyModifiers::NONE, None),
            Some(c) if !c.modifiers.any() && is_modifier_vk(c.vk) => {
                let mut m = KeyModifiers::NONE;
                apply_vk_to_modifiers(&mut m, c.vk, true);
                (m, None)
            }
            Some(c) => (c.modifiers, Some(c.vk)),
        };

        let mod_buttons: &[(&str, u16)] = &[
            ("Ctrl(L)", VK_LCONTROL),
            ("Ctrl(R)", VK_RCONTROL),
            ("Shift(L)", VK_LSHIFT),
            ("Alt(L)", VK_LMENU),
            ("Win(L)", VK_LWIN),
        ];
        let mut mod_row = div().flex().flex_row().flex_wrap().items_center().gap(px(4.0));
        for (idx, &(label, m_vk)) in mod_buttons.iter().enumerate() {
            let active = modifier_is_set(target_mods, m_vk);
            mod_row = mod_row.child(
                div()
                    .id(("modal-tgt-mod", idx))
                    .px(px(6.5))
                    .py(px(2.5))
                    .rounded(px(4.0))
                    .border_1()
                    .cursor_pointer()
                    .when(active, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::accent_blue())
                            .text_color(theme::accent_blue())
                    })
                    .when(!active, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| {
                                s.bg(theme::hover_bg()).text_color(theme::text_primary())
                            })
                    })
                    .font_family("Consolas")
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.handle_modal_toggle_target_modifier(m_vk, cx);
                        }),
                    ),
            );
        }

        let nav_keys: &[(&str, u16)] = &[
            ("Home", VK_HOME),
            ("End", VK_END),
            ("PgUp", VK_PRIOR),
            ("PgDn", VK_NEXT),
            ("Ins", VK_INSERT),
            ("Del", VK_DELETE),
            ("←", VK_LEFT),
            ("↓", VK_DOWN),
            ("↑", VK_UP),
            ("→", VK_RIGHT),
            ("Esc", VK_ESCAPE),
            ("Tab", VK_TAB),
            ("Enter", VK_RETURN),
            ("Bksp", VK_BACK),
        ];
        let mut nav_grid = div().flex().flex_row().flex_wrap().items_center().gap(px(4.0));
        for (idx, &(label, k_vk)) in nav_keys.iter().enumerate() {
            let active = target_primary_vk == Some(k_vk);
            nav_grid = nav_grid.child(
                div()
                    .id(("modal-tgt-nav", idx))
                    .px(px(6.5))
                    .py(px(2.5))
                    .rounded(px(4.0))
                    .border_1()
                    .cursor_pointer()
                    .when(active, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::accent_blue())
                            .text_color(theme::accent_blue())
                    })
                    .when(!active, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| {
                                s.bg(theme::hover_bg()).text_color(theme::text_primary())
                            })
                    })
                    .font_family("Consolas")
                    .text_size(px(10.0))
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.handle_modal_pick_target_key(k_vk, cx);
                        }),
                    ),
            );
        }

        let sys_keys: &[(&str, u16)] = &[
            ("F1", 0x70),
            ("F2", 0x71),
            ("F3", 0x72),
            ("F4", 0x73),
            ("F5", 0x74),
            ("F6", 0x75),
            ("F7", 0x76),
            ("F8", 0x77),
            ("F9", 0x78),
            ("F10", 0x79),
            ("F11", 0x7A),
            ("F12", 0x7B),
            ("Caps", VK_CAPITAL),
            ("PrtSc", VK_SNAPSHOT),
            ("Pause", VK_PAUSE),
            ("静音", VK_VOLUME_MUTE),
            ("音量-", VK_VOLUME_DOWN),
            ("音量+", VK_VOLUME_UP),
            ("播放", VK_MEDIA_PLAY_PAUSE),
        ];
        let mut sys_grid = div().flex().flex_row().flex_wrap().items_center().gap(px(4.0));
        for (idx, &(label, k_vk)) in sys_keys.iter().enumerate() {
            let active = target_primary_vk == Some(k_vk);
            sys_grid = sys_grid.child(
                div()
                    .id(("modal-tgt-sys", idx))
                    .px(px(6.5))
                    .py(px(2.5))
                    .rounded(px(4.0))
                    .border_1()
                    .cursor_pointer()
                    .when(active, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::accent_blue())
                            .text_color(theme::accent_blue())
                    })
                    .when(!active, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| {
                                s.bg(theme::hover_bg()).text_color(theme::text_primary())
                            })
                    })
                    .font_family("Consolas")
                    .text_size(px(10.0))
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.handle_modal_pick_target_key(k_vk, cx);
                        }),
                    ),
            );
        }

        let render_capture_box = |id: &'static str,
                                  caps: Vec<String>,
                                  is_capturing: bool,
                                  is_target: bool| {
            let mut pills = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(6.0));
            for cap in &caps {
                pills = pills.child(
                    div()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .when(is_target, |el| {
                            el.bg(theme::pill_blue_bg())
                                .border_color(theme::border_accent())
                                .text_color(theme::accent_blue())
                        })
                        .when(!is_target, |el| {
                            el.bg(theme::keycap_bg())
                                .border_color(theme::border_subtle())
                                .text_color(theme::text_primary())
                        })
                        .font_family("Consolas")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(cap.clone())),
                );
            }

            div()
                .id(id)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .w_full()
                .h(px(74.0))
                .px(px(10.0))
                .rounded(px(9.0))
                .cursor_pointer()
                .when(is_capturing, |el| {
                    el.bg(theme::pill_blue_bg())
                        .border_2()
                        .border_color(theme::accent_blue())
                })
                .when(!is_capturing, |el| {
                    el.bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .hover(|s| s.border_color(theme::border_accent()).bg(theme::hover_bg()))
                })
                .child(if !caps.is_empty() {
                    pills.into_any_element()
                } else {
                    div()
                        .text_size(px(12.0))
                        .text_color(if is_capturing {
                            theme::accent_blue()
                        } else {
                            theme::text_muted()
                        })
                        .child(if is_capturing {
                            "请直接按下按键或组合键..."
                        } else {
                            "点击此处并直接按下按键"
                        })
                        .into_any_element()
                })
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(if is_capturing {
                            theme::accent_blue()
                        } else {
                            theme::text_muted()
                        })
                        .child(if is_capturing {
                            "正在原生监听按键 · 松开后自动锁定"
                        } else if !caps.is_empty() {
                            "点击重新录制"
                        } else {
                            "支持单键、左右修饰键与组合键"
                        }),
                )
        };

        div()
            .id("keymap-modal-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::modal_scrim())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    // Clicking backdrop cancels active capture first; if idle, keeps modal clean
                    if this
                        .keymap_modal
                        .as_ref()
                        .is_some_and(|m| m.capture_target.is_some())
                    {
                        this.stop_key_capture();
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .id("keymap-modal-card")
                    .flex()
                    .flex_col()
                    .w(px(668.0))
                    .max_h(px(460.0))
                    .rounded(px(12.0))
                    .bg(theme::panel_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    // Modal Header
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(18.0))
                            .py(px(13.0))
                            .border_b_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_primary())
                                    .child(title),
                            )
                            .child(
                                div()
                                    .id("keymap-modal-close")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(24.0))
                                    .rounded(px(6.0))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::hover_bg()))
                                    .child(icon(IconName::X, 13.0, theme::text_secondary()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.close_keymap_modal(cx);
                                        }),
                                    ),
                            ),
                    )
                    // Modal Two-Column Body
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_stretch()
                            .flex_1()
                            .min_h_0()
                            .gap(px(12.0))
                            .px(px(16.0))
                            .py(px(12.0))
                            // Left column: Trigger key (capture only) + App scope
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .w(px(236.0))
                                    .flex_shrink_0()
                                    .gap(px(9.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_secondary())
                                            .child("源按键（触发键）"),
                                    )
                                    .child(
                                        render_capture_box(
                                            "keymap-capture-from",
                                            from_caps,
                                            capturing_from,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.start_key_capture(CaptureTarget::From, cx);
                                            }),
                                        ),
                                    )
                                    // Checkbox: Only apply to specific apps
                                    .child(
                                        div()
                                            .id("keymap-modal-only-apps")
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .pt(px(2.0))
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.stop_key_capture();
                                                    if let Some(m) = this.keymap_modal.as_mut() {
                                                        m.only_specific_apps =
                                                            !m.only_specific_apps;
                                                        if m.only_specific_apps {
                                                            this.active_plugin_field = Some(
                                                                PluginFieldEdit::KeymapModalScope,
                                                            );
                                                        } else {
                                                            this.active_plugin_field = None;
                                                        }
                                                    }
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .size(px(15.0))
                                                    .rounded(px(4.0))
                                                    .border_1()
                                                    .when(modal.only_specific_apps, |el| {
                                                        el.bg(theme::accent_blue())
                                                            .border_color(theme::accent_blue())
                                                            .text_color(theme::on_accent_text())
                                                    })
                                                    .when(!modal.only_specific_apps, |el| {
                                                        el.bg(theme::card_bg())
                                                            .border_color(theme::border_subtle())
                                                    })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .child(if modal.only_specific_apps {
                                                        "✓"
                                                    } else {
                                                        ""
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(theme::text_secondary())
                                                    .child("仅应用于特定应用"),
                                            ),
                                    )
                                    .when(modal.only_specific_apps, |el| {
                                        let is_empty = modal.scope_input.is_empty();
                                        el.child(
                                            div()
                                                .id("keymap-modal-scope-input")
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .w_full()
                                                .h(px(30.0))
                                                .px(px(9.0))
                                                .rounded(px(6.0))
                                                .bg(theme::terminal_bg())
                                                .border_1()
                                                .border_color(if scope_editing {
                                                    theme::accent_blue()
                                                } else {
                                                    theme::border_subtle()
                                                })
                                                .cursor_text()
                                                .overflow_hidden()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.stop_key_capture();
                                                        this.active_plugin_field = Some(
                                                            PluginFieldEdit::KeymapModalScope,
                                                        );
                                                        cx.notify();
                                                    }),
                                                )
                                                .child(if is_empty && !scope_editing {
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(theme::text_muted())
                                                        .truncate()
                                                        .child("Code.exe, WindowsTerminal.exe")
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .items_center()
                                                        .text_size(px(11.5))
                                                        .text_color(theme::text_primary())
                                                        .when(!scope_segs.0.is_empty(), |r| {
                                                            r.child(SharedString::from(
                                                                scope_segs.0.clone(),
                                                            ))
                                                        })
                                                        .when(scope_editing, |r| {
                                                            r.child(
                                                                div()
                                                                    .w(px(1.5))
                                                                    .h(px(14.0))
                                                                    .bg(theme::accent_blue()),
                                                            )
                                                        })
                                                        .when(!scope_segs.1.is_empty(), |r| {
                                                            r.child(SharedString::from(
                                                                scope_segs.1.clone(),
                                                            ))
                                                        })
                                                        .into_any_element()
                                                }),
                                        )
                                    }),
                            )
                            // Center vertical divider + arrow badge
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .w(px(28.0))
                                    .flex_shrink_0()
                                    .child(div().w(px(1.0)).flex_1().bg(theme::border_subtle()))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(26.0))
                                            .my(px(6.0))
                                            .rounded_full()
                                            .bg(theme::card_bg())
                                            .border_1()
                                            .border_color(theme::border_subtle())
                                            .text_size(px(13.0))
                                            .text_color(theme::accent_blue())
                                            .child("→"),
                                    )
                                    .child(div().w(px(1.0)).flex_1().bg(theme::border_subtle())),
                            )
                            // Right column: Target key capture + compact manual picker
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_secondary())
                                            .child("目标按键（映射为）"),
                                    )
                                    .child(
                                        render_capture_box(
                                            "keymap-capture-to",
                                            to_caps,
                                            capturing_to,
                                            true,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.start_key_capture(CaptureTarget::To, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        div()
                                            .id("keymap-target-picker-scroll")
                                            .flex()
                                            .flex_col()
                                            .max_h(px(206.0))
                                            .overflow_y_scroll()
                                            .gap(px(7.0))
                                            .p(px(9.0))
                                            .rounded(px(8.0))
                                            .bg(theme::card_bg())
                                            .border_1()
                                            .border_color(theme::border_subtle())
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .justify_between()
                                                    .child(
                                                        div()
                                                            .text_size(px(10.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(theme::text_muted())
                                                            .child("修饰键（可多选叠加 / 单独使用）"),
                                                    )
                                                    .when(modal.to_combo.is_some(), |el| {
                                                        el.child(
                                                            div()
                                                                .id("btn-modal-clear-primary")
                                                                .px(px(6.0))
                                                                .py(px(1.5))
                                                                .rounded(px(4.0))
                                                                .bg(theme::keycap_bg())
                                                                .cursor_pointer()
                                                                .hover(|s| {
                                                                    s.bg(theme::hover_bg())
                                                                        .text_color(
                                                                            theme::text_primary(),
                                                                        )
                                                                })
                                                                .text_size(px(9.5))
                                                                .text_color(theme::text_secondary())
                                                                .child(if target_primary_vk.is_some()
                                                                {
                                                                    "清除主键"
                                                                } else {
                                                                    "清空"
                                                                })
                                                                .on_mouse_down(
                                                                    MouseButton::Left,
                                                                    cx.listener(|this, _, _, cx| {
                                                                        this.handle_modal_clear_target_primary(cx);
                                                                    }),
                                                                ),
                                                        )
                                                    }),
                                            )
                                            .child(mod_row)
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_muted())
                                                    .child("导航 / 编辑键"),
                                            )
                                            .child(nav_grid)
                                            .child(
                                                div()
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_muted())
                                                    .child("功能 / 系统 / 媒体键"),
                                            )
                                            .child(sys_grid),
                                    ),
                            ),
                    )
                    // Modal Footer
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .px(px(18.0))
                            .py(px(12.0))
                            .bg(theme::sidebar_bg())
                            .border_t_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(11.0))
                                    .text_color(if modal.error.is_some() {
                                        theme::accent_red()
                                    } else {
                                        theme::text_muted()
                                    })
                                    .truncate()
                                    .child(SharedString::from(
                                        modal
                                            .error
                                            .clone()
                                            .unwrap_or_else(|| "点击左右捕获框直接按键即可录入".into()),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .flex_shrink_0()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("keymap-modal-cancel")
                                            .px(px(14.0))
                                            .py(px(6.0))
                                            .rounded(px(6.0))
                                            .bg(theme::keycap_bg())
                                            .border_1()
                                            .border_color(theme::border_subtle())
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme::hover_bg())
                                                    .text_color(theme::text_primary())
                                            })
                                            .text_size(px(12.0))
                                            .text_color(theme::text_secondary())
                                            .child("取消")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.close_keymap_modal(cx);
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("keymap-modal-save")
                                            .px(px(16.0))
                                            .py(px(6.0))
                                            .rounded(px(6.0))
                                            .bg(theme::accent_blue())
                                            .cursor_pointer()
                                            .hover(|s| s.opacity(0.9))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::on_accent_text())
                                            .child("保存")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.handle_save_keymap_modal(cx);
                                                }),
                                            ),
                                    ),
                            ),
                    ),
            )
    }

    fn render_ontop_plugin_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.plugin_host.is_enabled(PLUGIN_ID_ONTOP);
        let cfg = self.ontop_handle.config();
        let pinned = self.ontop_handle.pinned_windows();

        let hotkey_presets = ["Win+Ctrl+T", "Alt+T"];
        let color_swatches: &[u32] = &[0x4F8CFF, 0x22C55E, 0xF59E0B, 0xEF4444, 0xA855F7];
        let thicknesses: &[u32] = &[1, 2, 3, 4];

        let conflicts = self.all_global_hotkey_conflicts();
        let ontop_conflict = conflicts.contains(&GlobalHotkeySlot::OntopToggle);
        let excluded_editing = self.active_plugin_field == Some(PluginFieldEdit::OntopExcluded);

        let mut hotkey_pills = div().flex().flex_row().items_center().gap(px(6.0));
        for (idx, &hk) in hotkey_presets.iter().enumerate() {
            let selected = cfg.hotkey.eq_ignore_ascii_case(hk);
            hotkey_pills = hotkey_pills.child(
                div()
                    .id(("ontop-hk-preset", idx))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .border_1()
                    .when(selected, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::border_accent())
                            .text_color(theme::accent_blue())
                    })
                    .when(!selected, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                    })
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child(hk)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.active_plugin_field = None;
                            this.handle_ontop_set_hotkey(hk.to_string(), cx);
                        }),
                    ),
            );
        }

        let mut color_row = div().flex().flex_row().items_center().gap(px(8.0));
        for (idx, &hex) in color_swatches.iter().enumerate() {
            let active = cfg.border_color == hex;
            color_row = color_row.child(
                div()
                    .id(("ontop-color-dot", idx))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(22.0))
                    .rounded_full()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if active {
                        theme::text_primary()
                    } else {
                        gpui::transparent_black()
                    })
                    .child(div().size(px(14.0)).rounded_full().bg(rgb(hex)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.handle_ontop_set_color(hex, cx);
                        }),
                    ),
            );
        }

        let mut thick_row = div().flex().flex_row().items_center().gap(px(6.0));
        for &t in thicknesses {
            let active = cfg.border_thickness == t;
            thick_row = thick_row.child(
                div()
                    .id(("ontop-thick", t as usize))
                    .px(px(9.0))
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .border_1()
                    .when(active, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::border_accent())
                            .text_color(theme::accent_blue())
                    })
                    .when(!active, |el| {
                        el.bg(theme::keycap_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_secondary())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                    })
                    .text_size(px(11.0))
                    .child(SharedString::from(format!("{t}px")))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.handle_ontop_set_thickness(t, cx);
                        }),
                    ),
            );
        }

        let mut pinned_list = div().flex().flex_col().gap(px(6.0));
        if pinned.is_empty() {
            pinned_list = pinned_list.child(
                div()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(7.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .text_size(px(11.0))
                    .text_color(theme::text_muted())
                    .child(SharedString::from(format!(
                        "当前无已置顶窗口 · 开启插件后按 {} 可一键置顶任意前景窗口",
                        cfg.hotkey
                    ))),
            );
        } else {
            for (idx, win) in pinned.iter().enumerate() {
                let hwnd = win.hwnd;
                let title = win.title.clone();
                pinned_list = pinned_list.child(
                    div()
                        .id(("ontop-pinned-row", idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text_primary())
                                        .truncate()
                                        .child(SharedString::from(win.title.clone())),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(theme::text_muted())
                                        .truncate()
                                        .child(SharedString::from(win.exe_name.clone())),
                                ),
                        )
                        .child(
                            div()
                                .id(("ontop-unpin-btn", idx))
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(5.0))
                                .bg(theme::keycap_bg())
                                .border_1()
                                .border_color(theme::border_subtle())
                                .cursor_pointer()
                                .hover(|s| {
                                    s.bg(theme::danger_hover_bg())
                                        .text_color(theme::accent_red())
                                })
                                .text_size(px(11.0))
                                .text_color(theme::text_secondary())
                                .flex_shrink_0()
                                .child("取消置顶")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.handle_ontop_unpin(hwnd, title.clone(), cx);
                                    }),
                                ),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            // Header row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(34.0))
                                    .rounded(px(8.0))
                                    .bg(theme::pill_emerald_bg())
                                    .border_1()
                                    .border_color(theme::pill_emerald_border())
                                    .flex_shrink_0()
                                    .child(icon(IconName::Pin, 17.0, theme::accent_emerald())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(15.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(theme::text_primary())
                                                    .child("窗口置顶"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_muted())
                                                    .child("v1.0.0"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .truncate()
                                            .child("一键置顶前景窗口并绘制彩色圆角高亮描边"),
                                    ),
                            ),
                    )
                    .child(
                        render_toggle_switch("ontop-master-toggle", enabled, true).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.handle_toggle_plugin(PLUGIN_ID_ONTOP, "窗口置顶", cx);
                            }),
                        ),
                    ),
            )
            // Scrollable config + pinned windows body
            .child(
                div()
                    .id("ontop-body-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(8.0))
                    // Hotkey card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("触发热键"),
                                    )
                                    .child(hotkey_pills),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(self.render_hotkey_capture_capsule(
                                                "ontop-hotkey-capsule",
                                                GlobalHotkeySlot::OntopToggle,
                                                &cfg.hotkey,
                                                ontop_conflict,
                                                cx,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("点击直接按键盘录制"),
                                            ),
                                    )
                                    .when(!cfg.hotkey.eq_ignore_ascii_case("Win+Ctrl+T"), |el| {
                                        el.child(
                                            div()
                                                .id("btn-ontop-reset-hk")
                                                .px(px(8.0))
                                                .py(px(3.5))
                                                .rounded(px(5.0))
                                                .bg(theme::keycap_bg())
                                                .border_1()
                                                .border_color(theme::border_subtle())
                                                .cursor_pointer()
                                                .hover(|s| {
                                                    s.bg(theme::hover_bg())
                                                        .text_color(theme::text_primary())
                                                })
                                                .text_size(px(10.5))
                                                .text_color(theme::text_secondary())
                                                .child("恢复默认")
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.stop_key_capture();
                                                        this.handle_ontop_set_hotkey(
                                                            "Win+Ctrl+T".into(),
                                                            cx,
                                                        );
                                                    }),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    // Border toggle + Color + Thickness card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("显示高亮边框"),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "ontop-show-border-toggle",
                                            cfg.show_border,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_ontop_toggle_border(cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(theme::text_secondary())
                                            .child("边框颜色"),
                                    )
                                    .child(color_row),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(theme::text_secondary())
                                            .child("边框粗细"),
                                    )
                                    .child(thick_row),
                            ),
                    )
                    // Sound + Excluded apps card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("置顶提示音"),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "ontop-sound-toggle",
                                            cfg.play_sound,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_ontop_toggle_sound(cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        inline_input_box(
                                            "ontop-input-excluded",
                                            "排除应用 (逗号分隔，如 game.exe，回车保存)",
                                            &self.ontop_excluded_draft,
                                            excluded_editing,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.active_plugin_field =
                                                    Some(PluginFieldEdit::OntopExcluded);
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .when(excluded_editing, |el| {
                                        el.child(
                                            div()
                                                .id("btn-ontop-save-excl")
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(5.0))
                                                .bg(theme::accent_blue())
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .text_color(theme::on_accent_text())
                                                .child("保存")
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        this.active_plugin_field = None;
                                                        this.handle_ontop_save_excluded(cx);
                                                    }),
                                                ),
                                        )
                                    }),
                            ),
                    )
                    // Pinned windows section
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .pt(px(2.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text_secondary())
                                    .child(SharedString::from(format!(
                                        "当前已置顶窗口 ({})",
                                        pinned.len()
                                    ))),
                            )
                            .child(
                                div()
                                    .id("btn-ontop-refresh-pinned")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .px(px(8.0))
                                    .py(px(2.5))
                                    .rounded(px(5.0))
                                    .bg(theme::keycap_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                                    .text_size(px(10.5))
                                    .text_color(theme::text_secondary())
                                    .child(icon(IconName::Refresh, 11.0, theme::text_secondary()))
                                    .child("刷新")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_, _, _, cx| {
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .child(pinned_list),
            )
    }

    fn handle_screenshot_toggle_enabled(&mut self, cx: &mut Context<Self>) {
        let next = !self.plugin_host.is_enabled(PLUGIN_ID_SCREENSHOT);
        match self.plugin_host.set_enabled(PLUGIN_ID_SCREENSHOT, next) {
            Ok(()) => {
                let msg = if next {
                    "已启用区域截图插件，全局热键已激活"
                } else {
                    "已禁用区域截图插件，热键已注销且全部贴图已关闭"
                };
                self.set_feedback(msg, false);
            }
            Err(err) => {
                self.set_feedback(format!("切换区域截图插件状态失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn persist_screenshot_config(
        &mut self,
        cfg: ScreenshotConfig,
        ok_msg: &str,
        cx: &mut Context<Self>,
    ) {
        match cfg
            .to_toml_table()
            .and_then(|tbl| self.plugin_host.update_config(PLUGIN_ID_SCREENSHOT, tbl))
        {
            Ok(()) => {
                self.set_feedback(ok_msg, false);
            }
            Err(err) => {
                self.set_feedback(format!("保存区域截图配置失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn handle_screenshot_set_capture_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("区域截图热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.capture_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除区域截图快捷键（即时生效）".to_string()
        } else {
            format!("已更新区域截图热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_pin_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("快速贴图热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.pin_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除快速贴图快捷键（即时生效）".to_string()
        } else {
            format!("已更新快速贴图热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_ocr_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("截图 OCR 热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.ocr_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除截图 OCR 快捷键（即时生效）".to_string()
        } else {
            format!("已更新截图 OCR 热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_scroll_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("滚动长截图热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.scroll_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除滚动长截图快捷键（即时生效）".to_string()
        } else {
            format!("已更新滚动长截图热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_repeat_last_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("重复上次选区热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.repeat_last_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除重复上次选区快捷键（即时生效）".to_string()
        } else {
            format!("已更新重复上次选区热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_record_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("区域录屏热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.record_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除区域录屏快捷键（即时生效）".to_string()
        } else {
            format!("已更新区域录屏热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_canvas_hotkey(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_string();
        if !trimmed.is_empty() {
            if let Err(err) = parse_screenshot_hotkey_spec(&trimmed) {
                self.set_feedback(format!("全屏透明画布热键无效: {err}"), true);
                cx.notify();
                return;
            }
        }
        let mut cfg = self.screenshot_handle.config();
        cfg.canvas_hotkey = trimmed.clone();
        let msg = if trimmed.is_empty() {
            "已清除全屏透明画布快捷键（即时生效）".to_string()
        } else {
            format!("已更新全屏透明画布热键为 {trimmed} 并实时生效")
        };
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_ocr_engine(&mut self, kind: OcrEngineKind, cx: &mut Context<Self>) {
        let mut cfg = self.screenshot_handle.config();
        if cfg.ocr_engine == kind {
            return;
        }
        cfg.ocr_engine = kind;
        let msg = format!("已切换 OCR 识别引擎为 {}", kind.label());
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_set_export_format(&mut self, fmt: ExportFormat, cx: &mut Context<Self>) {
        let mut cfg = self.screenshot_handle.config();
        if cfg.export_format == fmt {
            return;
        }
        cfg.export_format = fmt;
        let msg = format!("已切换截图导出格式为 {}", fmt.label());
        self.persist_screenshot_config(cfg, &msg, cx);
    }

    fn handle_screenshot_restore_last_pin(&mut self, cx: &mut Context<Self>) {
        self.screenshot_handle.restore_last_pin();
        self.set_feedback("已发送恢复上次桌面贴图指令", false);
        cx.notify();
    }

    fn handle_screenshot_toggle_smart_window(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.screenshot_handle.config();
        cfg.smart_window_detect = !cfg.smart_window_detect;
        let msg = if cfg.smart_window_detect {
            "已开启智能窗口选区吸附"
        } else {
            "已关闭智能窗口选区吸附（仅自由拖拽框选）"
        };
        self.persist_screenshot_config(cfg, msg, cx);
    }

    fn handle_screenshot_toggle_auto_copy(&mut self, cx: &mut Context<Self>) {
        let mut cfg = self.screenshot_handle.config();
        cfg.auto_copy_on_save = !cfg.auto_copy_on_save;
        let msg = if cfg.auto_copy_on_save {
            "已开启保存截图时自动复制到剪贴板"
        } else {
            "已关闭保存时自动复制"
        };
        self.persist_screenshot_config(cfg, msg, cx);
    }

    fn handle_screenshot_open_save_dir(&mut self, cx: &mut Context<Self>) {
        let dir = self.screenshot_handle.config().resolved_save_dir();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.set_feedback(format!("创建保存目录失败: {err}"), true);
            cx.notify();
            return;
        }
        match launch_app(&dir, None, None, None) {
            Ok(()) => self.set_feedback(format!("已打开保存目录: {}", dir.display()), false),
            Err(err) => self.set_feedback(format!("打开保存目录失败: {err}"), true),
        }
        cx.notify();
    }

    fn handle_screenshot_close_all_pins(&mut self, cx: &mut Context<Self>) {
        self.screenshot_handle.close_all_pins();
        self.set_feedback("已发送关闭全部桌面贴图指令", false);
        cx.notify();
    }

    fn render_screenshot_plugin_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.plugin_host.is_enabled(PLUGIN_ID_SCREENSHOT);
        let cfg = self.screenshot_handle.config();
        let save_dir_display = cfg.resolved_save_dir().display().to_string();
        let active_pins = self.screenshot_handle.active_pin_count();
        let conflicts = self.all_global_hotkey_conflicts();
        let cap_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotCapture);
        let pin_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotPin);
        let ocr_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotOcr);
        let scroll_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotScroll);
        let repeat_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotRepeatLast);
        let record_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotRecord);
        let canvas_conflict = conflicts.contains(&GlobalHotkeySlot::ScreenshotCanvas);
        let recent = self.screenshot_handle.recent_history(4);
        let template_preview = format!("{}.{}", cfg.filename_template, cfg.export_format.extension());

        let build_presets = |id_prefix: &'static str,
                             presets: &[&'static str],
                             current: &str,
                             kind: u8,
                             cx: &mut Context<Self>| {
            let mut row = div().flex().flex_row().items_center().gap(px(6.0));
            for (idx, preset) in presets.iter().enumerate() {
                let active = current.eq_ignore_ascii_case(preset);
                let preset_str = (*preset).to_string();
                row = row.child(
                    div()
                        .id((id_prefix, idx))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .border_1()
                        .cursor_pointer()
                        .font_family("Consolas")
                        .text_size(px(11.0))
                        .when(active, |el| {
                            el.bg(theme::pill_blue_bg())
                                .border_color(theme::border_accent())
                                .text_color(theme::accent_blue())
                        })
                        .when(!active, |el| {
                            el.bg(theme::keycap_bg())
                                .border_color(theme::border_subtle())
                                .text_color(theme::text_secondary())
                                .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                        })
                        .child(*preset)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.active_plugin_field = None;
                                match kind {
                                    0 => this.handle_screenshot_set_capture_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                    1 => this.handle_screenshot_set_pin_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                    2 => this.handle_screenshot_set_ocr_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                    3 => this.handle_screenshot_set_scroll_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                    4 => this.handle_screenshot_set_repeat_last_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                    5 => this.handle_screenshot_set_record_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                    _ => this.handle_screenshot_set_canvas_hotkey(
                                        preset_str.clone(),
                                        cx,
                                    ),
                                }
                            }),
                        ),
                );
            }
            row
        };

        let cap_presets = build_presets(
            "shot-cap-preset",
            &["Alt+A", "Ctrl+Shift+A"],
            &cfg.capture_hotkey,
            0,
            cx,
        );
        let pin_presets = build_presets(
            "shot-pin-preset",
            &["Alt+S", "Ctrl+Shift+S"],
            &cfg.pin_hotkey,
            1,
            cx,
        );
        let ocr_presets = build_presets(
            "shot-ocr-preset",
            &["Alt+O", "Ctrl+Shift+O"],
            &cfg.ocr_hotkey,
            2,
            cx,
        );
        let scroll_presets = build_presets(
            "shot-scroll-preset",
            &["Alt+L", "Ctrl+Shift+L"],
            &cfg.scroll_hotkey,
            3,
            cx,
        );
        let repeat_presets = build_presets(
            "shot-repeat-preset",
            &["Alt+R", "Ctrl+Shift+R"],
            &cfg.repeat_last_hotkey,
            4,
            cx,
        );
        let record_presets = build_presets(
            "shot-record-preset",
            &["Alt+V", "Ctrl+Shift+V"],
            &cfg.record_hotkey,
            5,
            cx,
        );
        let canvas_presets = build_presets(
            "shot-canvas-preset",
            &["Alt+D", "Ctrl+Shift+D"],
            &cfg.canvas_hotkey,
            6,
            cx,
        );

        let ocr_engine_pills = {
            let mut row = div().flex().flex_row().items_center().gap(px(6.0));
            for (idx, kind) in [OcrEngineKind::WindowsNative, OcrEngineKind::PaddleOcrHttp]
                .into_iter()
                .enumerate()
            {
                let active = cfg.ocr_engine == kind;
                row = row.child(
                    div()
                        .id(("shot-ocr-engine", idx))
                        .px(px(9.0))
                        .py(px(3.5))
                        .rounded(px(5.0))
                        .border_1()
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_weight(if active {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .when(active, |el| {
                            el.bg(theme::pill_blue_bg())
                                .border_color(theme::border_accent())
                                .text_color(theme::accent_blue())
                        })
                        .when(!active, |el| {
                            el.bg(theme::keycap_bg())
                                .border_color(theme::border_subtle())
                                .text_color(theme::text_secondary())
                                .hover(|s| {
                                    s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                })
                        })
                        .child(kind.label())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.active_plugin_field = None;
                                this.handle_screenshot_set_ocr_engine(kind, cx);
                            }),
                        ),
                );
            }
            row
        };

        let ai_configured =
            !cfg.ai_api_base_url.trim().is_empty() && !cfg.ai_api_key.trim().is_empty();
        let paddle_configured = !cfg.paddle_ocr_url.trim().is_empty();
        let ai_model_display = if cfg.ai_model.trim().is_empty() {
            "默认模型".to_string()
        } else {
            cfg.ai_model.trim().to_string()
        };
        let ai_status_text = if ai_configured {
            if paddle_configured {
                format!("AI 已配置 ({ai_model_display}) · PaddleOCR HTTP 已配置")
            } else {
                format!("已配置 ({ai_model_display})")
            }
        } else if paddle_configured {
            "AI 未配置 · PaddleOCR HTTP 已配置 · 可在 official.screenshot.toml 中填写 ai_api_base_url / ai_api_key".to_string()
        } else {
            "未配置 · 可在 official.screenshot.toml 中填写 ai_api_base_url / ai_api_key / paddle_ocr_url".to_string()
        };

        let format_pills = {
            let mut row = div().flex().flex_row().items_center().gap(px(6.0));
            for (idx, fmt) in [ExportFormat::Png, ExportFormat::Jpg, ExportFormat::Webp]
                .into_iter()
                .enumerate()
            {
                let active = cfg.export_format == fmt;
                row = row.child(
                    div()
                        .id(("shot-export-fmt", idx))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .border_1()
                        .cursor_pointer()
                        .font_family("Consolas")
                        .text_size(px(11.0))
                        .when(active, |el| {
                            el.bg(theme::pill_blue_bg())
                                .border_color(theme::border_accent())
                                .text_color(theme::accent_blue())
                        })
                        .when(!active, |el| {
                            el.bg(theme::keycap_bg())
                                .border_color(theme::border_subtle())
                                .text_color(theme::text_secondary())
                                .hover(|s| {
                                    s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                })
                        })
                        .child(fmt.label())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.active_plugin_field = None;
                                this.handle_screenshot_set_export_format(fmt, cx);
                            }),
                        ),
                );
            }
            row
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            // Header + Master Toggle
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_primary())
                                            .child("区域截图"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(theme::text_muted())
                                            .child("v1.0.0"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme::text_muted())
                                    .child("Snow-Shot 风格多屏截图、智能选区、标注工具栏、桌面贴图与离线 OCR"),
                            ),
                    )
                    .child(
                        render_toggle_switch("shot-master-toggle", enabled, true).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.handle_screenshot_toggle_enabled(cx);
                            }),
                        ),
                    ),
            )
            // Scrollable body
            .child(
                div()
                    .id("shot-settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(8.0))
                    .pr(px(2.0))
                    // Hotkeys card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            // Capture Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("区域截图热键"),
                                            )
                                            .child(cap_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-cap-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotCapture,
                                                        &cfg.capture_hotkey,
                                                        cap_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.capture_hotkey.eq_ignore_ascii_case("Alt+A"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-cap-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_capture_hotkey(
                                                                        "Alt+A".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            // Pin Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("快速贴图热键（剪贴板图片）"),
                                            )
                                            .child(pin_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-pin-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotPin,
                                                        &cfg.pin_hotkey,
                                                        pin_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.pin_hotkey.eq_ignore_ascii_case("Alt+S"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-pin-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_pin_hotkey(
                                                                        "Alt+S".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            // OCR Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("截图 OCR 热键"),
                                            )
                                            .child(ocr_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-ocr-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotOcr,
                                                        &cfg.ocr_hotkey,
                                                        ocr_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.ocr_hotkey.eq_ignore_ascii_case("Alt+O"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-ocr-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_ocr_hotkey(
                                                                        "Alt+O".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            // Scroll Capture Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("滚动长截图热键"),
                                            )
                                            .child(scroll_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-scroll-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotScroll,
                                                        &cfg.scroll_hotkey,
                                                        scroll_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.scroll_hotkey.eq_ignore_ascii_case("Alt+L"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-scroll-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_scroll_hotkey(
                                                                        "Alt+L".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            // Repeat Last Selection Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("重复上次选区热键"),
                                            )
                                            .child(repeat_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-repeat-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotRepeatLast,
                                                        &cfg.repeat_last_hotkey,
                                                        repeat_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.repeat_last_hotkey
                                                    .eq_ignore_ascii_case("Alt+R"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-repeat-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_repeat_last_hotkey(
                                                                        "Alt+R".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            // Region Record / GIF Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("区域录屏 / GIF 热键"),
                                            )
                                            .child(record_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-record-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotRecord,
                                                        &cfg.record_hotkey,
                                                        record_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.record_hotkey.eq_ignore_ascii_case("Alt+V"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-record-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_record_hotkey(
                                                                        "Alt+V".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            )
                            // Fullscreen Transparent Canvas Hotkey
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .pt(px(6.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("全屏透明画布热键"),
                                            )
                                            .child(canvas_presets),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(self.render_hotkey_capture_capsule(
                                                        "shot-canvas-hk-capsule",
                                                        GlobalHotkeySlot::ScreenshotCanvas,
                                                        &cfg.canvas_hotkey,
                                                        canvas_conflict,
                                                        cx,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_muted())
                                                            .child("点击直接按键盘录制"),
                                                    ),
                                            )
                                            .when(
                                                !cfg.canvas_hotkey.eq_ignore_ascii_case("Alt+D"),
                                                |el| {
                                                    el.child(
                                                        div()
                                                            .id("btn-shot-reset-canvas-hk")
                                                            .px(px(8.0))
                                                            .py(px(3.5))
                                                            .rounded(px(5.0))
                                                            .bg(theme::keycap_bg())
                                                            .border_1()
                                                            .border_color(theme::border_subtle())
                                                            .cursor_pointer()
                                                            .hover(|s| {
                                                                s.bg(theme::hover_bg())
                                                                    .text_color(
                                                                        theme::text_primary(),
                                                                    )
                                                            })
                                                            .text_size(px(10.5))
                                                            .text_color(theme::text_secondary())
                                                            .child("恢复默认")
                                                            .on_mouse_down(
                                                                MouseButton::Left,
                                                                cx.listener(|this, _, _, cx| {
                                                                    this.stop_key_capture();
                                                                    this.handle_screenshot_set_canvas_hotkey(
                                                                        "Alt+D".into(),
                                                                        cx,
                                                                    );
                                                                }),
                                                            ),
                                                    )
                                                },
                                            ),
                                    ),
                            ),
                    )
                    // Behavior toggles card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("智能窗口 & UI 控件选区吸附"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("拖拽前移动鼠标自动高亮吸附桌面窗口与内部控件边界（按 Tab 切换层级），单击即选定"),
                                            ),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "shot-toggle-smart-win",
                                            cfg.smart_window_detect,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_screenshot_toggle_smart_window(cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("保存时自动复制到剪贴板"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("点击「保存」写入 PNG 文件的同时写入系统剪贴板"),
                                            ),
                                    )
                                    .child(
                                        render_toggle_switch(
                                            "shot-toggle-auto-copy",
                                            cfg.auto_copy_on_save,
                                            false,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.handle_screenshot_toggle_auto_copy(cx);
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("导出格式与命名模板"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .font_family("Consolas")
                                                    .text_color(theme::text_muted())
                                                    .truncate()
                                                    .child(SharedString::from(template_preview)),
                                            ),
                                    )
                                    .child(format_pills),
                            ),
                    )
                    // OCR Engine & Extended Image Tools card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_muted())
                                    .child("OCR 引擎与扩展工具"),
                            )
                            // Row 1: OCR Engine selector
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("OCR 识别引擎"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("Windows 离线零依赖，或切换本地 PaddleOCR HTTP 接口"),
                                            ),
                                    )
                                    .child(ocr_engine_pills),
                            )
                            // Row 2: Extended Image Tools quick launch
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("扩展图像工具"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("随时启动录屏、全屏涂鸦讲解、多图拼接或切图工具"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(5.0))
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .id("btn-shot-tool-record")
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .border_color(theme::border_accent())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child("区域录屏")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.screenshot_handle
                                                                .trigger_record_capture();
                                                            this.set_feedback(
                                                                "已启动区域录屏 / GIF 选区",
                                                                false,
                                                            );
                                                            cx.notify();
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-shot-tool-canvas")
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .border_color(theme::border_accent())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child("全屏画布")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.screenshot_handle
                                                                .trigger_global_canvas();
                                                            this.set_feedback(
                                                                "已打开全屏透明标注画布",
                                                                false,
                                                            );
                                                            cx.notify();
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-shot-tool-collage")
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .border_color(theme::border_accent())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child("多图拼接")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.screenshot_handle
                                                                .open_collage_tool();
                                                            this.set_feedback(
                                                                "已打开多图拼接工具",
                                                                false,
                                                            );
                                                            cx.notify();
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-shot-tool-split")
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .border_color(theme::border_accent())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child("剪贴板切图")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.screenshot_handle
                                                                .open_split_clipboard();
                                                            this.set_feedback(
                                                                "已启动剪贴板切图工具",
                                                                false,
                                                            );
                                                            cx.notify();
                                                        }),
                                                    ),
                                            ),
                                    ),
                            )
                            // Row 3: AI Vision & Translation API status readout
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("AI 视觉与翻译接口"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .truncate()
                                                    .child(SharedString::from(ai_status_text)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.5))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .flex_shrink_0()
                                            .when(ai_configured, |el| {
                                                el.bg(theme::pill_emerald_bg())
                                                    .border_color(theme::pill_emerald_border())
                                                    .text_color(theme::accent_emerald())
                                            })
                                            .when(!ai_configured, |el| {
                                                el.bg(theme::keycap_bg())
                                                    .border_color(theme::border_subtle())
                                                    .text_color(theme::text_muted())
                                            })
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(if ai_configured {
                                                SharedString::from(format!(
                                                    "已配置 ({ai_model_display})"
                                                ))
                                            } else {
                                                SharedString::from("未配置")
                                            }),
                                    ),
                            ),
                    )
                    // Save directory & desktop pins status card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("截图保存目录"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .font_family("Consolas")
                                                    .text_color(theme::text_muted())
                                                    .truncate()
                                                    .child(SharedString::from(save_dir_display)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("btn-shot-open-save-dir")
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(theme::keycap_bg())
                                            .border_1()
                                            .border_color(theme::border_subtle())
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme::hover_bg())
                                                    .text_color(theme::text_primary())
                                            })
                                            .text_size(px(11.0))
                                            .text_color(theme::text_secondary())
                                            .flex_shrink_0()
                                            .child(icon(
                                                IconName::FolderOpen,
                                                11.5,
                                                theme::text_secondary(),
                                            ))
                                            .child("打开保存目录")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    this.handle_screenshot_open_save_dir(cx);
                                                }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child(SharedString::from(format!(
                                                        "当前桌面贴图 ({active_pins})"
                                                    ))),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("滚轮缩放 25%~300% · Ctrl+滚轮调透明度 · 双击或 Esc 关闭"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id("btn-shot-refresh-pins")
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child(icon(
                                                        IconName::Refresh,
                                                        11.0,
                                                        theme::text_secondary(),
                                                    ))
                                                    .child("刷新")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|_, _, _, cx| {
                                                            cx.notify();
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-shot-restore-last-pin")
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .px(px(8.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child(icon(
                                                        IconName::History,
                                                        11.0,
                                                        theme::text_secondary(),
                                                    ))
                                                    .child("恢复上次")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.handle_screenshot_restore_last_pin(
                                                                cx,
                                                            );
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-shot-close-all-pins")
                                                    .px(px(10.0))
                                                    .py(px(4.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::agent_red_bg())
                                                    .border_1()
                                                    .border_color(theme::agent_red_border())
                                                    .cursor_pointer()
                                                    .text_size(px(11.0))
                                                    .text_color(theme::accent_red())
                                                    .child("关闭全部贴图")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.handle_screenshot_close_all_pins(cx);
                                                        }),
                                                    ),
                                            ),
                                    ),
                            )
                            // Recent Screenshot History
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("最近截图历史"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .child("保留最近 50 条 · 点击可再编辑、贴图或复制"),
                                            ),
                                    )
                                    .when(recent.is_empty(), |el| {
                                        el.child(
                                            div()
                                                .px(px(10.0))
                                                .py(px(10.0))
                                                .rounded(px(7.0))
                                                .bg(theme::preview_pane_bg())
                                                .border_1()
                                                .border_color(theme::border_subtle())
                                                .text_size(px(11.0))
                                                .text_color(theme::text_muted())
                                                .child("暂无截图历史，完成截图后将自动记录在这里"),
                                        )
                                    })
                                    .when(!recent.is_empty(), |el| {
                                        let mut row = div().flex().flex_row().gap(px(8.0));
                                        for (idx, entry) in recent.iter().enumerate() {
                                            let kind_label = match entry.kind.as_str() {
                                                "copy" => "复制",
                                                "save" => "保存",
                                                "pin" => "贴图",
                                                "ocr" => "OCR",
                                                "region" => "截图",
                                                other => other,
                                            }
                                            .to_string();
                                            let dim_label =
                                                format!("{}×{}", entry.width, entry.height);
                                            let time_label =
                                                format_screenshot_history_time(entry.created_ms);
                                            let id_edit = entry.id.clone();
                                            let id_pin = entry.id.clone();
                                            let id_copy = entry.id.clone();

                                            row = row.child(
                                                div()
                                                    .id(("shot-history-card", idx))
                                                    .flex()
                                                    .flex_col()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap(px(6.0))
                                                    .p(px(8.0))
                                                    .rounded(px(7.0))
                                                    .bg(theme::preview_pane_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_row()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap(px(4.0))
                                                            .child(
                                                                div()
                                                                    .px(px(5.0))
                                                                    .py(px(1.5))
                                                                    .rounded(px(4.0))
                                                                    .bg(theme::pill_blue_bg())
                                                                    .border_1()
                                                                    .border_color(
                                                                        theme::pill_blue_border(),
                                                                    )
                                                                    .text_size(px(10.0))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(theme::accent_blue())
                                                                    .flex_shrink_0()
                                                                    .child(SharedString::from(
                                                                        kind_label,
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .flex_row()
                                                                    .items_center()
                                                                    .gap(px(3.0))
                                                                    .flex_shrink_0()
                                                                    .child(
                                                                        div()
                                                                            .id((
                                                                                "shot-hist-edit",
                                                                                idx,
                                                                            ))
                                                                            .p(px(3.0))
                                                                            .rounded(px(4.0))
                                                                            .bg(theme::keycap_bg())
                                                                            .border_1()
                                                                            .border_color(
                                                                                theme::border_subtle(
                                                                                ),
                                                                            )
                                                                            .cursor_pointer()
                                                                            .hover(|s| {
                                                                                s.bg(
                                                                                    theme::hover_bg(
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .child(icon(
                                                                                IconName::Pencil,
                                                                                10.5,
                                                                                theme::text_secondary(
                                                                                ),
                                                                            ))
                                                                            .on_mouse_down(
                                                                                MouseButton::Left,
                                                                                cx.listener(
                                                                                    move |this,
                                                                                          _,
                                                                                          _,
                                                                                          cx| {
                                                                                        this.screenshot_handle
                                                                                            .reedit_history_item(
                                                                                                &id_edit,
                                                                                            );
                                                                                        this.set_feedback(
                                                                                            "已打开历史截图进入再编辑",
                                                                                            false,
                                                                                        );
                                                                                        cx.notify();
                                                                                    },
                                                                                ),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .id((
                                                                                "shot-hist-pin",
                                                                                idx,
                                                                            ))
                                                                            .p(px(3.0))
                                                                            .rounded(px(4.0))
                                                                            .bg(theme::keycap_bg())
                                                                            .border_1()
                                                                            .border_color(
                                                                                theme::border_subtle(
                                                                                ),
                                                                            )
                                                                            .cursor_pointer()
                                                                            .hover(|s| {
                                                                                s.bg(
                                                                                    theme::hover_bg(
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .child(icon(
                                                                                IconName::Pin,
                                                                                10.5,
                                                                                theme::text_secondary(
                                                                                ),
                                                                            ))
                                                                            .on_mouse_down(
                                                                                MouseButton::Left,
                                                                                cx.listener(
                                                                                    move |this,
                                                                                          _,
                                                                                          _,
                                                                                          cx| {
                                                                                        this.screenshot_handle
                                                                                            .pin_history_item(
                                                                                                &id_pin,
                                                                                            );
                                                                                        this.set_feedback(
                                                                                            "已将历史截图贴图置顶到桌面",
                                                                                            false,
                                                                                        );
                                                                                        cx.notify();
                                                                                    },
                                                                                ),
                                                                            ),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .id((
                                                                                "shot-hist-copy",
                                                                                idx,
                                                                            ))
                                                                            .p(px(3.0))
                                                                            .rounded(px(4.0))
                                                                            .bg(theme::keycap_bg())
                                                                            .border_1()
                                                                            .border_color(
                                                                                theme::border_subtle(
                                                                                ),
                                                                            )
                                                                            .cursor_pointer()
                                                                            .hover(|s| {
                                                                                s.bg(
                                                                                    theme::hover_bg(
                                                                                    ),
                                                                                )
                                                                            })
                                                                            .child(icon(
                                                                                IconName::Copy,
                                                                                10.5,
                                                                                theme::text_secondary(
                                                                                ),
                                                                            ))
                                                                            .on_mouse_down(
                                                                                MouseButton::Left,
                                                                                cx.listener(
                                                                                    move |this,
                                                                                          _,
                                                                                          _,
                                                                                          cx| {
                                                                                        match this
                                                                                            .screenshot_handle
                                                                                            .copy_history_item(
                                                                                                &id_copy,
                                                                                            )
                                                                                        {
                                                                                            Ok(()) => {
                                                                                                this.set_feedback(
                                                                                                    "已复制历史截图到剪贴板",
                                                                                                    false,
                                                                                                )
                                                                                            }
                                                                                            Err(err) => {
                                                                                                this.set_feedback(
                                                                                                    format!(
                                                                                                        "复制历史截图失败: {err}"
                                                                                                    ),
                                                                                                    true,
                                                                                                )
                                                                                            }
                                                                                        }
                                                                                        cx.notify();
                                                                                    },
                                                                                ),
                                                                            ),
                                                                    ),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_row()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap(px(4.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(10.5))
                                                                    .font_family("Consolas")
                                                                    .text_color(
                                                                        theme::text_secondary(),
                                                                    )
                                                                    .truncate()
                                                                    .child(SharedString::from(
                                                                        dim_label,
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(10.0))
                                                                    .text_color(theme::text_muted())
                                                                    .flex_shrink_0()
                                                                    .child(SharedString::from(
                                                                        time_label,
                                                                    )),
                                                            ),
                                                    ),
                                            );
                                        }
                                        el.child(row)
                                    }),
                            ),
                    ),
            )
    }

    #[allow(dead_code)]
    fn render_feedback_bar(&self) -> impl IntoElement {
        if let Some(fb) = &self.feedback {
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(6.0))
                .border_1()
                .when(fb.is_error, |el| {
                    el.bg(theme::agent_red_bg())
                        .border_color(theme::agent_red_border())
                        .text_color(theme::accent_red())
                })
                .when(!fb.is_error, |el| {
                    el.bg(theme::card_bg())
                        .border_color(theme::border_subtle())
                        .text_color(theme::text_secondary())
                })
                .text_size(px(11.0))
                .truncate()
                .child(SharedString::from(fb.text.clone()))
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(6.0))
                .bg(theme::card_bg())
                .border_1()
                .border_color(theme::border_subtle())
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .truncate()
                .child(SharedString::from(format!(
                    "注册表路径: {}",
                    self.registry_path.display()
                )))
        }
    }
}

impl Drop for SettingsView {
    fn drop(&mut self) {
        self.keymap_handle.cancel_key_capture();
    }
}

impl SettingsView {
    fn handle_open_external_plugins_dir(&mut self, cx: &mut Context<Self>) {
        let dir = self.plugin_host.external_plugins_dir();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.set_feedback(format!("创建外部插件目录失败: {err}"), true);
            cx.notify();
            return;
        }
        match launch_app(&dir, None, None, None) {
            Ok(()) => {
                self.set_feedback(format!("已打开外部插件目录: {}", dir.display()), false);
            }
            Err(err) => {
                self.set_feedback(format!("打开外部插件目录失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn handle_rescan_external_plugins(&mut self, cx: &mut Context<Self>) {
        match self.plugin_host.scan_and_load_external_plugins() {
            Ok(report) => {
                let _ = self.app_cmd_tx.send(AppCommand::ExternalPluginsChanged);
                let mut msg = format!(
                    "热扫描完成：发现 {} 个插件（新加载 {}，重载 {}，移除 {}）",
                    report.discovered,
                    report.newly_loaded.len(),
                    report.reloaded.len(),
                    report.removed.len()
                );
                let is_err = !report.errors.is_empty();
                if is_err {
                    msg.push_str(&format!(" · {} 个失败: {}", report.errors.len(), report.errors[0]));
                }
                self.set_feedback(msg, is_err);
            }
            Err(err) => {
                self.set_feedback(format!("扫描外部插件失败: {err}"), true);
            }
        }
        cx.notify();
    }

    fn handle_install_demo_wasm_plugin(&mut self, cx: &mut Context<Self>) {
        match self.plugin_host.install_demo_wasm_plugin() {
            Ok(dir) => {
                let _ = self.app_cmd_tx.send(AppCommand::ExternalPluginsChanged);
                self.active_tab = SettingsTab::ExternalPlugin(DEMO_WASM_PLUGIN_ID.into());
                self.set_feedback(
                    format!(
                        "已安装并热加载示例 WASM 插件 ({})！按 Alt+Space 搜索 demo / uuid 立即体验",
                        dir.display()
                    ),
                    false,
                );
            }
            Err(err) => {
                self.set_feedback(format!("安装示例 WASM 插件失败: {err:#}"), true);
            }
        }
        cx.notify();
    }

    fn handle_toggle_external_plugin(&mut self, plugin_id: &str, cx: &mut Context<Self>) {
        let next = !self.plugin_host.is_enabled(plugin_id);
        match self.plugin_host.set_enabled(plugin_id, next) {
            Ok(()) => {
                let _ = self.app_cmd_tx.send(AppCommand::ExternalPluginsChanged);
                let state = if next {
                    "已启用并加载至 wasmi 沙箱"
                } else {
                    "已关闭并卸载（不参与搜索，零内存占用）"
                };
                self.set_feedback(format!("第三方插件 `{plugin_id}` {state}"), false);
            }
            Err(err) => {
                self.set_feedback(format!("切换插件 `{plugin_id}` 状态失败: {err:#}"), true);
            }
        }
        cx.notify();
    }

    fn render_external_plugins_manager_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ext_dir = self.plugin_host.external_plugins_dir();
        let external_plugins = self.plugin_host.list_external_plugins();

        let mut list_cards = Vec::with_capacity(external_plugins.len());
        for ext in &external_plugins {
            let pid = ext.id.clone();
            let pid_click = ext.id.clone();
            let enabled = ext.enabled;
            let loaded = ext.loaded;
            list_cards.push(
                div()
                    .id(SharedString::from(format!("ext-mgr-row-{}", ext.id)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .cursor_pointer()
                    .hover(|s| s.border_color(theme::border_accent()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.active_tab = SettingsTab::ExternalPlugin(pid_click.clone());
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .size(px(7.0))
                                            .rounded_full()
                                            .bg(if enabled && loaded {
                                                theme::accent_emerald()
                                            } else {
                                                theme::text_muted()
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child(ext.manifest.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(theme::keycap_bg())
                                            .text_size(px(10.5))
                                            .text_color(theme::text_muted())
                                            .child(format!("v{}", ext.manifest.version)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::text_secondary())
                                    .truncate()
                                    .child(if ext.manifest.description.is_empty() {
                                        pid
                                    } else {
                                        ext.manifest.description.clone()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(if enabled {
                                theme::accent_emerald()
                            } else {
                                theme::text_muted()
                            })
                            .child(if enabled { "已启用 →" } else { "已停用 →" }),
                    )
                    .into_any_element(),
            );
        }

        div()
            .id("ext-plugins-manager-pane")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child("外部 WASM 插件管理"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme::text_secondary())
                            .child(
                                "基于 wasmi 纯 Rust 轻量沙箱（ABI v1 · 500,000 步 Fuel 死循环熔断）。将包含 plugin.toml 与 plugin.wasm 的文件夹放入外部插件目录即可热加载。",
                            ),
                    ),
            )
            // External directory & quick action buttons card
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(12.0))
                    .rounded(px(9.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text_muted())
                                    .child("外部插件目录"),
                            )
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(theme::panel_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .text_size(px(11.5))
                                    .text_color(theme::text_primary())
                                    .child(ext_dir.display().to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("ext-open-dir-btn")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(theme::panel_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::selected_bg())
                                            .border_color(theme::border_accent())
                                    })
                                    .text_size(px(12.0))
                                    .text_color(theme::text_primary())
                                    .child(icon(IconName::FolderOpen, 12.5, theme::text_secondary()))
                                    .child("打开插件目录")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_open_external_plugins_dir(cx);
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("ext-rescan-btn")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(5.0))
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(theme::panel_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(theme::selected_bg())
                                            .border_color(theme::border_accent())
                                    })
                                    .text_size(px(12.0))
                                    .text_color(theme::text_primary())
                                    .child(icon(IconName::Refresh, 12.5, theme::text_secondary()))
                                    .child("重新扫描热加载")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_rescan_external_plugins(cx);
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("ext-install-demo-btn")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(theme::pill_blue_bg())
                                    .border_1()
                                    .border_color(theme::border_accent())
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::selected_bg()))
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::accent_blue())
                                    .child("安装示例 WASM 插件")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.handle_install_demo_wasm_plugin(cx);
                                        }),
                                    ),
                            ),
                    ),
            )
            // Installed external plugins list
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_secondary())
                            .child(format!("已发现的第三方插件 ({})", external_plugins.len())),
                    )
                    .when(list_cards.is_empty(), |el| {
                        el.child(
                            div()
                                .p(px(14.0))
                                .rounded(px(8.0))
                                .bg(theme::card_bg())
                                .border_1()
                                .border_color(theme::border_subtle())
                                .text_size(px(12.0))
                                .text_color(theme::text_muted())
                                .child(
                                    "尚未安装第三方 WASM 插件。点击上方「安装示例 WASM 插件」可立即体验（支持在主面板搜索 demo / uuid 动态生成并复制 UUID）。",
                                ),
                        )
                    })
                    .children(list_cards),
            )
    }

    fn render_external_plugin_detail_pane(
        &self,
        plugin_id: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let found: Option<PluginStatus> = self
            .plugin_host
            .list_external_plugins()
            .into_iter()
            .find(|p| p.id == plugin_id);

        let Some(status) = found else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .gap(px(12.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_primary())
                        .child(format!("未找到第三方插件 `{plugin_id}`")),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme::text_secondary())
                        .child("该插件可能已从外部插件目录移除。"),
                )
                .child(
                    div()
                        .id("ext-back-to-mgr")
                        .w(px(130.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .text_color(theme::text_primary())
                        .child("返回外部插件管理")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.active_tab = SettingsTab::ExternalPluginsManager;
                                cx.notify();
                            }),
                        ),
                )
                .into_any_element();
        };

        let enabled = status.enabled;
        let loaded = status.loaded;
        let pid_for_toggle = status.id.clone();

        let (plugin_dir, wasm_path, wasm_size, fuel_limit) = match &status.source {
            PluginSource::ExternalWasm {
                plugin_dir,
                wasm_path,
                wasm_size_bytes,
                fuel_limit,
            } => (
                plugin_dir.clone(),
                wasm_path.display().to_string(),
                format_file_size(*wasm_size_bytes),
                *fuel_limit,
            ),
            PluginSource::BuiltIn => (PathBuf::new(), String::new(), "0 B".into(), 0),
        };

        let dir_for_open = plugin_dir.clone();

        let mut trigger_pills = Vec::new();
        for trig in &status.manifest.triggers {
            if let Some(kw) = &trig.keyword {
                trigger_pills.push(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(theme::panel_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(theme::keycap_bg())
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::accent_blue())
                                .child(kw.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme::text_secondary())
                                .child(trig.description.clone()),
                        )
                        .into_any_element(),
                );
            }
        }

        div()
            .id(SharedString::from(format!("ext-detail-{}", status.id)))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(12.0))
            // Header card with master toggle
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .p(px(14.0))
                    .rounded(px(10.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_primary())
                                            .child(status.manifest.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(theme::keycap_bg())
                                            .text_size(px(10.5))
                                            .text_color(theme::text_secondary())
                                            .child(format!("v{}", status.manifest.version)),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(theme::pill_violet_bg())
                                            .text_size(px(10.5))
                                            .text_color(theme::pill_violet_text())
                                            .child("WASM ABI v1"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::text_muted())
                                    .child(format!("ID: {}", status.id)),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("ext-toggle-{}", status.id)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .cursor_pointer()
                            .bg(if enabled {
                                theme::pill_emerald_bg()
                            } else {
                                theme::panel_bg()
                            })
                            .border_1()
                            .border_color(if enabled {
                                theme::accent_emerald()
                            } else {
                                theme::border_subtle()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.handle_toggle_external_plugin(&pid_for_toggle, cx);
                                }),
                            )
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(if enabled {
                                        theme::accent_emerald()
                                    } else {
                                        theme::text_muted()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if enabled {
                                        theme::accent_emerald()
                                    } else {
                                        theme::text_secondary()
                                    })
                                    .child(if enabled { "已启用" } else { "已关闭" }),
                            ),
                    ),
            )
            // Description
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .p(px(12.0))
                    .rounded(px(9.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_muted())
                            .child("插件简介"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(theme::text_primary())
                            .child(if status.manifest.description.is_empty() {
                                "暂无简介".to_string()
                            } else {
                                status.manifest.description.clone()
                            }),
                    ),
            )
            // Trigger keywords
            .when(!trigger_pills.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .p(px(12.0))
                        .rounded(px(9.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_muted())
                                .child("触发关键词"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(trigger_pills),
                        ),
                )
            })
            // WASM Sandbox runtime info
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(9.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text_muted())
                                    .child("WASM 沙箱运行状态"),
                            )
                            .child(
                                div()
                                    .id("ext-open-plugin-folder-btn")
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(theme::panel_bg())
                                    .border_1()
                                    .border_color(theme::border_subtle())
                                    .cursor_pointer()
                                    .hover(|s| s.border_color(theme::border_accent()))
                                    .text_size(px(11.0))
                                    .text_color(theme::text_secondary())
                                    .child(icon(IconName::FolderOpen, 11.5, theme::text_secondary()))
                                    .child("打开所在目录")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if let Err(err) =
                                                launch_app(&dir_for_open, None, None, None)
                                            {
                                                this.set_feedback(
                                                    format!("打开目录失败: {err}"),
                                                    true,
                                                );
                                            }
                                            cx.notify();
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(index_stat_card(
                                "沙箱状态",
                                if loaded { "运行中 (wasmi)" } else { "已卸载" },
                                loaded,
                            ))
                            .child(index_stat_card("模块体积", &wasm_size, false))
                            .child(index_stat_card(
                                "Fuel 熔断限额",
                                &format!("{fuel_limit} 步"),
                                false,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme::text_muted())
                            .child(format!("WASM 入口: {wasm_path}")),
                    ),
            )
            .into_any_element()
    }
    fn render_about_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        const REPO_URL: &str = "https://github.com/guyu-guyu/superlauncher";
        const VERSION: &str = env!("CARGO_PKG_VERSION");

        let config_dir_display = self
            .registry_path
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "%AppData%\\SuperLauncher".into());
        let config_dir_for_open = self.registry_path.parent().map(|p| p.to_path_buf());

        let feature_tags = [
            "极速文件秒搜 (NTFS MFT)",
            "多终端集成 (ConPTY)",
            "AI Agent Hook 监控",
            "区域截图 & 标注 & 贴图",
            "滚动长截图 & 录屏 GIF",
            "离线 OCR & 二维码 & AI 转换",
            "剪贴板历史",
            "键盘改键 & 窗口置顶",
            "WASM 外部插件沙箱",
        ];

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(10.0))
            // Header
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child("关于 SuperLauncher"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(theme::text_muted())
                            .child("软件版本、开源仓库与运行环境基础信息"),
                    ),
            )
            // Scrollable cards
            .child(
                div()
                    .id("about-settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(10.0))
                    .pr(px(2.0))
                    // Hero card
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(14.0))
                            .p(px(16.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(44.0))
                                    .rounded(px(10.0))
                                    .bg(theme::pill_blue_bg())
                                    .border_1()
                                    .border_color(theme::border_accent())
                                    .child(icon(IconName::Zap, 22.0, theme::accent_blue())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(16.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(theme::text_primary())
                                                    .child("SuperLauncher"),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .bg(theme::pill_blue_bg())
                                                    .border_1()
                                                    .border_color(theme::border_accent())
                                                    .font_family("Consolas")
                                                    .text_size(px(10.5))
                                                    .text_color(theme::accent_blue())
                                                    .child(format!("v{VERSION}")),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(theme::text_secondary())
                                            .child("面向 Windows 的轻量极速启动器、文件秒搜、多终端管理与效率插件平台"),
                                    ),
                            ),
                    )
                    // Metadata card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .p(px(14.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            // Version row
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("软件版本"),
                                    )
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(11.5))
                                            .text_color(theme::text_secondary())
                                            .child(format!("v{VERSION} (Windows x64)")),
                                    ),
                            )
                            // License row
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text_primary())
                                            .child("开源协议 & 技术栈"),
                                    )
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(11.0))
                                            .text_color(theme::text_secondary())
                                            .child("MIT License · Rust / GPUI / Win32"),
                                    ),
                            )
                            // Repository row
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("软件仓库"),
                                            )
                                            .child(
                                                div()
                                                    .font_family("Consolas")
                                                    .text_size(px(10.5))
                                                    .text_color(theme::accent_blue())
                                                    .truncate()
                                                    .child(REPO_URL),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .flex_shrink_0()
                                            .child(
                                                div()
                                                    .id("btn-about-copy-repo")
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .px(px(9.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(theme::keycap_bg())
                                                    .border_1()
                                                    .border_color(theme::border_subtle())
                                                    .cursor_pointer()
                                                    .hover(|s| {
                                                        s.bg(theme::hover_bg())
                                                            .text_color(theme::text_primary())
                                                    })
                                                    .text_size(px(11.0))
                                                    .text_color(theme::text_secondary())
                                                    .child(icon(
                                                        IconName::Copy,
                                                        11.0,
                                                        theme::text_secondary(),
                                                    ))
                                                    .child("复制")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    REPO_URL.into(),
                                                                ),
                                                            );
                                                            this.set_feedback(
                                                                "已复制软件仓库地址",
                                                                false,
                                                            );
                                                            cx.notify();
                                                        }),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("btn-about-open-repo")
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .px(px(10.0))
                                                    .py(px(5.0))
                                                    .rounded(px(6.0))
                                                    .bg(theme::pill_blue_bg())
                                                    .border_1()
                                                    .border_color(theme::border_accent())
                                                    .cursor_pointer()
                                                    .text_size(px(11.0))
                                                    .text_color(theme::accent_blue())
                                                    .child(icon(
                                                        IconName::ArrowUpRight,
                                                        11.5,
                                                        theme::accent_blue(),
                                                    ))
                                                    .child("打开仓库")
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            match launch_app(
                                                                std::path::Path::new(REPO_URL),
                                                                None,
                                                                None,
                                                                None,
                                                            ) {
                                                                Ok(()) => this.set_feedback(
                                                                    "已在浏览器中打开软件仓库",
                                                                    false,
                                                                ),
                                                                Err(err) => this.set_feedback(
                                                                    format!("打开仓库失败: {err}"),
                                                                    true,
                                                                ),
                                                            }
                                                            cx.notify();
                                                        }),
                                                    ),
                                            ),
                                    ),
                            )
                            // Config dir row
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .pt(px(8.0))
                                    .border_t_1()
                                    .border_color(theme::border_subtle())
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(theme::text_primary())
                                                    .child("配置与数据目录"),
                                            )
                                            .child(
                                                div()
                                                    .font_family("Consolas")
                                                    .text_size(px(10.5))
                                                    .text_color(theme::text_muted())
                                                    .truncate()
                                                    .child(SharedString::from(config_dir_display)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("btn-about-open-cfg-dir")
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(theme::keycap_bg())
                                            .border_1()
                                            .border_color(theme::border_subtle())
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.bg(theme::hover_bg())
                                                    .text_color(theme::text_primary())
                                            })
                                            .text_size(px(11.0))
                                            .text_color(theme::text_secondary())
                                            .flex_shrink_0()
                                            .child(icon(
                                                IconName::FolderOpen,
                                                11.5,
                                                theme::text_secondary(),
                                            ))
                                            .child("打开目录")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    if let Some(dir) = &config_dir_for_open {
                                                        let _ = std::fs::create_dir_all(dir);
                                                        match launch_app(dir, None, None, None) {
                                                            Ok(()) => this.set_feedback(
                                                                "已打开配置目录",
                                                                false,
                                                            ),
                                                            Err(err) => this.set_feedback(
                                                                format!("打开目录失败: {err}"),
                                                                true,
                                                            ),
                                                        }
                                                        cx.notify();
                                                    }
                                                }),
                                            ),
                                    ),
                            ),
                    )
                    // Built-in capabilities overview card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .p(px(14.0))
                            .rounded(px(8.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text_primary())
                                    .child("核心特性"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(feature_tags.into_iter().map(|tag| {
                                        div()
                                            .px(px(8.0))
                                            .py(px(3.5))
                                            .rounded(px(5.0))
                                            .bg(theme::preview_pane_bg())
                                            .border_1()
                                            .border_color(theme::border_subtle())
                                            .text_size(px(10.5))
                                            .text_color(theme::text_secondary())
                                            .child(tag)
                                    })),
                            ),
                    ),
            )
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let right_content = match &self.active_tab {
            SettingsTab::AgentHooks => self.render_agent_hooks_pane(cx).into_any_element(),
            SettingsTab::About => self.render_about_pane(cx).into_any_element(),
            SettingsTab::FileIndex => self.render_file_index_pane(cx).into_any_element(),
            SettingsTab::Shell => self.render_shell_pane(cx).into_any_element(),
            SettingsTab::General => self.render_general_pane(cx).into_any_element(),
            SettingsTab::Plugin(PluginStub::Keymap) => {
                self.render_keymap_plugin_pane(cx).into_any_element()
            }
            SettingsTab::Plugin(PluginStub::AlwaysOnTop) => {
                self.render_ontop_plugin_pane(cx).into_any_element()
            }
            SettingsTab::Plugin(PluginStub::Clipboard) => {
                self.render_clipboard_plugin_pane(cx).into_any_element()
            }
            SettingsTab::Plugin(PluginStub::Screenshot) => {
                self.render_screenshot_plugin_pane(cx).into_any_element()
            }
            SettingsTab::ExternalPluginsManager => self
                .render_external_plugins_manager_pane(cx)
                .into_any_element(),
            SettingsTab::ExternalPlugin(plugin_id) => {
                let id = plugin_id.clone();
                self.render_external_plugin_detail_pane(&id, cx)
                    .into_any_element()
            }
        };

        let modal_overlay = self
            .keymap_modal
            .as_ref()
            .map(|modal| self.render_keymap_modal(modal, cx).into_any_element());

        div()
            .id("settings-root")
            .relative()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::panel_bg())
            .text_color(theme::text_primary())
            .child(self.render_titlebar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .p(px(16.0))
                            .gap(px(10.0))
                            .child(right_content),
                    ),
            )
            .when_some(modal_overlay, |el, overlay| el.child(overlay))
    }
}

fn index_stat_card(label: &'static str, value: &str, emerald: bool) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(2.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(7.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .child(
            div()
                .text_size(px(10.0))
                .text_color(theme::text_muted())
                .truncate()
                .child(label),
        )
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if emerald {
                    theme::accent_emerald()
                } else {
                    theme::text_primary()
                })
                .truncate()
                .child(SharedString::from(value.to_string())),
        )
}

fn render_toggle_switch(
    id: impl Into<gpui::ElementId>,
    checked: bool,
    emerald: bool,
) -> gpui::Stateful<gpui::Div> {
    let track_bg = if checked {
        if emerald {
            theme::accent_emerald()
        } else {
            theme::accent_blue()
        }
    } else {
        theme::keycap_bg()
    };

    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .w(px(36.0))
        .h(px(20.0))
        .px(px(2.0))
        .rounded_full()
        .bg(track_bg)
        .border_1()
        .border_color(if checked {
            gpui::transparent_black()
        } else {
            theme::border_subtle()
        })
        .cursor_pointer()
        .when(checked, |el| el.justify_end())
        .when(!checked, |el| el.justify_start())
        .child(
            div()
                .size(px(14.0))
                .rounded_full()
                .bg(rgb(0xFFFFFF))
                .when(!checked, |el| {
                    el.border_1().border_color(gpui::rgba(0x00000018))
                }),
        )
}

fn keycap_badge(text: &str, accent: bool) -> impl IntoElement {
    div()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(5.0))
        .border_1()
        .when(accent, |el| {
            el.bg(theme::pill_blue_bg())
                .border_color(theme::border_accent())
                .text_color(theme::accent_blue())
        })
        .when(!accent, |el| {
            el.bg(theme::keycap_bg())
                .border_color(theme::border_subtle())
                .text_color(theme::text_primary())
        })
        .font_family("Consolas")
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .flex_shrink_0()
        .child(SharedString::from(text.to_string()))
}

fn inline_input_box(
    id: &'static str,
    placeholder: &'static str,
    value: &str,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    let is_empty = value.is_empty();
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .flex_1()
        .min_w_0()
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .bg(theme::terminal_bg())
        .border_1()
        .border_color(if active {
            theme::accent_blue()
        } else {
            theme::border_subtle()
        })
        .cursor_text()
        .text_size(px(11.5))
        .text_color(if is_empty {
            theme::text_muted()
        } else {
            theme::text_primary()
        })
        .truncate()
        .child(SharedString::from(if is_empty {
            if active { "|".to_string() } else { placeholder.to_string() }
        } else if active {
            format!("{value}|")
        } else {
            value.to_string()
        }))
}

fn modifier_is_set(mods: KeyModifiers, mod_vk: u16) -> bool {
    match mod_vk {
        VK_LCONTROL => matches!(mods.ctrl, Some(ModifierSide::Left | ModifierSide::Any)),
        VK_RCONTROL => mods.ctrl == Some(ModifierSide::Right),
        VK_LSHIFT => matches!(mods.shift, Some(ModifierSide::Left | ModifierSide::Any)),
        VK_RSHIFT => mods.shift == Some(ModifierSide::Right),
        VK_LMENU => matches!(mods.alt, Some(ModifierSide::Left | ModifierSide::Any)),
        VK_RMENU => mods.alt == Some(ModifierSide::Right),
        VK_LWIN => matches!(mods.win, Some(ModifierSide::Left | ModifierSide::Any)),
        VK_RWIN => mods.win == Some(ModifierSide::Right),
        _ => false,
    }
}

fn apply_vk_to_modifiers(mods: &mut KeyModifiers, mod_vk: u16, enabled: bool) {
    match mod_vk {
        VK_LCONTROL => mods.ctrl = enabled.then_some(ModifierSide::Left),
        VK_RCONTROL => mods.ctrl = enabled.then_some(ModifierSide::Right),
        VK_LSHIFT => mods.shift = enabled.then_some(ModifierSide::Left),
        VK_RSHIFT => mods.shift = enabled.then_some(ModifierSide::Right),
        VK_LMENU => mods.alt = enabled.then_some(ModifierSide::Left),
        VK_RMENU => mods.alt = enabled.then_some(ModifierSide::Right),
        VK_LWIN => mods.win = enabled.then_some(ModifierSide::Left),
        VK_RWIN => mods.win = enabled.then_some(ModifierSide::Right),
        _ => {}
    }
}

fn first_modifier_vk(mods: KeyModifiers) -> Option<u16> {
    if let Some(side) = mods.ctrl {
        return Some(match side {
            ModifierSide::Right => VK_RCONTROL,
            ModifierSide::Left | ModifierSide::Any => VK_LCONTROL,
        });
    }
    if let Some(side) = mods.alt {
        return Some(match side {
            ModifierSide::Right => VK_RMENU,
            ModifierSide::Left | ModifierSide::Any => VK_LMENU,
        });
    }
    if let Some(side) = mods.shift {
        return Some(match side {
            ModifierSide::Right => VK_RSHIFT,
            ModifierSide::Left | ModifierSide::Any => VK_LSHIFT,
        });
    }
    if let Some(side) = mods.win {
        return Some(match side {
            ModifierSide::Right => VK_RWIN,
            ModifierSide::Left | ModifierSide::Any => VK_LWIN,
        });
    }
    None
}

fn format_screenshot_history_time(created_ms: u64) -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = now_ms.saturating_sub(created_ms) / 1000;
    if secs < 60 {
        "刚刚".into()
    } else if secs < 3600 {
        format!("{}分钟前", secs / 60)
    } else if secs < 86_400 {
        format!("{}小时前", secs / 3600)
    } else {
        format!("{}天前", secs / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_conflict_detection_handles_case_whitespace_sides_and_empty() {
        // All 10 slots with distinct hotkeys have zero conflicts
        let unique_bindings = [
            (GlobalHotkeySlot::MainPanel, "Alt+Space"),
            (GlobalHotkeySlot::OntopToggle, "Win+Ctrl+T"),
            (GlobalHotkeySlot::ClipboardOpen, "Alt+V"),
            (GlobalHotkeySlot::ScreenshotCapture, "Alt+A"),
            (GlobalHotkeySlot::ScreenshotPin, "Alt+S"),
            (GlobalHotkeySlot::ScreenshotOcr, "Alt+O"),
            (GlobalHotkeySlot::ScreenshotScroll, "Alt+L"),
            (GlobalHotkeySlot::ScreenshotRepeatLast, "Alt+R"),
            (GlobalHotkeySlot::ScreenshotRecord, "Ctrl+Shift+V"),
            (GlobalHotkeySlot::ScreenshotCanvas, "Alt+D"),
        ];
        assert!(detect_hotkey_conflicts(&unique_bindings).is_empty());

        // Case-insensitive + modifier-order + left/right normalized collision (including record/canvas)
        let colliding = [
            (GlobalHotkeySlot::MainPanel, "Alt+Space"),
            (GlobalHotkeySlot::OntopToggle, "alt + space"),
            (GlobalHotkeySlot::ClipboardOpen, "Ctrl+Shift+A"),
            (
                GlobalHotkeySlot::ScreenshotCapture,
                "Shift (Left) + Ctrl (Right) + a",
            ),
            (GlobalHotkeySlot::ScreenshotPin, ""),
            (GlobalHotkeySlot::ScreenshotOcr, "   "),
            (GlobalHotkeySlot::ScreenshotScroll, "Alt+L"),
            (GlobalHotkeySlot::ScreenshotRepeatLast, "Alt+R"),
            (GlobalHotkeySlot::ScreenshotRecord, "Alt+V"),
            (GlobalHotkeySlot::ScreenshotCanvas, "alt + v"),
        ];
        let conflicts = detect_hotkey_conflicts(&colliding);
        assert!(conflicts.contains(&GlobalHotkeySlot::MainPanel));
        assert!(conflicts.contains(&GlobalHotkeySlot::OntopToggle));
        assert!(conflicts.contains(&GlobalHotkeySlot::ClipboardOpen));
        assert!(conflicts.contains(&GlobalHotkeySlot::ScreenshotCapture));
        assert!(conflicts.contains(&GlobalHotkeySlot::ScreenshotRecord));
        assert!(conflicts.contains(&GlobalHotkeySlot::ScreenshotCanvas));
        // Empty / unbound slots never conflict with each other
        assert!(!conflicts.contains(&GlobalHotkeySlot::ScreenshotPin));
        assert!(!conflicts.contains(&GlobalHotkeySlot::ScreenshotOcr));
        assert!(!conflicts.contains(&GlobalHotkeySlot::ScreenshotScroll));
        assert!(!conflicts.contains(&GlobalHotkeySlot::ScreenshotRepeatLast));
        assert_eq!(conflicts.len(), 6);
    }
}
