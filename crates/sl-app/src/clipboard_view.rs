//! Standalone CopyBox-style Clipboard History Popup Window (`ClipboardWindowView`).
//!
//! - Pops up near the mouse cursor clamped inside the active monitor's work area.
//! - Supports two persisted layout modes:
//!   - **Compact** (`420 × 600`, default): CopyBox-style narrow single-column list
//!     with inline rounded image previews, 4-line code blocks, file lists, and `Ctrl+1~9` quick paste.
//!   - **Split** (`760 × 520`): Two-column workbench with left card list + right big preview pane.
//! - `Esc` directly hides the popup (never returns to the main launcher).
//! - Auto-hides on blur unless pinned via the top-right pin button.

use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Bounds, Context, ElementInputHandler, EntityInputHandler, FocusHandle, Focusable,
    FontWeight, KeyDownEvent, MouseButton, ObjectFit, Pixels, Point, ScrollHandle, SharedString,
    UTF16Selection, Window, canvas, div, img, point, prelude::*, px, rgb, rgba, size,
};
use sl_core::TextInputState;
use sl_platform_win::window::{begin_window_drag, hide_window};
use sl_plugin_clipboard::{
    ClipboardCategory, ClipboardEntry, ClipboardHandle, ClipboardKind, ClipboardLayoutMode,
    ClipboardStats, PLUGIN_ID_CLIPBOARD, format_byte_size, format_relative_time_zh,
    format_timestamp_display, unix_now_secs,
};
use sl_plugin_host::PluginHost;

use crate::icons::{IconName, icon};

use crate::launcher_view::AppCommand;
use crate::settings_view::{PluginStub, SettingsTab};
use crate::theme;

pub const COMPACT_WIDTH: f32 = 420.0;
pub const COMPACT_HEIGHT: f32 = 600.0;
pub const SPLIT_WIDTH: f32 = 760.0;
pub const SPLIT_HEIGHT: f32 = 520.0;

const SPLIT_LEFT_WIDTH: f32 = 316.0;
const MAX_PREVIEW_CHARS: usize = 8000;

/// Return `(width, height)` for the given layout mode.
pub fn dimensions_for_layout(mode: ClipboardLayoutMode) -> (f32, f32) {
    match mode {
        ClipboardLayoutMode::Compact => (COMPACT_WIDTH, COMPACT_HEIGHT),
        ClipboardLayoutMode::Split => (SPLIT_WIDTH, SPLIT_HEIGHT),
    }
}

/// Standalone CopyBox-style clipboard popup window entity.
pub struct ClipboardWindowView {
    focus_handle: FocusHandle,
    hwnd: Option<isize>,
    clipboard_handle: ClipboardHandle,
    plugin_host: Arc<PluginHost>,
    app_cmd_tx: flume::Sender<AppCommand>,

    layout_mode: ClipboardLayoutMode,
    window_pinned: bool,
    query: TextInputState,
    category: ClipboardCategory,
    entries: Vec<ClipboardEntry>,
    selected_index: usize,
    scroll_handle: ScrollHandle,

    visible: Arc<AtomicBool>,
    last_shown_at: Instant,
}

impl ClipboardWindowView {
    pub fn new(
        clipboard_handle: ClipboardHandle,
        plugin_host: Arc<PluginHost>,
        app_cmd_tx: flume::Sender<AppCommand>,
        hwnd: Option<isize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let layout_mode = clipboard_handle.config().layout_mode;

        // Auto-hide when focus leaves the popup (unless window is pinned, with 200ms show debounce)
        cx.observe_window_activation(window, |this, _window, cx| {
            if !this.window_pinned
                && !cx.active_window().is_some_and(|w| w == _window.window_handle())
                && this.visible.load(Ordering::SeqCst)
                && this.last_shown_at.elapsed() > Duration::from_millis(200)
            {
                this.hide_popup(cx);
            }
        })
        .detach();

        let mut view = Self {
            focus_handle: cx.focus_handle(),
            hwnd,
            clipboard_handle,
            plugin_host,
            app_cmd_tx,
            layout_mode,
            window_pinned: false,
            query: TextInputState::new(),
            category: ClipboardCategory::All,
            entries: Vec::new(),
            selected_index: 0,
            scroll_handle: ScrollHandle::new(),
            visible: Arc::new(AtomicBool::new(true)),
            last_shown_at: Instant::now(),
        };
        view.refresh_entries();
        view
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.hwnd
    }

