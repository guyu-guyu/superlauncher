//! Main ZTools-style search panel (Artboard 01 & Artboard 05 left in `docs/prototype-preview.png`).

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseButton, Pixels, Point, ScrollHandle, SharedString,
    UTF16Selection, Window, canvas, div, img, point, prelude::*, px, rgb, rgba, size,
};
use sl_agent_monitor::{AgentMonitor, unix_now_secs};
use sl_core::{AppConfig, SearchEngine, SearchOutput, TextInputState, UsageStore, WidgetStore};
use sl_platform_win::launcher::{
    allow_any_foreground, launch_app, open_file, reveal_in_explorer, try_focus_running_app,
};
#[cfg(feature = "dev-logging")]
use sl_platform_win::memory::current_working_set_mb;
use sl_platform_win::memory::trim_working_set;
use sl_platform_win::window::{begin_window_drag, hide_window};
use sl_plugin_clipboard::PLUGIN_ID_CLIPBOARD;
use sl_plugin_host::PluginHost;
use sl_plugin_keymap::PLUGIN_ID_KEYMAP;
use sl_plugin_ontop::PLUGIN_ID_ONTOP;
use sl_plugin_screenshot::PLUGIN_ID_SCREENSHOT;
use sl_protocol::{
    AgentSession, AgentState, SearchAction, SearchItem, SearchItemKind, WasmActionResult,
    WidgetCard, WidgetKind, WidgetStatus,
};
use sl_search_file::{FilePreview, FileSearchResult, FileSearchService, SearchResponse};
use sl_terminal::{
    ParsedShellQuery, SessionState, SessionSummary, ShellHistoryEntry, ShellKind, TerminalManager,
    format_duration_compact, format_relative_time, parse_shell_body,
};

use crate::file_search_view::{
    FILE_SEARCH_HEIGHT, render_file_action_menu, render_file_list, render_file_search_footer,
    render_file_search_header, render_preview_pane,
};
use crate::icons::{IconName, icon};
use crate::settings_view::{PluginStub, SettingsTab};
use crate::theme;

/// Fixed main panel width per design spec.
pub const PANEL_WIDTH: f32 = 760.0;
const COLLAPSED_RECENT_COUNT: usize = 8;
const EXPANDED_RECENT_MAX: usize = 24;
const MAX_VISIBLE_RECENT_COMMANDS: usize = 6;
const MAX_INLINE_OUTPUT_LINES: usize = 9;

/// Commands emitted from UI views to the main GPUI coordinator loop so window
/// creation/focus happens cleanly outside any `App` borrow.
#[derive(Debug, Clone)]
pub enum AppCommand {
    OpenTerminal {
        session_id: Option<String>,
    },
    OpenClipboard,
    OpenSettings,
    OpenSettingsTab(SettingsTab),
    ConfigUpdated(AppConfig),
    ExternalPluginsChanged,
    FocusAgentWindow {
        id: String,
        hwnd: Option<isize>,
        pid: Option<u32>,
        window_title: Option<String>,
        dismiss_after_focus: bool,
    },
    QuitApp,
}

/// Unified in-place panel state machine (never spawns a separate window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelMode {
    Normal,
    Shell,
    FileSearch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveSection {
    Primary,
    Recommendations,
    Widgets,
}

pub struct LauncherView {
    focus_handle: FocusHandle,
    config: AppConfig,
    config_path: PathBuf,
    engine: SearchEngine,
    usage: UsageStore,
    usage_path: PathBuf,
    widgets: WidgetStore,
    terminal_mgr: Arc<TerminalManager>,
    agent_monitor: Option<Arc<AgentMonitor>>,
    file_search: Arc<FileSearchService>,
    plugin_host: Arc<PluginHost>,
    app_cmd_tx: flume::Sender<AppCommand>,

    mode: PanelMode,
    query: TextInputState,
    shell_input: TextInputState,
    search_output: SearchOutput,
    expanded_recent: bool,
    active_section: ActiveSection,
    selected_index: usize,
    /// Active action button index inside the currently selected custom widget card.
    widget_action_index: usize,
    /// Navigation index in Shell command mode: `0` = permanent "进入终端面板", `1..` = recent commands.
    shell_nav_index: usize,
    /// Original user-typed shell input preserved while navigating history with Up/Down
    /// so the history filter stays stable while `shell_input` mirrors the selected item.
    shell_filter_query: Option<String>,

    // In-place File Search state (Artboard 06)
    file_query: TextInputState,
    file_scope_dir: Option<PathBuf>,
    file_results: Vec<FileSearchResult>,
    file_selected_index: usize,
    file_action_menu_open: bool,
    file_action_selected_index: usize,
    file_list_scroll: ScrollHandle,
    file_search_gen: u64,
    file_preview_open: bool,
    file_preview: Option<FilePreview>,
    file_preview_loading: bool,
    file_preview_sheet: usize,
    file_preview_gen: u64,

    active_agents: Vec<AgentSession>,
    active_shells: Vec<SessionSummary>,
    /// Unread completed commands (within 5 min) + entries pinned during the current open panel session.
    completed_widgets: Vec<ShellHistoryEntry>,
    /// Completed entry IDs viewed during this open panel session so they stay visible until panel closes.
    session_pinned_completed_ids: Vec<String>,
    /// Currently expanded history entry ID for inline read-only plain-text output viewing.
    expanded_output_id: Option<String>,
    /// Entry ID whose output was most recently copied to clipboard.
    copied_output_id: Option<String>,
    status_toast: Option<String>,

    hwnd: Option<isize>,
    visible: Arc<AtomicBool>,
    hide_generation: Arc<AtomicU64>,
    last_shown_at: Instant,
}

