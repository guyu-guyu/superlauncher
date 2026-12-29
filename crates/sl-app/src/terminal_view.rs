//! Built-in mini terminal window (ELYTerminal-inspired, matching Artboard 05 right
//! in `docs/prototype-preview.png`).
//!
//! Frameless Win11 rounded dark frosted GPUI window:
//! - Top titlebar: `[>_] 内置终端 [PowerShell]` (draggable) | `完结自动关闭` toggle + panel close `×` ONLY
//! - Left sidebar: `活跃会话 (N)` + `+` new shell button, per-session kill `×`, and `已结束` list
//! - Right pane: TrueColor `alacritty_terminal` grid renderer, block cursor, direct ConPTY keyboard input,
//!   and lightweight bottom status bar.

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Context, FocusHandle, Focusable, FontFallbacks, FontStyle, FontWeight, HighlightStyle,
    KeyDownEvent, MouseButton, ScrollEvent, SharedString, StyledText, UnderlineStyle, Window, div,
    prelude::*, px, rgb, rgba,
};
use sl_platform_win::memory::current_working_set_mb;
use sl_platform_win::window::{begin_window_drag, hide_window};
use sl_terminal::{SessionState, SessionSummary, TerminalManager, TerminalSnapshot};

use crate::icons::{IconName, icon};
use crate::theme;

pub const TERMINAL_WINDOW_WIDTH: f32 = 820.0;
pub const TERMINAL_WINDOW_HEIGHT: f32 = 480.0;

const TERM_FONT_SIZE: f32 = 12.5;
const TERM_LINE_HEIGHT: f32 = 18.0;

/// Ordered preference list of Nerd Fonts for Oh My Posh / Powerline glyph rendering.
const PREFERRED_NERD_FONTS: &[&str] = &[
    "CaskaydiaCove Nerd Font Mono",
    "CaskaydiaCove Nerd Font",
    "CaskaydiaCove NF",
    "CaskaydiaMono Nerd Font Mono",
    "CaskaydiaMono Nerd Font",
    "CaskaydiaMono NF",
    "JetBrainsMono Nerd Font Mono",
    "JetBrainsMono Nerd Font",
    "JetBrainsMono NFM",
    "JetBrainsMono NF",
    "JetBrainsMonoNL NFM",
    "JetBrainsMonoNL NF",
    "MesloLGS NF",
    "MesloLGS Nerd Font",
    "MesloLGM Nerd Font",
    "FiraCode Nerd Font Mono",
    "FiraCode Nerd Font",
    "FiraCode NF",
    "Hack Nerd Font Mono",
    "Hack Nerd Font",
    "Hack NF",
];

/// Resolve the best terminal primary font family and fallback chain from system fonts.
pub fn resolve_terminal_fonts(
    configured: Option<&str>,
    available_fonts: &[String],
) -> (String, Vec<String>) {
    let find_ci = |target: &str| -> Option<String> {
        available_fonts
            .iter()
            .find(|f| f.eq_ignore_ascii_case(target))
            .cloned()
    };

    let primary = if let Some(explicit) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        find_ci(explicit).unwrap_or_else(|| explicit.to_string())
    } else if let Some(preferred) = PREFERRED_NERD_FONTS.iter().find_map(|name| find_ci(name)) {
        preferred
    } else if let Some(any_nerd) = available_fonts
        .iter()
        .filter(|f| {
            let lower = f.to_ascii_lowercase();
            lower.contains("nerd font") || lower.ends_with(" nf") || lower.ends_with(" nfm")
        })
        // Prefer Mono / regular weight variants over ExtraBold/Light/Thin
        .min_by_key(|f| {
            let lower = f.to_ascii_lowercase();
            let weight_penalty = if lower.contains("light")
                || lower.contains("thin")
                || lower.contains("bold")
                || lower.contains("medium")
            {
                10
            } else {
                0
            };
            let mono_bonus = if lower.contains("mono") || lower.ends_with(" nfm") {
                0
            } else {
                2
            };
            (weight_penalty + mono_bonus, f.len())
        })
        .cloned()
    {
        any_nerd
    } else if let Some(cascadia) = find_ci("Cascadia Mono").or_else(|| find_ci("Cascadia Code")) {
        cascadia
    } else {
        "Consolas".to_string()
    };

    let mut fallbacks: Vec<String> = Vec::new();
    for sym in ["Symbols Nerd Font Mono", "Symbols Nerd Font"] {
        if let Some(found) = find_ci(sym) {
            if !found.eq_ignore_ascii_case(&primary) {
                fallbacks.push(found);
            }
        }
    }
    for fb in ["Cascadia Mono", "Consolas", "Microsoft YaHei UI"] {
        if !fb.eq_ignore_ascii_case(&primary)
            && !fallbacks.iter().any(|existing| existing.eq_ignore_ascii_case(fb))
        {
            fallbacks.push(fb.to_string());
        }
    }

    (primary, fallbacks)
}

