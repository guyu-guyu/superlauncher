#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! SuperLauncher main entry point (GPUI + Win32 native integration + M2 Built-in Terminal).

#[macro_use]
mod logging;
mod assets;
mod cli_hook;
mod clipboard_view;
mod file_search_view;
mod icons;
mod launcher_view;
mod settings_view;
mod terminal_view;
mod theme;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, Bounds, Focusable, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowHandle, WindowKind, WindowOptions, prelude::*, px, size,
};
use gpui_platform::application;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sl_agent_monitor::{AgentMonitor, AgentMonitorEvent};
use sl_core::{AppConfig, SearchEngine, UsageStore};
use sl_platform_win::PlatformEvent;
use sl_platform_win::agent_window::focus_agent_window;
use sl_platform_win::apps::scan_start_menu_apps;
use sl_platform_win::hotkey::HotkeyHandle;
use sl_platform_win::icons::spawn_icon_extraction;
#[cfg(feature = "dev-logging")]
use sl_platform_win::memory::current_working_set_mb;
use sl_platform_win::memory::trim_working_set;
use sl_platform_win::tray::TrayController;
use sl_platform_win::window::{
    apply_window_theme, configure_launcher_window, configure_terminal_window,
    position_window_at_cursor, show_and_focus_normal_window, show_and_focus_window,
};
use sl_plugin_clipboard::{ClipboardEvent, ClipboardPlugin};
use sl_plugin_host::PluginHost;
use sl_plugin_keymap::KeymapPlugin;
use sl_plugin_ontop::AlwaysOnTopPlugin;
use sl_plugin_screenshot::ScreenshotPlugin;
use sl_search_file::{FileSearchService, FilterPolicy};
use sl_terminal::{ShellHistoryStore, ShellKind, TerminalEvent, TerminalManager};

use crate::assets::SlAssets;
use crate::clipboard_view::{ClipboardWindowView, dimensions_for_layout};
use crate::launcher_view::{AppCommand, LauncherView, PANEL_WIDTH};
use crate::settings_view::{
    SETTINGS_WINDOW_HEIGHT, SETTINGS_WINDOW_WIDTH, SettingsTab, SettingsView,
};
use crate::terminal_view::{TERMINAL_WINDOW_HEIGHT, TERMINAL_WINDOW_WIDTH, TerminalView};