impl LauncherView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: AppConfig,
        config_path: PathBuf,
        engine: SearchEngine,
        usage: UsageStore,
        usage_path: PathBuf,
        terminal_mgr: Arc<TerminalManager>,
        agent_monitor: Option<Arc<AgentMonitor>>,
        file_search: Arc<FileSearchService>,
        plugin_host: Arc<PluginHost>,
        app_cmd_tx: flume::Sender<AppCommand>,
        hwnd: Option<isize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let preview_open = config.file_search_preview_open;
        let search_output = engine.search_with_prefixes(
            "",
            &usage,
            &config.shell_prefix,
            &config.file_search_prefix,
        );

        // Auto-hide when the launcher window loses focus (with 200ms show debounce).
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active()
                && this.visible.load(Ordering::SeqCst)
                && this.last_shown_at.elapsed() > Duration::from_millis(200)
            {
                dev_trace!("Main panel lost focus -> auto-hiding");
                this.hide_panel(window, cx);
            }
        })
        .detach();

        let mut view = Self {
            focus_handle: cx.focus_handle(),
            config,
            config_path,
            engine,
            usage,
            usage_path,
            widgets: WidgetStore::new(),
            terminal_mgr,
            agent_monitor,
            file_search,
            plugin_host,
            app_cmd_tx,
            mode: PanelMode::Normal,
            query: TextInputState::new(),
            shell_input: TextInputState::new(),
            search_output,
            expanded_recent: false,
            active_section: ActiveSection::Primary,
            selected_index: 0,
            widget_action_index: 0,
            shell_nav_index: 0,
            shell_filter_query: None,
            file_query: TextInputState::new(),
            file_scope_dir: None,
            file_results: Vec::new(),
            file_selected_index: 0,
            file_action_menu_open: false,
            file_action_selected_index: 0,
            file_list_scroll: ScrollHandle::new(),
            file_search_gen: 0,
            file_preview_open: preview_open,
            file_preview: None,
            file_preview_loading: false,
            file_preview_sheet: 0,
            file_preview_gen: 0,
            active_agents: Vec::new(),
            active_shells: Vec::new(),
            completed_widgets: Vec::new(),
            session_pinned_completed_ids: Vec::new(),
            expanded_output_id: None,
            copied_output_id: None,
            status_toast: None,
            hwnd,
            visible: Arc::new(AtomicBool::new(false)),
            hide_generation: Arc::new(AtomicU64::new(0)),
            last_shown_at: Instant::now(),
        };
        view.refresh_agent_widget_state();
        view.refresh_shell_widget_state();
        view.refresh_external_plugin_widgets();
        view.sync_window_height(window);
        view
    }

    /// Apply asynchronously extracted native app icon paths and re-render.
    pub fn apply_icon_updates(&mut self, updates: Vec<(String, PathBuf)>, cx: &mut Context<Self>) {
        if self.engine.update_icon_paths(&updates) {
            self.refresh_search();
            cx.notify();
        }
    }

    /// Hot-reload updated configuration (e.g. custom `shell_prefix` / `file_search_prefix`) from Settings.
    pub fn apply_config_update(&mut self, config: AppConfig, cx: &mut Context<Self>) {
        dev_log!(
            "Hot-reloading launcher config: shell_prefix={:?}, file_search_prefix={:?}, preview_open={}",
            config.shell_prefix,
            config.file_search_prefix,
            config.file_search_preview_open
        );
        self.file_preview_open = config.file_search_preview_open;
        self.config = config;
        if self.mode == PanelMode::Normal {
            self.refresh_search();
        }
        cx.notify();
    }

    /// Called when the background file index finishes initial scan or receives incremental updates.
    pub fn on_file_index_updated(&mut self, cx: &mut Context<Self>) {
        if self.mode == PanelMode::FileSearch {
            self.run_file_search(cx);
            cx.notify();
        }
    }

    pub fn start_drag_window(&self) {
        if let Some(hwnd) = self.hwnd {
            dev_trace!("Dragging main launcher panel");
            begin_window_drag(hwnd);
        }
    }

    pub fn open_settings_from_footer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_panel(window, cx);
        let _ = self.app_cmd_tx.send(AppCommand::OpenSettings);
    }

    fn enter_shell_mode(
        &mut self,
        initial_query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        dev_log!("Switching main panel in-place to PanelMode::Shell");
        self.mode = PanelMode::Shell;
        self.query.clear();
        self.shell_input.set_text(initial_query);
        self.shell_nav_index = 0;
        self.shell_filter_query = None;
        self.status_toast = None;
        self.refresh_search();
        self.sync_window_height(window);
        cx.notify();
    }

    fn enter_file_search_mode(
        &mut self,
        initial_query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        dev_log!(
            "Switching main panel in-place to PanelMode::FileSearch (query={:?}, preview_open={})",
            initial_query,
            self.file_preview_open
        );
        self.mode = PanelMode::FileSearch;
        self.query.clear();
        self.shell_input.clear();
        self.file_query.set_text(initial_query);
        self.file_scope_dir = None;
        self.file_selected_index = 0;
        // Preserve persisted `file_preview_open` state across entries
        self.file_preview = None;
        self.file_preview_sheet = 0;
        self.status_toast = None;
        self.run_file_search(cx);
        self.file_list_scroll.scroll_to_item(0);
        self.sync_window_height(window);
        cx.notify();
    }

    fn exit_to_normal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        dev_log!("Returning main panel in-place to PanelMode::Normal");
        self.mode = PanelMode::Normal;
        self.query.clear();
        self.shell_input.clear();
        self.shell_nav_index = 0;
        self.shell_filter_query = None;
        self.file_query.clear();
        self.file_scope_dir = None;
        self.file_results.clear();
        self.file_selected_index = 0;
        self.file_preview = None;
        self.file_preview_loading = false;
        self.file_preview_sheet = 0;
        self.expanded_output_id = None;
        self.status_toast = None;
        self.refresh_search();
        self.sync_window_height(window);
        cx.notify();
    }

    fn run_file_search(&mut self, _cx: &mut Context<Self>) {
        // Non-blocking (< 1 µs): UI thread immediately repaints typed characters & cursor at 120fps.
        self.file_search_gen = self.file_search.submit_search(
            self.file_query.as_str().to_string(),
            self.file_scope_dir.clone(),
            80,
        );
    }

    /// Receive completed async file search results from the background SIMD worker.
    pub fn apply_file_search_response(
        &mut self,
        resp: SearchResponse,
        cx: &mut Context<Self>,
    ) {
        if self.mode != PanelMode::FileSearch || resp.generation != self.file_search_gen {
            return;
        }
        dev_log!(
            "File search '{}' -> {} hits in {:.2} ms",
            resp.query,
            resp.results.len(),
            resp.elapsed_us as f64 / 1000.0
        );
        self.file_results = resp.results;
        if self.file_results.is_empty() {
            self.file_selected_index = 0;
            self.file_preview = None;
            self.file_preview_loading = false;
        } else {
            self.file_selected_index = self.file_selected_index.min(self.file_results.len() - 1);
            self.file_preview_sheet = 0;
            self.file_list_scroll.scroll_to_item(self.file_selected_index);
            if self.file_preview_open {
                self.trigger_preview_load(cx);
            }
        }
        cx.notify();
    }

    fn trigger_preview_load(&mut self, cx: &mut Context<Self>) {
        if !self.file_preview_open {
            return;
        }
        let Some(selected) = self.file_results.get(self.file_selected_index) else {
            self.file_preview = None;
            self.file_preview_loading = false;
            return;
        };
        let path = selected.path.clone();
        let sheet = self.file_preview_sheet;
        self.file_preview_gen = self.file_preview_gen.wrapping_add(1);
        let preview_gen = self.file_preview_gen;
        self.file_preview_loading = true;
        let svc = Arc::clone(&self.file_search);

        cx.spawn(async move |this, cx| {
            // Brief 35ms debounce prevents opening intermediate files/Excels during rapid Up/Down or typing
            cx.background_executor()
                .timer(Duration::from_millis(35))
                .await;
            let still_valid = this
                .read_with(cx, |view, _| {
                    view.file_preview_gen == preview_gen && view.mode == PanelMode::FileSearch
                })
                .unwrap_or(false);
            if !still_valid {
                return;
            }
            let preview = cx
                .background_executor()
                .spawn(async move { svc.load_preview(&path, sheet) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.file_preview_gen == preview_gen && view.mode == PanelMode::FileSearch {
                    view.file_preview = Some(preview);
                    view.file_preview_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn select_file_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.file_results.len() {
            self.file_selected_index = idx;
            self.file_action_menu_open = false;
            self.file_preview_sheet = 0;
            self.file_list_scroll.scroll_to_item(idx);
            if self.file_preview_open {
                self.trigger_preview_load(cx);
            }
            cx.notify();
        }
    }

    pub fn open_file_action_menu(&mut self, cx: &mut Context<Self>) {
        if self.file_results.get(self.file_selected_index).is_some() {
            self.file_action_menu_open = true;
            self.file_action_selected_index = 0;
            cx.notify();
        }
    }

    pub fn close_file_action_menu(&mut self, cx: &mut Context<Self>) {
        if self.file_action_menu_open {
            self.file_action_menu_open = false;
            cx.notify();
        }
    }

    pub fn execute_file_action(
        &mut self,
        action_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file_action_menu_open = false;
        let Some(item) = self.file_results.get(self.file_selected_index).cloned() else {
            cx.notify();
            return;
        };
        match action_idx {
            0 => {
                // 打开文件所在位置
                self.open_selected_file(true, window, cx);
            }
            1 => {
                // 复制文件路径
                let path_str = item.path.to_string_lossy().to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(path_str));
                self.status_toast = Some("已复制文件路径".into());
                cx.notify();
            }
            _ => {
                cx.notify();
            }
        }
    }

    pub fn select_excel_sheet(&mut self, sheet_idx: usize, cx: &mut Context<Self>) {
        if self.file_preview_sheet != sheet_idx {
            self.file_preview_sheet = sheet_idx;
            self.trigger_preview_load(cx);
            cx.notify();
        }
    }

    pub fn toggle_file_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_preview_open = !self.file_preview_open;
        self.config.file_search_preview_open = self.file_preview_open;
        if let Err(err) = self.config.save(&self.config_path) {
            log::warn!("Failed to persist file_search_preview_open: {err}");
        }
        let _ = self
            .app_cmd_tx
            .send(AppCommand::ConfigUpdated(self.config.clone()));
        if self.file_preview_open {
            self.trigger_preview_load(cx);
        } else {
            self.file_preview_loading = false;
        }
        self.sync_window_height(window);
        cx.notify();
    }

    pub fn clear_file_scope(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.file_scope_dir.take().is_some() {
            self.file_selected_index = 0;
            self.run_file_search(cx);
            cx.notify();
        }
    }

    pub fn handle_file_search_clear_or_exit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.file_query.is_empty() {
            self.file_query.clear();
            self.file_selected_index = 0;
            self.run_file_search(cx);
            cx.notify();
        } else if self.file_scope_dir.is_some() {
            self.clear_file_scope(window, cx);
        } else {
            self.exit_to_normal_mode(window, cx);
        }
    }

    pub fn open_selected_file(
        &mut self,
        in_explorer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.file_results.get(self.file_selected_index).cloned() else {
            return;
        };
        let res = if in_explorer {
            dev_log!("Revealing in Explorer: {}", item.path.display());
            reveal_in_explorer(&item.path)
        } else {
            dev_log!("Opening file/folder: {}", item.path.display());
            open_file(&item.path)
        };
        match res {
            Ok(()) => self.hide_panel(window, cx),
            Err(err) => {
                log::warn!("File action failed for '{}': {err}", item.path.display());
                self.status_toast = Some(format!("打开失败: {err}"));
                cx.notify();
            }
        }
    }

    /// Rebuild `active_shells`, `completed_widgets` (5-min unread + current-session pinned),
    /// and mirror them into `self.widgets`.
    fn refresh_shell_widget_state(&mut self) {
        let active = self.terminal_mgr.active_sessions();

        // Remove stale shell:* cards
        let stale_ids: Vec<String> = self
            .widgets
            .sorted_cards()
            .into_iter()
            .filter(|c| matches!(c.kind, WidgetKind::ShellProcess { .. }))
            .map(|c| c.id)
            .collect();
        for id in stale_ids {
            self.widgets.remove(&id);
        }

        for sess in &active {
            self.widgets.upsert(sess.to_widget_card());
        }

        // Collect 5-min unread completed commands + any pinned for current open session
        let mut completed: Vec<ShellHistoryEntry> = self.terminal_mgr.recent_unread_completed();
        for pinned_id in &self.session_pinned_completed_ids {
            if !completed.iter().any(|e| &e.id == pinned_id) {
                if let Some(entry) = self.terminal_mgr.history_entry(pinned_id) {
                    completed.push(entry);
                }
            }
        }
        // Avoid duplicating a command that is actively running right now
        completed.retain(|entry| {
            !active
                .iter()
                .any(|s| s.command == entry.command && s.shell == entry.shell)
        });
        completed.truncate(3);

        for entry in &completed {
            let status = match entry.exit_code {
                Some(0) | None => WidgetStatus::Completed,
                Some(_) => WidgetStatus::Error,
            };
            self.widgets.upsert(WidgetCard {
                id: format!("shell:done:{}", entry.id),
                title: entry.command.clone(),
                subtitle: entry.output_summary.clone().unwrap_or_default(),
                badge: entry.last_duration_ms.map(format_duration_compact),
                status,
                elapsed_secs: 0,
                kind: WidgetKind::ShellProcess {
                    shell_name: entry.shell.badge().into(),
                    session_id: entry.id.clone(),
                    command: entry.command.clone(),
                },
            });
        }

        self.active_shells = active;
        self.completed_widgets = completed;
    }

    /// Rebuild `active_agents` from `AgentMonitor` and mirror them into `self.widgets`.
    fn refresh_agent_widget_state(&mut self) {
        let agents = self
            .agent_monitor
            .as_ref()
            .map(|m| m.active_sessions())
            .unwrap_or_default();

        let stale_ids: Vec<String> = self
            .widgets
            .sorted_cards()
            .into_iter()
            .filter(|c| matches!(c.kind, WidgetKind::AgentSession { .. }))
            .map(|c| c.id)
            .collect();
        for id in stale_ids {
            self.widgets.remove(&id);
        }

        let now = unix_now_secs();
        for sess in &agents {
            self.widgets.upsert(WidgetCard {
                id: format!("agent:{}", sess.id),
                title: sess.name.clone(),
                subtitle: format_agent_subtitle(&sess.project, &sess.summary, sess.state),
                badge: if sess.state == AgentState::Working {
                    Some(sess.formatted_elapsed(now))
                } else {
                    Some(sess.state.label_zh().to_string())
                },
                status: sess.state.to_widget_status(),
                elapsed_secs: sess.elapsed_secs(now),
                kind: WidgetKind::AgentSession {
                    project: sess.project.clone(),
                    pid: sess.pid,
                    hwnd: sess.hwnd,
                },
            });
        }

        self.active_agents = agents;
    }

    /// Synchronize AI Agent status cards and dynamically resize the panel.
    pub fn sync_agent_widgets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_agent_widget_state();
        self.sync_window_height(window);
        cx.notify();
    }

    fn focus_agent_session(
        &mut self,
        sess: AgentSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Keep agent cards persistent across focus jumps (even when Completed);
        // sessions are only removed via SessionEnd `--clear`, host process exit, or manual `×`.
        let dismiss_after_focus = false;
        dev_log!(
            "Clicking AI Agent card '{}' (state={}, pid={:?}, hwnd={:?}, dismiss={})",
            sess.id,
            sess.state.as_str(),
            sess.pid,
            sess.hwnd,
            dismiss_after_focus
        );
        let _ = self.app_cmd_tx.send(AppCommand::FocusAgentWindow {
            id: sess.id,
            hwnd: sess.hwnd,
            pid: sess.pid,
            window_title: sess.window_title,
            dismiss_after_focus,
        });
        self.hide_panel(window, cx);
    }

    fn dismiss_agent_session(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mon) = &self.agent_monitor {
            dev_log!("Manually dismissing AI Agent card '{}'", id);
            mon.remove_session(id);
            self.sync_agent_widgets(window, cx);
        }
    }

    /// Synchronize active & completed shell widgets and dynamically resize the panel.
    pub fn sync_shell_widgets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_shell_widget_state();
        self.sync_window_height(window);
        cx.notify();
    }

    /// Rebuild custom widget cards exported by enabled external WASM plugins (`sl_widgets`).
    fn refresh_external_plugin_widgets(&mut self) {
        let stale_ids: Vec<String> = self
            .widgets
            .sorted_cards()
            .into_iter()
            .filter(|c| matches!(c.kind, WidgetKind::Custom { .. }))
            .map(|c| c.id)
            .collect();
        for id in stale_ids {
            self.widgets.remove(&id);
        }

        for card in self.plugin_host.collect_external_widgets() {
            self.widgets.upsert(card);
        }
    }

    /// Synchronize external WASM plugin widgets and refresh search results after hot-reload/toggle.
    pub fn sync_external_plugin_widgets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_external_plugin_widgets();
        if self.mode == PanelMode::Normal {
            self.refresh_search();
        }
        self.sync_window_height(window);
        cx.notify();
    }

    /// Expose the custom widget store for M3+ integrations.
    #[allow(dead_code)]
    pub fn widgets_mut(&mut self) -> &mut WidgetStore {
        &mut self.widgets
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.hwnd
    }

    pub fn prepare_toggle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, Option<isize>) {
        if self.visible.load(Ordering::SeqCst) {
            self.hide_panel(window, cx);
            (false, self.hwnd)
        } else {
            (true, self.prepare_show(window, cx))
        }
    }

    pub fn prepare_show(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<isize> {
        dev_log!("Showing main launcher panel");
        self.visible.store(true, Ordering::SeqCst);
        self.last_shown_at = Instant::now();
        self.hide_generation.fetch_add(1, Ordering::SeqCst);
        self.status_toast = None;
        // Reset per-open-session pins so already-viewed or >5min completed cards don't reappear
        self.session_pinned_completed_ids.clear();
        self.expanded_output_id = None;
        self.copied_output_id = None;
        self.refresh_search();
        self.refresh_agent_widget_state();
        self.refresh_external_plugin_widgets();
        self.sync_shell_widgets(window, cx);
        self.hwnd
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        window.focus(&self.focus_handle, cx);
    }

    pub fn hide_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        dev_log!("Hiding main launcher panel");
        self.visible.store(false, Ordering::SeqCst);
        // Hide the native window immediately before resetting search/UI state so
        // the panel disappears with zero perceptible latency.
        if let Some(hwnd) = self.hwnd {
            hide_window(hwnd);
        }

        self.mode = PanelMode::Normal;
        self.query.clear();
        self.shell_input.clear();
        self.file_query.clear();
        self.file_scope_dir = None;
        self.file_results.clear();
        self.file_selected_index = 0;
        self.file_action_menu_open = false;
        self.file_action_selected_index = 0;
        self.file_preview = None;
        self.file_preview_loading = false;
        self.file_preview_sheet = 0;
        self.expanded_recent = false;
        self.active_section = ActiveSection::Primary;
        self.selected_index = 0;
        self.widget_action_index = 0;
        self.shell_nav_index = 0;
        self.shell_filter_query = None;
        self.session_pinned_completed_ids.clear();
        self.expanded_output_id = None;
        self.copied_output_id = None;
        self.status_toast = None;
        self.refresh_search();
        self.sync_window_height(window);

        let generation = self.hide_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let visible_flag = Arc::clone(&self.visible);
        let gen_counter = Arc::clone(&self.hide_generation);
        let delay = Duration::from_secs(self.config.idle_trim_secs.max(1));

        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(delay).await;
                if !visible_flag.load(Ordering::SeqCst)
                    && gen_counter.load(Ordering::SeqCst) == generation
                {
                    trim_working_set();
                    dev_log!(
                        "Idle memory trim complete; Working Set = {:.2} MiB",
                        current_working_set_mb()
                    );
                }
            })
            .detach();

        cx.notify();
    }

    fn parsed_shell_query(&self) -> Option<ParsedShellQuery> {
        if self.mode == PanelMode::Shell {
            Some(parse_shell_body(
                self.shell_input.as_str(),
                self.terminal_mgr.default_shell(),
            ))
        } else {
            None
        }
    }

    fn shell_history_items(&self, parsed: &ParsedShellQuery) -> Vec<ShellHistoryEntry> {
        let filter_parsed = self
            .shell_filter_query
            .as_deref()
            .map(|raw| parse_shell_body(raw, self.terminal_mgr.default_shell()));
        let query = filter_parsed
            .as_ref()
            .map(|p| p.command.as_str())
            .unwrap_or(parsed.command.as_str());
        self.terminal_mgr
            .recent_history(query, MAX_VISIBLE_RECENT_COMMANDS)
    }

    fn toggle_inline_output(
        &mut self,
        entry_id: String,
        pin_in_completed_slot: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.expanded_output_id.as_deref() == Some(entry_id.as_str()) {
            self.expanded_output_id = None;
            self.copied_output_id = None;
        } else {
            dev_log!("Expanding read-only output for history entry {}", entry_id);
            if pin_in_completed_slot && !self.session_pinned_completed_ids.contains(&entry_id) {
                self.session_pinned_completed_ids.push(entry_id.clone());
            }
            // Mark viewed so next time panel reopens it will not auto-show in Custom Widget Slot
            self.terminal_mgr.mark_history_viewed(&entry_id);
            self.expanded_output_id = Some(entry_id);
            self.copied_output_id = None;
        }
        self.refresh_shell_widget_state();
        self.sync_window_height(window);
        cx.notify();
    }

    fn copy_output_to_clipboard(
        &mut self,
        entry_id: &str,
        text: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_output_id = Some(entry_id.to_string());
        dev_trace!("Copied command output ({}) to clipboard", entry_id);
        cx.notify();
    }

    fn execute_shell_command(
        &mut self,
        command: String,
        shell: ShellKind,
        open_terminal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return;
        }

        dev_log!(
            "Executing '>' command (shell={}, open_terminal={}): {}",
            shell.badge(),
            open_terminal,
            trimmed
        );

        match self.terminal_mgr.spawn_command(trimmed, Some(shell), None) {
            Ok(session_id) => {
                self.mode = PanelMode::Normal;
                self.query.clear();
                self.shell_input.clear();
                self.shell_nav_index = 0;
                self.shell_filter_query = None;
                self.expanded_output_id = None;
                self.copied_output_id = None;
                self.status_toast = None;
                self.refresh_search();
                self.sync_shell_widgets(window, cx);

                if open_terminal {
                    let _ = self.app_cmd_tx.send(AppCommand::OpenTerminal {
                        session_id: Some(session_id),
                    });
                }
            }
            Err(err) => {
                log::error!("Failed to run shell command '{}': {err}", trimmed);
                self.status_toast = Some(format!("命令执行失败: {err}"));
                self.sync_window_height(window);
                cx.notify();
            }
        }
    }

    fn open_terminal_for_session(&self, session_id: Option<String>) {
        dev_log!("Requesting built-in terminal open for session {:?}", session_id);
        let _ = self
            .app_cmd_tx
            .send(AppCommand::OpenTerminal { session_id });
    }

    fn kill_shell_session(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        dev_log!("Terminating shell session {} from main panel widget", session_id);
        self.terminal_mgr.kill_session(session_id);
        self.sync_shell_widgets(window, cx);
    }

    fn visible_primary_len(&self) -> usize {
        if self.query.as_str().trim().is_empty() {
            let cap = if self.expanded_recent {
                EXPANDED_RECENT_MAX
            } else {
                COLLAPSED_RECENT_COUNT
            };
            self.search_output.primary.len().min(cap)
        } else {
            self.search_output.primary.len().min(16)
        }
    }

    fn visible_recommendations_len(&self) -> usize {
        if self.query.as_str().trim().is_empty() {
            0
        } else {
            self.search_output.recommendations.len()
        }
    }

    fn refresh_search(&mut self) {
        if self.mode == PanelMode::Shell {
            let parsed = parse_shell_body(self.shell_input.as_str(), self.terminal_mgr.default_shell());
            let total_nav = 1 + self.shell_history_items(&parsed).len();
            self.shell_nav_index = self.shell_nav_index.min(total_nav.saturating_sub(1));
            self.status_toast = None;
            return;
        }
        if self.mode == PanelMode::FileSearch {
            return;
        }

        self.search_output = self.engine.search_with_prefixes(
            self.query.as_str(),
            &self.usage,
            &self.config.shell_prefix,
            &self.config.file_search_prefix,
        );
        if !self.query.as_str().trim().is_empty() {
            let plugin_items = self.plugin_host.search(self.query.as_str());
            if !plugin_items.is_empty() {
                self.search_output.primary.extend(plugin_items);
                self.search_output.primary.sort_by(|a, b| {
                    b.score
                        .cmp(&a.score)
                        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                });
                self.search_output.primary.truncate(16);
            }
        }
        self.status_toast = None;

        let primary_len = self.visible_primary_len();
        let rec_len = self.visible_recommendations_len();

        if primary_len > 0 {
            self.active_section = ActiveSection::Primary;
            self.selected_index = self.selected_index.min(primary_len - 1);
        } else if rec_len > 0 {
            self.active_section = ActiveSection::Recommendations;
            self.selected_index = self.selected_index.min(rec_len - 1);
        } else {
            self.active_section = ActiveSection::Primary;
            self.selected_index = 0;
        }
    }

    fn expanded_output_extra_height(&self) -> f32 {
        let Some(id) = self.expanded_output_id.as_deref() else {
            return 0.0;
        };
        let Some(entry) = self.terminal_mgr.history_entry(id) else {
            return 0.0;
        };
        let lines = entry
            .output_text
            .as_deref()
            .unwrap_or("")
            .lines()
            .count()
            .clamp(1, MAX_INLINE_OUTPUT_LINES);
        32.0 + (lines as f32) * 16.5 + 18.0
    }

    fn compute_desired_height(&self) -> f32 {
        // Search bar (62px)
        let mut h = 64.0_f32;

        if let Some(parsed) = self.parsed_shell_query() {
            let hist_count = self.shell_history_items(&parsed).len();
            // Permanent "进入终端面板" row (46px) + "最近命令" header (28px)
            h += 54.0 + 28.0;
            h += if hist_count == 0 {
                44.0
            } else {
                (hist_count as f32) * 38.0 + 8.0
            };

            // Inline output drawer in `>` mode (when viewing a recent command or completed card)
            let expanded_in_completed = self.expanded_output_id.as_deref().is_some_and(|id| {
                self.completed_widgets.iter().any(|c| c.id == id)
            });
            if self.expanded_output_id.is_some() && !expanded_in_completed {
                h += self.expanded_output_extra_height() + 36.0;
            }

            if !self.active_shells.is_empty() || !self.completed_widgets.is_empty() {
                let active_shown = self.active_shells.len().min(2);
                let done_shown = self.completed_widgets.len().min(2);
                h += 28.0 + ((active_shown + done_shown) as f32) * 52.0 + 12.0;
                if expanded_in_completed {
                    h += self.expanded_output_extra_height();
                }
            } else {
                h += 12.0;
            }
        } else {
            let cols = self.config.grid_columns.max(1);
            if self.query.as_str().trim().is_empty() {
                let count = self.visible_primary_len().max(1);
                let rows = count.div_ceil(cols);
                h += 28.0 + (rows as f32) * 88.0 + 18.0;
            } else {
                let p_count = self.visible_primary_len();
                if p_count > 0 {
                    let rows = p_count.div_ceil(cols);
                    h += 24.0 + (rows as f32) * 88.0 + 8.0;
                }
                let r_count = self.visible_recommendations_len();
                if r_count > 0 {
                    let rows = r_count.div_ceil(cols);
                    h += 28.0 + (rows as f32) * 88.0 + 16.0;
                }
            }

            // Custom Widget Slot: strictly 0px when empty, expands smoothly when active/completed.
            if !self.widgets.is_empty() {
                let agent_rows = self.active_agents.len().min(6).div_ceil(2);
                let shell_rows =
                    self.active_shells.len().min(2) + self.completed_widgets.len().min(2);
                let custom_rows = self
                    .widgets
                    .sorted_cards()
                    .into_iter()
                    .filter(|c| matches!(c.kind, WidgetKind::Custom { .. }))
                    .count()
                    .min(2);
                h += 14.0
                    + (agent_rows as f32) * 62.0
                    + (shell_rows as f32) * 52.0
                    + (custom_rows as f32) * 54.0;
                if self.expanded_output_id.is_some() {
                    h += self.expanded_output_extra_height();
                }
            }
        }

        if self.status_toast.is_some() {
            h += 36.0;
        }

        h.clamp(168.0, 660.0)
    }

    fn compute_desired_size(&self) -> (f32, f32) {
        if self.mode == PanelMode::FileSearch {
            return (PANEL_WIDTH, FILE_SEARCH_HEIGHT);
        }
        (PANEL_WIDTH, self.compute_desired_height())
    }

    fn sync_window_height(&self, window: &mut Window) {
        let (_, desired_h) = self.compute_desired_size();
        let current = window.bounds().size;
        if (f32::from(current.width) - PANEL_WIDTH).abs() > 2.0
            || (f32::from(current.height) - desired_h).abs() > 2.0
        {
            window.resize(size(px(PANEL_WIDTH), px(desired_h)));
        }
    }

    fn active_input(&self) -> &TextInputState {
        match self.mode {
            PanelMode::Normal => &self.query,
            PanelMode::Shell => &self.shell_input,
            PanelMode::FileSearch => &self.file_query,
        }
    }

    fn active_input_mut(&mut self) -> &mut TextInputState {
        match self.mode {
            PanelMode::Normal => &mut self.query,
            PanelMode::Shell => &mut self.shell_input,
            PanelMode::FileSearch => &mut self.file_query,
        }
    }

    fn after_active_input_edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            PanelMode::Normal => {
                if self.query.is_composing() {
                    self.refresh_search();
                    self.sync_window_height(window);
                    cx.notify();
                } else {
                    self.check_prefix_mode_transition(window, cx);
                }
            }
            PanelMode::Shell => {
                self.shell_filter_query = None;
                self.shell_nav_index = 0;
                self.refresh_search();
                self.sync_window_height(window);
                cx.notify();
            }
            PanelMode::FileSearch => {
                self.file_selected_index = 0;
                self.run_file_search(cx);
                cx.notify();
            }
        }
    }

    fn navigable_widget_counts(&self) -> (usize, usize, usize) {
        (
            self.active_agents.len().min(6),
            self.active_shells.len().min(2),
            self.completed_widgets.len().min(2),
        )
    }

    fn navigable_widget_total(&self) -> usize {
        let (a, s, c) = self.navigable_widget_counts();
        a + s + c
    }

    fn widget_action_count(&self, widget_idx: usize) -> usize {
        let (a, s, c) = self.navigable_widget_counts();
        if widget_idx < a {
            // Agent card: 0 = 打开面板, 1 = 关闭
            2
        } else if widget_idx < a + s {
            // Active shell bar: 0 = 打开终端, 1 = 自动关闭开关, 2 = 终止进程
            3
        } else if widget_idx < a + s + c {
            let entry = &self.completed_widgets[widget_idx - a - s];
            let is_expanded = self.expanded_output_id.as_deref() == Some(entry.id.as_str());
            if is_expanded { 2 } else { 1 }
        } else {
            1
        }
    }

    fn clamp_widget_selection(&mut self) {
        if self.active_section != ActiveSection::Widgets {
            return;
        }
        let total = self.navigable_widget_total();
        if total == 0 {
            self.active_section = ActiveSection::Primary;
            self.selected_index = 0;
            self.widget_action_index = 0;
            return;
        }
        if self.selected_index >= total {
            self.selected_index = total - 1;
        }
        let action_count = self.widget_action_count(self.selected_index).max(1);
        if self.widget_action_index >= action_count {
            self.widget_action_index = action_count - 1;
        }
    }

    fn activate_selected_widget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clamp_widget_selection();
        if self.active_section != ActiveSection::Widgets {
            return;
        }
        let (a, s, c) = self.navigable_widget_counts();
        let idx = self.selected_index;
        let act = self.widget_action_index;

        if idx < a {
            let sess = self.active_agents[idx].clone();
            match act {
                0 => self.focus_agent_session(sess, window, cx),
                _ => {
                    self.dismiss_agent_session(&sess.id, window, cx);
                    self.clamp_widget_selection();
                }
            }
        } else if idx < a + s {
            let sess = self.active_shells[idx - a].clone();
            match act {
                0 => self.open_terminal_for_session(Some(sess.id)),
                1 => {
                    let _ = self.terminal_mgr.toggle_session_auto_close(&sess.id);
                    self.sync_shell_widgets(window, cx);
                }
                _ => {
                    self.terminal_mgr.kill_session(&sess.id);
                    self.sync_shell_widgets(window, cx);
                    self.clamp_widget_selection();
                }
            }
        } else if idx < a + s + c {
            let entry = self.completed_widgets[idx - a - s].clone();
            let is_expanded = self.expanded_output_id.as_deref() == Some(entry.id.as_str());
            if is_expanded && act == 1 {
                let text = entry
                    .output_text
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "(无输出)".to_string());
                self.copy_output_to_clipboard(&entry.id, text, cx);
            } else {
                self.toggle_inline_output(entry.id, true, window, cx);
                self.clamp_widget_selection();
            }
        }
    }

    fn move_selection(&mut self, dx: isize, dy: isize) {
        if self.active_section == ActiveSection::Widgets {
            self.clamp_widget_selection();
            if self.active_section != ActiveSection::Widgets {
                return;
            }
            let (a, s, c) = self.navigable_widget_counts();
            let total = a + s + c;
            let idx = self.selected_index;

            if dx > 0 {
                let action_count = self.widget_action_count(idx);
                if self.widget_action_index + 1 < action_count {
                    self.widget_action_index += 1;
                } else if idx < a && idx % 2 == 0 && idx + 1 < a {
                    // Move to right-hand sibling agent card in the same 2-column row
                    self.selected_index = idx + 1;
                    self.widget_action_index = 0;
                }
                return;
            }

            if dx < 0 {
                if self.widget_action_index > 0 {
                    self.widget_action_index -= 1;
                } else if idx < a && idx % 2 == 1 {
                    // Move to left-hand sibling agent card in the same 2-column row
                    self.selected_index = idx - 1;
                    self.widget_action_index =
                        self.widget_action_count(self.selected_index).saturating_sub(1);
                }
                return;
            }

            if dy > 0 {
                let next_idx = if idx < a {
                    let next_row_start = ((idx / 2) + 1) * 2;
                    if next_row_start < a {
                        let preferred = next_row_start + (idx % 2);
                        Some(preferred.min(a - 1))
                    } else if a < total {
                        Some(a)
                    } else {
                        None
                    }
                } else if idx + 1 < total {
                    Some(idx + 1)
                } else {
                    None
                };
                if let Some(next) = next_idx {
                    self.selected_index = next;
                    self.widget_action_index = 0;
                }
                return;
            }

            if dy < 0 {
                let prev_idx = if idx < a {
                    if idx >= 2 {
                        Some(idx - 2)
                    } else {
                        None
                    }
                } else if idx > a {
                    Some(idx - 1)
                } else if a > 0 {
                    Some(((a - 1) / 2) * 2)
                } else {
                    None
                };

                if let Some(prev) = prev_idx {
                    self.selected_index = prev;
                    self.widget_action_index = 0;
                } else if self.visible_recommendations_len() > 0 {
                    self.active_section = ActiveSection::Recommendations;
                    self.selected_index = self.visible_recommendations_len() - 1;
                    self.widget_action_index = 0;
                } else if self.visible_primary_len() > 0 {
                    self.active_section = ActiveSection::Primary;
                    self.selected_index = self.visible_primary_len() - 1;
                    self.widget_action_index = 0;
                }
                return;
            }
            return;
        }

        let cols = self.config.grid_columns.max(1) as isize;
        let len = match self.active_section {
            ActiveSection::Primary => self.visible_primary_len(),
            ActiveSection::Recommendations => self.visible_recommendations_len(),
            ActiveSection::Widgets => return,
        };
        if len == 0 {
            if dy > 0 && self.navigable_widget_total() > 0 {
                self.active_section = ActiveSection::Widgets;
                self.selected_index = 0;
                self.widget_action_index = 0;
            }
            return;
        }

        let current = self.selected_index as isize;
        let next = current + dx + dy * cols;
        if next >= 0 && (next as usize) < len {
            self.selected_index = next as usize;
        } else if dy > 0
            && self.active_section == ActiveSection::Primary
            && self.visible_recommendations_len() > 0
        {
            self.active_section = ActiveSection::Recommendations;
            self.selected_index =
                (current % cols).min(self.visible_recommendations_len() as isize - 1) as usize;
        } else if dy > 0 && self.navigable_widget_total() > 0 {
            self.active_section = ActiveSection::Widgets;
            self.selected_index = 0;
            self.widget_action_index = 0;
        } else if dy < 0
            && self.active_section == ActiveSection::Recommendations
            && self.visible_primary_len() > 0
        {
            self.active_section = ActiveSection::Primary;
            self.selected_index = (self.visible_primary_len() - 1).min(current as usize);
        }
    }

    fn cycle_section_tab(&mut self) {
        let p_len = self.visible_primary_len();
        let r_len = self.visible_recommendations_len();
        let w_len = self.navigable_widget_total();

        match self.active_section {
            ActiveSection::Primary => {
                if r_len > 0 {
                    self.active_section = ActiveSection::Recommendations;
                    self.selected_index = 0;
                } else if w_len > 0 {
                    self.active_section = ActiveSection::Widgets;
                    self.selected_index = 0;
                    self.widget_action_index = 0;
                } else if p_len > 0 {
                    self.selected_index = (self.selected_index + 1) % p_len;
                }
            }
            ActiveSection::Recommendations => {
                if w_len > 0 {
                    self.active_section = ActiveSection::Widgets;
                    self.selected_index = 0;
                    self.widget_action_index = 0;
                } else if p_len > 0 {
                    self.active_section = ActiveSection::Primary;
                    self.selected_index = 0;
                } else if r_len > 0 {
                    self.selected_index = (self.selected_index + 1) % r_len;
                }
            }
            ActiveSection::Widgets => {
                if p_len > 0 {
                    self.active_section = ActiveSection::Primary;
                    self.selected_index = 0;
                    self.widget_action_index = 0;
                } else if r_len > 0 {
                    self.active_section = ActiveSection::Recommendations;
                    self.selected_index = 0;
                    self.widget_action_index = 0;
                } else if w_len > 0 {
                    self.selected_index = (self.selected_index + 1) % w_len;
                    self.widget_action_index = 0;
                }
            }
        }
    }

    fn selected_item(&self) -> Option<&SearchItem> {
        match self.active_section {
            ActiveSection::Primary => self.search_output.primary.get(self.selected_index),
            ActiveSection::Recommendations => {
                self.search_output.recommendations.get(self.selected_index)
            }
            ActiveSection::Widgets => None,
        }
    }

    fn activate_item(&mut self, item: SearchItem, window: &mut Window, cx: &mut Context<Self>) {
        match item.action {
            SearchAction::LaunchApp {
                app_id,
                target_path,
                arguments,
                working_dir,
                shortcut_path,
            } => {
                dev_log!("Launching app '{}' ({})", item.title, app_id);
                self.usage.record_launch(&app_id);
                let usage_snapshot = self.usage.clone();
                let usage_path = self.usage_path.clone();

                // Fast path: if the app is already running with a visible window on this
                // desktop, restore & focus it immediately (<5ms) instead of spawning a
                // duplicate process via ShellExecuteW.
                if try_focus_running_app(&target_path, arguments.as_deref()) {
                    self.hide_panel(window, cx);
                    std::thread::spawn(move || {
                        if let Err(err) = usage_snapshot.save(&usage_path) {
                            log::warn!("Failed to persist usage store: {err}");
                        }
                    });
                    return;
                }

                // Cold launch / UWP / tray-hidden app: grant foreground rights while
                // SuperLauncher is still active, hide immediately, and run ShellExecuteW
                // / COM activation off the GPUI UI thread so the panel never stalls.
                allow_any_foreground();
                self.hide_panel(window, cx);
                let title = item.title.clone();
                std::thread::spawn(move || {
                    if let Err(err) = launch_app(
                        &target_path,
                        arguments.as_deref(),
                        working_dir.as_deref(),
                        shortcut_path.as_deref(),
                    ) {
                        log::error!("Failed to launch app '{}': {err}", title);
                    }
                    if let Err(err) = usage_snapshot.save(&usage_path) {
                        log::warn!("Failed to persist usage store: {err}");
                    }
                });
            }
            SearchAction::OpenFileSearch { query } => {
                self.enter_file_search_mode(query, window, cx);
            }
            SearchAction::EnterShellMode { initial_query } => {
                self.enter_shell_mode(initial_query, window, cx);
            }
            SearchAction::RunShell { command } => {
                let shell = self.terminal_mgr.default_shell();
                self.execute_shell_command(command, shell, false, window, cx);
            }
            SearchAction::TriggerPlugin { plugin_id, query } => {
                if plugin_id == PLUGIN_ID_ONTOP {
                    let host = Arc::clone(&self.plugin_host);
                    self.hide_panel(window, cx);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(60));
                        let _ = host.trigger_hotkey(PLUGIN_ID_ONTOP, "toggle");
                    });
                } else if plugin_id == PLUGIN_ID_SCREENSHOT {
                    let host = Arc::clone(&self.plugin_host);
                    let action_key = query;
                    self.hide_panel(window, cx);
                    std::thread::spawn(move || {
                        // Brief delay so the launcher window finishes hiding before virtual screen freeze
                        std::thread::sleep(Duration::from_millis(120));
                        let _ = host.trigger_hotkey(PLUGIN_ID_SCREENSHOT, &action_key);
                    });
                } else if plugin_id == PLUGIN_ID_CLIPBOARD {
                    self.hide_panel(window, cx);
                    let _ = self.app_cmd_tx.send(AppCommand::OpenClipboard);
                } else if plugin_id == PLUGIN_ID_KEYMAP {
                    self.hide_panel(window, cx);
                    let _ = self
                        .app_cmd_tx
                        .send(AppCommand::OpenSettingsTab(SettingsTab::Plugin(
                            PluginStub::Keymap,
                        )));
                } else {
                    self.status_toast = Some(format!("插件 `{plugin_id}` 暂不支持直接触发"));
                    self.sync_window_height(window);
                    cx.notify();
                }
            }
            SearchAction::Custom {
                plugin_id,
                action_id,
                payload,
            } => {
                dev_log!(
                    "Executing external WASM plugin action: plugin={}, action_id={}",
                    plugin_id,
                    action_id
                );
                match self
                    .plugin_host
                    .execute_wasm_action(&plugin_id, &action_id, &payload)
                {
                    Ok(WasmActionResult::CopyText { text }) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        self.status_toast = Some(format!("已复制到剪贴板: {text}"));
                        self.sync_window_height(window);
                        cx.notify();
                    }
                    Ok(WasmActionResult::OpenUrl { url }) => {
                        let trimmed = url.trim();
                        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                            match launch_app(std::path::Path::new(trimmed), None, None, None) {
                                Ok(()) => self.hide_panel(window, cx),
                                Err(err) => {
                                    self.status_toast = Some(format!("打开链接失败: {err}"));
                                    self.sync_window_height(window);
                                    cx.notify();
                                }
                            }
                        } else {
                            self.status_toast =
                                Some("安全拦截：WASM 插件仅允许打开 http(s):// 链接".into());
                            self.sync_window_height(window);
                            cx.notify();
                        }
                    }
                    Ok(WasmActionResult::ShowToast { message }) => {
                        self.status_toast = Some(message);
                        self.sync_window_height(window);
                        cx.notify();
                    }
                    Ok(WasmActionResult::None) => {
                        self.hide_panel(window, cx);
                    }
                    Err(err) => {
                        log::warn!("WASM plugin '{}' execute failed: {err:#}", plugin_id);
                        self.status_toast = Some(format!("WASM 插件执行失败: {err}"));
                        self.sync_window_height(window);
                        cx.notify();
                    }
                }
            }
            SearchAction::OpenSettings => {
                self.hide_panel(window, cx);
                let _ = self.app_cmd_tx.send(AppCommand::OpenSettings);
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // When Windows IME is actively composing (pinyin candidate popup open), let IME handle keys!
        if self.active_input().is_composing() {
            return;
        }

        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // 1. In-place File Search mode (Artboard 06)
        if self.mode == PanelMode::FileSearch {
            if self.file_action_menu_open {
                match key {
                    "escape" | "left" => {
                        self.close_file_action_menu(cx);
                    }
                    "up" => {
                        if self.file_action_selected_index > 0 {
                            self.file_action_selected_index -= 1;
                            cx.notify();
                        }
                    }
                    "down" => {
                        if self.file_action_selected_index + 1 < 2 {
                            self.file_action_selected_index += 1;
                            cx.notify();
                        }
                    }
                    "enter" => {
                        self.execute_file_action(self.file_action_selected_index, window, cx);
                    }
                    _ => {}
                }
                return;
            }

            match key {
                "escape" => {
                    // Esc never closes preview; clears query/scope or returns directly to Normal
                    if !self.file_query.is_empty() {
                        self.file_query.clear();
                        self.file_selected_index = 0;
                        self.run_file_search(cx);
                        cx.notify();
                    } else if self.file_scope_dir.is_some() {
                        self.clear_file_scope(window, cx);
                    } else {
                        self.exit_to_normal_mode(window, cx);
                    }
                    return;
                }
                "enter" => {
                    self.open_selected_file(mods.control, window, cx);
                    return;
                }
                "tab" => {
                    if let Some(item) = self.file_results.get(self.file_selected_index) {
                        if item.is_dir {
                            self.file_scope_dir = Some(item.path.clone());
                            self.file_query.clear();
                            self.file_selected_index = 0;
                            self.run_file_search(cx);
                            cx.notify();
                        }
                    }
                    return;
                }
                "up" => {
                    if self.file_selected_index > 0 {
                        let next = self.file_selected_index - 1;
                        self.select_file_index(next, cx);
                    }
                    return;
                }
                "down" => {
                    if self.file_selected_index + 1 < self.file_results.len() {
                        let next = self.file_selected_index + 1;
                        self.select_file_index(next, cx);
                    }
                    return;
                }
                "left" => {
                    if self.file_query.move_left() {
                        cx.notify();
                    }
                    return;
                }
                "right" => {
                    if self.file_query.move_right() {
                        cx.notify();
                    } else if !self.file_results.is_empty() {
                        self.open_file_action_menu(cx);
                    }
                    return;
                }
                "home" => {
                    if self.file_query.move_home() {
                        cx.notify();
                    }
                    return;
                }
                "end" => {
                    if self.file_query.move_end() {
                        cx.notify();
                    }
                    return;
                }
                "p" if mods.control => {
                    self.toggle_file_preview(window, cx);
                    return;
                }
                "backspace" => {
                    if self.file_query.backspace() {
                        self.file_selected_index = 0;
                        self.run_file_search(cx);
                        cx.notify();
                    } else if self.file_query.is_empty() {
                        if self.file_scope_dir.is_some() {
                            self.clear_file_scope(window, cx);
                        } else {
                            self.exit_to_normal_mode(window, cx);
                        }
                    }
                    return;
                }
                "delete" => {
                    if self.file_query.delete_forward() {
                        self.file_selected_index = 0;
                        self.run_file_search(cx);
                        cx.notify();
                    }
                    return;
                }
                "v" if mods.control => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let single_line = text.replace(['\r', '\n'], " ");
                        self.file_query.insert_str(single_line.trim());
                        self.file_selected_index = 0;
                        self.run_file_search(cx);
                        cx.notify();
                    }
                    return;
                }
                _ => {}
            }
            return;
        }

        // 2. In-place Shell command mode (Artboard 05 left)
        if let Some(parsed) = self.parsed_shell_query() {
            match key {
                "escape" => {
                    if self.expanded_output_id.is_some() {
                        self.expanded_output_id = None;
                        self.sync_window_height(window);
                        cx.notify();
                    } else if !self.shell_input.is_empty() {
                        self.shell_input.clear();
                        self.shell_nav_index = 0;
                        self.shell_filter_query = None;
                        self.refresh_search();
                        self.sync_window_height(window);
                        cx.notify();
                    } else {
                        self.exit_to_normal_mode(window, cx);
                    }
                    return;
                }
                "enter" => {
                    let open_terminal = mods.shift;
                    if !parsed.command.trim().is_empty() {
                        self.execute_shell_command(
                            parsed.command,
                            parsed.shell,
                            open_terminal,
                            window,
                            cx,
                        );
                    } else if self.shell_nav_index == 0 {
                        // Permanent "进入终端面板" entry
                        self.exit_to_normal_mode(window, cx);
                        self.open_terminal_for_session(None);
                    } else {
                        let hist = self.shell_history_items(&parsed);
                        if let Some(entry) = hist.get(self.shell_nav_index - 1) {
                            self.execute_shell_command(
                                entry.command.clone(),
                                entry.shell,
                                open_terminal,
                                window,
                                cx,
                            );
                        }
                    }
                    return;
                }
                "up" => {
                    if self.shell_nav_index > 0 {
                        self.shell_nav_index -= 1;
                        if self.shell_nav_index == 0 {
                            if let Some(orig) = self.shell_filter_query.take() {
                                self.shell_input.set_text(orig);
                            }
                        } else {
                            let hist = self.shell_history_items(&parsed);
                            if let Some(entry) = hist.get(self.shell_nav_index - 1) {
                                self.shell_input.set_text(entry.command.clone());
                            }
                        }
                        cx.notify();
                    }
                    return;
                }
                "down" => {
                    let hist = self.shell_history_items(&parsed);
                    let total_nav = 1 + hist.len();
                    if self.shell_nav_index + 1 < total_nav {
                        if self.shell_filter_query.is_none() {
                            self.shell_filter_query = Some(self.shell_input.as_str().to_string());
                        }
                        self.shell_nav_index += 1;
                        if let Some(entry) = hist.get(self.shell_nav_index - 1) {
                            self.shell_input.set_text(entry.command.clone());
                        }
                        cx.notify();
                    }
                    return;
                }
                "left" => {
                    if self.shell_input.move_left() {
                        cx.notify();
                    }
                    return;
                }
                "right" => {
                    if self.shell_input.move_right() {
                        cx.notify();
                    }
                    return;
                }
                "home" => {
                    if self.shell_input.move_home() {
                        cx.notify();
                    }
                    return;
                }
                "end" => {
                    if self.shell_input.move_end() {
                        cx.notify();
                    }
                    return;
                }
                "backspace" => {
                    if self.shell_input.backspace() {
                        self.shell_filter_query = None;
                        self.shell_nav_index = 0;
                        self.refresh_search();
                        self.sync_window_height(window);
                        cx.notify();
                    } else if self.shell_input.is_empty() {
                        self.exit_to_normal_mode(window, cx);
                    }
                    return;
                }
                "delete" => {
                    if self.shell_input.delete_forward() {
                        self.shell_filter_query = None;
                        self.shell_nav_index = 0;
                        self.refresh_search();
                        self.sync_window_height(window);
                        cx.notify();
                    }
                    return;
                }
                "v" if mods.control => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let single_line = text.replace(['\r', '\n'], " ");
                        self.shell_input.insert_str(single_line.trim());
                        self.shell_filter_query = None;
                        self.shell_nav_index = 0;
                        self.refresh_search();
                        self.sync_window_height(window);
                        cx.notify();
                    }
                    return;
                }
                _ => {}
            }
            return;
        }

        // 3. Standard launcher mode key bindings
        match key {
            "escape" => {
                if self.expanded_output_id.is_some() {
                    self.expanded_output_id = None;
                    self.sync_window_height(window);
                    cx.notify();
                } else if !self.query.is_empty() {
                    self.query.clear();
                    self.refresh_search();
                    self.sync_window_height(window);
                    cx.notify();
                } else {
                    self.hide_panel(window, cx);
                }
                return;
            }
            "enter" => {
                if self.active_section == ActiveSection::Widgets {
                    self.activate_selected_widget(window, cx);
                } else if let Some(item) = self.selected_item().cloned() {
                    self.activate_item(item, window, cx);
                }
                return;
            }
            "tab" => {
                self.cycle_section_tab();
                cx.notify();
                return;
            }
            "left" => {
                self.move_selection(-1, 0);
                cx.notify();
                return;
            }
            "right" => {
                self.move_selection(1, 0);
                cx.notify();
                return;
            }
            "home" => {
                if !self.query.is_empty() && self.query.move_home() {
                    cx.notify();
                }
                return;
            }
            "end" => {
                if !self.query.is_empty() && self.query.move_end() {
                    cx.notify();
                }
                return;
            }
            "up" => {
                self.move_selection(0, -1);
                cx.notify();
                return;
            }
            "down" => {
                self.move_selection(0, 1);
                cx.notify();
                return;
            }
            "backspace" => {
                if self.query.backspace() {
                    self.refresh_search();
                    self.sync_window_height(window);
                    cx.notify();
                }
                return;
            }
            "delete" => {
                if self.query.delete_forward() {
                    self.refresh_search();
                    self.sync_window_height(window);
                    cx.notify();
                }
                return;
            }
            "v" if mods.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let single_line = text.replace(['\r', '\n'], " ");
                    self.query.insert_str(single_line.trim());
                    self.check_prefix_mode_transition(window, cx);
                }
                return;
            }
            _ => {}
        }
    }

    /// Check if the freshly typed `self.query` matches the configured `shell_prefix`
    /// or `file_search_prefix` (ignoring Chinese/English punctuation width) and
    /// transition in-place if so; otherwise refresh normal search.
    fn check_prefix_mode_transition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.config.shell_prefix.is_empty() {
            if let Some(rest) =
                sl_core::strip_trigger_prefix(self.query.as_str(), &self.config.shell_prefix)
            {
                let initial = rest.to_string();
                self.enter_shell_mode(initial, window, cx);
                return;
            }
        }
        if !self.config.file_search_prefix.is_empty() {
            if let Some(rest) =
                sl_core::strip_trigger_prefix(self.query.as_str(), &self.config.file_search_prefix)
            {
                let initial = rest.to_string();
                self.enter_file_search_mode(initial, window, cx);
                return;
            }
        }
        self.refresh_search();
        self.sync_window_height(window);
        cx.notify();
    }

    fn render_search_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shell_query = self.parsed_shell_query();
        let is_empty = self.query.is_empty();
        let focus_handle = self.focus_handle.clone();
        let entity = cx.entity();

        div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .flex_shrink_0()
            .h(px(62.0))
            .px(px(20.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &focus_handle,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                // Left: input display (flush caret with 1px spacing; spaces rendered as NBSP)
                div()
                    .id("launcher-drag-header")
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .h_full()
                    .overflow_hidden()
                    .gap(px(8.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            if let Some(hwnd) = this.hwnd {
                                dev_trace!("Dragging main launcher panel");
                                begin_window_drag(hwnd);
                            }
                        }),
                    )
                    .when_some(shell_query.as_ref(), |el, parsed| {
                        let has_cmd = !self.shell_input.is_empty();
                        let segs = self.shell_input.split_for_display_with_ime();
                        let has_before = !segs.before.is_empty();
                        let has_after = !segs.after.is_empty();
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .bg(theme::pill_blue_bg())
                                .border_1()
                                .border_color(theme::border_accent())
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::accent_blue())
                                .child(SharedString::from(format!(
                                    "> {}",
                                    parsed.shell.display_name()
                                ))),
                        )
                        .when(has_cmd, |inner| {
                            inner.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .when(has_before, |row| {
                                        row.child(
                                            div()
                                                .font_family("Consolas")
                                                .text_size(px(18.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::text_primary())
                                                .child(SharedString::from(segs.before)),
                                        )
                                    })
                                    .when_some(segs.marked, |row, marked| {
                                        row.child(
                                            div()
                                                .font_family("Consolas")
                                                .text_size(px(18.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::accent_blue())
                                                .border_b_1()
                                                .border_color(theme::accent_blue())
                                                .child(SharedString::from(marked)),
                                        )
                                    })
                                    .child(
                                        div()
                                            .w(px(2.0))
                                            .h(px(22.0))
                                            .mx(px(0.5))
                                            .rounded(px(1.0))
                                            .bg(theme::accent_blue()),
                                    )
                                    .when(has_after, |row| {
                                        row.child(
                                            div()
                                                .font_family("Consolas")
                                                .text_size(px(18.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::text_primary())
                                                .child(SharedString::from(segs.after)),
                                        )
                                    }),
                            )
                        })
                        .when(!has_cmd, |inner| {
                            inner.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .w(px(2.0))
                                            .h(px(22.0))
                                            .rounded(px(1.0))
                                            .bg(theme::accent_blue()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .text_color(theme::text_muted())
                                            .child("输入命令后回车执行 (如 ping -n 5 127.0.0.1)"),
                                    ),
                            )
                        })
                    })
                    .when(shell_query.is_none() && is_empty, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(2.0))
                                        .h(px(24.0))
                                        .rounded(px(1.0))
                                        .bg(theme::accent_blue()),
                                )
                                .child(
                                    div()
                                        .text_size(px(19.0))
                                        .text_color(theme::text_muted())
                                        .child(SharedString::from({
                                            let mut parts = vec!["搜索应用和指令".to_string()];
                                            if !self.config.shell_prefix.is_empty() {
                                                parts.push(format!("{} 命令", self.config.shell_prefix));
                                            }
                                            if !self.config.file_search_prefix.is_empty() {
                                                parts.push(format!("{} 文件", self.config.file_search_prefix));
                                            }
                                            parts.join(" / ")
                                        })),
                                ),
                        )
                    })
                    .when(shell_query.is_none() && !is_empty, |el| {
                        let segs = self.query.split_for_display_with_ime();
                        let has_before = !segs.before.is_empty();
                        let has_after = !segs.after.is_empty();
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .when(has_before, |row| {
                                    row.child(
                                        div()
                                            .text_size(px(20.0))
                                            .text_color(theme::text_primary())
                                            .child(SharedString::from(segs.before)),
                                    )
                                })
                                .when_some(segs.marked, |row, marked| {
                                    row.child(
                                        div()
                                            .text_size(px(20.0))
                                            .text_color(theme::accent_blue())
                                            .border_b_1()
                                            .border_color(theme::accent_blue())
                                            .child(SharedString::from(marked)),
                                    )
                                })
                                .child(
                                    div()
                                        .w(px(2.0))
                                        .h(px(24.0))
                                        .mx(px(0.5))
                                        .rounded(px(1.0))
                                        .bg(theme::accent_blue()),
                                )
                                .when(has_after, |row| {
                                    row.child(
                                        div()
                                            .text_size(px(20.0))
                                            .text_color(theme::text_primary())
                                            .child(SharedString::from(segs.after)),
                                    )
                                }),
                        )
                    }),
            )
            .child(
                // Right: `↵ 执行` in shell mode, or `切换选中 [Tab]` + Brand logo in normal mode
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .when(shell_query.is_some(), |el| {
                        el.child(
                            div()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(theme::keycap_bg())
                                .border_1()
                                .border_color(theme::border_subtle())
                                .text_size(px(12.0))
                                .text_color(theme::text_secondary())
                                .child("↵ 执行"),
                        )
                    })
                    .when(shell_query.is_none() && !is_empty, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(theme::text_muted())
                                        .child("切换选中"),
                                )
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .bg(theme::keycap_bg())
                                        .border_1()
                                        .border_color(theme::border_subtle())
                                        .text_size(px(11.0))
                                        .text_color(theme::text_secondary())
                                        .child("Tab"),
                                ),
                        )
                    })
                    .when(shell_query.is_none(), |el| {
                        el.child(
                            div()
                                .id("brand-logo-btn")
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(30.0))
                                .rounded_full()
                                .bg(gpui::linear_gradient(
                                    135.0,
                                    gpui::linear_color_stop(rgb(0x4F8CFF), 0.0),
                                    gpui::linear_color_stop(rgb(0x7C3AED), 1.0),
                                ))
                                .border_1()
                                .border_color(rgba(0xFFFFFF38))
                                .cursor_pointer()
                                .hover(|s| s.border_color(rgba(0xFFFFFF77)))
                                .child(icon(IconName::Zap, 15.0, rgb(0xFFFFFF).into()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.activate_item(
                                            SearchItem {
                                                id: "builtin.settings".into(),
                                                title: "设置".into(),
                                                subtitle: None,
                                                kind: SearchItemKind::Command,
                                                score: 0,
                                                icon_path: None,
                                                badge_text: "S".into(),
                                                accent_color: 0x4F8CFF,
                                                action: SearchAction::OpenSettings,
                                            },
                                            window,
                                            cx,
                                        );
                                    }),
                                ),
                        )
                    }),
            )
    }

    fn render_shell_mode_body(
        &self,
        parsed: &ParsedShellQuery,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let history = self.shell_history_items(parsed);
        let enter_terminal_selected =
            parsed.command.trim().is_empty() && self.shell_nav_index == 0;

        let mut body = div()
            .flex()
            .flex_col()
            .px(px(16.0))
            .pt(px(10.0))
            .pb(px(14.0))
            .gap(px(8.0));

        // Permanent entry: "[>_] 进入终端面板 | 打开内置终端 →" (Artboard 05 left)
        body = body.child(
            div()
                .id("enter-terminal-panel-row")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(40.0))
                .px(px(12.0))
                .rounded(px(9.0))
                .bg(if enter_terminal_selected {
                    theme::pill_blue_bg()
                } else {
                    theme::card_bg()
                })
                .border_1()
                .border_color(if enter_terminal_selected {
                    theme::border_accent()
                } else {
                    theme::border_subtle()
                })
                .hover(|s| s.bg(theme::pill_blue_bg()))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.query.clear();
                        this.refresh_search();
                        this.sync_window_height(window);
                        this.open_terminal_for_session(None);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(9.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(24.0))
                                .rounded(px(6.0))
                                .bg(theme::keycap_bg())
                                .child(icon(IconName::Terminal, 13.5, theme::accent_cyan())),
                        )
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_primary())
                                .child("进入终端面板"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(12.0))
                        .text_color(theme::accent_blue())
                        .child("打开内置终端")
                        .child(icon(IconName::ArrowRight, 13.0, theme::accent_blue())),
                ),
        );

        // Header: "最近命令" | "Shift+↵ 终端中运行"
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(4.0))
                .pt(px(2.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme::text_secondary())
                        .child("最近命令"),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::text_muted())
                        .child("Shift+↵ 终端中运行"),
                ),
        );

        // Recent commands list (with read-only "查看输出" button)
        let mut rendered_expanded_inline = false;
        if history.is_empty() {
            body = body.child(
                div()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .text_size(px(12.0))
                    .text_color(theme::text_muted())
                    .child("暂无最近命令 · 按 Enter 静默执行，按 Shift+Enter 打开内置终端查看"),
            );
        } else {
            let mut list = div().flex().flex_col().gap(px(4.0));
            for (idx, entry) in history.iter().enumerate() {
                let is_selected = self.shell_nav_index == idx + 1;
                let is_expanded = self.expanded_output_id.as_deref() == Some(entry.id.as_str());
                let cmd_clone = entry.command.clone();
                let shell_clone = entry.shell;
                let entry_id_view = entry.id.clone();

                let right_meta = match entry.last_duration_ms {
                    Some(ms) => format!(
                        "{} · {}",
                        format_relative_time(entry.last_used_unix),
                        format_duration_compact(ms)
                    ),
                    None => format_relative_time(entry.last_used_unix),
                };

                list = list.child(
                    div()
                        .id(SharedString::from(format!("shell-hist-{idx}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .h(px(36.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(if is_selected {
                            theme::selected_bg()
                        } else {
                            rgba(0x00000000).into()
                        })
                        .border_1()
                        .border_color(if is_selected {
                            theme::border_accent()
                        } else {
                            rgba(0x00000000).into()
                        })
                        .hover(|s| s.bg(theme::hover_bg()))
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                                this.execute_shell_command(
                                    cmd_clone.clone(),
                                    shell_clone,
                                    event.modifiers.shift,
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .flex_1()
                                .overflow_hidden()
                                .gap(px(10.0))
                                .child(icon(
                                    IconName::History,
                                    13.5,
                                    if is_selected {
                                        theme::accent_blue()
                                    } else {
                                        theme::text_muted()
                                    },
                                ))
                                .child(
                                    div()
                                        .font_family("Consolas")
                                        .text_size(px(13.0))
                                        .font_weight(if is_selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if is_selected {
                                            theme::text_primary()
                                        } else {
                                            theme::text_secondary()
                                        })
                                        .child(SharedString::from(truncate_label(
                                            &entry.command,
                                            42,
                                        ))),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme::text_muted())
                                        .child(SharedString::from(right_meta)),
                                )
                                .when(entry.has_output(), |el| {
                                    el.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "hist-view-out-{idx}"
                                            )))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(4.0))
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(if is_expanded {
                                                theme::pill_blue_bg()
                                            } else {
                                                theme::keycap_bg()
                                            })
                                            .border_1()
                                            .border_color(if is_expanded {
                                                theme::border_accent()
                                            } else {
                                                theme::border_subtle()
                                            })
                                            .hover(|s| {
                                                s.bg(theme::selected_bg())
                                                    .text_color(theme::text_primary())
                                            })
                                            .cursor_pointer()
                                            .text_size(px(11.0))
                                            .text_color(if is_expanded {
                                                theme::accent_blue()
                                            } else {
                                                theme::text_secondary()
                                            })
                                            .child(icon(
                                                if is_expanded {
                                                    IconName::ChevronUp
                                                } else {
                                                    IconName::FileText
                                                },
                                                11.5,
                                                if is_expanded {
                                                    theme::accent_blue()
                                                } else {
                                                    theme::text_secondary()
                                                },
                                            ))
                                            .child(if is_expanded { "收起" } else { "查看输出" })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_inline_output(
                                                        entry_id_view.clone(),
                                                        false,
                                                        window,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                    )
                                }),
                        ),
                );

                // Render expanded output directly beneath its corresponding history row
                if is_expanded {
                    rendered_expanded_inline = true;
                    list = list.child(
                        div()
                            .pl(px(12.0))
                            .py(px(2.0))
                            .child(self.render_completed_command_card(entry, true, false, None, cx)),
                    );
                }
            }
            body = body.child(list);
        }

        // Fallback: if the expanded entry is not in the visible history rows or completed_widgets,
        // still render its read-only output viewer here.
        if !rendered_expanded_inline {
            if let Some(expanded_id) = self.expanded_output_id.as_deref() {
                let shown_in_completed = self.completed_widgets.iter().any(|c| c.id == expanded_id);
                if !shown_in_completed {
                    if let Some(entry) = self.terminal_mgr.history_entry(expanded_id) {
                        body = body.child(
                            self.render_completed_command_card(&entry, true, false, None, cx),
                        );
                    }
                }
            }
        }

        // Active & recent completed shell cards beneath recent commands
        if !self.active_shells.is_empty() || !self.completed_widgets.is_empty() {
            body = body.child(div().h(px(1.0)).w_full().bg(theme::border_subtle()).my(px(2.0)));

            let mut widget_list = div().flex().flex_col().gap(px(6.0));
            for sess in self.active_shells.iter().take(2) {
                widget_list = widget_list.child(self.render_active_shell_bar(sess, None, cx));
            }
            for entry in self.completed_widgets.iter().take(2) {
                let is_expanded = !rendered_expanded_inline
                    && self.expanded_output_id.as_deref() == Some(entry.id.as_str());
                widget_list = widget_list.child(
                    self.render_completed_command_card(entry, is_expanded, true, None, cx),
                );
            }
            body = body.child(widget_list);
        }

        body
    }

    fn render_completed_command_card(
        &self,
        entry: &ShellHistoryEntry,
        is_expanded: bool,
        pin_in_slot: bool,
        selected_action: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let exit_code = entry.exit_code.unwrap_or(0);
        let is_success = exit_code == 0;
        let status_color = if is_success {
            theme::accent_emerald()
        } else {
            theme::accent_red()
        };
        let status_badge = if is_success {
            "已完成".to_string()
        } else {
            format!("失败 · {exit_code}")
        };
        let duration_label = entry
            .last_duration_ms
            .map(format_duration_compact)
            .unwrap_or_else(|| "0.0s".into());
        let summary_text = entry
            .output_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!("{} · {}", truncate_label(s, 36), duration_label))
            .unwrap_or_else(|| duration_label.clone());

        let entry_id_toggle = entry.id.clone();
        let entry_id_btn = entry.id.clone();
        let entry_id_copy = entry.id.clone();
        let is_copied = self.copied_output_id.as_deref() == Some(entry.id.as_str());
        let full_output = entry
            .output_text
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "(无输出)".to_string());

        let is_card_selected = selected_action.is_some();
        let toggle_btn_selected = selected_action == Some(0);
        let copy_btn_selected = selected_action == Some(1);

        let mut card = div()
            .id(SharedString::from(format!("completed-card-{}", entry.id)))
            .flex()
            .flex_col()
            .rounded(px(10.0))
            .bg(if is_card_selected {
                theme::selected_card_bg()
            } else {
                theme::card_bg()
            })
            .border_1()
            .border_color(if is_card_selected {
                theme::border_accent()
            } else if is_success {
                theme::pill_emerald_border()
            } else {
                theme::pill_red_border()
            })
            .overflow_hidden();

        // Top summary row
        card = card.child(
            div()
                .id(SharedString::from(format!("completed-head-{}", entry.id)))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .h(px(44.0))
                .px(px(12.0))
                .hover(|s| s.bg(theme::hover_bg()))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.toggle_inline_output(entry_id_toggle.clone(), pin_in_slot, window, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_1()
                        .overflow_hidden()
                        .gap(px(9.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if is_success {
                                    theme::pill_emerald_bg()
                                } else {
                                    theme::danger_hover_bg()
                                })
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(status_color)
                                .child(icon(
                                    if is_success {
                                        IconName::CheckCircle
                                    } else {
                                        IconName::AlertTriangle
                                    },
                                    11.5,
                                    status_color,
                                ))
                                .child(SharedString::from(status_badge)),
                        )
                        .child(
                            div()
                                .font_family("Consolas")
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_primary())
                                .child(SharedString::from(truncate_label(&entry.command, 28))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_size(px(11.5))
                                .text_color(theme::text_muted())
                                .child(SharedString::from(if is_expanded {
                                    duration_label
                                } else {
                                    summary_text
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .when(is_expanded, |el| {
                            let copy_text = full_output.clone();
                            el.child(
                                div()
                                    .id(SharedString::from(format!("copy-out-{}", entry.id)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(if copy_btn_selected {
                                        theme::pill_blue_bg()
                                    } else {
                                        theme::keycap_bg()
                                    })
                                    .border_1()
                                    .border_color(if copy_btn_selected {
                                        theme::border_accent()
                                    } else {
                                        theme::border_subtle()
                                    })
                                    .hover(|s| {
                                        s.bg(theme::selected_bg())
                                            .text_color(theme::text_primary())
                                    })
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(if is_copied {
                                        theme::accent_emerald()
                                    } else {
                                        theme::text_secondary()
                                    })
                                    .child(icon(
                                        if is_copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        },
                                        11.5,
                                        if is_copied {
                                            theme::accent_emerald()
                                        } else {
                                            theme::text_secondary()
                                        },
                                    ))
                                    .child(if is_copied { "已复制" } else { "复制" })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_output_to_clipboard(
                                                &entry_id_copy,
                                                copy_text.clone(),
                                                cx,
                                            );
                                        }),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("toggle-out-{}", entry.id)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(if toggle_btn_selected {
                                    theme::pill_blue_bg()
                                } else if is_success {
                                    theme::pill_emerald_bg()
                                } else {
                                    theme::keycap_bg()
                                })
                                .border_1()
                                .border_color(if toggle_btn_selected {
                                    theme::border_accent()
                                } else if is_success {
                                    theme::pill_emerald_border()
                                } else {
                                    theme::border_subtle()
                                })
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(if is_success {
                                    theme::accent_emerald()
                                } else {
                                    theme::text_secondary()
                                })
                                .child(icon(
                                    if is_expanded {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::FileText
                                    },
                                    11.5,
                                    if is_success {
                                        theme::accent_emerald()
                                    } else {
                                        theme::text_secondary()
                                    },
                                ))
                                .child(if is_expanded { "收起" } else { "查看输出" })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_inline_output(
                                            entry_id_btn.clone(),
                                            pin_in_slot,
                                            window,
                                            cx,
                                        );
                                    }),
                                ),
                        ),
                ),
        );

        // Expanded read-only pure-text output drawer (never spawns Shell)
        if is_expanded {
            let all_lines: Vec<&str> = full_output.lines().collect();
            let total_lines = all_lines.len();
            let shown_lines = if total_lines > MAX_INLINE_OUTPUT_LINES {
                &all_lines[total_lines - MAX_INLINE_OUTPUT_LINES..]
            } else {
                &all_lines[..]
            };

            let mut out_box = div()
                .flex()
                .flex_col()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .bg(theme::terminal_bg())
                .border_t_1()
                .border_color(theme::border_subtle())
                .font_family("Consolas")
                .text_size(px(11.5))
                .gap(px(2.0));

            if total_lines > MAX_INLINE_OUTPUT_LINES {
                out_box = out_box.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::text_muted())
                        .child(SharedString::from(format!(
                            "… 前 {} 行已省略（点右上角「复制」获取完整 {} 行输出）",
                            total_lines - MAX_INLINE_OUTPUT_LINES,
                            total_lines
                        ))),
                );
            }

            for line in shown_lines {
                let display_line = if line.is_empty() {
                    "\u{00A0}".to_string()
                } else {
                    line.replace(' ', "\u{00A0}")
                };
                out_box = out_box.child(
                    div()
                        .h(px(16.0))
                        .line_height(px(16.0))
                        .overflow_hidden()
                        .text_color(theme::text_secondary())
                        .child(SharedString::from(display_line)),
                );
            }

            card = card.child(out_box);
        }

        card
    }

    fn render_active_shell_bar(
        &self,
        sess: &SessionSummary,
        selected_action: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_card_selected = selected_action.is_some();
        let open_btn_selected = selected_action == Some(0);
        let auto_btn_selected = selected_action == Some(1);
        let kill_btn_selected = selected_action == Some(2);
        let is_waiting = sess.state == SessionState::WaitingInput;
        let dot_color = if is_waiting {
            theme::accent_amber()
        } else {
            theme::accent_emerald()
        };
        let status_label = if is_waiting {
            "等待输入".to_string()
        } else {
            sess.formatted_elapsed()
        };
        let output_preview = if sess.last_line.is_empty() {
            "正在运行...".to_string()
        } else {
            truncate_label(&sess.last_line, 40)
        };

        let sid_open_card = sess.id.clone();
        let sid_toggle_auto = sess.id.clone();
        let sid_open_btn = sess.id.clone();
        let sid_kill = sess.id.clone();
        let auto_close = sess.auto_close;

        div()
            .id(SharedString::from(format!("widget-shell-{}", sess.id)))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(44.0))
            .px(px(12.0))
            .rounded(px(10.0))
            .bg(if is_card_selected {
                theme::selected_card_bg()
            } else {
                theme::card_bg()
            })
            .border_1()
            .border_color(if is_card_selected {
                theme::border_accent()
            } else if is_waiting {
                theme::pill_amber_border()
            } else {
                theme::border_subtle()
            })
            .hover(|s| s.bg(theme::hover_bg()))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    this.open_terminal_for_session(Some(sid_open_card.clone()));
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .overflow_hidden()
                    .gap(px(9.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(12.0))
                            .rounded_full()
                            .bg(if is_waiting {
                                theme::status_amber_halo()
                            } else {
                                theme::status_emerald_halo()
                            })
                            .child(div().size(px(6.0)).rounded_full().bg(dot_color)),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(theme::keycap_bg())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(sess.shell.accent_color()))
                            .child(SharedString::from(sess.shell.badge())),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child(SharedString::from(truncate_label(&sess.display_title, 26))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_size(px(11.5))
                            .text_color(theme::text_muted())
                            .child(SharedString::from(output_preview)),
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
                            .font_family("Consolas")
                            .text_size(px(11.5))
                            .text_color(dot_color)
                            .child(SharedString::from(status_label)),
                    )
                    // Per-session compact auto-close toggle pill (`● 自动关闭` / `○ 自动关闭`)
                    .child(
                        div()
                            .id(SharedString::from(format!("widget-autoclose-{}", sess.id)))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(7.0))
                            .h(px(22.0))
                            .rounded(px(11.0))
                            .bg(if auto_btn_selected {
                                theme::pill_blue_bg()
                            } else if auto_close {
                                theme::pill_emerald_bg()
                            } else {
                                theme::keycap_bg()
                            })
                            .border_1()
                            .border_color(if auto_btn_selected {
                                theme::border_accent()
                            } else if auto_close {
                                theme::pill_emerald_border()
                            } else {
                                theme::border_subtle()
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::selected_bg()))
                            .text_size(px(10.5))
                            .text_color(if auto_close {
                                theme::accent_emerald()
                            } else {
                                theme::text_muted()
                            })
                            .child(if auto_close { "● 自动关闭" } else { "○ 自动关闭" })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(_next) =
                                        this.terminal_mgr.toggle_session_auto_close(&sid_toggle_auto)
                                    {
                                        dev_log!(
                                            "Toggled widget session {} auto_close -> {}",
                                            sid_toggle_auto,
                                            _next
                                        );
                                    }
                                    this.sync_shell_widgets(window, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("open-term-{}", sess.id)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.0))
                            .rounded(px(5.0))
                            .bg(if open_btn_selected {
                                theme::pill_blue_bg()
                            } else {
                                theme::keycap_bg()
                            })
                            .border_1()
                            .border_color(if open_btn_selected {
                                theme::border_accent()
                            } else {
                                theme::border_subtle()
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::selected_bg()))
                            .child(icon(
                                IconName::Terminal,
                                13.0,
                                if open_btn_selected {
                                    theme::accent_blue()
                                } else {
                                    theme::text_secondary()
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_terminal_for_session(Some(sid_open_btn.clone()));
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("kill-widget-{}", sess.id)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(24.0))
                            .rounded(px(5.0))
                            .bg(theme::danger_hover_bg())
                            .border_1()
                            .border_color(if kill_btn_selected {
                                theme::accent_red()
                            } else {
                                rgba(0x00000000).into()
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::danger_hover_bg()))
                            .child(icon(IconName::X, 12.5, theme::accent_red()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.kill_shell_session(&sid_kill, window, cx);
                                }),
                            ),
                    ),
            )
    }

    fn render_grid_tile(
        &self,
        item: &SearchItem,
        index: usize,
        section: ActiveSection,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item_clone = item.clone();
        let is_file_trigger = item.kind == SearchItemKind::FileSearchTrigger;
        let accent = rgb(item.accent_color);
        let tile_bg = if is_selected {
            theme::selected_bg()
        } else {
            rgba(0x00000000).into()
        };
        let tile_border = if is_selected {
            theme::border_accent()
        } else {
            rgba(0x00000000).into()
        };

        div()
            .id(SharedString::from(format!("{:?}-{}", section, index)))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .w(px(86.0))
            .h(px(82.0))
            .px(px(4.0))
            .rounded(px(10.0))
            .bg(tile_bg)
            .border_1()
            .border_color(tile_border)
            .hover(|style| style.bg(theme::hover_bg()))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.active_section = section;
                    this.selected_index = index;
                    this.activate_item(item_clone.clone(), window, cx);
                }),
            )
            .child(
                if let Some(icon_path) = item.icon_path.as_ref().filter(|p| p.is_file()) {
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.0))
                        .rounded(px(10.0))
                        .child(img(icon_path.clone()).size(px(36.0)).rounded(px(8.0)))
                        .into_any_element()
                } else if let Some(svg_icon) = builtin_search_item_icon(item) {
                    let fg = if is_file_trigger {
                        theme::text_primary()
                    } else {
                        accent.into()
                    };
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.0))
                        .rounded(px(10.0))
                        .bg(if is_file_trigger {
                            theme::accent_blue()
                        } else {
                            theme::card_bg()
                        })
                        .border_1()
                        .border_color(if is_file_trigger {
                            theme::accent_blue()
                        } else {
                            rgba((item.accent_color << 8) | 0x55).into()
                        })
                        .child(icon(svg_icon, 19.0, fg))
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.0))
                        .rounded(px(10.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(rgba((item.accent_color << 8) | 0x55))
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(accent)
                        .child(SharedString::from(item.badge_text.clone()))
                        .into_any_element()
                },
            )
            .child(
                div()
                    .mt(px(7.0))
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_center()
                    .text_size(px(11.5))
                    .text_color(if is_selected {
                        theme::text_primary()
                    } else {
                        theme::text_secondary()
                    })
                    .child(SharedString::from(item.title.clone())),
            )
    }

    fn render_grid_rows(
        &self,
        items: &[SearchItem],
        section: ActiveSection,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cols = self.config.grid_columns.max(1);
        let mut container = div().flex().flex_col().gap(px(4.0)).w_full();

        for (row_idx, chunk) in items.chunks(cols).enumerate() {
            let mut row = div().flex().flex_row().items_center().gap(px(4.0)).w_full();
            for (col_idx, item) in chunk.iter().enumerate() {
                let idx = row_idx * cols + col_idx;
                let is_selected = self.active_section == section && self.selected_index == idx;
                row = row.child(self.render_grid_tile(item, idx, section, is_selected, cx));
            }
            container = container.child(row);
        }

        container
    }

    fn render_agent_card(
        &self,
        sess: &AgentSession,
        now_secs: u64,
        selected_action: Option<usize>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (card_bg, hover_bg, border_color, pill_bg, accent, glyph_icon) = match sess.state {
            AgentState::WaitingApproval | AgentState::WaitingInput => (
                theme::agent_amber_bg(),
                theme::agent_amber_hover_bg(),
                theme::agent_amber_border(),
                theme::agent_amber_pill_bg(),
                theme::accent_amber(),
                IconName::Bot,
            ),
            AgentState::Working => (
                theme::agent_blue_bg(),
                theme::agent_blue_hover_bg(),
                theme::agent_blue_border(),
                theme::agent_blue_pill_bg(),
                theme::accent_blue(),
                IconName::Sparkles,
            ),
            AgentState::Error => (
                theme::agent_red_bg(),
                theme::agent_red_hover_bg(),
                theme::agent_red_border(),
                theme::danger_hover_bg(),
                theme::accent_red(),
                IconName::AlertTriangle,
            ),
            AgentState::Completed => (
                theme::agent_green_bg(),
                theme::agent_green_hover_bg(),
                theme::agent_green_border(),
                theme::pill_emerald_bg(),
                theme::accent_emerald(),
                IconName::CheckCircle,
            ),
        };

        let is_working = sess.state == AgentState::Working;
        let is_card_selected = selected_action.is_some();
        let open_btn_selected = selected_action == Some(0);
        let close_btn_selected = selected_action == Some(1);
        let subtitle = format_agent_subtitle(&sess.project, &sess.summary, sess.state);
        let sess_click = sess.clone();
        let sess_open_btn = sess.clone();
        let close_id = sess.id.clone();

        div()
            .id(SharedString::from(format!("widget-agent-{}", sess.id)))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .flex_1()
            .min_w(px(0.0))
            .h(px(54.0))
            .px(px(12.0))
            .gap(px(10.0))
            .rounded(px(10.0))
            .bg(if is_card_selected { hover_bg } else { card_bg })
            .border_1()
            .border_color(if is_card_selected {
                theme::border_accent()
            } else {
                border_color
            })
            .hover(move |s| s.bg(hover_bg))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.focus_agent_session(sess_click.clone(), window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(30.0))
                            .rounded(px(7.0))
                            .bg(pill_bg)
                            .child(icon(glyph_icon, 15.0, accent)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .gap(px(2.0))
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
                                            .child(SharedString::from(truncate_label(
                                                &sess.name, 16,
                                            ))),
                                    )
                                    .child(if is_working {
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(11.0))
                                            .text_color(accent)
                                            .child(SharedString::from(
                                                sess.formatted_elapsed(now_secs),
                                            ))
                                            .into_any_element()
                                    } else {
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(pill_bg)
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(accent)
                                            .child(sess.state.label_zh())
                                            .into_any_element()
                                    }),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .text_size(px(11.0))
                                    .text_color(theme::text_secondary())
                                    .child(SharedString::from(truncate_label(&subtitle, 34))),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id(SharedString::from(format!("widget-agent-open-{}", sess.id)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.0))
                            .rounded(px(5.0))
                            .bg(if open_btn_selected {
                                theme::pill_blue_bg()
                            } else {
                                rgba(0x00000000).into()
                            })
                            .border_1()
                            .border_color(if open_btn_selected {
                                theme::border_accent()
                            } else {
                                rgba(0x00000000).into()
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::selected_bg()))
                            .child(icon(
                                IconName::ArrowUpRight,
                                14.0,
                                if open_btn_selected {
                                    theme::accent_blue()
                                } else if is_working {
                                    theme::text_muted()
                                } else {
                                    accent
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.focus_agent_session(sess_open_btn.clone(), window, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("widget-agent-close-{}", sess.id)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.0))
                            .rounded(px(5.0))
                            .bg(if close_btn_selected {
                                theme::danger_hover_bg()
                            } else {
                                rgba(0x00000000).into()
                            })
                            .border_1()
                            .border_color(if close_btn_selected {
                                theme::accent_red()
                            } else {
                                rgba(0x00000000).into()
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::danger_hover_bg()))
                            .child(icon(
                                IconName::X,
                                12.0,
                                if close_btn_selected {
                                    theme::accent_red()
                                } else {
                                    theme::text_muted()
                                },
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.dismiss_agent_session(&close_id, window, cx);
                                }),
                            ),
                    ),
            )
    }

    fn render_widget_slot(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.widgets.is_empty() {
            return None;
        }

        let mut slot = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(16.0))
            .pb(px(14.0))
            .pt(px(2.0));

        let widgets_focused = self.active_section == ActiveSection::Widgets;
        let sel_idx = self.selected_index;
        let sel_act = self.widget_action_index;
        let mut nav_idx = 0usize;

        // 1. Render AI Agent monitor cards at the top (1 card = full width, 2+ = 2-column grid)
        if !self.active_agents.is_empty() {
            let now_secs = unix_now_secs();
            let visible_agents: Vec<&AgentSession> = self.active_agents.iter().take(6).collect();
            for chunk in visible_agents.chunks(2) {
                let mut row = div().flex().flex_row().items_center().gap(px(8.0)).w_full();
                for sess in chunk {
                    let selected_action = if widgets_focused && sel_idx == nav_idx {
                        Some(sel_act)
                    } else {
                        None
                    };
                    row = row.child(self.render_agent_card(sess, now_secs, selected_action, cx));
                    nav_idx += 1;
                }
                slot = slot.child(row);
            }
        }

        // 2. Render any other custom plugin widgets
        let other_cards: Vec<WidgetCard> = self
            .widgets
            .sorted_cards()
            .into_iter()
            .filter(|c| matches!(c.kind, WidgetKind::Custom { .. }))
            .take(2)
            .collect();

        for card in other_cards {
            slot = slot.child(render_generic_widget_card(&card));
        }

        // 3. Render active Shell status bars
        for sess in self.active_shells.iter().take(2) {
            let selected_action = if widgets_focused && sel_idx == nav_idx {
                Some(sel_act)
            } else {
                None
            };
            slot = slot.child(self.render_active_shell_bar(sess, selected_action, cx));
            nav_idx += 1;
        }

        // 4. Render recently completed Shell cards (5-min unread rule, expandable read-only output)
        for entry in self.completed_widgets.iter().take(2) {
            let is_expanded = self.expanded_output_id.as_deref() == Some(entry.id.as_str());
            let selected_action = if widgets_focused && sel_idx == nav_idx {
                Some(sel_act)
            } else {
                None
            };
            slot = slot.child(self.render_completed_command_card(
                entry,
                is_expanded,
                true,
                selected_action,
                cx,
            ));
            nav_idx += 1;
        }

        Some(slot)
    }
}

