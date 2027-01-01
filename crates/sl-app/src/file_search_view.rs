//! Artboard 06: In-place Full-Disk File Search & Offline Preview UI helpers.
//!
//! Rendered directly inside `LauncherView` when `PanelMode::FileSearch` is active
//! (never spawns a separate window). Matches Artboard 06 (`980 × 540`) in
//! `docs/prototype-preview.png` without any design-note annotations.

use gpui::{
    AnyElement, Context, ElementInputHandler, FocusHandle, FontWeight, MouseButton, ObjectFit,
    ScrollHandle, SharedString, canvas, div, img, prelude::*, px, rgb, rgba,
};
use sl_core::DisplaySegments;
use sl_search_file::{
    CellTone, FileKind, FilePreview, FileSearchResult, IndexStats, format_file_size,
};

use crate::icons::{IconName, icon};
use crate::launcher_view::LauncherView;
use crate::theme;

pub const FILE_SEARCH_HEIGHT: f32 = 540.0;
const LEFT_LIST_WIDTH: f32 = 348.0;

/// Render a filename with matched byte ranges highlighted in bold electric blue (`#4F8CFF`).
pub fn render_highlighted_filename(name: &str, ranges: &[(usize, usize)]) -> AnyElement {
    if ranges.is_empty() {
        return div()
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::text_primary())
            .truncate()
            .child(SharedString::from(name.to_string()))
            .into_any_element();
    }

    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .min_w_0();

    let mut cursor = 0usize;
    for &(start, end) in ranges {
        let s = start.min(name.len());
        let e = end.min(name.len());
        if s > cursor {
            if let Some(plain) = name.get(cursor..s) {
                row = row.child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_primary())
                        .flex_shrink_0()
                        .child(SharedString::from(plain.to_string())),
                );
            }
        }
        if e > s {
            if let Some(hl) = name.get(s..e) {
                row = row.child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::accent_blue())
                        .flex_shrink_0()
                        .child(SharedString::from(hl.to_string())),
                );
            }
        }
        cursor = e.max(cursor);
    }

    if cursor < name.len() {
        if let Some(tail) = name.get(cursor..) {
            row = row.child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_primary())
                    .truncate()
                    .child(SharedString::from(tail.to_string())),
            );
        }
    }

    row.into_any_element()
}

/// Render a file-type colored vector SVG icon badge (`28×28`).
fn render_file_type_icon(kind: FileKind) -> AnyElement {
    let (icon_name, accent, bg_tint) = match kind {
        FileKind::Folder => (IconName::Folder, 0x4F8CFFu32, rgba(0x4F8CFF22)),
        FileKind::Excel => (IconName::FileSpreadsheet, 0x22C55Eu32, rgba(0x22C55E22)),
        FileKind::Word => (IconName::FileText, 0x3B82F6u32, rgba(0x3B82F622)),
        FileKind::Pdf => (IconName::FileText, 0xEF4444u32, rgba(0xEF444422)),
        FileKind::Code => (IconName::FileCode, 0x38BDF8u32, rgba(0x38BDF822)),
        FileKind::Markdown => (IconName::FileText, 0x949BA8u32, rgba(0x949BA822)),
        FileKind::Image => (IconName::FileImage, 0x8B5CF6u32, rgba(0x8B5CF622)),
        FileKind::Archive => (IconName::File, 0xA855F7u32, rgba(0xA855F722)),
        FileKind::Media => (IconName::FileImage, 0xEC4899u32, rgba(0xEC489922)),
        FileKind::Executable => (IconName::Terminal, 0x06B6D4u32, rgba(0x06B6D422)),
        FileKind::Other => (IconName::File, 0x949BA8u32, rgba(0x64748B22)),
    };

    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .rounded(px(7.0))
        .bg(bg_tint)
        .border_1()
        .border_color(rgba((accent << 8) | 0x44))
        .flex_shrink_0()
        .child(icon(icon_name, 15.0, rgb(accent).into()))
        .into_any_element()
}