fn extract_hwnd(window: &gpui::Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

fn main() {
    // Fast-path CLI subcommand: `superlauncher hook agent ...`
    // Runs before any GPUI, logging, or tray initialization (< 10 ms, zero GUI).
    let cli_args: Vec<String> = std::env::args().collect();
    if cli_args.len() >= 3
        && cli_args[1].eq_ignore_ascii_case("hook")
        && cli_args[2].eq_ignore_ascii_case("agent")
    {
        std::process::exit(cli_hook::run_agent_hook_cli(&cli_args[3..]));
    }

    let _log_file = logging::init_logging();

    let config_path = AppConfig::default_path();
    let config = AppConfig::load_or_default(&config_path);
    theme::set_dark_mode(theme::resolve_is_dark(config.theme));
    let usage_path = UsageStore::default_path();
    let usage = UsageStore::load_or_default(&usage_path);

    let default_shell = ShellKind::from_config(&config.default_shell);
    let terminal_font_override = config.terminal_font_family.clone();
    let shell_history_path = ShellHistoryStore::default_path();
    let terminal_mgr = Arc::new(TerminalManager::new(default_shell, shell_history_path));
    let extra_file_roots: Vec<std::path::PathBuf> = config
        .file_search_roots
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    let file_search =
        FileSearchService::start_background(extra_file_roots, FilterPolicy::default_lumen());
    let agent_monitor = match AgentMonitor::start_default() {
        Ok(mon) => {
            dev_log!("AI Agent Named Pipe monitor listening on {}", mon.pipe_name());
            Some(Arc::new(mon))
        }
        Err(err) => {
            log::warn!("Failed to start AI Agent Named Pipe monitor: {err}");
            None
        }
    };

    let plugin_host = Arc::new(PluginHost::new());
    let (keymap_plugin, keymap_handle) = KeymapPlugin::new();
    if let Err(err) = plugin_host.register(Box::new(keymap_plugin), false) {
        log::warn!("Failed to register keymap plugin: {err}");
    }
    let (ontop_plugin, ontop_handle) = AlwaysOnTopPlugin::new();
    if let Err(err) = plugin_host.register(Box::new(ontop_plugin), false) {
        log::warn!("Failed to register always-on-top plugin: {err}");
    }
    let clipboard_handle = match ClipboardPlugin::new() {
        Ok((clipboard_plugin, handle)) => {
            if let Err(err) = plugin_host.register(Box::new(clipboard_plugin), true) {
                log::warn!("Failed to register clipboard plugin: {err}");
            }
            Some(handle)
        }
        Err(err) => {
            log::warn!("Failed to initialize clipboard store: {err}");
            None
        }
    };
    let (screenshot_plugin, screenshot_handle) = ScreenshotPlugin::new();
    if let Err(err) = plugin_host.register(Box::new(screenshot_plugin), true) {
        log::warn!("Failed to register screenshot plugin: {err}");
    }
    match plugin_host.scan_and_load_external_plugins() {
        Ok(report) => {
            dev_log!(
                "External WASM plugins scan complete: discovered={}, loaded={}, errors={}",
                report.discovered,
                report.newly_loaded.len(),
                report.errors.len()
            );
            for err in &report.errors {
                log::warn!("External WASM plugin error: {err}");
            }
        }
        Err(err) => {
            log::warn!("Failed to scan external WASM plugins: {err}");
        }
    }

    let apps = scan_start_menu_apps();
    let indexed_app_count = apps.len();
    dev_log!(
        "SuperLauncher M3 starting: indexed {} apps, hotkey={}, default_shell={}",
        indexed_app_count,
        config.hotkey,
        default_shell.display_name()
    );

    let (event_tx, event_rx) = flume::unbounded::<PlatformEvent>();
    let (app_cmd_tx, app_cmd_rx) = flume::unbounded::<AppCommand>();
    spawn_icon_extraction(apps.clone(), event_tx.clone());
    let engine = SearchEngine::new(apps);
    let hotkey_handle = Arc::new(HotkeyHandle::spawn(&config.hotkey, event_tx.clone()));
    let _tray_guard = match TrayController::new(event_tx.clone()) {
        Ok(tray) => Some(tray),
        Err(err) => {
            log::warn!("Failed to create system tray icon: {err}");
            None
        }
    };

    let terminal_mgr_run = Arc::clone(&terminal_mgr);
    let file_search_run = Arc::clone(&file_search);
    let agent_monitor_run = agent_monitor.clone();
    let plugin_host_run = Arc::clone(&plugin_host);
    let keymap_handle_run = keymap_handle.clone();
    let ontop_handle_run = ontop_handle.clone();
    let clipboard_handle_run = clipboard_handle.clone();
    let screenshot_handle_run = screenshot_handle.clone();
    let hotkey_handle_run = Arc::clone(&hotkey_handle);
    let config_for_settings = Rc::new(RefCell::new(config.clone()));
    let config_path_for_settings = config_path.clone();
    let app_cmd_tx_for_events = app_cmd_tx.clone();
    let app_cmd_tx_for_settings = app_cmd_tx.clone();

    application().with_assets(SlAssets).run(move |cx: &mut App| {
        let initial_height = 198.0_f32;
        let bounds = Bounds::centered(None, size(px(PANEL_WIDTH), px(initial_height)), cx);

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Blurred,
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        };

        let term_for_launcher = Arc::clone(&terminal_mgr_run);
        let agent_for_launcher = agent_monitor_run.clone();
        let file_for_launcher = Arc::clone(&file_search_run);
        let plugin_for_launcher = Arc::clone(&plugin_host_run);
        let config_path_for_launcher = config_path.clone();
        let cmd_tx_for_launcher = app_cmd_tx.clone();

        let open_task = cx.open_window(window_options, move |window, cx| {
            let hwnd = extract_hwnd(window);
            if let Some(raw) = hwnd {
                configure_launcher_window(raw);
                apply_window_theme(raw, theme::is_dark_mode());
            }

            let view = cx.new(|cx| {
                LauncherView::new(
                    config,
                    config_path_for_launcher,
                    engine,
                    usage,
                    usage_path,
                    term_for_launcher,
                    agent_for_launcher,
                    file_for_launcher,
                    plugin_for_launcher,
                    cmd_tx_for_launcher,
                    hwnd,
                    window,
                    cx,
                )
            });
            let focus = view.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            view
        });

        cx.activate(true);

        let terminal_window_slot: Rc<RefCell<Option<WindowHandle<TerminalView>>>> =
            Rc::new(RefCell::new(None));
        let settings_window_slot: Rc<RefCell<Option<WindowHandle<SettingsView>>>> =
            Rc::new(RefCell::new(None));
        let clipboard_window_slot: Rc<RefCell<Option<WindowHandle<ClipboardWindowView>>>> =
            Rc::new(RefCell::new(None));

        // Task 1: Bridge Win32 hotkey/tray events onto GPUI's main loop.
        let term_for_quit = Arc::clone(&terminal_mgr_run);
        let term_for_events = Arc::clone(&terminal_mgr_run);
        let agent_for_quit = agent_monitor_run.clone();
        let agent_for_events = agent_monitor_run.clone();
        let agent_for_tick = agent_monitor_run.clone();
        let agent_for_cmd = agent_monitor_run.clone();
        let term_win_for_events = Rc::clone(&terminal_window_slot);
        let term_win_for_cmds = Rc::clone(&terminal_window_slot);
        let settings_win_for_file = Rc::clone(&settings_window_slot);
        let settings_win_for_clip = Rc::clone(&settings_window_slot);
        let settings_win_for_cmds = Rc::clone(&settings_window_slot);
        let clip_win_for_events = Rc::clone(&clipboard_window_slot);
        let clip_win_for_cmds = Rc::clone(&clipboard_window_slot);
        let file_search_for_settings = Arc::clone(&file_search_run);
        let plugin_host_for_settings = Arc::clone(&plugin_host_run);
        let plugin_host_for_clip = Arc::clone(&plugin_host_run);
        let plugin_host_for_quit = Arc::clone(&plugin_host_run);
        let keymap_for_settings = keymap_handle_run.clone();
        let ontop_for_settings = ontop_handle_run.clone();
        let clipboard_for_settings = clipboard_handle_run.clone();
        let screenshot_for_settings = screenshot_handle_run.clone();
        let clipboard_for_cmds = clipboard_handle_run.clone();
        let clipboard_for_events = clipboard_handle_run.clone();
        let cmd_tx_for_clip_events = app_cmd_tx.clone();
        let cmd_tx_for_clip_win = app_cmd_tx.clone();

        cx.spawn(async move |cx| {
            let launcher_handle = match open_task.await {
                Ok(handle) => handle,
                Err(err) => {
                    log::error!("Failed to open main launcher window: {err}");
                    let _ = cx.update(|cx| cx.quit());
                    return;
                }
            };

            // Bring window to foreground outside any `App` borrow to prevent WndProc re-entry.
            if let Ok(Some(hwnd)) = launcher_handle.read_with(cx, |view, _| view.hwnd()) {
                show_and_focus_window(hwnd);
                let _ = launcher_handle.update(cx, |view, window, cx| {
                    view.focus_input(window, cx);
                });
            }

            // Spawn Task 2: Bridge ConPTY TerminalEvent updates to UI with zero wasted redraws
            let term_rx = term_for_events.event_receiver();
            let launcher_for_term = launcher_handle;
            let term_win_ref = Rc::clone(&term_win_for_events);
            cx.spawn(async move |cx| {
                while let Ok(ev) = term_rx.recv_async().await {
                    match ev {
                        TerminalEvent::ScreenUpdated { session_id } => {
                            // Fast-path: ONLY wake the visible TerminalView; never touch hidden LauncherView!
                            let maybe_term_win = *term_win_ref.borrow();
                            if let Some(term_win) = maybe_term_win {
                                let _ = term_win.update(cx, |view, _window, cx| {
                                    view.refresh_screen_if_watching(&session_id, cx);
                                });
                            }
                        }
                        TerminalEvent::SessionExited {
                            session_id,
                            exit_code,
                        } => {
                            #[cfg(feature = "dev-logging")]
                            dev_log!(
                                "UI observed session {} exited with code {}",
                                session_id,
                                exit_code
                            );
                            #[cfg(not(feature = "dev-logging"))]
                            let _ = (session_id, exit_code);

                            let _ = launcher_for_term.update(cx, |view, window, cx| {
                                view.sync_shell_widgets(window, cx);
                            });
                            let maybe_term_win = *term_win_ref.borrow();
                            if let Some(term_win) = maybe_term_win {
                                let _ = term_win.update(cx, |view, _window, cx| {
                                    view.refresh_from_manager(cx);
                                });
                            }
                        }
                        TerminalEvent::SessionsChanged => {
                            let _ = launcher_for_term.update(cx, |view, window, cx| {
                                view.sync_shell_widgets(window, cx);
                            });
                            let maybe_term_win = *term_win_ref.borrow();
                            if let Some(term_win) = maybe_term_win {
                                let _ = term_win.update(cx, |view, _window, cx| {
                                    view.refresh_from_manager(cx);
                                });
                            }
                        }
                    }
                }
            })
            .detach();

            // Spawn Task 2b: Bridge AI Agent Named Pipe updates to LauncherView
            if let Some(agent_mon) = agent_for_events.clone() {
                let agent_rx = agent_mon.event_receiver();
                let launcher_for_agent = launcher_handle;
                cx.spawn(async move |cx| {
                    while let Ok(ev) = agent_rx.recv_async().await {
                        match ev {
                            AgentMonitorEvent::SessionsChanged => {
                                dev_trace!("AI Agent sessions changed -> refreshing widget slot");
                                let _ = launcher_for_agent.update(cx, |view, window, cx| {
                                    view.sync_agent_widgets(window, cx);
                                });
                            }
                        }
                    }
                })
                .detach();
            }

            // Spawn Task 2c: Bridge FileSearchService index updates to LauncherView & open SettingsView
            let file_rx = file_search_run.change_receiver();
            let launcher_for_file = launcher_handle;
            cx.spawn(async move |cx| {
                while file_rx.recv_async().await.is_ok() {
                    let _ = launcher_for_file.update(cx, |view, _window, cx| {
                        view.on_file_index_updated(cx);
                    });
                    let maybe_settings = *settings_win_for_file.borrow();
                    if let Some(settings_win) = maybe_settings {
                        let _ = settings_win.update(cx, |view, _window, cx| {
                            view.on_file_index_updated(cx);
                        });
                    }
                }
            })
            .detach();

            // Spawn Task 2d: Bridge async SIMD FileSearchService responses back to LauncherView (0ms UI typing)
            let search_res_rx = file_search_run.search_result_receiver();
            let launcher_for_search_res = launcher_handle;
            cx.spawn(async move |cx| {
                while let Ok(resp) = search_res_rx.recv_async().await {
                    let _ = launcher_for_search_res.update(cx, |view, _window, cx| {
                        view.apply_file_search_response(resp, cx);
                    });
                }
            })
            .detach();

            // Spawn Task 2e: Bridge ClipboardPlugin events (Alt+V / Win+V OpenPanel & HistoryChanged)
            if let Some(clip_handle) = clipboard_for_events.clone() {
                let clip_rx = clip_handle.event_receiver();
                cx.spawn(async move |cx| {
                    while let Ok(ev) = clip_rx.recv_async().await {
                        match ev {
                            ClipboardEvent::OpenPanel => {
                                dev_trace!("Clipboard hotkey triggered -> opening standalone popup at cursor");
                                let _ = cmd_tx_for_clip_events.send(AppCommand::OpenClipboard);
                            }
                            ClipboardEvent::HistoryChanged => {
                                let maybe_clip = *clip_win_for_events.borrow();
                                if let Some(clip_win) = maybe_clip {
                                    let _ = clip_win.update(cx, |view, _window, cx| {
                                        view.on_history_changed(cx);
                                    });
                                }
                                let maybe_settings = *settings_win_for_clip.borrow();
                                if let Some(settings_win) = maybe_settings {
                                    let _ = settings_win.update(cx, |view, _window, cx| {
                                        view.on_clipboard_history_changed(cx);
                                    });
                                }
                            }
                        }
                    }
                })
                .detach();
            }

            // Spawn Task 3: 1-second tick ONLY refreshes UI when there are active shell or AI Agent sessions
            let term_for_tick = Arc::clone(&term_for_events);
            let launcher_for_tick = launcher_handle;
            let term_win_for_tick = Rc::clone(&term_win_for_events);
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let has_shells = !term_for_tick.active_sessions().is_empty();
                    let has_agents = agent_for_tick
                        .as_ref()
                        .is_some_and(|m| m.has_active_sessions());
                    if !has_shells && !has_agents {
                        continue;
                    }
                    if has_shells {
                        let _ = launcher_for_tick.update(cx, |view, window, cx| {
                            view.sync_shell_widgets(window, cx);
                        });
                        let maybe_term_win = *term_win_for_tick.borrow();
                        if let Some(term_win) = maybe_term_win {
                            let _ = term_win.update(cx, |view, _window, cx| {
                                view.refresh_from_manager(cx);
                            });
                        }
                    }
                    if has_agents {
                        let _ = launcher_for_tick.update(cx, |view, window, cx| {
                            view.sync_agent_widgets(window, cx);
                        });
                    }
                }
            })
            .detach();

            // Spawn Task 4: Handle AppCommand (OpenTerminal / OpenSettings / ConfigUpdated) cleanly outside any App borrow
            let term_for_cmd = Arc::clone(&term_for_events);
            let font_override_for_cmd = terminal_font_override.clone();
            let launcher_for_cmd = launcher_handle;
            let cfg_shared_for_cmd = Rc::clone(&config_for_settings);
            let cmd_tx_for_settings_win = app_cmd_tx_for_settings.clone();
            let event_tx_for_cmds = event_tx.clone();
            let hotkey_for_cmds = Arc::clone(&hotkey_handle_run);
            cx.spawn(async move |cx| {
                while let Ok(cmd) = app_cmd_rx.recv_async().await {
                    match cmd {
                        AppCommand::ConfigUpdated(new_cfg) => {
                            let prev_hotkey = cfg_shared_for_cmd.borrow().hotkey.clone();
                            if new_cfg.hotkey != prev_hotkey {
                                if let Err(err) = hotkey_for_cmds.update_hotkey(&new_cfg.hotkey) {
                                    log::warn!(
                                        "Failed to hot-reload main panel hotkey '{}': {err}",
                                        new_cfg.hotkey
                                    );
                                } else {
                                    dev_log!(
                                        "Hot-reloaded main panel hotkey -> '{}'",
                                        new_cfg.hotkey
                                    );
                                }
                            }
                            let is_dark = theme::resolve_is_dark(new_cfg.theme);
                            theme::set_dark_mode(is_dark);
                            *cfg_shared_for_cmd.borrow_mut() = new_cfg.clone();
                            let _ = launcher_for_cmd.update(cx, |view, _window, cx| {
                                if let Some(hwnd) = view.hwnd() {
                                    apply_window_theme(hwnd, is_dark);
                                }
                                view.apply_config_update(new_cfg, cx);
                            });
                            if let Some(settings_win) = *settings_win_for_cmds.borrow() {
                                let _ = settings_win.update(cx, |view, _window, cx| {
                                    if let Some(hwnd) = view.hwnd() {
                                        apply_window_theme(hwnd, is_dark);
                                    }
                                    cx.notify();
                                });
                            }
                            if let Some(clip_win) = *clip_win_for_cmds.borrow() {
                                let _ = clip_win.update(cx, |view, _window, cx| {
                                    if let Some(hwnd) = view.hwnd() {
                                        apply_window_theme(hwnd, is_dark);
                                    }
                                    cx.notify();
                                });
                            }
                            if let Some(term_win) = *term_win_for_cmds.borrow() {
                                let _ = term_win.update(cx, |view, _window, cx| {
                                    if let Some(hwnd) = view.hwnd() {
                                        apply_window_theme(hwnd, is_dark);
                                    }
                                    cx.notify();
                                });
                            }
                        }
                        AppCommand::ExternalPluginsChanged => {
                            let _ = launcher_for_cmd.update(cx, |view, window, cx| {
                                view.sync_external_plugin_widgets(window, cx);
                            });
                        }
                        AppCommand::OpenClipboard => {
                            let Some(clip_handle) = clipboard_for_cmds.clone() else {
                                continue;
                            };
                            let existing = *clip_win_for_cmds.borrow();
                            if let Some(clip_win) = existing {
                                if let Ok((hwnd_opt, w, h)) = clip_win.update(cx, |view, window, cx| {
                                    view.prepare_show(window, cx)
                                }) {
                                    if let Some(hwnd) = hwnd_opt {
                                        position_window_at_cursor(hwnd, w as i32, h as i32);
                                        show_and_focus_window(hwnd);
                                    }
                                    let _ = clip_win.update(cx, |view, window, cx| {
                                        view.focus_input(window, cx);
                                    });
                                    continue;
                                } else {
                                    *clip_win_for_cmds.borrow_mut() = None;
                                }
                            }

                            let (init_w, init_h) = dimensions_for_layout(clip_handle.config().layout_mode);
                            let plugin_host_clone = Arc::clone(&plugin_host_for_clip);
                            let cmd_tx_clone = cmd_tx_for_clip_win.clone();
                            let open_res = cx.update(|cx| {
                                let bounds = Bounds::centered(
                                    None,
                                    size(px(init_w), px(init_h)),
                                    cx,
                                );
                                let opts = WindowOptions {
                                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                                    titlebar: None,
                                    focus: true,
                                    show: true,
                                    kind: WindowKind::PopUp,
                                    is_movable: true,
                                    is_resizable: false,
                                    is_minimizable: false,
                                    window_background: WindowBackgroundAppearance::Blurred,
                                    window_decorations: Some(WindowDecorations::Client),
                                    ..Default::default()
                                };
                                cx.open_window(opts, move |window, cx| {
                                    let hwnd = extract_hwnd(window);
                                    if let Some(raw) = hwnd {
                                        configure_launcher_window(raw);
                                        apply_window_theme(raw, theme::is_dark_mode());
                                        position_window_at_cursor(raw, init_w as i32, init_h as i32);
                                    }
                                    let view = cx.new(|cx| {
                                        ClipboardWindowView::new(
                                            clip_handle,
                                            plugin_host_clone,
                                            cmd_tx_clone,
                                            hwnd,
                                            window,
                                            cx,
                                        )
                                    });
                                    let focus = view.read(cx).focus_handle(cx);
                                    window.focus(&focus, cx);
                                    view
                                })
                            });

                            if let Ok(new_handle) = open_res.await {
                                *clip_win_for_cmds.borrow_mut() = Some(new_handle);
                                if let Ok((Some(hwnd), (w, h))) = new_handle.read_with(cx, |view, _| {
                                    (view.hwnd(), view.layout_dimensions())
                                }) {
                                    position_window_at_cursor(hwnd, w as i32, h as i32);
                                    show_and_focus_window(hwnd);
                                    let _ = new_handle.update(cx, |view, window, cx| {
                                        view.focus_input(window, cx);
                                    });
                                }
                                dev_log!("Opened standalone CopyBox-style clipboard popup window");
                            }
                        }
                        AppCommand::OpenTerminal { session_id } => {
                            let existing = *term_win_for_cmds.borrow();
                            if let Some(term_win) = existing {
                                if let Ok(hwnd_opt) = term_win.update(cx, |view, _window, cx| {
                                    view.select_session(session_id.clone(), cx);
                                    view.hwnd()
                                }) {
                                    if let Some(hwnd) = hwnd_opt {
                                        show_and_focus_normal_window(hwnd);
                                    }
                                    let _ = term_win.update(cx, |view, window, cx| {
                                        view.focus_terminal(window, cx);
                                    });
                                    continue;
                                } else {
                                    // Window was closed externally; recreate below
                                    *term_win_for_cmds.borrow_mut() = None;
                                }
                            }

                            let mgr_clone = Arc::clone(&term_for_cmd);
                            let sid_clone = session_id.clone();
                            let font_clone = font_override_for_cmd.clone();
                            let open_res = cx.update(|cx| {
                                let bounds = Bounds::centered(
                                    None,
                                    size(px(TERMINAL_WINDOW_WIDTH), px(TERMINAL_WINDOW_HEIGHT)),
                                    cx,
                                );
                                let opts = WindowOptions {
                                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                                    titlebar: None,
                                    focus: true,
                                    show: true,
                                    kind: WindowKind::Normal,
                                    is_movable: true,
                                    is_resizable: true,
                                    is_minimizable: false,
                                    window_background: WindowBackgroundAppearance::Blurred,
                                    window_decorations: Some(WindowDecorations::Client),
                                    ..Default::default()
                                };
                                cx.open_window(opts, move |window, cx| {
                                    let hwnd = extract_hwnd(window);
                                    if let Some(raw) = hwnd {
                                        configure_terminal_window(raw);
                                        apply_window_theme(raw, theme::is_dark_mode());
                                    }
                                    let view = cx.new(|cx| {
                                        TerminalView::new(mgr_clone, sid_clone, font_clone, hwnd, cx)
                                    });
                                    let focus = view.read(cx).focus_handle(cx);
                                    window.focus(&focus, cx);
                                    view
                                })
                            });

                            if let Ok(new_handle) = open_res.await {
                                *term_win_for_cmds.borrow_mut() = Some(new_handle);
                                if let Ok(Some(hwnd)) =
                                    new_handle.read_with(cx, |view, _| view.hwnd())
                                {
                                    show_and_focus_normal_window(hwnd);
                                    let _ = new_handle.update(cx, |view, window, cx| {
                                        view.focus_terminal(window, cx);
                                    });
                                }
                                dev_log!("Opened built-in mini terminal window");
                            }
                        }
                        AppCommand::OpenSettings | AppCommand::OpenSettingsTab(_) => {
                            let target_tab = match cmd {
                                AppCommand::OpenSettingsTab(tab) => tab,
                                _ => SettingsTab::AgentHooks,
                            };
                            let existing = *settings_win_for_cmds.borrow();
                            if let Some(settings_win) = existing {
                                if let Ok(hwnd_opt) = settings_win.update(cx, |view, _window, cx| {
                                    view.prepare_show(Some(target_tab.clone()), cx)
                                }) {
                                    if let Some(hwnd) = hwnd_opt {
                                        show_and_focus_normal_window(hwnd);
                                    }
                                    let _ = settings_win.update(cx, |view, window, cx| {
                                        view.focus_view(window, cx);
                                    });
                                    continue;
                                } else {
                                    *settings_win_for_cmds.borrow_mut() = None;
                                }
                            }

                            let cfg_clone = cfg_shared_for_cmd.borrow().clone();
                            let cfg_path_clone = config_path_for_settings.clone();
                            let mgr_clone = Arc::clone(&term_for_cmd);
                            let file_search_clone = Arc::clone(&file_search_for_settings);
                            let plugin_host_clone = Arc::clone(&plugin_host_for_settings);
                            let keymap_clone = keymap_for_settings.clone();
                            let ontop_clone = ontop_for_settings.clone();
                            let clipboard_clone = clipboard_for_settings.clone();
                            let screenshot_clone = screenshot_for_settings.clone();
                            let settings_cmd_tx = cmd_tx_for_settings_win.clone();
                            let open_res = cx.update(|cx| {
                                let bounds = Bounds::centered(
                                    None,
                                    size(px(SETTINGS_WINDOW_WIDTH), px(SETTINGS_WINDOW_HEIGHT)),
                                    cx,
                                );
                                let opts = WindowOptions {
                                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                                    titlebar: None,
                                    focus: true,
                                    show: true,
                                    kind: WindowKind::Normal,
                                    is_movable: true,
                                    is_resizable: false,
                                    is_minimizable: false,
                                    window_background: WindowBackgroundAppearance::Blurred,
                                    window_decorations: Some(WindowDecorations::Client),
                                    ..Default::default()
                                };
                                cx.open_window(opts, move |window, cx| {
                                    let hwnd = extract_hwnd(window);
                                    if let Some(raw) = hwnd {
                                        configure_terminal_window(raw);
                                        apply_window_theme(raw, theme::is_dark_mode());
                                    }
                                    let view = cx.new(|cx| {
                                        let mut sv = SettingsView::new(
                                            cfg_clone,
                                            cfg_path_clone,
                                            indexed_app_count,
                                            mgr_clone,
                                            file_search_clone,
                                            plugin_host_clone,
                                            keymap_clone,
                                            ontop_clone,
                                            clipboard_clone,
                                            screenshot_clone,
                                            settings_cmd_tx,
                                            hwnd,
                                            cx,
                                        );
                                        sv.prepare_show(Some(target_tab), cx);
                                        sv
                                    });
                                    let focus = view.read(cx).focus_handle(cx);
                                    window.focus(&focus, cx);
                                    view
                                })
                            });

                            if let Ok(new_handle) = open_res.await {
                                *settings_win_for_cmds.borrow_mut() = Some(new_handle);
                                if let Ok(Some(hwnd)) =
                                    new_handle.read_with(cx, |view, _| view.hwnd())
                                {
                                    show_and_focus_normal_window(hwnd);
                                    let _ = new_handle.update(cx, |view, window, cx| {
                                        view.focus_view(window, cx);
                                    });
                                }
                                dev_log!("Opened Settings window (Agent Hook installer)");
                            }
                        }
                        AppCommand::FocusAgentWindow {
                            id,
                            hwnd,
                            pid,
                            window_title,
                            dismiss_after_focus,
                        } => {
                            if dismiss_after_focus {
                                if let Some(mon) = &agent_for_cmd {
                                    mon.remove_session(&id);
                                }
                            }
                            match focus_agent_window(hwnd, pid, window_title.as_deref()) {
                                Ok(true) => {
                                    dev_log!(
                                        "Focused AI Agent '{}' window (hwnd={:?}, pid={:?})",
                                        id,
                                        hwnd,
                                        pid
                                    );
                                }
                                Ok(false) => {
                                    dev_log!(
                                        "No matching visible window found for AI Agent '{}' (hwnd={:?}, pid={:?}, title={:?})",
                                        id,
                                        hwnd,
                                        pid,
                                        window_title
                                    );
                                }
                                Err(err) => {
                                    log::warn!("Failed to focus AI Agent '{}' window: {err}", id);
                                }
                            }
                        }
                        AppCommand::QuitApp => {
                            let _ = event_tx_for_cmds.send(PlatformEvent::Quit);
                        }
                    }
                }
            })
            .detach();

            // Main platform event loop
            while let Ok(event) = event_rx.recv_async().await {
                match event {
                    PlatformEvent::ToggleMainPanel => {
                        dev_trace!("Hotkey triggered: ToggleMainPanel");
                        if let Ok((true, Some(hwnd))) = launcher_handle
                            .update(cx, |view, window, cx| view.prepare_toggle(window, cx))
                        {
                            show_and_focus_window(hwnd);
                            let _ = launcher_handle.update(cx, |view, window, cx| {
                                view.focus_input(window, cx);
                            });
                        }
                    }
                    PlatformEvent::ShowMainPanel => {
                        dev_trace!("Tray triggered: ShowMainPanel");
                        if let Ok(Some(hwnd)) = launcher_handle
                            .update(cx, |view, window, cx| view.prepare_show(window, cx))
                        {
                            show_and_focus_window(hwnd);
                            let _ = launcher_handle.update(cx, |view, window, cx| {
                                view.focus_input(window, cx);
                            });
                        }
                    }
                    PlatformEvent::OpenSettings => {
                        dev_trace!("Tray triggered: OpenSettings");
                        let _ = app_cmd_tx_for_events.send(AppCommand::OpenSettings);
                    }
                    PlatformEvent::TrimMemoryNow => {
                        trim_working_set();
                        dev_log!(
                            "Manual memory trim complete; Working Set = {:.2} MiB",
                            current_working_set_mb()
                        );
                    }
                    PlatformEvent::IconsUpdated(updates) => {
                        let _ = launcher_handle.update(cx, |view, _window, cx| {
                            view.apply_icon_updates(updates, cx);
                        });
                    }
                    PlatformEvent::Quit => {
                        dev_log!("Quitting SuperLauncher; shutting down plugins, ConPTY & Agent monitor");
                        plugin_host_for_quit.shutdown_all();
                        term_for_quit.kill_all();
                        if let Some(mon) = &agent_for_quit {
                            mon.shutdown();
                        }
                        let _ = cx.update(|cx| cx.quit());
                        break;
                    }
                }
            }
        })
        .detach();
    });
}