fn builtin_search_item_icon(item: &SearchItem) -> Option<IconName> {
    match &item.action {
        SearchAction::OpenFileSearch { .. } => Some(IconName::Search),
        SearchAction::EnterShellMode { .. } | SearchAction::RunShell { .. } => {
            Some(IconName::Terminal)
        }
        SearchAction::OpenSettings => Some(IconName::Settings),
        SearchAction::TriggerPlugin { plugin_id, .. }
        | SearchAction::Custom { plugin_id, .. } => Some(match plugin_id.as_str() {
            PLUGIN_ID_CLIPBOARD => IconName::Clipboard,
            PLUGIN_ID_SCREENSHOT => IconName::Scissors,
            PLUGIN_ID_KEYMAP => IconName::Keyboard,
            PLUGIN_ID_ONTOP => IconName::Pin,
            _ => IconName::Puzzle,
        }),
        SearchAction::LaunchApp { .. } => {
            if item.kind == SearchItemKind::FileSearchTrigger {
                Some(IconName::Search)
            } else {
                None
            }
        }
    }
}

fn render_generic_widget_card(card: &WidgetCard) -> impl IntoElement {
    let status_color = match card.status {
        WidgetStatus::WaitingApproval | WidgetStatus::WaitingInput => theme::accent_amber(),
        WidgetStatus::Error => theme::accent_red(),
        WidgetStatus::Running => theme::accent_blue(),
        WidgetStatus::Completed => theme::accent_emerald(),
    };

    let card_icon = match &card.kind {
        WidgetKind::ShellProcess { .. } => IconName::Terminal,
        WidgetKind::AgentSession { .. } => IconName::Bot,
        WidgetKind::Custom { .. } => IconName::Puzzle,
    };

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(46.0))
        .px(px(14.0))
        .rounded(px(10.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(26.0))
                        .rounded(px(6.0))
                        .bg(theme::keycap_bg())
                        .child(icon(card_icon, 14.0, status_color)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(theme::text_primary())
                                .child(SharedString::from(card.title.clone())),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(theme::text_muted())
                                .child(SharedString::from(card.subtitle.clone())),
                        ),
                ),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(status_color)
                .child(SharedString::from(
                    card.badge
                        .clone()
                        .unwrap_or_else(|| format!("{}s", card.elapsed_secs)),
                )),
        )
}