/// Render the top search bar of Artboard 06 (magnifying glass + optional Tab scope pill + input + count + close).
pub fn render_file_search_header(
    segments: DisplaySegments,
    is_empty: bool,
    scope_label: Option<String>,
    result_count: usize,
    stats: IndexStats,
    focus_handle: FocusHandle,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    let count_text = if stats.indexing && result_count == 0 {
        "索引中...".to_string()
    } else {
        format!("{result_count} 项")
    };
    let entity = cx.entity();

    div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(54.0))
        .px(px(16.0))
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
            div()
                .id("file-search-drag-header")
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w_0()
                .h_full()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, _| {
                        this.start_drag_window();
                    }),
                )
                .child(icon(IconName::Search, 16.0, theme::text_muted()))
                .when_some(scope_label, |el, label| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(9.0))
                            .py(px(3.5))
                            .rounded(px(6.0))
                            .bg(theme::pill_blue_bg())
                            .border_1()
                            .border_color(theme::border_accent())
                            .flex_shrink_0()
                            .child(icon(IconName::Folder, 13.0, theme::accent_blue()))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::accent_blue())
                                    .child(SharedString::from(label)),
                            )
                            .child(
                                div()
                                    .id("file-scope-clear-btn")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .pl(px(2.0))
                                    .cursor_pointer()
                                    .child(icon(IconName::X, 11.0, theme::text_secondary()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.clear_file_scope(window, cx);
                                        }),
                                    ),
                            ),
                    )
                })
                .when(is_empty, |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(2.0))
                                    .h(px(20.0))
                                    .rounded(px(1.0))
                                    .bg(theme::accent_blue()),
                            )
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .text_color(theme::text_muted())
                                    .truncate()
                                    .child("搜索文件... 支持 ext:pdf / folder: / size:>10mb / dm:today"),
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
                                        .text_size(px(16.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text_primary())
                                        .flex_shrink_0()
                                        .child(SharedString::from(segments.before)),
                                )
                            })
                            .when_some(segments.marked, |inner, marked| {
                                inner.child(
                                    div()
                                        .text_size(px(16.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::accent_blue())
                                        .border_b_1()
                                        .border_color(theme::accent_blue())
                                        .flex_shrink_0()
                                        .child(SharedString::from(marked)),
                                )
                            })
                            .child(
                                div()
                                    .w(px(2.0))
                                    .h(px(20.0))
                                    .mx(px(0.5))
                                    .rounded(px(1.0))
                                    .flex_shrink_0()
                                    .bg(theme::accent_blue()),
                            )
                            .when(has_after, |inner| {
                                inner.child(
                                    div()
                                        .text_size(px(16.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text_primary())
                                        .truncate()
                                        .child(SharedString::from(segments.after)),
                                )
                            }),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(theme::text_muted())
                        .child(SharedString::from(count_text)),
                )
                .child(
                    div()
                        .id("file-search-close-btn")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.0))
                        .rounded(px(6.0))
                        .bg(theme::card_bg())
                        .border_1()
                        .border_color(theme::border_subtle())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::selected_bg()))
                        .child(icon(IconName::X, 13.0, theme::text_secondary()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.handle_file_search_clear_or_exit(window, cx);
                            }),
                        ),
                ),
        )
        .into_any_element()
}

/// Render the left-hand file results list (`446px` when preview is open, full width when compact).
pub fn render_file_list(
    results: &[FileSearchResult],
    selected_index: usize,
    preview_open: bool,
    stats: IndexStats,
    scroll_handle: &ScrollHandle,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    let mut list = div()
        .id("file-search-list-scroll")
        .track_scroll(scroll_handle)
        .flex()
        .flex_col()
        .h_full()
        .overflow_y_scroll()
        .px(px(10.0))
        .py(px(8.0))
        .gap(px(4.0));

    if preview_open {
        list = list.w(px(LEFT_LIST_WIDTH)).flex_shrink_0();
    } else {
        list = list.flex_1().min_w_0();
    }

    if results.is_empty() {
        let msg = if stats.indexing {
            "正在后台建立轻量化文件索引，请稍候..."
        } else {
            "未找到匹配的文件或文件夹"
        };
        list = list.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .py(px(64.0))
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(theme::text_secondary())
                        .child(msg),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::text_muted())
                        .child(SharedString::from(format!(
                            "已索引 {} 项 · {}",
                            stats.total_entries,
                            stats.backend.label()
                        ))),
                ),
        );
        return list.into_any_element();
    }

    for (idx, item) in results.iter().enumerate() {
        let selected = idx == selected_index;
        let path_display = item.parent_dir.clone();
        let pill_label = item.kind.pill_label();

        let row = div()
            .id(("file-row", idx))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .cursor_pointer()
            .when(selected, |el| {
                el.bg(theme::selected_card_bg()).border_color(theme::border_accent())
            })
            .when(!selected, |el| {
                el.border_color(gpui::transparent_black())
                    .hover(|s| s.bg(theme::hover_bg()))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                    if ev.click_count >= 2 {
                        this.select_file_index(idx, cx);
                        this.open_selected_file(false, window, cx);
                    } else {
                        this.select_file_index(idx, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    this.select_file_index(idx, cx);
                    this.open_file_action_menu(cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .flex_1()
                    .min_w_0()
                    .child(render_file_type_icon(item.kind))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(render_highlighted_filename(
                                &item.name,
                                &item.highlight_ranges,
                            ))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(theme::text_muted())
                                    .truncate()
                                    .child(SharedString::from(path_display)),
                            ),
                    ),
            )
            .child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .flex_shrink_0()
                    .border_1()
                    .when(selected, |el| {
                        el.bg(theme::pill_blue_bg())
                            .border_color(theme::border_accent())
                            .text_color(theme::accent_blue())
                    })
                    .when(!selected, |el| {
                        el.bg(theme::card_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_muted())
                    })
                    .text_size(px(10.5))
                    .child(pill_label),
            );

        list = list.child(row);
    }

    list.into_any_element()
}