    pub fn layout_dimensions(&self) -> (f32, f32) {
        dimensions_for_layout(self.layout_mode)
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        window.focus(&self.focus_handle, cx);
    }

    /// Prepare the popup before showing at the cursor position.
    pub fn prepare_show(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<isize>, f32, f32) {
        let cfg_layout = self.clipboard_handle.config().layout_mode;
        if self.layout_mode != cfg_layout {
            self.layout_mode = cfg_layout;
            let (w, h) = dimensions_for_layout(self.layout_mode);
            window.resize(size(px(w), px(h)));
        }
        self.visible.store(true, Ordering::SeqCst);
        self.last_shown_at = Instant::now();
        self.query.clear();
        self.category = ClipboardCategory::All;
        self.selected_index = 0;
        self.refresh_entries();
        self.scroll_handle.scroll_to_item(0);
        cx.notify();
        let (w, h) = dimensions_for_layout(self.layout_mode);
        (self.hwnd, w, h)
    }

    pub fn hide_popup(&mut self, cx: &mut Context<Self>) {
        self.visible.store(false, Ordering::SeqCst);
        self.query.clear();
        if let Some(hwnd) = self.hwnd {
            hide_window(hwnd);
        }
        cx.notify();
    }

    pub fn on_history_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_entries();
        cx.notify();
    }

    fn refresh_entries(&mut self) {
        match self
            .clipboard_handle
            .query(self.query.as_str(), self.category, 200)
        {
            Ok(entries) => {
                self.entries = entries;
                if self.entries.is_empty() {
                    self.selected_index = 0;
                } else {
                    self.selected_index = self.selected_index.min(self.entries.len() - 1);
                }
            }
            Err(err) => {
                log::warn!("Clipboard query failed: {err}");
            }
        }
    }

    fn toggle_layout_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.layout_mode.toggle();
        self.layout_mode = next;
        let (w, h) = dimensions_for_layout(next);
        window.resize(size(px(w), px(h)));

        let mut cfg = self.clipboard_handle.config();
        cfg.layout_mode = next;
        if let Ok(tbl) = cfg.to_toml_table() {
            if let Err(err) = self.plugin_host.update_config(PLUGIN_ID_CLIPBOARD, tbl) {
                log::warn!("Failed to persist clipboard layout_mode: {err}");
            }
        }
        cx.notify();
    }

    fn toggle_window_pin(&mut self, cx: &mut Context<Self>) {
        self.window_pinned = !self.window_pinned;
        cx.notify();
    }

    fn set_category(&mut self, category: ClipboardCategory, cx: &mut Context<Self>) {
        if self.category != category {
            self.category = category;
            self.selected_index = 0;
            self.refresh_entries();
            self.scroll_handle.scroll_to_item(0);
            cx.notify();
        }
    }

    fn select_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.entries.len() {
            self.selected_index = idx;
            self.scroll_handle.scroll_to_item(idx);
            cx.notify();
        }
    }

    fn paste_at_index(&mut self, idx: usize, plain_only: bool, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(idx).cloned() else {
            return;
        };
        let handle = self.clipboard_handle.clone();
        self.hide_popup(cx);
        if let Err(err) = handle.paste_entry(&entry, plain_only) {
            log::warn!("Failed to paste clipboard entry {}: {err}", entry.id);
        }
    }

    fn toggle_pin_at_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry_id) = self.entries.get(idx).map(|e| e.id) else {
            return;
        };
        if let Err(err) = self.clipboard_handle.toggle_pin(entry_id) {
            log::warn!("Failed to toggle pin on clipboard entry {entry_id}: {err}");
            return;
        }
        self.refresh_entries();
        if let Some(new_idx) = self.entries.iter().position(|e| e.id == entry_id) {
            self.selected_index = new_idx;
            self.scroll_handle.scroll_to_item(new_idx);
        }
        cx.notify();
    }

    fn delete_at_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry_id) = self.entries.get(idx).map(|e| e.id) else {
            return;
        };
        if let Err(err) = self.clipboard_handle.delete_entry(entry_id) {
            log::warn!("Failed to delete clipboard entry {entry_id}: {err}");
            return;
        }
        self.refresh_entries();
        cx.notify();
    }

    fn open_clipboard_settings(&mut self, cx: &mut Context<Self>) {
        self.hide_popup(cx);
        let _ = self
            .app_cmd_tx
            .send(AppCommand::OpenSettingsTab(SettingsTab::Plugin(
                PluginStub::Clipboard,
            )));
    }

    fn after_query_edited(&mut self, cx: &mut Context<Self>) {
        self.selected_index = 0;
        self.refresh_entries();
        self.scroll_handle.scroll_to_item(0);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.query.is_composing() {
            return;
        }

        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        // `Ctrl + 1..9` instant quick paste
        if mods.control && !mods.alt && !mods.platform && key.len() == 1 {
            let b = key.as_bytes()[0];
            if (b'1'..=b'9').contains(&b) {
                let idx = (b - b'1') as usize;
                if idx < self.entries.len() {
                    self.paste_at_index(idx, mods.shift, cx);
                }
                return;
            }
        }

        match key {
            // `Esc` directly closes/hides the standalone clipboard popup
            "escape" => {
                self.hide_popup(cx);
            }
            "enter" => {
                self.paste_at_index(self.selected_index, mods.shift, cx);
            }
            "tab" => {
                let next = self.category.next();
                self.set_category(next, cx);
            }
            "up" => {
                if self.selected_index > 0 {
                    self.select_index(self.selected_index - 1, cx);
                }
            }
            "down" => {
                if self.selected_index + 1 < self.entries.len() {
                    self.select_index(self.selected_index + 1, cx);
                }
            }
            "p" if mods.control => {
                self.toggle_pin_at_index(self.selected_index, cx);
            }
            "delete" if mods.control => {
                self.delete_at_index(self.selected_index, cx);
            }
            "left" => {
                if self.query.move_left() {
                    cx.notify();
                }
            }
            "right" => {
                if self.query.move_right() {
                    cx.notify();
                }
            }
            "home" => {
                if self.query.move_home() {
                    cx.notify();
                }
            }
            "end" => {
                if self.query.move_end() {
                    cx.notify();
                }
            }
            "backspace" => {
                if self.query.backspace() {
                    self.after_query_edited(cx);
                }
            }
            "delete" => {
                if self.query.delete_forward() {
                    self.after_query_edited(cx);
                }
            }
            "v" if mods.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let single_line = text.replace(['\r', '\n'], " ");
                    self.query.insert_str(single_line.trim());
                    self.after_query_edited(cx);
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_titlebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_split = self.layout_mode == ClipboardLayoutMode::Split;
        let is_pinned = self.window_pinned;

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(40.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .id("clip-win-drag-bar")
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
                            .bg(theme::agent_amber_pill_bg())
                            .border_1()
                            .border_color(theme::pill_amber_border())
                            .child(icon(IconName::Clipboard, 13.0, theme::accent_amber())),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_primary())
                            .child("剪贴板"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    // Layout toggle: Compact <-> Split
                    .child(
                        div()
                            .id("clip-win-layout-btn")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(7.5))
                            .py(px(3.5))
                            .rounded(px(5.0))
                            .border_1()
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .when(is_split, |el| {
                                el.bg(theme::pill_blue_bg())
                                    .border_color(theme::border_accent())
                                    .text_color(theme::accent_blue())
                            })
                            .when(!is_split, |el| {
                                el.bg(theme::card_bg())
                                    .border_color(theme::border_subtle())
                                    .text_color(theme::text_secondary())
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                            })
                            .child(icon(
                                if is_split {
                                    IconName::LayoutList
                                } else {
                                    IconName::LayoutPanelLeft
                                },
                                11.5,
                                if is_split {
                                    theme::accent_blue()
                                } else {
                                    theme::text_secondary()
                                },
                            ))
                            .child(if is_split { "窄版" } else { "双栏" })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_layout_mode(window, cx);
                                }),
                            ),
                    )
                    // Window pin button (prevents auto-hide on blur)
                    .child(
                        div()
                            .id("clip-win-pin-btn")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(7.5))
                            .py(px(3.5))
                            .rounded(px(5.0))
                            .border_1()
                            .cursor_pointer()
                            .text_size(px(10.5))
                            .when(is_pinned, |el| {
                                el.bg(theme::agent_amber_pill_bg())
                                    .border_color(theme::agent_amber_border())
                                    .text_color(theme::accent_amber())
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .when(!is_pinned, |el| {
                                el.bg(theme::card_bg())
                                    .border_color(theme::border_subtle())
                                    .text_color(theme::text_secondary())
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                            })
                            .child(icon(
                                IconName::Pin,
                                11.0,
                                if is_pinned {
                                    theme::accent_amber()
                                } else {
                                    theme::text_secondary()
                                },
                            ))
                            .child(if is_pinned { "已固定" } else { "固定" })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_window_pin(cx);
                                }),
                            ),
                    )
                    // Settings button
                    .child(
                        div()
                            .id("clip-win-settings-btn")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.0))
                            .rounded(px(5.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .hover(|s| s.bg(theme::hover_bg()))
                            .cursor_pointer()
                            .child(icon(IconName::Settings, 12.0, theme::text_secondary()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_clipboard_settings(cx);
                                }),
                            ),
                    )
                    // Close button
                    .child(
                        div()
                            .id("clip-win-close-btn")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::danger_hover_bg()))
                            .child(icon(IconName::X, 13.0, theme::text_secondary()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.hide_popup(cx);
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_search_and_categories(&self, cx: &mut Context<Self>) -> AnyElement {
        let segments = self.query.split_for_display_with_ime();
        let is_empty = self.query.is_empty();
        let focus_handle = self.focus_handle.clone();
        let entity = cx.entity();

        let mut cat_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .w_full()
            .overflow_hidden();

        for cat in ClipboardCategory::ALL_TABS {
            let active = cat == self.category;
            cat_row = cat_row.child(
                div()
                    .id(SharedString::from(format!("clip-cat-{}", cat.label_zh())))
                    .px(px(8.5))
                    .py(px(3.5))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .border_1()
                    .text_size(px(11.5))
                    .when(active, |el| {
                        el.bg(theme::selected_bg())
                            .border_color(theme::border_accent())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_primary())
                    })
                    .when(!active, |el| {
                        el.border_color(rgba(0x00000000))
                            .text_color(theme::text_secondary())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                    })
                    .child(cat.label_zh())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.set_category(cat, cx);
                        }),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .px(px(12.0))
            .pt(px(10.0))
            .pb(px(8.0))
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            // Rounded search input box
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(34.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(theme::terminal_bg())
                    .border_1()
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
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.0))
                            .overflow_hidden()
                            .child(icon(IconName::Search, 13.0, theme::text_muted()))
                            .when(is_empty, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .w(px(1.5))
                                                .h(px(16.0))
                                                .rounded(px(1.0))
                                                .bg(theme::accent_amber()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .text_color(theme::text_muted())
                                                .truncate()
                                                .child("搜索 / 拼音 / @应用"),
                                        ),
                                )
                            })
                            .when(!is_empty, |el| {
                                let has_before = !segments.before.is_empty();
                                let has_after = !segments.after.is_empty();
                                el.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .when(has_before, |inner| {
                                            inner.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(theme::text_primary())
                                                    .flex_shrink_0()
                                                    .child(SharedString::from(segments.before)),
                                            )
                                        })
                                        .when_some(segments.marked, |inner, marked| {
                                            inner.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(theme::accent_amber())
                                                    .border_b_1()
                                                    .border_color(theme::accent_amber())
                                                    .flex_shrink_0()
                                                    .child(SharedString::from(marked)),
                                            )
                                        })
                                        .child(
                                            div()
                                                .w(px(1.5))
                                                .h(px(16.0))
                                                .mx(px(0.5))
                                                .rounded(px(1.0))
                                                .bg(theme::accent_amber())
                                                .flex_shrink_0(),
                                        )
                                        .when(has_after, |inner| {
                                            inner.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(theme::text_primary())
                                                    .truncate()
                                                    .child(SharedString::from(segments.after)),
                                            )
                                        }),
                                )
                            }),
                    )
                    .when(!is_empty, |el| {
                        el.child(
                            div()
                                .id("clip-search-clear")
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(18.0))
                                .rounded(px(4.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(theme::hover_bg()))
                                .child(icon(IconName::X, 11.5, theme::text_muted()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.query.clear();
                                        this.after_query_edited(cx);
                                    }),
                                ),
                        )
                    }),
            )
            // Category pills row
            .child(cat_row)
            .into_any_element()
    }

    /// Render the scrollable card list (in Compact mode, renders inline image previews & 4-line code blocks!).
    fn render_card_list(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let now = unix_now_secs();
        let is_filtered = !self.query.is_empty() || self.category != ClipboardCategory::All;

        let mut list = div()
            .id("clip-win-card-list")
            .flex()
            .flex_col()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .p(px(10.0))
            .gap(px(8.0));

        if compact {
            list = list.flex_1().w_full();
        } else {
            list = list
                .w(px(SPLIT_LEFT_WIDTH))
                .flex_shrink_0()
                .border_r_1()
                .border_color(theme::border_subtle());
        }

        if self.entries.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .py(px(64.0))
                    .px(px(16.0))
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_secondary())
                            .child(if is_filtered {
                                "无匹配剪贴板记录"
                            } else {
                                "暂无剪贴板历史"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::text_muted())
                            .text_center()
                            .child(if is_filtered {
                                "试试搜索拼音、@应用名 或按 Tab 切换分类"
                            } else {
                                "复制文本、代码、文件或透明截图后将自动收录"
                            }),
                    ),
            );
            return list.into_any_element();
        }

        for (idx, entry) in self.entries.iter().enumerate() {
            let is_selected = idx == self.selected_index;
            let accent = entry.kind.accent_color();
            let badge_bg = rgba((accent << 8) | 0x22);
            let badge_border = rgba((accent << 8) | 0x55);
            let rel_time = format_relative_time_zh(entry.updated_at_secs, now);
            let meta = entry.card_meta();
            let quick_num = (idx < 9).then_some(idx + 1);

            let card_body: AnyElement = match entry.kind {
                ClipboardKind::Image if compact => {
                    let img_exists = entry.image_path.as_ref().is_some_and(|p| p.exists());
                    if img_exists {
                        let path = entry.image_path.clone().unwrap();
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w_full()
                            .rounded(px(6.0))
                            .bg(theme::terminal_bg())
                            .p(px(4.0))
                            .overflow_hidden()
                            .child(
                                img(path)
                                    .max_w_full()
                                    .max_h(px(136.0))
                                    .object_fit(ObjectFit::Contain)
                                    .rounded(px(4.0)),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_size(px(12.0))
                            .text_color(theme::text_muted())
                            .child(SharedString::from(entry.card_summary()))
                            .into_any_element()
                    }
                }
                ClipboardKind::Image => div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_primary())
                    .truncate()
                    .child(SharedString::from(entry.card_summary()))
                    .into_any_element(),
                ClipboardKind::Code => {
                    let lines = if compact { 4 } else { 2 };
                    let summary = entry.card_summary_lines(lines, if compact { 240 } else { 110 });
                    div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(theme::terminal_bg())
                        .font_family("Consolas")
                        .text_size(px(11.0))
                        .line_height(px(15.5))
                        .text_color(theme::text_primary())
                        .max_h(px(if compact { 74.0 } else { 42.0 }))
                        .overflow_hidden()
                        .child(SharedString::from(summary))
                        .into_any_element()
                }
                ClipboardKind::Files => {
                    let mut col = div().flex().flex_col().gap(px(3.0)).w_full();
                    let shown_max = if compact { 3 } else { 2 };
                    for p in entry.file_paths.iter().take(shown_max) {
                        let name = Path::new(p)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or(p.as_str())
                            .to_string();
                        col = col.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .child(icon(IconName::File, 12.0, theme::accent_cyan()))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text_primary())
                                        .truncate()
                                        .child(SharedString::from(name)),
                                ),
                        );
                    }
                    if entry.file_paths.len() > shown_max {
                        col = col.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::text_muted())
                                .child(SharedString::from(format!(
                                    "等 {} 个文件",
                                    entry.file_paths.len()
                                ))),
                        );
                    }
                    col.into_any_element()
                }
                ClipboardKind::Url => div()
                    .text_size(px(12.0))
                    .text_color(theme::accent_blue())
                    .truncate()
                    .child(SharedString::from(entry.card_summary()))
                    .into_any_element(),
                ClipboardKind::RichText | ClipboardKind::Text => {
                    let lines = if compact { 3 } else { 2 };
                    let summary = entry.card_summary_lines(lines, if compact { 180 } else { 110 });
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.0))
                        .text_color(theme::text_primary())
                        .max_h(px(if compact { 54.0 } else { 36.0 }))
                        .overflow_hidden()
                        .child(SharedString::from(summary))
                        .into_any_element()
                }
            };

            let card = div()
                .id(("clip-win-card", idx))
                .flex()
                .flex_col()
                .w_full()
                .gap(px(6.0))
                .px(px(11.0))
                .py(px(9.0))
                .rounded(px(9.0))
                .cursor_pointer()
                .border_1()
                .when(is_selected, |el| {
                    el.bg(theme::selected_card_bg()).border_color(theme::accent_blue())
                })
                .when(!is_selected, |el| {
                    el.bg(theme::card_bg())
                        .border_color(theme::border_subtle())
                        .hover(|s| s.bg(theme::hover_bg()))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                        this.select_index(idx, cx);
                        if event.click_count >= 2 || (compact && event.modifiers.shift) {
                            this.paste_at_index(idx, event.modifiers.shift, cx);
                        }
                    }),
                )
                // Card header: [quick num] [badge] [source_app] ... [pin] [rel_time]
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .min_w_0()
                                .gap(px(5.0))
                                .when_some(quick_num, |el, num| {
                                    el.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .min_w(px(16.0))
                                            .h(px(16.0))
                                            .px(px(3.0))
                                            .rounded(px(4.0))
                                            .bg(theme::keycap_bg())
                                            .font_family("Consolas")
                                            .text_size(px(9.5))
                                            .text_color(theme::text_muted())
                                            .flex_shrink_0()
                                            .child(SharedString::from(num.to_string())),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(3.0))
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(badge_bg)
                                        .border_1()
                                        .border_color(badge_border)
                                        .flex_shrink_0()
                                        .text_size(px(9.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(accent))
                                        .child(icon(
                                            match entry.kind {
                                                ClipboardKind::Image => IconName::Image,
                                                ClipboardKind::Code => IconName::Code,
                                                ClipboardKind::Url => IconName::Link,
                                                ClipboardKind::Files => IconName::File,
                                                ClipboardKind::RichText | ClipboardKind::Text => {
                                                    IconName::FileText
                                                }
                                            },
                                            10.0,
                                            rgb(accent).into(),
                                        ))
                                        .child(entry.kind.badge_label()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(theme::text_secondary())
                                        .truncate()
                                        .child(SharedString::from(entry.source_app.clone())),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .flex_shrink_0()
                                .gap(px(5.0))
                                .when(entry.pinned, |el| {
                                    el.child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(2.5))
                                            .px(px(4.5))
                                            .py(px(0.5))
                                            .rounded(px(3.5))
                                            .bg(theme::agent_amber_pill_bg())
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::accent_amber())
                                            .child(icon(IconName::Pin, 9.5, theme::accent_amber()))
                                            .child("置顶"),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(theme::text_muted())
                                        .child(SharedString::from(rel_time)),
                                ),
                        ),
                )
                // Card body
                .child(card_body)
                // Card footer: meta + compact inline quick actions
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::text_muted())
                                .truncate()
                                .child(SharedString::from(meta)),
                        )
                        .when(compact, |el| {
                            let is_pinned = entry.pinned;
                            el.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .flex_shrink_0()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(("clip-inline-paste", idx))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(3.0))
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(theme::pill_blue_bg())
                                            .border_1()
                                            .border_color(theme::border_accent())
                                            .cursor_pointer()
                                            .text_size(px(10.0))
                                            .text_color(theme::accent_blue())
                                            .hover(|s| {
                                                s.bg(theme::accent_blue())
                                                    .text_color(theme::on_accent_text())
                                            })
                                            .child(icon(IconName::Copy, 10.0, theme::accent_blue()))
                                            .child("粘贴")
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.paste_at_index(idx, false, cx);
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("clip-inline-pin", idx))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(20.0))
                                            .rounded(px(4.0))
                                            .bg(theme::keycap_bg())
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme::hover_bg()))
                                            .child(icon(
                                                IconName::Pin,
                                                11.0,
                                                if is_pinned {
                                                    theme::accent_amber()
                                                } else {
                                                    theme::text_muted()
                                                },
                                            ))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_pin_at_index(idx, cx);
                                                }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id(("clip-inline-del", idx))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .size(px(20.0))
                                            .rounded(px(4.0))
                                            .bg(theme::keycap_bg())
                                            .cursor_pointer()
                                            .hover(|s| s.bg(theme::danger_hover_bg()))
                                            .child(icon(IconName::Trash, 11.0, theme::text_muted()))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.delete_at_index(idx, cx);
                                                }),
                                            ),
                                    ),
                            )
                        }),
                );

            list = list.child(card);
        }

        list.into_any_element()
    }

    /// Render the right preview pane in Split layout mode (`760 × 520`).
    fn render_split_preview_pane(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.entries.get(self.selected_index) else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .justify_center()
                .p(px(20.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(theme::text_muted())
                        .child("选择左侧剪贴板记录查看预览与操作"),
                )
                .into_any_element();
        };

        let preview_stage = render_split_preview_stage(entry);
        let format_and_size = if entry.kind == ClipboardKind::Image {
            format!(
                "{} · {}",
                entry.kind.format_label_zh(),
                format_byte_size(entry.byte_size)
            )
        } else if entry.kind == ClipboardKind::Files {
            format!(
                "{} 个文件 · {}",
                entry.file_paths.len().max(1),
                format_byte_size(entry.byte_size)
            )
        } else if entry.has_rich_payload() {
            format!("富文本 (LZ4) · {}", format_byte_size(entry.byte_size))
        } else {
            format!(
                "{} · {} 字符",
                entry.kind.format_label_zh(),
                entry.plain_text.chars().count()
            )
        };
        let captured_at = format_timestamp_display(entry.updated_at_secs);
        let is_pinned = entry.pinned;
        let sel = self.selected_index;

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .p(px(12.0))
            .gap(px(10.0))
            .child(preview_stage)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap(px(5.0))
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .bg(theme::card_bg())
                    .border_1()
                    .border_color(theme::border_subtle())
                    .child(meta_row("来源应用", &entry.source_app))
                    .child(meta_row("格式与大小", &format_and_size))
                    .child(meta_row("捕获时间", &captured_at)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .h(px(34.0))
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("clip-split-paste")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .flex_1()
                            .h_full()
                            .rounded(px(7.0))
                            .bg(theme::accent_blue())
                            .hover(|s| s.bg(theme::accent_blue_hover()))
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::on_accent_text())
                            .child(icon(IconName::Check, 13.0, theme::on_accent_text()))
                            .child("粘贴 (↵)")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.paste_at_index(sel, false, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("clip-split-pin")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(4.0))
                            .h_full()
                            .px(px(11.0))
                            .rounded(px(7.0))
                            .border_1()
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .when(is_pinned, |el| {
                                el.bg(theme::agent_amber_pill_bg())
                                    .border_color(theme::agent_amber_border())
                                    .text_color(theme::accent_amber())
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .when(!is_pinned, |el| {
                                el.bg(theme::card_bg())
                                    .border_color(theme::border_subtle())
                                    .text_color(theme::text_secondary())
                                    .hover(|s| {
                                        s.bg(theme::hover_bg()).text_color(theme::text_primary())
                                    })
                            })
                            .child(icon(
                                IconName::Pin,
                                12.0,
                                if is_pinned {
                                    theme::accent_amber()
                                } else {
                                    theme::text_secondary()
                                },
                            ))
                            .child(if is_pinned { "已置顶" } else { "置顶" })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle_pin_at_index(sel, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("clip-split-plain")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(4.0))
                            .h_full()
                            .px(px(11.0))
                            .rounded(px(7.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_primary()))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(theme::text_secondary())
                            .child(icon(IconName::Copy, 12.0, theme::text_secondary()))
                            .child("纯文本")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.paste_at_index(sel, true, cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("clip-split-del")
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .gap(px(4.0))
                            .h_full()
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .bg(theme::card_bg())
                            .border_1()
                            .border_color(theme::border_subtle())
                            .hover(|s| {
                                s.bg(theme::danger_hover_bg())
                                    .border_color(theme::agent_red_border())
                                    .text_color(theme::accent_red())
                            })
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(theme::text_secondary())
                            .child(icon(IconName::Trash, 12.0, theme::text_secondary()))
                            .child("删除")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.delete_at_index(sel, cx);
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_footer(&self, stats: ClipboardStats) -> AnyElement {
        let is_filtered = !self.query.is_empty() || self.category != ClipboardCategory::All;
        let count_label = if is_filtered {
            format!("{} / {} 条", self.entries.len(), stats.total_count)
        } else {
            format!("{} 条", stats.total_count)
        };
        let hints = if self.layout_mode == ClipboardLayoutMode::Compact {
            "↵ 粘贴  Shift+↵ 纯文本  Ctrl+1~9 速贴"
        } else {
            "↵ 粘贴   Shift+↵ 纯文本   Ctrl+P 置顶   Ctrl+1~9 速贴   Tab 分类"
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(30.0))
            .px(px(12.0))
            .border_t_1()
            .border_color(theme::border_subtle())
            .bg(theme::sidebar_bg())
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::text_secondary())
                    .child(SharedString::from(count_label)),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::text_muted())
                    .child(hints),
            )
            .into_any_element()
    }
}