/// Pre-built per-row `StyledText` payload cached across frames until `screen_gen` changes.
struct CachedTerminalFrame {
    session_id: String,
    generation: u64,
    is_active: bool,
    is_dark: bool,
    /// `None` for empty rows (rendered as zero-shaping empty `div`), `Some((text, highlights))` for non-empty rows.
    rows: Vec<Option<(SharedString, Vec<(Range<usize>, HighlightStyle)>)>>,
}

impl CachedTerminalFrame {
    fn from_snapshot(
        session_id: String,
        generation: u64,
        is_active: bool,
        snap: &TerminalSnapshot,
    ) -> Self {
        let is_dark = theme::is_dark_mode();
        let mut rows = Vec::with_capacity(snap.lines.len());
        for line in &snap.lines {
            if line.spans.is_empty() {
                rows.push(None);
                continue;
            }
            let mut row_text = String::new();
            let mut highlights: Vec<(Range<usize>, HighlightStyle)> =
                Vec::with_capacity(line.spans.len());

            for span in &line.spans {
                let start = row_text.len();
                let rendered = span.text.replace(' ', "\u{00A0}");
                row_text.push_str(&rendered);
                let end = row_text.len();

                let fg_color = theme::terminal_span_fg(span.fg, span.bg.is_some());
                let mut style = HighlightStyle {
                    color: Some(fg_color),
                    background_color: span.bg.map(|b| rgb(b).into()),
                    font_weight: if span.bold {
                        Some(FontWeight::BOLD)
                    } else {
                        None
                    },
                    font_style: if span.italic {
                        Some(FontStyle::Italic)
                    } else {
                        None
                    },
                    underline: if span.underline {
                        Some(UnderlineStyle {
                            thickness: px(1.0),
                            color: Some(fg_color),
                            wavy: false,
                        })
                    } else {
                        None
                    },
                    ..Default::default()
                };

                // Cell-bound cursor highlight directly in StyledText (zero pixel drift, 1 element/row!)
                if is_active && span.is_cursor {
                    style.background_color = Some(theme::cursor_highlight_bg());
                    style.underline = Some(UnderlineStyle {
                        thickness: px(2.0),
                        color: Some(theme::accent_blue()),
                        wavy: false,
                    });
                }

                highlights.push((start..end, style));
            }

            rows.push(Some((SharedString::from(row_text), highlights)));
        }

        Self {
            session_id,
            generation,
            is_active,
            is_dark,
            rows,
        }
    }
}

pub struct TerminalView {
    focus_handle: FocusHandle,
    manager: Arc<TerminalManager>,
    selected_session_id: Option<String>,
    font_family: String,
    font_fallbacks: Vec<String>,
    cached_frame: Option<CachedTerminalFrame>,
    cached_mem_mb: f64,
    last_mem_refresh: Instant,
    hwnd: Option<isize>,
    visible: bool,
}