/// Render the right-hand offline preview pane (Excel multi-sheet table, code/MD, image, folder, metadata).
pub fn render_preview_pane(
    preview: Option<&FilePreview>,
    loading: bool,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    let header_title = match preview {
        Some(FilePreview::Excel { file_name, .. })
        | Some(FilePreview::Text { file_name, .. })
        | Some(FilePreview::Image { file_name, .. })
        | Some(FilePreview::Folder { file_name, .. })
        | Some(FilePreview::Metadata { file_name, .. })
        | Some(FilePreview::Error { file_name, .. }) => file_name.clone(),
        None => "离线预览".into(),
    };

    let mut pane = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(theme::preview_pane_bg())
        .border_l_1()
        .border_color(theme::border_subtle());

    // Top preview header bar
    pane = pane.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_primary())
                    .truncate()
                    .flex_1()
                    .min_w_0()
                    .child(SharedString::from(header_title)),
            )
            .child(
                div()
                    .id("file-preview-close-btn")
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
                    .flex_shrink_0()
                    .child(icon(IconName::X, 12.0, theme::text_secondary()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.toggle_file_preview(window, cx);
                        }),
                    ),
            ),
    );

    if loading && preview.is_none() {
        return pane
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(theme::text_muted())
                    .child("正在加载离线预览..."),
            )
            .into_any_element();
    }

    let body: AnyElement = match preview {
        None => div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .text_size(px(12.5))
            .text_color(theme::text_muted())
            .child("选中文件后可在此离线预览内容")
            .into_any_element(),

        Some(FilePreview::Excel {
            sheets,
            active_sheet,
            col_headers,
            rows,
            total_rows,
            truncated,
            ..
        }) => render_excel_preview(sheets, *active_sheet, col_headers, rows, *total_rows, *truncated, cx),

        Some(FilePreview::Text {
            language,
            lines,
            truncated,
            size_bytes,
            ..
        }) => render_text_preview(language, lines, *truncated, *size_bytes),

        Some(FilePreview::Image {
            path,
            width,
            height,
            size_bytes,
            ..
        }) => render_image_preview(path, *width, *height, *size_bytes),

        Some(FilePreview::Folder {
            full_path,
            modified_label,
            children,
            total_children,
            ..
        }) => render_folder_preview(full_path, modified_label, children, *total_children),

        Some(FilePreview::Metadata {
            full_path,
            type_label,
            size_label,
            modified_label,
            note,
            ..
        }) => render_metadata_preview(full_path, type_label, size_label, modified_label, note.as_deref()),

        Some(FilePreview::Error { message, .. }) => div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .p(px(20.0))
            .text_size(px(12.5))
            .text_color(theme::accent_red())
            .child(SharedString::from(message.clone()))
            .into_any_element(),
    };

    pane.child(body).into_any_element()
}