fn render_split_preview_stage(entry: &ClipboardEntry) -> AnyElement {
    let base = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .rounded(px(10.0))
        .bg(theme::terminal_bg())
        .border_1()
        .border_color(theme::border_subtle())
        .overflow_hidden();

    if entry.kind == ClipboardKind::Image {
        let caption = match (entry.image_width, entry.image_height) {
            (Some(w), Some(h)) => {
                format!("{w} × {h} · PNG (RGBA) · {}", format_byte_size(entry.byte_size))
            }
            _ => format!("PNG (RGBA) · {}", format_byte_size(entry.byte_size)),
        };
        let img_available = entry.image_path.as_ref().is_some_and(|p| p.exists());

        return base
            .items_center()
            .justify_center()
            .p(px(12.0))
            .gap(px(8.0))
            .child(if img_available {
                let path = entry.image_path.clone().unwrap();
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        img(path)
                            .max_w_full()
                            .max_h(px(210.0))
                            .object_fit(ObjectFit::Contain)
                            .rounded(px(6.0)),
                    )
                    .into_any_element()
            } else {
                div()
                    .text_size(px(12.0))
                    .text_color(theme::text_muted())
                    .child("图片文件已不存在")
                    .into_any_element()
            })
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme::text_muted())
                    .child(SharedString::from(caption)),
            )
            .into_any_element();
    }

    if entry.kind == ClipboardKind::Files {
        let mut list = div()
            .id("clip-split-files-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .p(px(12.0))
            .gap(px(6.0));
        for p in &entry.file_paths {
            list = list.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(theme::card_bg())
                    .child(icon(IconName::File, 12.5, theme::accent_cyan()))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::text_primary())
                            .truncate()
                            .child(SharedString::from(p.clone())),
                    ),
            );
        }
        return base.child(list).into_any_element();
    }

    let preview_text: String = if entry.plain_text.chars().count() > MAX_PREVIEW_CHARS {
        let mut s: String = entry.plain_text.chars().take(MAX_PREVIEW_CHARS).collect();
        s.push_str("\n…（内容过长，仅展示前 8000 字符）");
        s
    } else {
        entry.plain_text.clone()
    };

    let content_el = match entry.kind {
        ClipboardKind::Code => div()
            .font_family("Consolas")
            .text_size(px(12.0))
            .line_height(px(18.0))
            .text_color(theme::text_primary())
            .child(SharedString::from(preview_text)),
        ClipboardKind::Url => div()
            .text_size(px(12.5))
            .line_height(px(19.0))
            .text_color(theme::accent_blue())
            .child(SharedString::from(preview_text)),
        _ => div()
            .text_size(px(12.5))
            .line_height(px(19.0))
            .text_color(theme::text_primary())
            .child(SharedString::from(preview_text)),
    };

    base.child(
        div()
            .id("clip-split-text-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .p(px(12.0))
            .child(content_el),
    )
    .into_any_element()
}