impl TerminalView {
    pub fn new(
        manager: Arc<TerminalManager>,
        initial_session_id: Option<String>,
        configured_font: Option<String>,
        hwnd: Option<isize>,
        cx: &mut Context<Self>,
    ) -> Self {
        let available_fonts = cx.text_system().all_font_names();
        let (font_family, font_fallbacks) =
            resolve_terminal_fonts(configured_font.as_deref(), &available_fonts);
        dev_log!(
            "Built-in terminal font resolved: primary='{}', fallbacks={:?}",
            font_family,
            font_fallbacks
        );

        let mut view = Self {
            focus_handle: cx.focus_handle(),
            manager,
            selected_session_id: initial_session_id.clone(),
            font_family,
            font_fallbacks,
            cached_frame: None,
            cached_mem_mb: current_working_set_mb(),
            last_mem_refresh: Instant::now(),
            hwnd,
            visible: true,
        };
        if initial_session_id.is_none() && view.manager.active_sessions().is_empty() {
            view.spawn_new_interactive_shell(cx);
        } else {
            view.ensure_valid_selection();
        }
        view
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.hwnd
    }

    /// Select a specific session and mark the terminal window visible.
    /// When opened via the permanent "进入终端面板" entry (`session_id = None`)
    /// with no active sessions, automatically spawns a ready-to-use interactive shell.
    pub fn select_session(&mut self, session_id: Option<String>, cx: &mut Context<Self>) {
        if let Some(id) = session_id {
            dev_log!("TerminalView selecting session {}", id);
            self.selected_session_id = Some(id);
            self.visible = true;
            self.ensure_valid_selection();
        } else {
            self.visible = true;
            if self.manager.active_sessions().is_empty() {
                self.spawn_new_interactive_shell(cx);
            } else {
                self.ensure_valid_selection();
            }
        }
        cx.notify();
    }