fn render_excel_preview(
    sheets: &[String],
    active_sheet: usize,
    col_headers: &[String],
    rows: &[Vec<sl_search_file::TableCell>],
    total_rows: usize,
    truncated: bool,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    let mut wrap = div().flex().flex_col().flex_1().min_h_0().overflow_hidden();

    // Sheet tab bar
    if !sheets.is_empty() {
        let mut tabs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(14.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            .overflow_hidden();

        for (idx, sheet_name) in sheets.iter().enumerate() {
            let active = idx == active_sheet;
            tabs = tabs.child(
                div()
                    .id(("excel-sheet-tab", idx))
                    .px(px(10.0))
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .border_1()
                    .when(active, |el| {
                        el.bg(theme::selected_bg())
                            .border_color(theme::border_subtle())
                            .text_color(theme::text_primary())
                    })
                    .when(!active, |el| {
                        el.border_color(gpui::transparent_black())
                            .text_color(theme::text_muted())
                            .hover(|s| s.bg(theme::hover_bg()).text_color(theme::text_secondary()))
                    })
                    .text_size(px(11.5))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .child(SharedString::from(sheet_name.clone()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.select_excel_sheet(idx, cx);
                        }),
                    ),
            );
        }
        wrap = wrap.child(tabs);
    }

    // Table area
    let mut table = div()
        .id("excel-table-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(12.0))
        .py(px(8.0));

    // Column header row (`# | A | B | C | D`)
    let visible_cols = col_headers.len().min(6);
    if visible_cols > 0 {
        let mut header_row = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .py(px(5.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .w(px(28.0))
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .text_color(theme::text_muted())
                    .child("#"),
            );

        for col in col_headers.iter().take(visible_cols) {
            header_row = header_row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(4.0))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_muted())
                    .truncate()
                    .child(SharedString::from(col.clone())),
            );
        }
        table = table.child(header_row);
    }

    // Data rows with zebra striping
    for (r_idx, row) in rows.iter().enumerate() {
        let is_header_row = r_idx == 0;
        let zebra_bg: gpui::Hsla = if r_idx % 2 == 1 {
            theme::zebra_row_bg()
        } else {
            gpui::transparent_black()
        };

        let mut row_el = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .py(px(6.0))
            .bg(zebra_bg)
            .border_b_1()
            .border_color(theme::divider_hairline())
            .child(
                div()
                    .w(px(28.0))
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .text_color(theme::text_muted())
                    .child(SharedString::from((r_idx + 1).to_string())),
            );

        for cell in row.iter().take(visible_cols) {
            let color = match cell.tone {
                CellTone::Positive => theme::accent_emerald(),
                CellTone::Negative => theme::accent_red(),
                CellTone::Accent => theme::accent_blue(),
                CellTone::Normal => {
                    if is_header_row {
                        theme::text_primary()
                    } else {
                        theme::text_secondary()
                    }
                }
            };
            row_el = row_el.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(4.0))
                    .text_size(px(11.5))
                    .font_weight(if is_header_row || cell.tone != CellTone::Normal {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(color)
                    .truncate()
                    .child(SharedString::from(cell.text.clone())),
            );
        }
        table = table.child(row_el);
    }

    if truncated {
        table = table.child(
            div()
                .pt(px(8.0))
                .text_size(px(10.5))
                .text_color(theme::text_muted())
                .child(SharedString::from(format!(
                    "已截断展示前 {} 行（共 {} 行）",
                    rows.len(),
                    total_rows
                ))),
        );
    }

    wrap.child(table).into_any_element()
}

fn render_text_preview(
    language: &str,
    lines: &[String],
    truncated: bool,
    size_bytes: u64,
) -> AnyElement {
    let mut wrap = div().flex().flex_col().flex_1().min_h_0().overflow_hidden();

    wrap = wrap.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(14.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .px(px(7.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(theme::pill_blue_bg())
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::accent_blue())
                    .child(SharedString::from(language.to_string())),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::text_muted())
                    .child(SharedString::from(format!(
                        "{} 行 · {}",
                        lines.len(),
                        format_file_size(size_bytes)
                    ))),
            ),
    );

    let mut code = div()
        .id("text-preview-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(12.0))
        .py(px(8.0))
        .gap(px(2.0));

    for (idx, line) in lines.iter().enumerate() {
        code = code.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(30.0))
                        .flex_shrink_0()
                        .font_family("Consolas")
                        .text_size(px(11.0))
                        .text_color(theme::text_muted())
                        .child(SharedString::from((idx + 1).to_string())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family("Consolas")
                        .text_size(px(11.5))
                        .text_color(theme::text_primary())
                        .child(SharedString::from(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.clone()
                        })),
                ),
        );
    }

    if truncated {
        code = code.child(
            div()
                .pt(px(8.0))
                .text_size(px(10.5))
                .text_color(theme::text_muted())
                .child("文件较大，仅展示前 32 KiB 预览"),
        );
    }

    wrap.child(code).into_any_element()
}