fn format_agent_subtitle(project: &str, summary: &str, state: AgentState) -> String {
    let p = project.trim();
    let s = summary.trim();
    match (p.is_empty(), s.is_empty()) {
        (false, false) => format!("{p} · {s}"),
        (false, true) => p.to_string(),
        (true, false) => s.to_string(),
        (true, true) => state.label_zh().to_string(),
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

impl Focusable for LauncherView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for LauncherView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (adj, text) = self.active_input().text_for_range_utf16(range_utf16);
        *adjusted_range = Some(adj);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.active_input().selected_range_utf16(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.active_input().marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.active_input_mut().unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_input_mut()
            .replace_text_in_range_utf16(range_utf16, text);
        self.after_active_input_edited(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_input_mut().replace_and_mark_text_in_range_utf16(
            range_utf16,
            new_text,
            new_selected_range_utf16,
        );
        self.after_active_input_edited(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // Position the Windows IME candidate window directly beneath the active caret
        let base_x = match self.mode {
            PanelMode::Normal => 22.0_f32,
            PanelMode::Shell => 140.0_f32,
            PanelMode::FileSearch => {
                if self.file_scope_dir.is_some() {
                    150.0_f32
                } else {
                    44.0_f32
                }
            }
        };
        let approx_char_w = 10.5_f32;
        let offset_x = (base_x + (range_utf16.start as f32) * approx_char_w)
            .min(f32::from(element_bounds.size.width) - 40.0);
        Some(Bounds::new(
            point(
                element_bounds.origin.x + px(offset_x),
                element_bounds.origin.y + px(14.0),
            ),
            size(px(2.0), px(28.0)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.active_input().selected_range_utf16().end)
    }
}

impl Render for LauncherView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.visible.load(Ordering::SeqCst)
            && window.is_window_active()
            && !self.focus_handle.is_focused(window)
        {
            window.focus(&self.focus_handle, cx);
        }

        // In-place Artboard 06 File Search mode
        if self.mode == PanelMode::FileSearch {
            let stats = self.file_search.stats();
            let scope_label = self.file_scope_dir.as_ref().map(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .map(String::from)
                    .unwrap_or_else(|| p.display().to_string())
            });
            let segments = self.file_query.split_for_display_with_ime();
            let is_empty = self.file_query.is_empty();

            let mut body_row = div()
                .relative()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(render_file_list(
                    &self.file_results,
                    self.file_selected_index,
                    self.file_preview_open,
                    stats.clone(),
                    &self.file_list_scroll,
                    cx,
                ));

            if self.file_preview_open {
                body_row = body_row.child(render_preview_pane(
                    self.file_preview.as_ref(),
                    self.file_preview_loading,
                    cx,
                ));
            }

            if self.file_action_menu_open {
                if let Some(selected_item) = self.file_results.get(self.file_selected_index) {
                    body_row = body_row.child(render_file_action_menu(
                        selected_item,
                        self.file_action_selected_index,
                        self.file_preview_open,
                        cx,
                    ));
                }
            }

            return div()
                .id("superlauncher-root")
                .key_context("Launcher")
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::on_key_down))
                .flex()
                .flex_col()
                .size_full()
                .overflow_hidden()
                .bg(theme::panel_bg())
                .text_color(theme::text_primary())
                .child(render_file_search_header(
                    segments,
                    is_empty,
                    scope_label,
                    self.file_results.len(),
                    stats,
                    self.focus_handle.clone(),
                    cx,
                ))
                .child(body_row)
                .child(render_file_search_footer(
                    self.file_preview_open,
                    self.status_toast.as_deref(),
                    cx,
                ));
        }

        let shell_query = self.parsed_shell_query();
        let is_empty_query = self.query.as_str().trim().is_empty();
        let primary_count = self.visible_primary_len();
        let primary_slice = &self.search_output.primary[..primary_count];
        let total_apps = self.search_output.total_apps;

        let root = div()
            .id("superlauncher-root")
            .key_context("Launcher")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme::panel_bg())
            .text_color(theme::text_primary())
            .child(self.render_search_header(cx));

        let mut content = div()
            .id("launcher-body-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();

        if let Some(parsed) = shell_query {
            content = content.child(self.render_shell_mode_body(&parsed, cx));
        } else if is_empty_query {
            let expand_label = if self.expanded_recent {
                "收起".to_string()
            } else {
                format!("展开 ({total_apps})")
            };

            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .px(px(16.0))
                    .pt(px(12.0))
                    .pb(px(14.0))
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme::text_secondary())
                                    .child("最近使用"),
                            )
                            .when(total_apps > COLLAPSED_RECENT_COUNT, |el| {
                                el.child(
                                    div()
                                        .id("toggle-expand-recent")
                                        .text_size(px(12.0))
                                        .text_color(theme::text_muted())
                                        .hover(|s| s.text_color(theme::text_primary()))
                                        .cursor_pointer()
                                        .child(SharedString::from(expand_label))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, window, cx| {
                                                this.expanded_recent = !this.expanded_recent;
                                                this.refresh_search();
                                                this.sync_window_height(window);
                                                cx.notify();
                                            }),
                                        ),
                                )
                            }),
                    )
                    .child(if primary_slice.is_empty() {
                        div()
                            .py(px(24.0))
                            .text_center()
                            .text_size(px(13.0))
                            .text_color(theme::text_muted())
                            .child("未在开始菜单发现可用应用")
                            .into_any_element()
                    } else {
                        self.render_grid_rows(primary_slice, ActiveSection::Primary, cx)
                            .into_any_element()
                    }),
            );

            // Custom Widget Slot beneath grid (collapsed to 0px when empty)
            if let Some(slot) = self.render_widget_slot(cx) {
                content = content.child(slot);
            }
        } else {
            let mut body = div()
                .flex()
                .flex_col()
                .px(px(16.0))
                .pt(px(10.0))
                .pb(px(14.0))
                .gap(px(10.0));

            if !primary_slice.is_empty() {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .px(px(4.0))
                                .text_size(px(12.0))
                                .text_color(theme::text_secondary())
                                .child("最佳匹配"),
                        )
                        .child(self.render_grid_rows(primary_slice, ActiveSection::Primary, cx)),
                );
            }

            if !self.search_output.recommendations.is_empty() {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .px(px(4.0))
                                .text_size(px(12.0))
                                .text_color(theme::text_secondary())
                                .child("匹配推荐"),
                        )
                        .child(self.render_grid_rows(
                            &self.search_output.recommendations,
                            ActiveSection::Recommendations,
                            cx,
                        )),
                );
            }

            content = content.child(body);

            if let Some(slot) = self.render_widget_slot(cx) {
                content = content.child(slot);
            }
        }

        if let Some(msg) = &self.status_toast {
            content = content.child(
                div()
                    .mx(px(16.0))
                    .mb(px(12.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .text_size(px(12.0))
                    .text_color(theme::text_secondary())
                    .child(SharedString::from(msg.clone())),
            );
        }

        root.child(content)
    }
}