    pub fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        window.focus(&self.focus_handle, cx);
    }

    /// Fast-path screen refresh triggered by `TerminalEvent::ScreenUpdated`.
    /// Only wakes GPUI when the terminal panel is visible and displaying `session_id`.
    pub fn refresh_screen_if_watching(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if self.visible && self.selected_session_id.as_deref() == Some(session_id) {
            cx.notify();
        }
    }

    /// Refresh view when session list / lifecycle metadata changes.
    pub fn refresh_from_manager(&mut self, cx: &mut Context<Self>) {
        self.ensure_valid_selection();
        if self.visible {
            cx.notify();
        }
    }

    /// Hide/close ONLY the terminal panel window — never kills active background shells.
    pub fn close_panel_only(&mut self, cx: &mut Context<Self>) {
        dev_log!("Closing built-in terminal panel (background shells remain active)");
        self.visible = false;
        if let Some(hwnd) = self.hwnd {
            hide_window(hwnd);
        }
        cx.notify();
    }

    fn ensure_valid_selection(&mut self) {
        if let Some(id) = &self.selected_session_id {
            if self.manager.session_summary(id).is_some() {
                return;
            }
        }
        if let Some(first_active) = self.manager.active_sessions().first() {
            self.selected_session_id = Some(first_active.id.clone());
        } else if let Some(first_finished) = self.manager.finished_sessions().first() {
            self.selected_session_id = Some(first_finished.id.clone());
        } else {
            self.selected_session_id = None;
        }
    }

    fn spawn_new_interactive_shell(&mut self, cx: &mut Context<Self>) {
        match self.manager.spawn_interactive(None, None) {
            Ok(sid) => {
                dev_log!("Spawned new interactive shell session {} from '+' button", sid);
                self.selected_session_id = Some(sid);
                cx.notify();
            }
            Err(err) => {
                log::error!("Failed to spawn interactive shell: {err}");
            }
        }
    }

    fn kill_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        dev_log!("User requested kill for shell session {}", session_id);
        self.manager.kill_session(session_id);
        self.ensure_valid_selection();
        cx.notify();
    }

    fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // Esc always hides the terminal panel without terminating background shells
        if key == "escape" {
            self.close_panel_only(cx);
            return;
        }

        let Some(sid) = self.selected_session_id.clone() else {
            return;
        };

        // Ctrl+V paste from clipboard into ConPTY
        if key == "v" && mods.control && !mods.alt {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
                let _ = self.manager.send_input(&sid, normalized.as_bytes());
                dev_trace!("Pasted {} bytes into session {}", normalized.len(), sid);
            }
            return;
        }

        // Control sequences (Ctrl+A .. Ctrl+Z)
        if mods.control && !mods.alt && !mods.platform && key.len() == 1 {
            if let Some(ch) = key.chars().next() {
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let ctrl_byte = (lower as u8) - b'a' + 1;
                    dev_trace!("Sending Ctrl+{} (0x{:02x}) to session {}", lower, ctrl_byte, sid);
                    let _ = self.manager.send_input(&sid, &[ctrl_byte]);
                    return;
                }
            }
        }

        let bytes: Option<&[u8]> = match key {
            "enter" => Some(b"\r"),
            "backspace" => Some(b"\x7f"),
            "tab" => Some(b"\t"),
            "up" => Some(b"\x1b[A"),
            "down" => Some(b"\x1b[B"),
            "right" => Some(b"\x1b[C"),
            "left" => Some(b"\x1b[D"),
            "home" => Some(b"\x1b[H"),
            "end" => Some(b"\x1b[F"),
            "delete" => Some(b"\x1b[3~"),
            "pageup" => Some(b"\x1b[5~"),
            "pagedown" => Some(b"\x1b[6~"),
            _ => None,
        };

        if let Some(seq) = bytes {
            let _ = self.manager.send_input(&sid, seq);
            return;
        }

        // Regular printable character input
        if !mods.control && !mods.alt && !mods.platform {
            if let Some(ch) = &event.keystroke.key_char {
                if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                    let _ = self.manager.send_input(&sid, ch.as_bytes());
                }
            }
        }
    }

    fn on_scroll(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sid) = self.selected_session_id.clone() else {
            return;
        };
        let dy: f32 = event.delta.pixel_delta(px(TERM_LINE_HEIGHT)).y.into();
        let lines = (dy / TERM_LINE_HEIGHT).round() as i32;
        if lines != 0 {
            self.manager.scroll(&sid, lines);
            cx.notify();
        }
    }

    fn render_titlebar(
        &self,
        selected_summary: Option<&SessionSummary>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let shell_label = selected_summary
            .map(|s| s.shell.display_name())
            .unwrap_or_else(|| self.manager.default_shell().display_name());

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
                // Draggable left titlebar area: [>_] 内置终端 [PowerShell]
                div()
                    .id("terminal-titlebar-drag")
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
                                dev_trace!("Dragging terminal window");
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
                            .border_color(theme::pill_blue_border())
                            .child(icon(IconName::Terminal, 13.0, theme::accent_cyan())),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_primary())
                            .child("内置终端"),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(theme::pill_blue_bg())
                            .border_1()
                            .border_color(theme::border_accent())
                            .text_size(px(11.0))
                            .text_color(theme::accent_blue())
                            .child(SharedString::from(shell_label)),
                    ),
            )
            .child(
                // Right control: panel close `×` ONLY (hides panel, never kills background shells)
                div()
                    .id("terminal-close-panel-btn")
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
                        cx.listener(|this, _, _, cx| {
                            this.close_panel_only(cx);
                        }),
                    ),
            )
    }

    fn render_sidebar(
        &self,
        active: &[SessionSummary],
        finished: &[SessionSummary],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut sidebar = div()
            .flex()
            .flex_col()
            .w(px(210.0))
            .h_full()
            .bg(theme::sidebar_bg())
            .border_r_1()
            .border_color(theme::border_subtle())
            .p(px(10.0))
            .gap(px(8.0))
            .overflow_hidden();

        // Active sessions header + '+' new interactive shell button
        sidebar = sidebar.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(4.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::text_secondary())
                        .child(SharedString::from(format!("活跃会话 ({})", active.len()))),
                )
                .child(
                    div()
                        .id("terminal-new-shell-btn")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.0))
                        .rounded(px(5.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::selected_bg()))
                        .child(icon(IconName::Plus, 13.0, theme::text_secondary()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.spawn_new_interactive_shell(cx);
                            }),
                        ),
                ),
        );

        // Active session cards
        if active.is_empty() {
            sidebar = sidebar.child(
                div()
                    .px(px(8.0))
                    .py(px(12.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .text_size(px(11.5))
                    .text_color(theme::text_muted())
                    .child("暂无活跃会话，点 + 新建"),
            );
        } else {
            let mut list = div().flex().flex_col().gap(px(6.0));
            for sess in active {
                let is_selected = self.selected_session_id.as_deref() == Some(sess.id.as_str());
                let sid_select = sess.id.clone();
                let sid_kill = sess.id.clone();
                let dot_color = match sess.state {
                    SessionState::WaitingInput => theme::accent_amber(),
                    _ => theme::accent_emerald(),
                };
                let status_text = match sess.state {
                    SessionState::WaitingInput => "等待输入".to_string(),
                    _ => format!("运行中 · {}", sess.formatted_elapsed()),
                };

                list = list.child(
                    div()
                        .id(SharedString::from(format!("sess-active-{}", sess.id)))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(if is_selected {
                            theme::selected_bg()
                        } else {
                            theme::card_bg()
                        })
                        .border_1()
                        .border_color(if is_selected {
                            theme::border_accent()
                        } else {
                            theme::border_subtle()
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::hover_bg()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.select_session(Some(sid_select.clone()), cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .overflow_hidden()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                                        .child(
                                            div()
                                                .flex_1()
                                                .overflow_hidden()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::text_primary())
                                                .child(SharedString::from(truncate_str(
                                                    &sess.display_title,
                                                    13,
                                                ))),
                                        ),
                                )
                                .child(
                                    div()
                                        .pl(px(12.0))
                                        .text_size(px(10.5))
                                        .text_color(if sess.state == SessionState::WaitingInput {
                                            theme::accent_amber()
                                        } else {
                                            theme::text_muted()
                                        })
                                        .child(SharedString::from(status_text)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(sess.shell.accent_color()))
                                                .child(SharedString::from(sess.shell.badge())),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "kill-sess-{}",
                                                    sess.id
                                                )))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .size(px(18.0))
                                                .rounded(px(4.0))
                                                .cursor_pointer()
                                                .hover(|s| s.bg(theme::danger_hover_bg()))
                                                .child(icon(IconName::X, 11.0, theme::text_muted()))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.kill_session(&sid_kill, cx);
                                                    }),
                                                ),
                                        ),
                                )
                                .child(if sess.auto_close {
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(theme::pill_emerald_bg())
                                        .border_1()
                                        .border_color(theme::pill_emerald_border())
                                        .text_size(px(9.5))
                                        .text_color(theme::accent_emerald())
                                        .child("自动关闭")
                                        .into_any_element()
                                } else {
                                    div()
                                        .text_size(px(9.5))
                                        .text_color(theme::text_muted())
                                        .child("保持会话")
                                        .into_any_element()
                                }),
                        ),
                );
            }
            sidebar = sidebar.child(list);
        }

        // Finished sessions summary section ("已结束")
        if !finished.is_empty() {
            sidebar = sidebar
                .child(div().h(px(1.0)).w_full().bg(theme::border_subtle()).my(px(4.0)))
                .child(
                    div()
                        .px(px(4.0))
                        .text_size(px(11.0))
                        .text_color(theme::text_muted())
                        .child("已结束"),
                );

            let mut fin_list = div().flex().flex_col().gap(px(4.0));
            for sess in finished.iter().take(6) {
                let is_selected = self.selected_session_id.as_deref() == Some(sess.id.as_str());
                let sid_select = sess.id.clone();
                let exit_code = match sess.state {
                    SessionState::Exited(c) => c,
                    _ => 0,
                };
                let code_color = if exit_code == 0 {
                    theme::accent_emerald()
                } else {
                    theme::accent_red()
                };

                fin_list = fin_list.child(
                    div()
                        .id(SharedString::from(format!("sess-fin-{}", sess.id)))
                        .flex()
                        .flex_col()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(if is_selected {
                            theme::selected_bg()
                        } else {
                            rgba(0x00000000).into()
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::hover_bg()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.select_session(Some(sid_select.clone()), cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(theme::text_secondary())
                                        .child(SharedString::from(truncate_str(
                                            &sess.display_title,
                                            16,
                                        ))),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(code_color)
                                        .child(SharedString::from(format!("{exit_code}"))),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(theme::text_muted())
                                .child(SharedString::from(format!(
                                    "已退出 · {}",
                                    sess.formatted_duration()
                                ))),
                        ),
                );
            }
            sidebar = sidebar.child(fin_list);
        }

        sidebar
    }

    fn sync_cached_frame_and_mem(&mut self, selected_summary: Option<&SessionSummary>) {
        let is_active = selected_summary
            .map(|s| s.state.is_active())
            .unwrap_or(false);

        if let Some(sid) = self.selected_session_id.clone() {
            let generation = self.manager.screen_generation(&sid);
            let is_dark = theme::is_dark_mode();
            let cache_valid = self.cached_frame.as_ref().is_some_and(|c| {
                c.session_id == sid
                    && c.generation == generation
                    && c.is_active == is_active
                    && c.is_dark == is_dark
            });
            if !cache_valid {
                self.cached_frame = self
                    .manager
                    .snapshot(&sid)
                    .map(|snap| {
                        CachedTerminalFrame::from_snapshot(sid, generation, is_active, &snap)
                    });
            }
        } else {
            self.cached_frame = None;
        }

        if self.last_mem_refresh.elapsed() >= Duration::from_secs(2) {
            self.cached_mem_mb = current_working_set_mb();
            self.last_mem_refresh = Instant::now();
        }
    }

    fn render_terminal_body(
        &self,
        selected_summary: Option<&SessionSummary>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {

        let mut term_font = gpui::font(self.font_family.clone());
        term_font.fallbacks = Some(FontFallbacks::from_fonts(self.font_fallbacks.clone()));

        let mut canvas = div()
            .id("terminal-vte-canvas")
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(theme::terminal_bg())
            .px(px(14.0))
            .py(px(10.0))
            .font(term_font)
            .text_size(px(TERM_FONT_SIZE))
            .on_scroll(cx.listener(Self::on_scroll));

        if let Some(frame) = &self.cached_frame {
            let mut rows_container = div().flex().flex_col().w_full();

            for row in &frame.rows {
                if let Some((text, highlights)) = row {
                    rows_container = rows_container.child(
                        div()
                            .h(px(TERM_LINE_HEIGHT))
                            .line_height(px(TERM_LINE_HEIGHT))
                            .w_full()
                            .overflow_hidden()
                            .child(StyledText::new(text.clone()).with_highlights(highlights.clone())),
                    );
                } else {
                    rows_container = rows_container.child(div().h(px(TERM_LINE_HEIGHT)));
                }
            }

            canvas = canvas.child(rows_container);
        } else {
            canvas = canvas.items_center().justify_center().child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme::text_muted())
                    .child("点击左侧 + 新建 Shell，或在主面板输入 > 执行命令"),
            );
        }

        // Bottom lightweight status bar: PID · Shell · per-session `● 本会话完结自动关闭` toggle · shortcuts
        let pid_label = selected_summary
            .and_then(|s| s.pid)
            .map(|p| format!("PID: {p}"))
            .unwrap_or_else(|| "PID: -".into());
        let shell_status = selected_summary
            .map(|s| s.shell.status_label())
            .unwrap_or_else(|| self.manager.default_shell().status_label());
        let mem_label = format!("{:.1} MB", self.cached_mem_mb);
        let active_toggle_target = selected_summary
            .filter(|s| s.state.is_active())
            .map(|s| (s.id.clone(), s.auto_close));

        let status_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(30.0))
            .px(px(14.0))
            .bg(theme::panel_bg())
            .border_t_1()
            .border_color(theme::border_subtle())
            .text_size(px(11.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().text_color(theme::text_muted()).child(SharedString::from(pid_label)))
                    .child(
                        div()
                            .text_color(theme::text_secondary())
                            .child(SharedString::from(shell_status)),
                    )
                    .when_some(active_toggle_target, |el, (sid, auto_close)| {
                        el.child(
                            div()
                                .id("toggle-session-auto-close")
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(10.0))
                                .bg(if auto_close {
                                    theme::pill_emerald_bg()
                                } else {
                                    theme::card_bg()
                                })
                                .border_1()
                                .border_color(if auto_close {
                                    theme::pill_emerald_border()
                                } else {
                                    theme::border_subtle()
                                })
                                .cursor_pointer()
                                .hover(|s| s.bg(theme::hover_bg()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if let Some(_next) =
                                            this.manager.toggle_session_auto_close(&sid)
                                        {
                                            dev_log!(
                                                "Toggled session {} auto_close -> {}",
                                                sid,
                                                _next
                                            );
                                        }
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .size(px(5.5))
                                        .rounded_full()
                                        .bg(if auto_close {
                                            theme::accent_emerald()
                                        } else {
                                            theme::text_muted()
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(if auto_close {
                                            theme::accent_emerald()
                                        } else {
                                            theme::text_secondary()
                                        })
                                        .child("本会话完结自动关闭"),
                                ),
                        )
                    })
                    .child(
                        div()
                            .text_color(theme::text_muted())
                            .child(SharedString::from(mem_label)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .child(div().text_color(theme::text_muted()).child("Ctrl+C 终止"))
                    .child(div().text_color(theme::text_muted()).child("Esc 收起")),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .child(canvas)
            .child(status_bar)
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.visible && window.is_window_active() && !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }

        let active = self.manager.active_sessions();
        let finished = self.manager.finished_sessions();
        let selected_summary = self
            .selected_session_id
            .as_deref()
            .and_then(|id| self.manager.session_summary(id));

        self.sync_cached_frame_and_mem(selected_summary.as_ref());

        div()
            .id("superlauncher-terminal-root")
            .key_context("MiniTerminal")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme::panel_bg())
            .text_color(theme::text_primary())
            .child(self.render_titlebar(selected_summary.as_ref(), cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(self.render_sidebar(&active, &finished, cx))
                    .child(self.render_terminal_body(selected_summary.as_ref(), cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_terminal_fonts;

    #[test]
    fn resolves_preferred_nerd_font_and_fallbacks() {
        let installed: Vec<String> = vec![
            "Consolas".into(),
            "Cascadia Mono".into(),
            "JetBrainsMono NF".into(),
            "JetBrainsMono NFM".into(),
            "MesloLGS Nerd Font".into(),
        ];

        let (primary, fallbacks) = resolve_terminal_fonts(None, &installed);
        assert_eq!(primary, "JetBrainsMono NFM");
        assert!(fallbacks.iter().any(|f| f == "Microsoft YaHei UI"));

        // Explicit config override takes precedence
        let (override_font, _) = resolve_terminal_fonts(Some("MesloLGS Nerd Font"), &installed);
        assert_eq!(override_font, "MesloLGS Nerd Font");
    }
}