fn render_image_preview(
    path: &std::path::Path,
    width: Option<u32>,
    height: Option<u32>,
    size_bytes: u64,
) -> AnyElement {
    let dim_label = match (width, height) {
        (Some(w), Some(h)) => format!("{w} × {h} · {}", format_file_size(size_bytes)),
        _ => format_file_size(size_bytes),
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_between()
        .p(px(16.0))
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_1()
                .w_full()
                .min_h_0()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .bg(theme::card_bg())
                .border_1()
                .border_color(theme::border_subtle())
                .p(px(10.0))
                .overflow_hidden()
                .child(
                    img(path.to_path_buf())
                        .max_w(px(360.0))
                        .max_h(px(320.0))
                        .object_fit(ObjectFit::Contain)
                        .rounded(px(4.0)),
                ),
        )
        .child(
            div()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(5.0))
                .bg(theme::card_bg())
                .border_1()
                .border_color(theme::border_subtle())
                .text_size(px(11.0))
                .text_color(theme::text_secondary())
                .child(SharedString::from(dim_label)),
        )
        .into_any_element()
}

fn render_folder_preview(
    full_path: &str,
    modified_label: &str,
    children: &[sl_search_file::FolderChildPreview],
    total_children: usize,
) -> AnyElement {
    let mut body = div()
        .id("folder-preview-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p(px(14.0))
        .gap(px(8.0));

    body = body.child(
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .p(px(10.0))
            .rounded(px(7.0))
            .bg(theme::card_bg())
            .border_1()
            .border_color(theme::border_subtle())
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme::text_muted())
                    .truncate()
                    .child(SharedString::from(full_path.to_string())),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme::text_secondary())
                    .child(SharedString::from(format!(
                        "共 {total_children} 个子项 · 修改时间 {modified_label} · 按 Tab 锁定该目录搜索"
                    ))),
            ),
    );

    if children.is_empty() {
        body = body.child(
            div()
                .py(px(24.0))
                .text_center()
                .text_size(px(12.0))
                .text_color(theme::text_muted())
                .child("空文件夹"),
        );
    } else {
        for child in children {
            let child_icon = if child.is_dir {
                icon(IconName::Folder, 13.0, theme::accent_blue())
            } else {
                icon(IconName::File, 13.0, theme::text_secondary())
            };
            let right = if child.is_dir {
                "文件夹".to_string()
            } else {
                format_file_size(child.size_bytes)
            };
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .bg(theme::subtle_surface_bg())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .flex_1()
                            .min_w_0()
                            .child(child_icon)
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme::text_primary())
                                    .truncate()
                                    .child(SharedString::from(child.name.clone())),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_muted())
                            .flex_shrink_0()
                            .child(SharedString::from(right)),
                    ),
            );
        }
    }

    body.into_any_element()
}