fn meta_row(label: &'static str, value: &str) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .flex_shrink_0()
                .child(label),
        )
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_primary())
                .truncate()
                .child(SharedString::from(value.to_string())),
        )
        .into_any_element()
}

impl Focusable for ClipboardWindowView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for ClipboardWindowView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let (adj, text) = self.query.text_for_range_utf16(range_utf16);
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
            range: self.query.selected_range_utf16(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.query.marked_range_utf16()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.query.unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.query.replace_text_in_range_utf16(range_utf16, text);
        self.after_query_edited(cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.query.replace_and_mark_text_in_range_utf16(
            range_utf16,
            new_text,
            new_selected_range_utf16,
        );
        self.after_query_edited(cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let offset_x = (34.0 + (range_utf16.start as f32) * 8.5)
            .min(f32::from(element_bounds.size.width) - 32.0);
        Some(Bounds::new(
            point(
                element_bounds.origin.x + px(offset_x),
                element_bounds.origin.y + px(8.0),
            ),
            size(px(2.0), px(20.0)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.query.selected_range_utf16().end)
    }
}

impl Render for ClipboardWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.visible.load(Ordering::SeqCst)
            && window.is_window_active()
            && !self.focus_handle.is_focused(window)
        {
            window.focus(&self.focus_handle, cx);
        }

        let stats = self.clipboard_handle.stats();
        let compact = self.layout_mode == ClipboardLayoutMode::Compact;

        let body: AnyElement = if compact {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(self.render_card_list(true, cx))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(self.render_card_list(false, cx))
                .child(self.render_split_preview_pane(cx))
                .into_any_element()
        };

        div()
            .id("clipboard-popup-root")
            .key_context("ClipboardPopup")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme::panel_bg())
            .text_color(theme::text_primary())
            .child(self.render_titlebar(cx))
            .child(self.render_search_and_categories(cx))
            .child(body)
            .child(self.render_footer(stats))
    }
}