fn render_metadata_preview(
    full_path: &str,
    type_label: &str,
    size_label: &str,
    modified_label: &str,
    note: Option<&str>,
) -> AnyElement {
    let rows = [
        ("类型", type_label),
        ("大小", size_label),
        ("修改时间", modified_label),
        ("完整路径", full_path),
    ];

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(16.0))
        .m(px(14.0))
        .rounded(px(8.0))
        .bg(theme::card_bg())
        .border_1()
        .border_color(theme::border_subtle());

    for (k, v) in rows {
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .w(px(64.0))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(theme::text_muted())
                        .child(k),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(theme::text_primary())
                        .child(SharedString::from(v.to_string())),
                ),
        );
    }

    if let Some(msg) = note {
        card = card.child(
            div()
                .mt(px(4.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .bg(theme::agent_amber_bg())
                .border_1()
                .border_color(theme::agent_amber_border())
                .text_size(px(11.0))
                .text_color(theme::accent_amber())
                .child(SharedString::from(msg.to_string())),
        );
    }

    div().flex().flex_col().flex_1().child(card).into_any_element()
}

/// Render the contextual action panel opened via Right Arrow (`→`) or Right-Click
/// on a file/folder result in File Search mode.
pub fn render_file_action_menu(
    item: &FileSearchResult,
    selected_action: usize,
    preview_open: bool,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    let actions: [(IconName, &'static str, &'static str); 2] = [
        (IconName::FolderOpen, "打开文件所在位置", "Ctrl+↵"),
        (IconName::Copy, "复制文件路径", ""),
    ];

    let mut menu_card = div()
        .id("file-action-menu-card")
        .absolute()
        .top(px(16.0))
        .when(preview_open, |el| el.left(px(LEFT_LIST_WIDTH - 8.0)))
        .when(!preview_open, |el| el.right(px(16.0)))
        .w(px(244.0))
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme::panel_bg())
        .border_1()
        .border_color(theme::border_accent())
        .p(px(8.0))
        .gap(px(4.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .px(px(6.0))
                .pb(px(6.0))
                .mb(px(2.0))
                .border_b_1()
                .border_color(theme::border_subtle())
                .child(render_file_type_icon(item.kind))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_primary())
                                .truncate()
                                .child(SharedString::from(item.name.clone())),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme::text_muted())
                                .child("文件操作"),
                        ),
                ),
        );

    for (idx, (ic, label, shortcut)) in actions.iter().enumerate() {
        let is_selected = idx == selected_action;
        menu_card = menu_card.child(
            div()
                .id(("file-action-row", idx))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(7.0))
                .bg(if is_selected {
                    theme::selected_card_bg()
                } else {
                    gpui::transparent_black().into()
                })
                .border_1()
                .border_color(if is_selected {
                    theme::border_accent()
                } else {
                    gpui::transparent_black().into()
                })
                .hover(|s| s.bg(theme::hover_bg()))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.execute_file_action(idx, window, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(
                            *ic,
                            14.0,
                            if is_selected {
                                theme::accent_blue()
                            } else {
                                theme::text_secondary()
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(if is_selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme::text_primary())
                                .child(*label),
                        ),
                )
                .when(!shortcut.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_muted())
                            .child(*shortcut),
                    )
                }),
        );
    }

    menu_card = menu_card.child(
        div()
            .pt(px(5.0))
            .mt(px(2.0))
            .px(px(6.0))
            .border_t_1()
            .border_color(theme::border_subtle())
            .text_size(px(10.5))
            .text_color(theme::text_muted())
            .child("↑↓ 选择 · ↵ 执行 · ←/Esc 关闭"),
    );

    div()
        .id("file-action-menu-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000018))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.close_file_action_menu(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, _, _, cx| {
                this.close_file_action_menu(cx);
            }),
        )
        .child(menu_card)
        .into_any_element()
}

/// Render the bottom full-keyboard action bar matching Artboard 06.
pub fn render_file_search_footer(
    _preview_open: bool,
    toast: Option<&str>,
    cx: &mut Context<LauncherView>,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(36.0))
        .px(px(14.0))
        .bg(theme::sidebar_bg())
        .border_t_1()
        .border_color(theme::border_subtle())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(12.0))
                .child(hint_pair("↑↓", "选择"))
                .child(hint_pair("↵", "打开"))
                .child(hint_pair("→/右键", "操作"))
                .child(hint_pair("Tab", "锁定目录"))
                .child(hint_pair("Ctrl+↵", "资源管理器"))
                .child(
                    div()
                        .id("footer-toggle-preview")
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::text_primary()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.toggle_file_preview(window, cx);
                            }),
                        )
                        .child(hint_pair("Ctrl+P", "预览")),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .when_some(toast, |el, msg| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(theme::pill_emerald_bg())
                            .border_1()
                            .border_color(theme::pill_emerald_border())
                            .text_size(px(11.0))
                            .text_color(theme::accent_emerald())
                            .child(SharedString::from(msg.to_string())),
                    )
                })
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme::text_muted())
                        .child("Esc 返回"),
                )
                .child(
                    div()
                        .id("file-footer-settings-btn")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::hover_bg()))
                        .child(icon(IconName::Settings, 13.0, theme::text_muted()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.open_settings_from_footer(window, cx);
                            }),
                        ),
                ),
        )
        .into_any_element()
}

fn hint_pair(key: &'static str, label: &'static str) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_secondary())
                .child(key),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .child(label),
        )
        .into_any_element()
}
