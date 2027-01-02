//! Native Win32 zero-flicker fullscreen screenshot overlay & Snow-Shot-grade floating toolbar:
//! - Full virtual desktop freeze (`WS_POPUP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`)
//! - Dimmed backdrop + 100% original brightness inside selection + `2px` Electric Blue `#4F8CFF`
//!   border + 8 white-filled blue-bordered anchor handles (resize & move)
//! - Smart window boundary magnetic snapping on hover before dragging
//! - `120 × 120` pixel magnifier Loupe (`8×` zoom, pixel grid, centered crosshair, `(x, y)`,
//!   `#RRGGBB` / `RGB(r,g,b)`, press `C` to copy Hex)
//! - Enlarged `48px` primary floating toolbar with 15 crisp antialiased `36 × 36` vector-icon
//!   buttons + hover tooltips
//! - Auto-expanding `38px` secondary property bar (3 stroke/size tiers + 8-color palette,
//!   remembering the user's last chosen color and size)
//! - Full annotation suite: Rect, Ellipse, Arrow, Pen, translucent Highlighter, Mosaic,
//!   auto-incrementing StepBadge, live Text input (`WM_CHAR`), Undo (`Ctrl+Z`) & Redo (`Ctrl+Y` / `Ctrl+Shift+Z`)
//! - `1px` arrow-key selection nudging & right-click clear-selection / exit
//! - Drops the entire frame buffer and backbuffer immediately on close (0 MB idle memory).

use std::path::PathBuf;
use std::sync::Arc;

use crate::capture::ScreenRect;
use crate::config::ScreenshotConfig;
use crate::history::ScreenshotHistoryStore;
use crate::pin_win::PinRequest;

/// Launch mode for the screenshot overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureMode {
    /// Normal interactive region screenshot + annotation toolbar.
    Normal,
    /// Direct OCR mode (`Alt+O`): runs offline OCR immediately after selecting a region.
    DirectOcr,
    /// Direct scrolling long-screenshot region selection (`Alt+L`).
    ScrollSelect,
    /// Direct region screen recording selection (`Alt+V`).
    RecordSelect,
    /// Re-capture the last saved selection region (falls back to Normal if none saved).
    RepeatLast,
    /// Pre-select the currently focused foreground window.
    FocusedWindow,
    /// Pre-select the active monitor containing the mouse cursor.
    ActiveMonitor,
    /// Wait `secs` seconds before freezing the screen, then open normal overlay.
    Delayed(u8),
    /// Re-edit an existing RGBA image (e.g., from screenshot history) inside the overlay.
    EditImage {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// Outcome returned when the fullscreen overlay closes.
pub enum OverlayOutcome {
    Cancelled,
    Copied,
    CopiedHex(String),
    Saved(PathBuf),
    OcrCopied(String),
    Pin(PinRequest),
    StartScroll {
        region_local: ScreenRect,
        origin_x: i32,
        origin_y: i32,
    },
    StartRecord {
        region_local: ScreenRect,
        origin_x: i32,
        origin_y: i32,
    },
}

/// Run the modal fullscreen screenshot overlay on the calling thread and return its outcome.
pub fn run_capture_overlay(
    mode: CaptureMode,
    config: ScreenshotConfig,
    history: Arc<ScreenshotHistoryStore>,
) -> OverlayOutcome {
    #[cfg(target_os = "windows")]
    {
        win_overlay::run_overlay(mode, config, history)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (mode, config, history);
        OverlayOutcome::Cancelled
    }
}

#[cfg(target_os = "windows")]
mod win_overlay {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::{Arc, Mutex, OnceLock};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC,
        CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE,
        DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_MEDIUM, FW_SEMIBOLD, GetDC,
        HBITMAP, HDC, HFONT, InvalidateRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject,
        SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN,
        VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, GetSystemMetrics, GetWindowRect, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM,
        IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, LWA_COLORKEY, LoadCursorW,
        MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN,
        SW_SHOW, SendMessageW, SetCursor, SetForegroundWindow, SetLayeredWindowAttributes,
        ShowWindow, TranslateMessage, WM_CHAR, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
        WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_QUIT,
        WM_RBUTTONDOWN, WM_SETCURSOR, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{CaptureMode, OverlayOutcome};
    use crate::annotate::{
        Annotation, AnnotationStack, AnnotationStyle, AnnotationTool, DEFAULT_HIGHLIGHTER_ALPHA,
        PALETTE_COLORS, StrokeSize, composite_annotations_bgra, composite_annotations_rgba,
        compute_dual_toolbar_layout, compute_loupe_rect,
    };
    use crate::capture::{
        CapturedFrame, ScreenRect, capture_active_monitor_rect, capture_focused_window_rect,
        save_rgba_with_options, write_image_to_clipboard, write_text_to_clipboard,
    };
    use crate::config::{ExportFormat, ScreenshotConfig};
    use crate::history::ScreenshotHistoryStore;
    use crate::ocr_win::recognize_rgba_structured;
    use crate::pin_win::PinRequest;
    use crate::window_detect::{
        DetectedWindow, enumerate_ui_elements_for_top_windows, enumerate_visible_windows,
        hit_test_best_rect,
    };

    const OVERLAY_CLASS_NAME: PCWSTR = w!("SuperLauncherScreenshotOverlay");
    const EDIT_COLORKEY_RGB: u8 = 0x01;
    const EDIT_COLORKEY_CR: COLORREF = COLORREF(0x0001_0101);
    const EDIT_TOOLBAR_RESERVE_H: i32 = 114;
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const HTCAPTION: usize = 2;

    // Enlarged Snow-Shot toolbar geometry
    const TOOLBAR_H: i32 = 48;
    const SUB_TOOLBAR_H: i32 = 38;
    const BTN_SIZE: i32 = 36;
    const BTN_GAP: i32 = 5;
    const TOOLBAR_PAD_X: i32 = 10;
    const DIVIDER_EXTRA: i32 = 14;
    const HANDLE_HALF: i32 = 4;

    // Pixel magnifier loupe geometry (120×120 viewport = 15×15 pixels @ 8× zoom)
    const LOUPE_VIEW_SIZE: i32 = 120;
    const LOUPE_ZOOM: i32 = 8;
    const LOUPE_PAD: i32 = 4;
    const LOUPE_FOOTER_H: i32 = 46;
    const LOUPE_TOTAL_W: i32 = LOUPE_VIEW_SIZE + LOUPE_PAD * 2;
    const LOUPE_TOTAL_H: i32 = LOUPE_VIEW_SIZE + LOUPE_PAD * 2 + LOUPE_FOOTER_H;

    // RGB colors (0x00RRGGBB) for antialiased BGRA UI rendering
    const ACCENT_BLUE_RGB: u32 = 0x4F8CFF;
    const VIOLET_RGB: u32 = 0xA855F7;
    const TECH_BLUE_RGB: u32 = 0x38BDF8;
    const EMERALD_RGB: u32 = 0x22C55E;
    const EMERALD_HOVER_RGB: u32 = 0x16A34A;
    const DANGER_RED_RGB: u32 = 0xEF4444;
    const TOOLBAR_BG_RGB: u32 = 0x1C1F26;
    const TOOLBAR_BORDER_RGB: u32 = 0x2E3543;
    const DIVIDER_RGB: u32 = 0x333B4A;
    const BADGE_BG_RGB: u32 = 0x14171E;
    const BTN_HOVER_RGB: u32 = 0x2C3240;
    const ICON_IDLE_RGB: u32 = 0xCBD5E1;
    const ICON_DISABLED_RGB: u32 = 0x525C6E;
    const WHITE_RGB: u32 = 0xFFFFFF;
    const DARK_INK_RGB: u32 = 0x111827;

    // COLORREF (0x00BBGGRR) for GDI text rendering
    const TEXT_PRIMARY_CR: COLORREF = COLORREF(0x00F8_F4F1);
    const TEXT_MUTED_CR: COLORREF = COLORREF(0x00B4_A394);
    const TEXT_WHITE_CR: COLORREF = COLORREF(0x00FF_FFFF);

    /// Remember the user's last selected annotation color & stroke size across sessions.
    fn last_style_store() -> &'static Mutex<AnnotationStyle> {
        static STORE: OnceLock<Mutex<AnnotationStyle>> = OnceLock::new();
        STORE.get_or_init(|| Mutex::new(AnnotationStyle::default()))
    }

    fn load_last_style() -> AnnotationStyle {
        *last_style_store().lock().expect("annotation style lock")
    }

    fn save_last_style(style: AnnotationStyle) {
        *last_style_store().lock().expect("annotation style lock") = style;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ToolbarAction {
        Tool(AnnotationTool),
        Undo,
        Redo,
        ScrollCapture,
        Ocr,
        Pin,
        Save,
        Cancel,
        Copy,
    }

    #[derive(Debug, Clone, Copy)]
    struct ToolbarButton {
        rect: ScreenRect,
        tooltip: &'static str,
        action: ToolbarAction,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SecondaryItem {
        ToggleFilled,
        ToggleDashed,
        ToggleCornerRadius,
        Size(StrokeSize),
        Color(u32),
    }

    #[derive(Debug, Clone, Copy)]
    struct SecondaryButton {
        rect: ScreenRect,
        item: SecondaryItem,
    }

    #[derive(Debug, Clone)]
    struct TextDraft {
        x: i32,
        y: i32,
        text: String,
        color: u32,
        font_size: u32,
        pending_high_surrogate: Option<u16>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum DragOp {
        None,
        Selecting {
            start_x: i32,
            start_y: i32,
        },
        Moving {
            offset_x: i32,
            offset_y: i32,
        },
        Resizing {
            handle_idx: usize,
            orig: ScreenRect,
            start_x: i32,
            start_y: i32,
        },
        Annotating,
        MovingAnnotation {
            last_x: i32,
            last_y: i32,
        },
        EditingHandle {
            handle_idx: usize,
        },
    }

    struct EditSourceImage {
        orig_w: u32,
        orig_h: u32,
        rgba: Vec<u8>,
        display_rect: ScreenRect,
    }

    fn scale_annotation_to_source(
        ann: &Annotation,
        disp: ScreenRect,
        orig_w: u32,
        orig_h: u32,
    ) -> Annotation {
        let sx = (orig_w as f32) / (disp.width.max(1) as f32);
        let sy = (orig_h as f32) / (disp.height.max(1) as f32);
        let s_avg = (sx + sy) * 0.5;
        let mx = |x: i32| (((x - disp.x) as f32) * sx).round() as i32;
        let my = |y: i32| (((y - disp.y) as f32) * sy).round() as i32;
        let ms = |v: u32| (((v as f32) * s_avg).round() as u32).max(1);
        let msi = |v: i32| (((v as f32) * s_avg).round() as i32).max(1);

        match ann {
            Annotation::Rect {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
                filled,
                dashed,
                corner_radius,
            } => Annotation::Rect {
                x0: mx(*x0),
                y0: my(*y0),
                x1: mx(*x1),
                y1: my(*y1),
                color: *color,
                thickness: ms(*thickness),
                filled: *filled,
                dashed: *dashed,
                corner_radius: if *corner_radius > 0 {
                    msi(*corner_radius)
                } else {
                    0
                },
            },
            Annotation::Ellipse {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
                filled,
                dashed,
            } => Annotation::Ellipse {
                x0: mx(*x0),
                y0: my(*y0),
                x1: mx(*x1),
                y1: my(*y1),
                color: *color,
                thickness: ms(*thickness),
                filled: *filled,
                dashed: *dashed,
            },
            Annotation::Line {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
                dashed,
            } => Annotation::Line {
                x0: mx(*x0),
                y0: my(*y0),
                x1: mx(*x1),
                y1: my(*y1),
                color: *color,
                thickness: ms(*thickness),
                dashed: *dashed,
            },
            Annotation::Arrow {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
            } => Annotation::Arrow {
                x0: mx(*x0),
                y0: my(*y0),
                x1: mx(*x1),
                y1: my(*y1),
                color: *color,
                thickness: ms(*thickness),
            },
            Annotation::Pen {
                points,
                color,
                thickness,
            } => Annotation::Pen {
                points: points.iter().map(|&(x, y)| (mx(x), my(y))).collect(),
                color: *color,
                thickness: ms(*thickness),
            },
            Annotation::Highlighter {
                points,
                color,
                thickness,
                alpha,
            } => Annotation::Highlighter {
                points: points.iter().map(|&(x, y)| (mx(x), my(y))).collect(),
                color: *color,
                thickness: ms(*thickness),
                alpha: *alpha,
            },
            Annotation::Mosaic {
                points,
                brush_radius,
                block_size,
            } => Annotation::Mosaic {
                points: points.iter().map(|&(x, y)| (mx(x), my(y))).collect(),
                brush_radius: msi(*brush_radius),
                block_size: msi(*block_size),
            },
            Annotation::Blur {
                x0,
                y0,
                x1,
                y1,
                radius,
            } => Annotation::Blur {
                x0: mx(*x0),
                y0: my(*y0),
                x1: mx(*x1),
                y1: my(*y1),
                radius: msi(*radius),
            },
            Annotation::Spotlight { x0, y0, x1, y1 } => Annotation::Spotlight {
                x0: mx(*x0),
                y0: my(*y0),
                x1: mx(*x1),
                y1: my(*y1),
            },
            Annotation::StepBadge {
                x,
                y,
                number,
                radius,
                bg_color,
            } => Annotation::StepBadge {
                x: mx(*x),
                y: my(*y),
                number: *number,
                radius: msi(*radius),
                bg_color: *bg_color,
            },
            Annotation::Text {
                x,
                y,
                text,
                color,
                font_size,
            } => Annotation::Text {
                x: mx(*x),
                y: my(*y),
                text: text.clone(),
                color: *color,
                font_size: ms(*font_size),
            },
        }
    }

    struct OverlayState {
        mode: CaptureMode,
        config: ScreenshotConfig,
        is_edit_image: bool,
        edit_source: Option<EditSourceImage>,
        smart_window_detect: bool,
        save_dir: PathBuf,
        auto_copy_on_save: bool,
        export_format: ExportFormat,
        filename_template: String,
        history: Arc<ScreenshotHistoryStore>,
        frame: CapturedFrame,
        dimmed_bgra: Vec<u8>,
        windows: Vec<DetectedWindow>,
        ui_elements: Vec<DetectedWindow>,
        prefer_ui_element: bool,

        // Offscreen GDI DIB backbuffer (zero flicker)
        mem_dc: HDC,
        hbm: HBITMAP,
        bits_ptr: *mut u8,
        font_ui: HFONT,
        font_mono: HFONT,
        font_mono_sm: HFONT,

        // Interaction state
        cursor_x: i32,
        cursor_y: i32,
        hovered_window: Option<ScreenRect>,
        selection: Option<ScreenRect>,
        drag_op: DragOp,
        active_tool: AnnotationTool,
        style: AnnotationStyle,
        annotations: AnnotationStack,
        draft_annotation: Option<Annotation>,
        text_draft: Option<TextDraft>,

        // Floating toolbar + secondary property bar layout
        toolbar_buttons: Vec<ToolbarButton>,
        toolbar_rect: Option<ScreenRect>,
        secondary_buttons: Vec<SecondaryButton>,
        secondary_rect: Option<ScreenRect>,
        secondary_above_primary: bool,
        hovered_btn: Option<usize>,
        hovered_sub_btn: Option<usize>,

        outcome: OverlayOutcome,
    }

    impl OverlayState {
        fn free_gdi(&mut self) {
            unsafe {
                if !self.font_ui.is_invalid() {
                    let _ = DeleteObject(self.font_ui.into());
                    self.font_ui = HFONT::default();
                }
                if !self.font_mono.is_invalid() {
                    let _ = DeleteObject(self.font_mono.into());
                    self.font_mono = HFONT::default();
                }
                if !self.font_mono_sm.is_invalid() {
                    let _ = DeleteObject(self.font_mono_sm.into());
                    self.font_mono_sm = HFONT::default();
                }
                if !self.hbm.is_invalid() {
                    let _ = DeleteObject(self.hbm.into());
                    self.hbm = HBITMAP::default();
                }
                if !self.mem_dc.is_invalid() {
                    let _ = DeleteDC(self.mem_dc);
                    self.mem_dc = HDC::default();
                }
                self.bits_ptr = ptr::null_mut();
            }
        }

        fn commit_text_draft(&mut self) {
            if let Some(draft) = self.text_draft.take() {
                if !draft.text.is_empty() {
                    self.annotations.push(Annotation::Text {
                        x: draft.x,
                        y: draft.y,
                        text: draft.text,
                        color: draft.color,
                        font_size: draft.font_size,
                    });
                }
            }
        }

        fn should_show_loupe(&self) -> bool {
            if self.is_edit_image {
                return false;
            }
            self.selection.is_none()
                || matches!(
                    self.drag_op,
                    DragOp::Selecting { .. } | DragOp::Resizing { .. }
                )
        }

        fn rebuild_toolbar(&mut self) {
            self.toolbar_buttons.clear();
            self.toolbar_rect = None;
            self.secondary_buttons.clear();
            self.secondary_rect = None;
            self.secondary_above_primary = false;

            if matches!(
                self.mode,
                CaptureMode::DirectOcr | CaptureMode::ScrollSelect | CaptureMode::RecordSelect
            ) {
                return;
            }
            let Some(sel) = self.selection else {
                return;
            };
            if sel.width < 4 || sel.height < 4 {
                return;
            }
            if matches!(self.drag_op, DragOp::Selecting { .. }) {
                return;
            }

            let mut specs: Vec<(&str, ToolbarAction)> = vec![
                // Drawing & editing tools (0..12)
                ("选择/编辑", ToolbarAction::Tool(AnnotationTool::Select)),
                ("矩形", ToolbarAction::Tool(AnnotationTool::Rect)),
                ("椭圆", ToolbarAction::Tool(AnnotationTool::Ellipse)),
                ("直线", ToolbarAction::Tool(AnnotationTool::Line)),
                ("箭头", ToolbarAction::Tool(AnnotationTool::Arrow)),
                ("画笔", ToolbarAction::Tool(AnnotationTool::Pen)),
                ("荧光笔", ToolbarAction::Tool(AnnotationTool::Highlighter)),
                ("马赛克", ToolbarAction::Tool(AnnotationTool::Mosaic)),
                ("高斯模糊", ToolbarAction::Tool(AnnotationTool::Blur)),
                ("聚光灯", ToolbarAction::Tool(AnnotationTool::Spotlight)),
                ("序号", ToolbarAction::Tool(AnnotationTool::StepBadge)),
                ("文字", ToolbarAction::Tool(AnnotationTool::Text)),
                // Divider before idx 12; History (12..14)
                ("撤销 (Ctrl+Z)", ToolbarAction::Undo),
                ("重做 (Ctrl+Y)", ToolbarAction::Redo),
            ];
            if !self.is_edit_image {
                specs.push(("滚动长截图", ToolbarAction::ScrollCapture));
            }
            specs.extend_from_slice(&[
                ("OCR 识字", ToolbarAction::Ocr),
                ("贴图", ToolbarAction::Pin),
                ("保存", ToolbarAction::Save),
                ("取消 (Esc)", ToolbarAction::Cancel),
                ("复制 (Enter)", ToolbarAction::Copy),
            ]);

            let btn_count = specs.len() as i32;
            let total_w = TOOLBAR_PAD_X * 2
                + btn_count * BTN_SIZE
                + (btn_count - 1) * BTN_GAP
                + DIVIDER_EXTRA * 2;

            // Secondary property bar dimensions when any drawing tool is active
            // or when Select tool has an annotation selected
            let show_secondary = self.active_tool.is_drawing_tool()
                || (self.active_tool == AnnotationTool::Select
                    && self.annotations.selected().is_some());

            let toggle_items: Vec<SecondaryItem> = if show_secondary {
                let mut toggles = Vec::new();
                let (allow_filled, allow_dashed, allow_radius) =
                    if self.active_tool == AnnotationTool::Select {
                        match self.annotations.selected() {
                            Some(Annotation::Rect { .. }) => (true, true, true),
                            Some(Annotation::Ellipse { .. }) => (true, true, false),
                            Some(Annotation::Line { .. }) => (false, true, false),
                            _ => (false, false, false),
                        }
                    } else {
                        match self.active_tool {
                            AnnotationTool::Rect => (true, true, true),
                            AnnotationTool::Ellipse => (true, true, false),
                            AnnotationTool::Line => (false, true, false),
                            _ => (false, false, false),
                        }
                    };
                if allow_filled {
                    toggles.push(SecondaryItem::ToggleFilled);
                }
                if allow_dashed {
                    toggles.push(SecondaryItem::ToggleDashed);
                }
                if allow_radius {
                    toggles.push(SecondaryItem::ToggleCornerRadius);
                }
                toggles
            } else {
                Vec::new()
            };

            let sub_item_size = 24;
            let sub_toggle_w = 38;
            let sub_toggle_gap = 5;
            let sub_pad_x = 12;
            let sub_size_gap = 6;
            let sub_div_w = 14;
            let sub_color_gap = 5;
            let secondary_dims = if show_secondary {
                let toggles_w = if toggle_items.is_empty() {
                    0
                } else {
                    (toggle_items.len() as i32) * sub_toggle_w
                        + (toggle_items.len() as i32 - 1) * sub_toggle_gap
                        + sub_div_w
                };
                let sw = sub_pad_x * 2
                    + toggles_w
                    + 3 * sub_item_size
                    + 2 * sub_size_gap
                    + sub_div_w
                    + (PALETTE_COLORS.len() as i32) * sub_item_size
                    + (PALETTE_COLORS.len() as i32 - 1) * sub_color_gap;
                Some((sw, SUB_TOOLBAR_H))
            } else {
                None
            };

            let dual = compute_dual_toolbar_layout(
                sel,
                self.frame.width as i32,
                self.frame.height as i32,
                total_w,
                TOOLBAR_H,
                secondary_dims,
            );
            let primary_rect = dual.primary.rect();
            self.toolbar_rect = Some(primary_rect);
            self.secondary_rect = dual.secondary;
            self.secondary_above_primary = dual.secondary_above_primary;

            let mut cur_x = primary_rect.x + TOOLBAR_PAD_X;
            let btn_y = primary_rect.y + (TOOLBAR_H - BTN_SIZE) / 2;
            for (idx, &(tooltip, action)) in specs.iter().enumerate() {
                if idx == 12 || idx == 14 {
                    cur_x += DIVIDER_EXTRA;
                }
                self.toolbar_buttons.push(ToolbarButton {
                    rect: ScreenRect::new(cur_x, btn_y, BTN_SIZE, BTN_SIZE),
                    tooltip,
                    action,
                });
                cur_x += BTN_SIZE + BTN_GAP;
            }

            if let Some(sub_rect) = dual.secondary {
                let mut sx = sub_rect.x + sub_pad_x;
                let sy = sub_rect.y + (SUB_TOOLBAR_H - sub_item_size) / 2;
                if !toggle_items.is_empty() {
                    for (idx, &item) in toggle_items.iter().enumerate() {
                        self.secondary_buttons.push(SecondaryButton {
                            rect: ScreenRect::new(sx, sy, sub_toggle_w, sub_item_size),
                            item,
                        });
                        sx += sub_toggle_w;
                        if idx + 1 < toggle_items.len() {
                            sx += sub_toggle_gap;
                        }
                    }
                    sx += sub_div_w;
                }
                for (idx, size) in StrokeSize::ALL.iter().enumerate() {
                    self.secondary_buttons.push(SecondaryButton {
                        rect: ScreenRect::new(sx, sy, sub_item_size, sub_item_size),
                        item: SecondaryItem::Size(*size),
                    });
                    sx += sub_item_size;
                    if idx + 1 < StrokeSize::ALL.len() {
                        sx += sub_size_gap;
                    }
                }
                sx += sub_div_w;
                for (idx, &color) in PALETTE_COLORS.iter().enumerate() {
                    self.secondary_buttons.push(SecondaryButton {
                        rect: ScreenRect::new(sx, sy, sub_item_size, sub_item_size),
                        item: SecondaryItem::Color(color),
                    });
                    sx += sub_item_size;
                    if idx + 1 < PALETTE_COLORS.len() {
                        sx += sub_color_gap;
                    }
                }
            }
        }

        fn active_annotations_slice(&self) -> Vec<Annotation> {
            let mut all = self.annotations.items().to_vec();
            if let Some(draft) = &self.draft_annotation {
                all.push(draft.clone());
            }
            if let Some(td) = &self.text_draft {
                if !td.text.is_empty() {
                    all.push(Annotation::Text {
                        x: td.x,
                        y: td.y,
                        text: td.text.clone(),
                        color: td.color,
                        font_size: td.font_size,
                    });
                }
            }
            all
        }

        fn export_selection_rgba(&mut self) -> Option<(u32, u32, Vec<u8>, ScreenRect)> {
            self.commit_text_draft();
            let sel = self
                .selection?
                .clamp_to_bounds(self.frame.width as i32, self.frame.height as i32);
            if sel.width < 2 || sel.height < 2 {
                return None;
            }
            if let Some(src) = &self.edit_source {
                let disp = src.display_rect;
                let sx = (src.orig_w as f32) / (disp.width.max(1) as f32);
                let sy = (src.orig_h as f32) / (disp.height.max(1) as f32);
                let crop_x0 = (((sel.x - disp.x) as f32) * sx)
                    .floor()
                    .clamp(0.0, src.orig_w as f32) as i32;
                let crop_y0 = (((sel.y - disp.y) as f32) * sy)
                    .floor()
                    .clamp(0.0, src.orig_h as f32) as i32;
                let crop_x1 = (((sel.right() - disp.x) as f32) * sx)
                    .ceil()
                    .clamp(crop_x0 as f32, src.orig_w as f32) as i32;
                let crop_y1 = (((sel.bottom() - disp.y) as f32) * sy)
                    .ceil()
                    .clamp(crop_y0 as f32, src.orig_h as f32) as i32;
                let cw = (crop_x1 - crop_x0).max(0) as usize;
                let ch = (crop_y1 - crop_y0).max(0) as usize;
                if cw >= 2 && ch >= 2 {
                    let mut out_rgba = vec![0u8; cw * ch * 4];
                    let src_w = src.orig_w as usize;
                    for row in 0..ch {
                        let s_off = ((crop_y0 as usize + row) * src_w + crop_x0 as usize) * 4;
                        let d_off = row * cw * 4;
                        out_rgba[d_off..d_off + cw * 4]
                            .copy_from_slice(&src.rgba[s_off..s_off + cw * 4]);
                    }
                    if !self.annotations.is_empty() {
                        let scaled_anns: Vec<Annotation> = self
                            .annotations
                            .items()
                            .iter()
                            .map(|a| scale_annotation_to_source(a, disp, src.orig_w, src.orig_h))
                            .collect();
                        composite_annotations_rgba(
                            &mut out_rgba,
                            cw as u32,
                            ch as u32,
                            &scaled_anns,
                            crop_x0,
                            crop_y0,
                        );
                    }
                    return Some((cw as u32, ch as u32, out_rgba, sel));
                }
            }
            let (w, h, mut rgba) = self.frame.crop_rgba(sel).ok()?;
            if !self.annotations.is_empty() {
                composite_annotations_rgba(&mut rgba, w, h, self.annotations.items(), sel.x, sel.y);
            }
            Some((w, h, rgba, sel))
        }

        fn record_capture_outcome(
            &self,
            kind: &str,
            w: u32,
            h: u32,
            rgba: &[u8],
            sel: ScreenRect,
        ) {
            if let Err(err) = self.history.record_rgba(kind, w, h, rgba) {
                log::warn!("Failed to record screenshot history ({kind}): {err}");
            }
            if !self.is_edit_image {
                self.history.save_last_selection(sel);
            }
        }

        fn execute_action(&mut self, hwnd: HWND, action: ToolbarAction) {
            match action {
                ToolbarAction::Tool(tool) => {
                    self.commit_text_draft();
                    if self.active_tool == tool {
                        self.active_tool = AnnotationTool::None;
                        self.annotations.set_selected(None);
                    } else {
                        self.active_tool = tool;
                        if tool != AnnotationTool::Select {
                            self.annotations.set_selected(None);
                        }
                    }
                    self.rebuild_toolbar();
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                ToolbarAction::Undo => {
                    self.commit_text_draft();
                    if self.annotations.undo().is_some() {
                        self.rebuild_toolbar();
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                ToolbarAction::Redo => {
                    self.commit_text_draft();
                    if self.annotations.redo().is_some() {
                        self.rebuild_toolbar();
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                ToolbarAction::Cancel => {
                    self.outcome = OverlayOutcome::Cancelled;
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ToolbarAction::Copy => {
                    if let Some((w, h, rgba, sel)) = self.export_selection_rgba() {
                        if let Err(err) = write_image_to_clipboard(&rgba, w, h) {
                            log::warn!("Screenshot copy failed: {err}");
                        } else {
                            self.record_capture_outcome("copy", w, h, &rgba, sel);
                            self.outcome = OverlayOutcome::Copied;
                        }
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ToolbarAction::Save => {
                    if let Some((w, h, rgba, sel)) = self.export_selection_rgba() {
                        match save_rgba_with_options(
                            &rgba,
                            w,
                            h,
                            &self.save_dir,
                            self.export_format,
                            &self.filename_template,
                        ) {
                            Ok(path) => {
                                if self.auto_copy_on_save {
                                    let _ = write_image_to_clipboard(&rgba, w, h);
                                }
                                self.record_capture_outcome("save", w, h, &rgba, sel);
                                self.outcome = OverlayOutcome::Saved(path);
                            }
                            Err(err) => log::warn!("Screenshot save failed: {err}"),
                        }
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ToolbarAction::Pin => {
                    if let Some((w, h, rgba, sel)) = self.export_selection_rgba() {
                        self.record_capture_outcome("pin", w, h, &rgba, sel);
                        self.outcome = OverlayOutcome::Pin(PinRequest {
                            width: w,
                            height: h,
                            rgba,
                            screen_x: Some(self.frame.origin_x + sel.x),
                            screen_y: Some(self.frame.origin_y + sel.y),
                            save_dir: self.save_dir.clone(),
                            auto_copy_on_save: self.auto_copy_on_save,
                        });
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ToolbarAction::ScrollCapture => {
                    if let Some(sel) = self.selection {
                        let clamped = sel
                            .clamp_to_bounds(self.frame.width as i32, self.frame.height as i32);
                        if clamped.width >= 4 && clamped.height >= 4 {
                            self.outcome = OverlayOutcome::StartScroll {
                                region_local: clamped,
                                origin_x: self.frame.origin_x,
                                origin_y: self.frame.origin_y,
                            };
                        }
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                ToolbarAction::Ocr => {
                    if let Some((w, h, rgba, sel)) = self.export_selection_rgba() {
                        let scan_res = if self.config.ocr_engine
                            == crate::config::OcrEngineKind::PaddleOcrHttp
                            && !self.config.paddle_ocr_url.trim().is_empty()
                        {
                            match crate::ai_ocr::run_paddle_ocr_http(
                                &rgba,
                                w,
                                h,
                                &self.config.paddle_ocr_url,
                            ) {
                                Ok(scan) => Ok(scan),
                                Err(err) => {
                                    log::warn!(
                                        "PaddleOCR HTTP failed, falling back to Windows native OCR: {err}"
                                    );
                                    recognize_rgba_structured(&rgba, w, h)
                                }
                            }
                        } else {
                            recognize_rgba_structured(&rgba, w, h)
                        };
                        match scan_res {
                            Ok(scan) => {
                                let copy_text = if !scan.full_text.is_empty() {
                                    Some(scan.full_text.as_str())
                                } else {
                                    scan.qr_codes.first().map(|q| q.content.as_str())
                                };
                                if let Some(text) = copy_text {
                                    if !text.is_empty() {
                                        let _ = write_text_to_clipboard(text);
                                    }
                                }
                                self.record_capture_outcome("ocr", w, h, &rgba, sel);
                                let full_text = scan.full_text.clone();
                                crate::ocr_window_win::spawn_ocr_preview_window(
                                    w,
                                    h,
                                    rgba,
                                    scan,
                                    self.save_dir.clone(),
                                    self.config.clone(),
                                );
                                self.outcome = OverlayOutcome::OcrCopied(full_text);
                            }
                            Err(err) => {
                                log::warn!("Screenshot OCR failed: {err}");
                            }
                        }
                    }
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
        }

        fn paint_backbuffer(&mut self) {
            if self.bits_ptr.is_null() {
                return;
            }
            let fw = self.frame.width as usize;
            let fh = self.frame.height as usize;
            let byte_len = fw * fh * 4;
            let back = unsafe { std::slice::from_raw_parts_mut(self.bits_ptr, byte_len) };

            // 1. Copy dimmed virtual screen backdrop
            back.copy_from_slice(&self.dimmed_bgra);

            // 2. Highlight active selection (or smart-hovered window before drag)
            let active_rect = self.selection.or(self.hovered_window);
            if let Some(r) = active_rect {
                let c = r.clamp_to_bounds(fw as i32, fh as i32);
                if !c.is_empty() {
                    let row_bytes = c.width as usize * 4;
                    for row in 0..c.height as usize {
                        let y = c.y as usize + row;
                        let off = (y * fw + c.x as usize) * 4;
                        back[off..off + row_bytes]
                            .copy_from_slice(&self.frame.bgra[off..off + row_bytes]);
                    }

                    // 3. Composite vector annotations clipped inside selection
                    if self.selection.is_some() {
                        let anns = self.active_annotations_slice();
                        if !anns.is_empty() {
                            composite_annotations_bgra(
                                back,
                                self.frame.width,
                                self.frame.height,
                                &anns,
                                0,
                                0,
                                Some(c),
                            );
                        }
                    }

                    // 4. Draw 2px Electric Blue `#4F8CFF` border around selection/hover
                    draw_rect_border_bgra(back, fw, fh, c, 2, ACCENT_BLUE_RGB);

                    // 5. Draw 8 white-filled blue-bordered anchor handles when selected
                    if self.selection.is_some() {
                        for (hx, hy) in selection_handles(c) {
                            let hr = ScreenRect::new(
                                hx - HANDLE_HALF,
                                hy - HANDLE_HALF,
                                HANDLE_HALF * 2,
                                HANDLE_HALF * 2,
                            );
                            fill_rect_bgra(back, fw, fh, hr, WHITE_RGB);
                            draw_rect_border_bgra(back, fw, fh, hr, 1, ACCENT_BLUE_RGB);
                        }
                    }
                }
            }

            // 6. Draw live text input focus box & caret onto BGRA buffer (supports multi-line)
            let text_caret_box = self.text_draft.as_ref().map(|td| {
                let fs = td.font_size.clamp(10, 96) as f32;
                let line_h = (fs * 1.25).round().max(fs) as i32;
                let lines: Vec<&str> = td.text.split('\n').collect();
                let num_lines = lines.len().max(1) as i32;
                let mut max_line_w = 0.0f32;
                let mut last_line_w = 0.0f32;
                for (i, raw_line) in lines.iter().enumerate() {
                    let mut w = 0.0f32;
                    for ch in raw_line.chars() {
                        w += if ch.is_ascii() { fs * 0.62 } else { fs * 1.02 };
                    }
                    if w > max_line_w {
                        max_line_w = w;
                    }
                    if i + 1 == lines.len() {
                        last_line_w = w;
                    }
                }
                let box_w = (max_line_w.ceil() as i32).max(24) + 16;
                let box_h = num_lines * line_h + 8;
                let caret_x = td.x + last_line_w.ceil() as i32 + 2;
                let caret_y0 = td.y + (num_lines - 1) * line_h + 2;
                let caret_y1 = caret_y0 + line_h - 4;
                (
                    ScreenRect::new(td.x - 4, td.y - 2, box_w, box_h),
                    caret_x,
                    caret_y0,
                    caret_y1,
                    td.color,
                )
            });

            // Capture selected annotation overlay geometry (dashed bounding box + control handles)
            let selected_ann_overlay = if self.selection.is_some() {
                self.annotations.selected().map(|ann| {
                    let b = ann.bounding_box();
                    let padded = ScreenRect::new(b.x - 3, b.y - 3, b.width + 6, b.height + 6);
                    (padded, ann.control_handles())
                })
            } else {
                None
            };

            // 7. Antialiased BGRA UI pass: selected annotation chrome, dimension badge bg,
            //    primary & secondary toolbars, crisp vector icons, tooltip pill bg, and loupe.
            let mut ui = UiPainter {
                buf: back,
                w: fw as i32,
                h: fh as i32,
            };

            if let Some((bbox, handles)) = selected_ann_overlay {
                draw_dashed_rect_ui(&mut ui, bbox, ACCENT_BLUE_RGB);
                for (hx, hy) in handles {
                    let hr = ScreenRect::new(
                        hx - HANDLE_HALF,
                        hy - HANDLE_HALF,
                        HANDLE_HALF * 2,
                        HANDLE_HALF * 2,
                    );
                    ui.fill_rounded_rect(hr, 2.0, WHITE_RGB, 1.0);
                    ui.stroke_rounded_rect(hr, 2.0, 1.5, ACCENT_BLUE_RGB, 1.0);
                }
            }

            if let Some((box_rect, caret_x, caret_y0, caret_y1, caret_color)) = text_caret_box {
                ui.fill_rounded_rect(box_rect, 4.0, 0x0F172A, 0.35);
                ui.stroke_rounded_rect(box_rect, 4.0, 1.2, ACCENT_BLUE_RGB, 0.9);
                ui.draw_aa_line(
                    caret_x as f32,
                    caret_y0 as f32,
                    caret_x as f32,
                    caret_y1 as f32,
                    1.6,
                    caret_color,
                    0.95,
                );
            }

            // Dimension badge background (hidden in EditImage mode for clean pin-like look)
            let badge_rect = if self.is_edit_image {
                None
            } else {
                active_rect.map(|r| {
                let badge_w = 196;
                let badge_h = 26;
                let bx = r
                    .x
                    .clamp(8, (self.frame.width as i32 - badge_w - 8).max(8));
                let by = if r.y - badge_h - 6 >= 6 {
                    r.y - badge_h - 6
                } else {
                    r.y + 6
                };
                let br = ScreenRect::new(bx, by, badge_w, badge_h);
                ui.fill_rounded_rect(br, 6.0, BADGE_BG_RGB, 0.94);
                ui.stroke_rounded_rect(br, 6.0, 1.0, TOOLBAR_BORDER_RGB, 1.0);
                let rgb = self
                    .frame
                    .pixel_rgb(self.cursor_x, self.cursor_y)
                    .unwrap_or((24, 29, 39));
                let swatch_rgb = ((rgb.0 as u32) << 16) | ((rgb.1 as u32) << 8) | rgb.2 as u32;
                ui.fill_rounded_rect(ScreenRect::new(bx + 8, by + 7, 12, 12), 3.0, swatch_rgb, 1.0);
                ui.stroke_rounded_rect(
                    ScreenRect::new(bx + 8, by + 7, 12, 12),
                    3.0,
                    1.0,
                    WHITE_RGB,
                    0.45,
                );
                (br, r)
            })
            };

            // Primary toolbar & vector icons
            if let Some(tb) = self.toolbar_rect {
                paint_primary_toolbar_bgra(
                    &mut ui,
                    tb,
                    &self.toolbar_buttons,
                    self.active_tool,
                    self.hovered_btn,
                    self.annotations.can_undo(),
                    self.annotations.can_redo(),
                );
            }

            // Secondary property bar (3 sizes + 8 colors)
            if let Some(sub) = self.secondary_rect {
                paint_secondary_toolbar_bgra(
                    &mut ui,
                    sub,
                    &self.secondary_buttons,
                    self.style,
                    self.hovered_sub_btn,
                );
            }

            // Hover Tooltip pill background (computed here, text rendered in GDI pass below)
            let tooltip_draw: Option<(ScreenRect, &'static str)> =
                self.hovered_btn.and_then(|idx| {
                    let btn = self.toolbar_buttons.get(idx)?;
                    let tb = self.toolbar_rect?;
                    let tip_h = 26;
                    let tip_w = estimate_tooltip_width(btn.tooltip);
                    let tx = (btn.rect.x + btn.rect.width / 2 - tip_w / 2)
                        .clamp(8, (self.frame.width as i32 - tip_w - 8).max(8));

                    // Place tooltip on the opposite side of the secondary bar so they never collide.
                    let prefer_above =
                        self.secondary_rect.is_some() && !self.secondary_above_primary;
                    let ty = if prefer_above {
                        if tb.y - 6 - tip_h >= 8 {
                            tb.y - 6 - tip_h
                        } else {
                            tb.bottom() + 6
                        }
                    } else if tb.bottom() + 6 + tip_h <= self.frame.height as i32 - 8 {
                        tb.bottom() + 6
                    } else {
                        (tb.y - 6 - tip_h).max(8)
                    };

                    let tr = ScreenRect::new(tx, ty, tip_w, tip_h);
                    ui.fill_rounded_rect(tr, 6.0, 0x11141B, 0.96);
                    ui.stroke_rounded_rect(tr, 6.0, 1.0, TOOLBAR_BORDER_RGB, 1.0);
                    Some((tr, btn.tooltip))
                });

            // Pixel magnifier loupe (when hovering before selection, creating, or resizing)
            let loupe_rect = if self.should_show_loupe() {
                let lr = compute_loupe_rect(
                    self.cursor_x,
                    self.cursor_y,
                    self.frame.width as i32,
                    self.frame.height as i32,
                    LOUPE_TOTAL_W,
                    LOUPE_TOTAL_H,
                );
                paint_loupe_bgra(&mut ui, lr, &self.frame, self.cursor_x, self.cursor_y);
                Some(lr)
            } else {
                None
            };

            // 8. GDI text pass (crisp ClearType text over antialiased BGRA cards)
            unsafe {
                SetBkMode(self.mem_dc, TRANSPARENT);
                if let Some((br, sel)) = badge_rect {
                    self.paint_dimension_badge_text(br, sel);
                }
                if self.secondary_rect.is_some() {
                    self.paint_secondary_toggle_labels();
                }
                if let Some((tr, label)) = tooltip_draw {
                    self.paint_tooltip_text(tr, label);
                }
                if let Some(lr) = loupe_rect {
                    self.paint_loupe_text(lr);
                }
            }
        }

        unsafe fn paint_secondary_toggle_labels(&self) {
            unsafe {
                let old_f = SelectObject(self.mem_dc, self.font_ui.into());
                for btn in &self.secondary_buttons {
                    let (label, active) = match btn.item {
                        SecondaryItem::ToggleFilled => ("填充", self.style.filled),
                        SecondaryItem::ToggleDashed => ("虚线", self.style.dashed),
                        SecondaryItem::ToggleCornerRadius => ("圆角", self.style.corner_radius > 0),
                        _ => continue,
                    };
                    SetTextColor(
                        self.mem_dc,
                        if active { TEXT_WHITE_CR } else { TEXT_PRIMARY_CR },
                    );
                    let mut wide: Vec<u16> = label.encode_utf16().collect();
                    let mut trc = RECT {
                        left: btn.rect.x,
                        top: btn.rect.y,
                        right: btn.rect.right(),
                        bottom: btn.rect.bottom(),
                    };
                    let _ = DrawTextW(
                        self.mem_dc,
                        &mut wide,
                        &mut trc,
                        DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
                    );
                }
                SelectObject(self.mem_dc, old_f);
            }
        }

        unsafe fn paint_dimension_badge_text(&self, br: ScreenRect, sel: ScreenRect) {
            let hex = self.frame.pixel_hex(self.cursor_x, self.cursor_y);
            let text = format!("{} × {}   {}", sel.width, sel.height, hex);
            unsafe {
                let old_f = SelectObject(self.mem_dc, self.font_mono.into());
                SetTextColor(self.mem_dc, TEXT_PRIMARY_CR);
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut trc = RECT {
                    left: br.x + 26,
                    top: br.y,
                    right: br.right() - 6,
                    bottom: br.bottom(),
                };
                let _ = DrawTextW(
                    self.mem_dc,
                    &mut wide,
                    &mut trc,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
                );
                SelectObject(self.mem_dc, old_f);
            }
        }

        unsafe fn paint_tooltip_text(&self, tr: ScreenRect, label: &str) {
            unsafe {
                let old_f = SelectObject(self.mem_dc, self.font_ui.into());
                SetTextColor(self.mem_dc, TEXT_WHITE_CR);
                let mut wide: Vec<u16> = label.encode_utf16().collect();
                let mut trc = RECT {
                    left: tr.x + 4,
                    top: tr.y,
                    right: tr.right() - 4,
                    bottom: tr.bottom(),
                };
                let _ = DrawTextW(
                    self.mem_dc,
                    &mut wide,
                    &mut trc,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
                );
                SelectObject(self.mem_dc, old_f);
            }
        }

        unsafe fn paint_loupe_text(&self, lr: ScreenRect) {
            let rgb = self
                .frame
                .pixel_rgb(self.cursor_x, self.cursor_y)
                .unwrap_or((0, 0, 0));
            let line1 = format!("({}, {})  #{:02X}{:02X}{:02X}", self.cursor_x, self.cursor_y, rgb.0, rgb.1, rgb.2);
            let line2 = format!("RGB({},{},{})  [C]", rgb.0, rgb.1, rgb.2);
            let footer_top = lr.y + LOUPE_PAD + LOUPE_VIEW_SIZE + 4;
            unsafe {
                let old_f = SelectObject(self.mem_dc, self.font_mono_sm.into());

                SetTextColor(self.mem_dc, TEXT_PRIMARY_CR);
                let mut w1: Vec<u16> = line1.encode_utf16().collect();
                let mut rc1 = RECT {
                    left: lr.x + 6,
                    top: footer_top,
                    right: lr.right() - 6,
                    bottom: footer_top + 19,
                };
                let _ = DrawTextW(
                    self.mem_dc,
                    &mut w1,
                    &mut rc1,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
                );

                SetTextColor(self.mem_dc, TEXT_MUTED_CR);
                let mut w2: Vec<u16> = line2.encode_utf16().collect();
                let mut rc2 = RECT {
                    left: lr.x + 6,
                    top: footer_top + 19,
                    right: lr.right() - 6,
                    bottom: lr.bottom() - 4,
                };
                let _ = DrawTextW(
                    self.mem_dc,
                    &mut w2,
                    &mut rc2,
                    DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX,
                );

                SelectObject(self.mem_dc, old_f);
            }
        }
    }

    thread_local! {
        static OVERLAY_STATE: RefCell<Option<OverlayState>> = const { RefCell::new(None) };
    }

    pub fn run_overlay(
        mode: CaptureMode,
        config: ScreenshotConfig,
        history: Arc<ScreenshotHistoryStore>,
    ) -> OverlayOutcome {
        let smart_window_detect = config.smart_window_detect;
        let save_dir = config.resolved_save_dir();
        let auto_copy_on_save = config.auto_copy_on_save;
        let export_format = config.export_format;
        let filename_template = config.filename_template.clone();
        // Delayed capture sleeps BEFORE freezing the screen!
        if let CaptureMode::Delayed(secs) = mode {
            if secs > 0 {
                std::thread::sleep(std::time::Duration::from_secs(secs as u64));
            }
        }

        let is_edit_image = matches!(mode, CaptureMode::EditImage { .. });

        let (frame, windows, ui_elements, initial_selection, edit_source) = match &mode {
            CaptureMode::EditImage {
                width,
                height,
                rgba,
            } => {
                let w = *width;
                let h = *height;
                if w == 0 || h == 0 || rgba.len() != (w * h * 4) as usize {
                    return OverlayOutcome::Cancelled;
                }
                let (sx, sy) = unsafe {
                    (
                        GetSystemMetrics(SM_CXSCREEN).max(800),
                        GetSystemMetrics(SM_CYSCREEN).max(600),
                    )
                };

                // Pin-style clean floating editor: transparent desktop around the image & toolbar,
                // auto-scaled to fit the monitor with guaranteed room for the full 19-button toolbar
                // + secondary property bar so nothing ever clips or overflows the screen!
                let min_toolbar_w = TOOLBAR_PAD_X * 2 + 19 * BTN_SIZE + 18 * BTN_GAP + DIVIDER_EXTRA * 2 + 24;
                let max_win_w = (sx - 24).max(min_toolbar_w.min(sx));
                let max_win_h = (sy - 48).max(320);
                let avail_w = (max_win_w - 24).max(240);
                let avail_h = (max_win_h - EDIT_TOOLBAR_RESERVE_H - 16).max(180);

                let (disp_w, disp_h) = if (w as i32) <= avail_w && (h as i32) <= avail_h {
                    (w as i32, h as i32)
                } else {
                    let fit = (avail_w as f64 / w as f64).min(avail_h as f64 / h as f64);
                    (
                        ((w as f64 * fit).round() as i32).clamp(24, avail_w),
                        ((h as f64 * fit).round() as i32).clamp(24, avail_h),
                    )
                };

                let sw = (disp_w + 24).max(min_toolbar_w).min(max_win_w);
                let sh = (disp_h + EDIT_TOOLBAR_RESERVE_H + 16).min(max_win_h);
                let win_x = (sx - sw) / 2;
                let win_y = (sy - sh) / 2;

                // Fill outer area with near-black colorkey (1,1,1) -> 100% transparent to desktop!
                let mut bgra = vec![EDIT_COLORKEY_RGB; (sw as usize) * (sh as usize) * 4];
                for px in bgra.chunks_exact_mut(4) {
                    px[3] = 255;
                }

                let ox = ((sw - disp_w) / 2).max(8);
                let oy = 8;
                let dst_stride = sw as usize * 4;
                let src_w = w as usize;
                let src_h = h as usize;

                if disp_w == w as i32 && disp_h == h as i32 {
                    for row in 0..src_h {
                        let dst_row = (oy as usize + row) * dst_stride + ox as usize * 4;
                        let src_row = row * src_w * 4;
                        for col in 0..src_w {
                            let s = src_row + col * 4;
                            let d = dst_row + col * 4;
                            bgra[d] = rgba[s + 2];
                            bgra[d + 1] = rgba[s + 1];
                            bgra[d + 2] = rgba[s];
                            bgra[d + 3] = 255;
                        }
                    }
                } else {
                    let scale_x = (w as f32) / (disp_w as f32);
                    let scale_y = (h as f32) / (disp_h as f32);
                    for dy in 0..(disp_h as usize) {
                        let sy_f = ((dy as f32 + 0.5) * scale_y - 0.5)
                            .clamp(0.0, (src_h.saturating_sub(1)) as f32);
                        let y0 = sy_f.floor() as usize;
                        let y1 = (y0 + 1).min(src_h - 1);
                        let fy = sy_f - y0 as f32;
                        let dst_row = (oy as usize + dy) * dst_stride + ox as usize * 4;
                        for dx in 0..(disp_w as usize) {
                            let sx_f = ((dx as f32 + 0.5) * scale_x - 0.5)
                                .clamp(0.0, (src_w.saturating_sub(1)) as f32);
                            let x0 = sx_f.floor() as usize;
                            let x1 = (x0 + 1).min(src_w - 1);
                            let fx = sx_f - x0 as f32;

                            let i00 = (y0 * src_w + x0) * 4;
                            let i10 = (y0 * src_w + x1) * 4;
                            let i01 = (y1 * src_w + x0) * 4;
                            let i11 = (y1 * src_w + x1) * 4;

                            let w00 = (1.0 - fx) * (1.0 - fy);
                            let w10 = fx * (1.0 - fy);
                            let w01 = (1.0 - fx) * fy;
                            let w11 = fx * fy;

                            let r = (rgba[i00] as f32 * w00
                                + rgba[i10] as f32 * w10
                                + rgba[i01] as f32 * w01
                                + rgba[i11] as f32 * w11)
                                .round()
                                .clamp(0.0, 255.0) as u8;
                            let g = (rgba[i00 + 1] as f32 * w00
                                + rgba[i10 + 1] as f32 * w10
                                + rgba[i01 + 1] as f32 * w01
                                + rgba[i11 + 1] as f32 * w11)
                                .round()
                                .clamp(0.0, 255.0) as u8;
                            let b = (rgba[i00 + 2] as f32 * w00
                                + rgba[i10 + 2] as f32 * w10
                                + rgba[i01 + 2] as f32 * w01
                                + rgba[i11 + 2] as f32 * w11)
                                .round()
                                .clamp(0.0, 255.0) as u8;

                            let d = dst_row + dx * 4;
                            let (rb, gb, bb) = if r == EDIT_COLORKEY_RGB
                                && g == EDIT_COLORKEY_RGB
                                && b == EDIT_COLORKEY_RGB
                            {
                                (2, 2, 2)
                            } else {
                                (r, g, b)
                            };
                            bgra[d] = bb;
                            bgra[d + 1] = gb;
                            bgra[d + 2] = rb;
                            bgra[d + 3] = 255;
                        }
                    }
                }

                let frame = CapturedFrame {
                    origin_x: win_x,
                    origin_y: win_y,
                    width: sw as u32,
                    height: sh as u32,
                    bgra,
                };
                let display_rect = ScreenRect::new(ox, oy, disp_w, disp_h);
                let src_img = EditSourceImage {
                    orig_w: w,
                    orig_h: h,
                    rgba: rgba.clone(),
                    display_rect,
                };
                (
                    frame,
                    Vec::new(),
                    Vec::new(),
                    Some(display_rect),
                    Some(src_img),
                )
            }
            _ => {
                // Capture pre-selected rect BEFORE our overlay window exists (critical for FocusedWindow!)
                let pre_sel = match mode {
                    CaptureMode::FocusedWindow => capture_focused_window_rect().ok(),
                    CaptureMode::ActiveMonitor => capture_active_monitor_rect().ok(),
                    CaptureMode::RepeatLast => history.load_last_selection(),
                    _ => None,
                };
                let frame = match CapturedFrame::capture_virtual_screen() {
                    Ok(f) => f,
                    Err(err) => {
                        log::warn!("Failed to capture virtual screen: {err}");
                        return OverlayOutcome::Cancelled;
                    }
                };
                let (windows, ui_elements) = if smart_window_detect {
                    let wins = enumerate_visible_windows(
                        frame.origin_x,
                        frame.origin_y,
                        frame.width as i32,
                        frame.height as i32,
                    );
                    let elems = enumerate_ui_elements_for_top_windows(
                        frame.origin_x,
                        frame.origin_y,
                        frame.width as i32,
                        frame.height as i32,
                        3,
                    );
                    (wins, elems)
                } else {
                    (Vec::new(), Vec::new())
                };
                let clamped_sel = pre_sel
                    .map(|r| r.clamp_to_bounds(frame.width as i32, frame.height as i32))
                    .filter(|r| r.width >= 4 && r.height >= 4);
                (frame, windows, ui_elements, clamped_sel, None)
            }
        };

        let dimmed_bgra = if is_edit_image {
            let mut d = vec![EDIT_COLORKEY_RGB; (frame.width as usize) * (frame.height as usize) * 4];
            for px in d.chunks_exact_mut(4) {
                px[3] = 255;
            }
            d
        } else {
            frame.make_dimmed_bgra()
        };

        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: hinst.into(),
                hCursor: cursor,
                lpszClassName: OVERLAY_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.width as i32,
                    biHeight: -(frame.height as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return OverlayOutcome::Cancelled;
            };
            SelectObject(mem_dc, hbm.into());
            ReleaseDC(None, screen_dc);

            let font_ui = CreateFontW(
                -12,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(1),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                w!("Microsoft YaHei UI"),
            );
            let font_mono = CreateFontW(
                -12,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(1),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                w!("Consolas"),
            );
            let font_mono_sm = CreateFontW(
                -11,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(1),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                w!("Consolas"),
            );

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let cx = pt.x - frame.origin_x;
            let cy = pt.y - frame.origin_y;
            let prefer_ui_element = true;
            let hovered = if smart_window_detect && !is_edit_image {
                hit_test_best_rect(&windows, &ui_elements, cx, cy, prefer_ui_element)
            } else {
                None
            };

            let vx = frame.origin_x;
            let vy = frame.origin_y;
            let vw = frame.width as i32;
            let vh = frame.height as i32;

            let mut state = OverlayState {
                mode,
                config,
                is_edit_image,
                edit_source,
                smart_window_detect: smart_window_detect && !is_edit_image,
                save_dir,
                auto_copy_on_save,
                export_format,
                filename_template,
                history,
                frame,
                dimmed_bgra,
                windows,
                ui_elements,
                prefer_ui_element,
                mem_dc,
                hbm,
                bits_ptr: bits as *mut u8,
                font_ui,
                font_mono,
                font_mono_sm,
                cursor_x: cx,
                cursor_y: cy,
                hovered_window: if initial_selection.is_some() {
                    None
                } else {
                    hovered
                },
                selection: initial_selection,
                drag_op: DragOp::None,
                active_tool: AnnotationTool::None,
                style: load_last_style(),
                annotations: AnnotationStack::new(),
                draft_annotation: None,
                text_draft: None,
                toolbar_buttons: Vec::new(),
                toolbar_rect: None,
                secondary_buttons: Vec::new(),
                secondary_rect: None,
                secondary_above_primary: false,
                hovered_btn: None,
                hovered_sub_btn: None,
                outcome: OverlayOutcome::Cancelled,
            };
            if state.selection.is_some() {
                state.rebuild_toolbar();
            }
            state.paint_backbuffer();
            OVERLAY_STATE.with(|slot| *slot.borrow_mut() = Some(state));

            let ex_style = if is_edit_image {
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED
            } else {
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW
            };
            let Ok(hwnd) = CreateWindowExW(
                ex_style,
                OVERLAY_CLASS_NAME,
                w!("SuperLauncher Screenshot"),
                WS_POPUP,
                vx,
                vy,
                vw,
                vh,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                OVERLAY_STATE.with(|slot| {
                    if let Some(mut st) = slot.borrow_mut().take() {
                        st.free_gdi();
                    }
                });
                return OverlayOutcome::Cancelled;
            };

            if is_edit_image {
                let _ = SetLayeredWindowAttributes(hwnd, EDIT_COLORKEY_CR, 255, LWA_COLORKEY);
            }

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));

            // Drain any stale WM_QUIT left on this thread from a previous modal loop
            // (e.g. transitioning from scrolling capture into EditImage overlay).
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}

            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Immediately free full-screen frame buffer & GDI backbuffer -> 0 MB idle memory!
            OVERLAY_STATE.with(|slot| match slot.borrow_mut().take() {
                Some(mut st) => {
                    st.free_gdi();
                    st.outcome
                }
                None => OverlayOutcome::Cancelled,
            })
        }
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_SETCURSOR => {
                let cursor_id = OVERLAY_STATE.with(|slot| {
                    let borrow = slot.borrow();
                    let Some(st) = borrow.as_ref() else {
                        return IDC_ARROW;
                    };
                    let mut pt = POINT::default();
                    let (x, y) = if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                        (pt.x - st.frame.origin_x, pt.y - st.frame.origin_y)
                    } else {
                        (st.cursor_x, st.cursor_y)
                    };
                    resolve_overlay_cursor(st, x, y)
                });
                unsafe {
                    if let Ok(hcur) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(hcur));
                    }
                }
                LRESULT(1)
            }
            WM_PAINT => {
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    OVERLAY_STATE.with(|slot| {
                        if let Some(st) = slot.borrow_mut().as_mut() {
                            st.paint_backbuffer();
                            let _ = BitBlt(
                                hdc,
                                0,
                                0,
                                st.frame.width as i32,
                                st.frame.height as i32,
                                Some(st.mem_dc),
                                0,
                                0,
                                SRCCOPY,
                            );
                        }
                    });
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = unpack_lparam(lparam);
                OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    st.cursor_x = x;
                    st.cursor_y = y;

                    match st.drag_op {
                        DragOp::None => {
                            if st.selection.is_none() && st.smart_window_detect {
                                st.hovered_window = hit_test_best_rect(
                                    &st.windows,
                                    &st.ui_elements,
                                    x,
                                    y,
                                    st.prefer_ui_element,
                                );
                            }
                            st.hovered_btn = st
                                .toolbar_buttons
                                .iter()
                                .position(|b| b.rect.contains(x, y));
                            st.hovered_sub_btn = st
                                .secondary_buttons
                                .iter()
                                .position(|b| b.rect.contains(x, y));
                        }
                        DragOp::Selecting { start_x, start_y } => {
                            let r = ScreenRect::from_points(start_x, start_y, x, y)
                                .clamp_to_bounds(st.frame.width as i32, st.frame.height as i32);
                            st.selection = Some(r);
                        }
                        DragOp::Moving { offset_x, offset_y } => {
                            if let Some(sel) = st.selection {
                                let nx = (x - offset_x)
                                    .clamp(0, (st.frame.width as i32 - sel.width).max(0));
                                let ny = (y - offset_y)
                                    .clamp(0, (st.frame.height as i32 - sel.height).max(0));
                                st.selection = Some(ScreenRect::new(nx, ny, sel.width, sel.height));
                                st.rebuild_toolbar();
                            }
                        }
                        DragOp::Resizing {
                            handle_idx,
                            orig,
                            start_x,
                            start_y,
                        } => {
                            let dx = x - start_x;
                            let dy = y - start_y;
                            let mut l = orig.x;
                            let mut t = orig.y;
                            let mut r = orig.right();
                            let mut b = orig.bottom();
                            match handle_idx {
                                0 => {
                                    l += dx;
                                    t += dy;
                                } // TL
                                1 => {
                                    t += dy;
                                } // T
                                2 => {
                                    r += dx;
                                    t += dy;
                                } // TR
                                3 => {
                                    r += dx;
                                } // R
                                4 => {
                                    r += dx;
                                    b += dy;
                                } // BR
                                5 => {
                                    b += dy;
                                } // B
                                6 => {
                                    l += dx;
                                    b += dy;
                                } // BL
                                7 => {
                                    l += dx;
                                } // L
                                _ => {}
                            }
                            st.selection = Some(
                                ScreenRect::from_points(l, t, r, b)
                                    .clamp_to_bounds(st.frame.width as i32, st.frame.height as i32),
                            );
                            st.rebuild_toolbar();
                        }
                        DragOp::Annotating => {
                            if let Some(draft) = st.draft_annotation.as_mut() {
                                match draft {
                                    Annotation::Rect { x1, y1, .. }
                                    | Annotation::Ellipse { x1, y1, .. }
                                    | Annotation::Line { x1, y1, .. }
                                    | Annotation::Arrow { x1, y1, .. }
                                    | Annotation::Blur { x1, y1, .. }
                                    | Annotation::Spotlight { x1, y1, .. } => {
                                        *x1 = x;
                                        *y1 = y;
                                    }
                                    Annotation::Pen { points, .. }
                                    | Annotation::Highlighter { points, .. }
                                    | Annotation::Mosaic { points, .. } => {
                                        points.push((x, y));
                                    }
                                    Annotation::StepBadge { .. } | Annotation::Text { .. } => {}
                                }
                            }
                        }
                        DragOp::MovingAnnotation { last_x, last_y } => {
                            let dx = x - last_x;
                            let dy = y - last_y;
                            if let Some(ann) = st.annotations.selected_mut() {
                                ann.translate(dx, dy);
                            }
                            st.drag_op = DragOp::MovingAnnotation {
                                last_x: x,
                                last_y: y,
                            };
                        }
                        DragOp::EditingHandle { handle_idx } => {
                            if let Some(ann) = st.annotations.selected_mut() {
                                ann.move_handle(handle_idx, x, y);
                            }
                        }
                    }
                });
                let cursor_id = OVERLAY_STATE.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|st| resolve_overlay_cursor(st, x, y))
                });
                unsafe {
                    if let Some(cid) = cursor_id {
                        if let Ok(hcur) = LoadCursorW(None, cid) {
                            SetCursor(Some(hcur));
                        }
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = unpack_lparam(lparam);
                // In pin-style EditImage mode, dragging inside the image with no active tool
                // moves the entire floating editor window smoothly across the desktop!
                let drag_whole_window = OVERLAY_STATE.with(|slot| {
                    let borrow = slot.borrow();
                    let st = borrow.as_ref()?;
                    if !st.is_edit_image || st.active_tool != AnnotationTool::None {
                        return None;
                    }
                    if st.toolbar_rect.is_some_and(|r| r.contains(x, y))
                        || st.secondary_rect.is_some_and(|r| r.contains(x, y))
                    {
                        return None;
                    }
                    let sel = st.selection?;
                    if hit_test_handles(sel, x, y).is_some() {
                        return None;
                    }
                    sel.contains(x, y).then_some(())
                });
                if drag_whole_window.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                        SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            Some(WPARAM(HTCAPTION)),
                            Some(LPARAM(0)),
                        );
                        let mut rc = RECT::default();
                        if GetWindowRect(hwnd, &mut rc).is_ok() {
                            OVERLAY_STATE.with(|slot| {
                                if let Some(st) = slot.borrow_mut().as_mut() {
                                    st.frame.origin_x = rc.left;
                                    st.frame.origin_y = rc.top;
                                }
                            });
                        }
                    }
                    return LRESULT(0);
                }
                OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    st.cursor_x = x;
                    st.cursor_y = y;

                    // 1. Check primary toolbar button clicks first
                    if let Some(btn_idx) = st
                        .toolbar_buttons
                        .iter()
                        .position(|b| b.rect.contains(x, y))
                    {
                        let action = st.toolbar_buttons[btn_idx].action;
                        st.execute_action(hwnd, action);
                        return;
                    }
                    // Swallow clicks on the primary toolbar background
                    if st.toolbar_rect.is_some_and(|r| r.contains(x, y)) {
                        return;
                    }

                    // 2. Check secondary property bar clicks (toggles / stroke size / color palette)
                    if let Some(sub_idx) = st
                        .secondary_buttons
                        .iter()
                        .position(|b| b.rect.contains(x, y))
                    {
                        match st.secondary_buttons[sub_idx].item {
                            SecondaryItem::ToggleFilled => {
                                let filled = st.style.toggle_filled();
                                save_last_style(st.style);
                                st.annotations.mutate_selected_style(|a| a.set_filled(filled));
                            }
                            SecondaryItem::ToggleDashed => {
                                let dashed = st.style.toggle_dashed();
                                save_last_style(st.style);
                                st.annotations.mutate_selected_style(|a| a.set_dashed(dashed));
                            }
                            SecondaryItem::ToggleCornerRadius => {
                                let cr = st.style.toggle_corner_radius();
                                save_last_style(st.style);
                                st.annotations
                                    .mutate_selected_style(|a| a.set_corner_radius(cr));
                            }
                            SecondaryItem::Size(size) => {
                                st.style.set_size(size);
                                save_last_style(st.style);
                                if let Some(td) = st.text_draft.as_mut() {
                                    td.font_size = size.font_size();
                                }
                                st.annotations.mutate_selected_style(|a| a.set_size(size));
                            }
                            SecondaryItem::Color(color) => {
                                st.style.set_color(color);
                                save_last_style(st.style);
                                if let Some(td) = st.text_draft.as_mut() {
                                    td.color = color;
                                }
                                st.annotations.mutate_selected_style(|a| a.set_color(color));
                            }
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                        return;
                    }
                    // Swallow clicks on the secondary bar background
                    if st.secondary_rect.is_some_and(|r| r.contains(x, y)) {
                        return;
                    }

                    // 3. If selection exists, handle object-level select / annotation / resize / move
                    if let Some(sel) = st.selection {
                        if st.active_tool == AnnotationTool::Select && sel.contains(x, y) {
                            st.commit_text_draft();
                            if let Some(handle_idx) = st
                                .annotations
                                .selected()
                                .and_then(|ann| ann.hit_test_handle(x, y))
                            {
                                st.annotations.begin_mutation();
                                st.drag_op = DragOp::EditingHandle { handle_idx };
                                unsafe {
                                    SetCapture(hwnd);
                                }
                                return;
                            }
                            if st.annotations.select_at(x, y).is_some() {
                                st.annotations.begin_mutation();
                                st.drag_op = DragOp::MovingAnnotation {
                                    last_x: x,
                                    last_y: y,
                                };
                                st.rebuild_toolbar();
                                unsafe {
                                    SetCapture(hwnd);
                                    let _ = InvalidateRect(Some(hwnd), None, false);
                                }
                                return;
                            }
                            st.annotations.set_selected(None);
                            st.rebuild_toolbar();
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                            return;
                        }

                        if st.active_tool.is_drawing_tool() && sel.contains(x, y) {
                            let color = st.style.color;
                            let size = st.style.size;
                            match st.active_tool {
                                AnnotationTool::Text => {
                                    st.commit_text_draft();
                                    st.text_draft = Some(TextDraft {
                                        x,
                                        y: y - (size.font_size() as i32 / 2),
                                        text: String::new(),
                                        color,
                                        font_size: size.font_size(),
                                        pending_high_surrogate: None,
                                    });
                                    unsafe {
                                        let _ = InvalidateRect(Some(hwnd), None, false);
                                    }
                                    return;
                                }
                                AnnotationTool::StepBadge => {
                                    st.commit_text_draft();
                                    let num = st.annotations.next_step_number();
                                    st.annotations.push(Annotation::StepBadge {
                                        x,
                                        y,
                                        number: num,
                                        radius: size.badge_radius(),
                                        bg_color: color,
                                    });
                                    unsafe {
                                        let _ = InvalidateRect(Some(hwnd), None, false);
                                    }
                                    return;
                                }
                                AnnotationTool::Rect => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Rect {
                                        x0: x,
                                        y0: y,
                                        x1: x,
                                        y1: y,
                                        color,
                                        thickness: size.stroke_thickness(),
                                        filled: st.style.filled,
                                        dashed: st.style.dashed,
                                        corner_radius: st.style.corner_radius,
                                    });
                                }
                                AnnotationTool::Ellipse => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Ellipse {
                                        x0: x,
                                        y0: y,
                                        x1: x,
                                        y1: y,
                                        color,
                                        thickness: size.stroke_thickness(),
                                        filled: st.style.filled,
                                        dashed: st.style.dashed,
                                    });
                                }
                                AnnotationTool::Line => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Line {
                                        x0: x,
                                        y0: y,
                                        x1: x,
                                        y1: y,
                                        color,
                                        thickness: size.stroke_thickness(),
                                        dashed: st.style.dashed,
                                    });
                                }
                                AnnotationTool::Arrow => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Arrow {
                                        x0: x,
                                        y0: y,
                                        x1: x,
                                        y1: y,
                                        color,
                                        thickness: size.stroke_thickness(),
                                    });
                                }
                                AnnotationTool::Pen => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Pen {
                                        points: vec![(x, y)],
                                        color,
                                        thickness: size.stroke_thickness(),
                                    });
                                }
                                AnnotationTool::Highlighter => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Highlighter {
                                        points: vec![(x, y)],
                                        color,
                                        thickness: size.highlighter_thickness(),
                                        alpha: DEFAULT_HIGHLIGHTER_ALPHA,
                                    });
                                }
                                AnnotationTool::Mosaic => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Mosaic {
                                        points: vec![(x, y)],
                                        brush_radius: size.mosaic_brush_radius(),
                                        block_size: size.mosaic_block_size(),
                                    });
                                }
                                AnnotationTool::Blur => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Blur {
                                        x0: x,
                                        y0: y,
                                        x1: x,
                                        y1: y,
                                        radius: size.blur_radius(),
                                    });
                                }
                                AnnotationTool::Spotlight => {
                                    st.commit_text_draft();
                                    st.draft_annotation = Some(Annotation::Spotlight {
                                        x0: x,
                                        y0: y,
                                        x1: x,
                                        y1: y,
                                    });
                                }
                                AnnotationTool::None | AnnotationTool::Select => {}
                            }
                            st.drag_op = DragOp::Annotating;
                            unsafe {
                                SetCapture(hwnd);
                            }
                            return;
                        }

                        if let Some(handle_idx) = hit_test_handles(sel, x, y) {
                            st.commit_text_draft();
                            st.drag_op = DragOp::Resizing {
                                handle_idx,
                                orig: sel,
                                start_x: x,
                                start_y: y,
                            };
                            unsafe {
                                SetCapture(hwnd);
                            }
                            return;
                        }

                        if sel.contains(x, y) {
                            st.commit_text_draft();
                            st.drag_op = DragOp::Moving {
                                offset_x: x - sel.x,
                                offset_y: y - sel.y,
                            };
                            unsafe {
                                SetCapture(hwnd);
                            }
                            return;
                        }
                    }

                    // 4. Start a brand-new selection drag (clearing previous annotations)
                    st.text_draft = None;
                    st.annotations.clear();
                    st.active_tool = AnnotationTool::None;
                    st.toolbar_buttons.clear();
                    st.toolbar_rect = None;
                    st.secondary_buttons.clear();
                    st.secondary_rect = None;
                    st.drag_op = DragOp::Selecting {
                        start_x: x,
                        start_y: y,
                    };
                    unsafe {
                        SetCapture(hwnd);
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = unpack_lparam(lparam);
                OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    unsafe {
                        let _ = ReleaseCapture();
                    }

                    match st.drag_op {
                        DragOp::Selecting { start_x, start_y } => {
                            let dx = (x - start_x).abs();
                            let dy = (y - start_y).abs();
                            if dx < 5 && dy < 5 {
                                // Single click -> snap to hovered smart window!
                                if let Some(win_rect) = st.hovered_window {
                                    st.selection = Some(win_rect);
                                }
                            } else {
                                st.selection = Some(
                                    ScreenRect::from_points(start_x, start_y, x, y)
                                        .clamp_to_bounds(
                                            st.frame.width as i32,
                                            st.frame.height as i32,
                                        ),
                                );
                            }
                            st.drag_op = DragOp::None;
                            if st.mode == CaptureMode::DirectOcr && st.selection.is_some() {
                                st.execute_action(hwnd, ToolbarAction::Ocr);
                                return;
                            }
                            if st.mode == CaptureMode::ScrollSelect && st.selection.is_some() {
                                st.execute_action(hwnd, ToolbarAction::ScrollCapture);
                                return;
                            }
                            if st.mode == CaptureMode::RecordSelect {
                                if let Some(sel) = st.selection {
                                    st.outcome = OverlayOutcome::StartRecord {
                                        region_local: sel,
                                        origin_x: st.frame.origin_x,
                                        origin_y: st.frame.origin_y,
                                    };
                                    unsafe {
                                        let _ = DestroyWindow(hwnd);
                                    }
                                    return;
                                }
                            }
                            st.rebuild_toolbar();
                        }
                        DragOp::Moving { .. } | DragOp::Resizing { .. } => {
                            st.drag_op = DragOp::None;
                            st.rebuild_toolbar();
                        }
                        DragOp::Annotating => {
                            if let Some(draft) = st.draft_annotation.take() {
                                st.annotations.push(draft);
                            }
                            st.drag_op = DragOp::None;
                        }
                        DragOp::MovingAnnotation { .. } | DragOp::EditingHandle { .. } => {
                            st.drag_op = DragOp::None;
                            st.rebuild_toolbar();
                        }
                        DragOp::None => {}
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = unpack_lparam(lparam);
                OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    if let Some(sel) = st.selection {
                        if sel.contains(x, y) && st.active_tool == AnnotationTool::None {
                            st.execute_action(hwnd, ToolbarAction::Copy);
                        }
                    }
                });
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                let should_close = OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return true;
                    };
                    if st.text_draft.is_some() {
                        st.text_draft = None;
                        return false;
                    }
                    if st.is_edit_image {
                        return false;
                    }
                    if st.selection.is_some() {
                        // Right-click with an active selection clears it and returns to re-selecting!
                        st.selection = None;
                        st.drag_op = DragOp::None;
                        st.active_tool = AnnotationTool::None;
                        st.annotations.clear();
                        st.draft_annotation = None;
                        st.toolbar_buttons.clear();
                        st.toolbar_rect = None;
                        st.secondary_buttons.clear();
                        st.secondary_rect = None;
                        st.hovered_btn = None;
                        st.hovered_sub_btn = None;
                        if st.smart_window_detect {
                            st.hovered_window = hit_test_best_rect(
                                &st.windows,
                                &st.ui_elements,
                                st.cursor_x,
                                st.cursor_y,
                                st.prefer_ui_element,
                            );
                        }
                        return false;
                    }
                    true
                });
                unsafe {
                    if should_close {
                        let _ = DestroyWindow(hwnd);
                    } else {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_CHAR => {
                let code_unit = wparam.0 as u16;
                let changed = OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return false;
                    };
                    let Some(td) = st.text_draft.as_mut() else {
                        return false;
                    };

                    match code_unit {
                        0x08 => {
                            // Backspace
                            td.pending_high_surrogate = None;
                            td.text.pop();
                            true
                        }
                        0x0D => {
                            // Shift+Enter newline is handled in WM_KEYDOWN; plain Enter commits
                            let shift_down = unsafe {
                                (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
                            };
                            if shift_down {
                                false
                            } else {
                                st.commit_text_draft();
                                true
                            }
                        }
                        0x1B => {
                            // Escape -> cancel text draft
                            st.text_draft = None;
                            true
                        }
                        c if c < 0x20 => false,
                        c if (0xD800..=0xDBFF).contains(&c) => {
                            td.pending_high_surrogate = Some(c);
                            false
                        }
                        c if (0xDC00..=0xDFFF).contains(&c) => {
                            if let Some(high) = td.pending_high_surrogate.take() {
                                let pair = [high, c];
                                if let Some(Ok(ch)) = char::decode_utf16(pair).next() {
                                    td.text.push(ch);
                                    return true;
                                }
                            }
                            false
                        }
                        c => {
                            td.pending_high_surrogate = None;
                            if let Some(ch) = char::from_u32(c as u32) {
                                td.text.push(ch);
                                true
                            } else {
                                false
                            }
                        }
                    }
                });
                if changed {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                let shift_down = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                OVERLAY_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };

                    // While typing text: Esc cancels, Shift+Enter inserts newline, Enter commits
                    if st.text_draft.is_some() {
                        if vk == VK_ESCAPE.0 {
                            st.text_draft = None;
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        } else if vk == VK_RETURN.0 {
                            if shift_down {
                                if let Some(td) = st.text_draft.as_mut() {
                                    td.text.push('\n');
                                }
                            } else {
                                st.commit_text_draft();
                            }
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                        return;
                    }

                    if vk == VK_ESCAPE.0 {
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    } else if vk == VK_TAB.0 && !ctrl_down && st.selection.is_none() {
                        st.prefer_ui_element = !st.prefer_ui_element;
                        if st.smart_window_detect {
                            st.hovered_window = hit_test_best_rect(
                                &st.windows,
                                &st.ui_elements,
                                st.cursor_x,
                                st.cursor_y,
                                st.prefer_ui_element,
                            );
                        }
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if (vk == VK_DELETE.0 || vk == VK_BACK.0) && !ctrl_down {
                        if st.annotations.delete_selected() {
                            st.rebuild_toolbar();
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    } else if vk == VK_RETURN.0 && st.selection.is_some() {
                        st.execute_action(hwnd, ToolbarAction::Copy);
                    } else if ctrl_down && vk == b'Z' as u16 {
                        if shift_down {
                            st.execute_action(hwnd, ToolbarAction::Redo);
                        } else {
                            st.execute_action(hwnd, ToolbarAction::Undo);
                        }
                    } else if ctrl_down && vk == b'Y' as u16 {
                        st.execute_action(hwnd, ToolbarAction::Redo);
                    } else if !ctrl_down && vk == b'C' as u16 {
                        // Copy live pixel Hex color under cursor and exit!
                        let hex = st.frame.pixel_hex(st.cursor_x, st.cursor_y);
                        if write_text_to_clipboard(&hex).is_ok() {
                            st.outcome = OverlayOutcome::CopiedHex(hex);
                        }
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    } else if !ctrl_down
                        && st.selection.is_some()
                        && (vk == VK_LEFT.0
                            || vk == VK_RIGHT.0
                            || vk == VK_UP.0
                            || vk == VK_DOWN.0)
                    {
                        // 1px precision arrow-key nudging for the active selection
                        if let Some(sel) = st.selection {
                            let (dx, dy) = if vk == VK_LEFT.0 {
                                (-1, 0)
                            } else if vk == VK_RIGHT.0 {
                                (1, 0)
                            } else if vk == VK_UP.0 {
                                (0, -1)
                            } else {
                                (0, 1)
                            };
                            let max_x = (st.frame.width as i32 - sel.width).max(0);
                            let max_y = (st.frame.height as i32 - sel.height).max(0);
                            let nx = (sel.x + dx).clamp(0, max_x);
                            let ny = (sel.y + dy).clamp(0, max_y);
                            st.selection = Some(ScreenRect::new(nx, ny, sel.width, sel.height));
                            st.rebuild_toolbar();
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // -------------------------------------------------------------------------
    // High-Quality Antialiased BGRA UI & Vector Icon Renderer
    // -------------------------------------------------------------------------

    struct UiPainter<'a> {
        buf: &'a mut [u8],
        w: i32,
        h: i32,
    }

    impl UiPainter<'_> {
        #[inline]
        fn blend_px(&mut self, x: i32, y: i32, rgb: u32, alpha: f32) {
            if x < 0 || y < 0 || x >= self.w || y >= self.h || alpha <= 0.001 {
                return;
            }
            let a = alpha.clamp(0.0, 1.0);
            let idx = (y as usize * self.w as usize + x as usize) * 4;
            let sr = ((rgb >> 16) & 0xFF) as f32;
            let sg = ((rgb >> 8) & 0xFF) as f32;
            let sb = (rgb & 0xFF) as f32;
            if a >= 0.999 {
                self.buf[idx] = sb as u8;
                self.buf[idx + 1] = sg as u8;
                self.buf[idx + 2] = sr as u8;
                self.buf[idx + 3] = 255;
            } else {
                let inv = 1.0 - a;
                self.buf[idx] = (self.buf[idx] as f32 * inv + sb * a).round() as u8;
                self.buf[idx + 1] = (self.buf[idx + 1] as f32 * inv + sg * a).round() as u8;
                self.buf[idx + 2] = (self.buf[idx + 2] as f32 * inv + sr * a).round() as u8;
                self.buf[idx + 3] = 255;
            }
        }

        fn fill_rounded_rect(&mut self, r: ScreenRect, radius: f32, rgb: u32, alpha: f32) {
            if r.is_empty() {
                return;
            }
            let cx = r.x as f32 + r.width as f32 * 0.5;
            let cy = r.y as f32 + r.height as f32 * 0.5;
            let hx = r.width as f32 * 0.5;
            let hy = r.height as f32 * 0.5;
            let rad = radius.min(hx).min(hy).max(0.0);

            let min_x = (r.x - 1).max(0);
            let max_x = (r.right() + 1).min(self.w - 1);
            let min_y = (r.y - 1).max(0);
            let max_y = (r.bottom() + 1).min(self.h - 1);

            for y in min_y..=max_y {
                let py = (y as f32 + 0.5 - cy).abs();
                for x in min_x..=max_x {
                    let px = (x as f32 + 0.5 - cx).abs();
                    let sd = sd_rounded_box(px, py, hx, hy, rad);
                    let cov = (0.5 - sd).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(x, y, rgb, cov * alpha);
                    }
                }
            }
        }

        fn stroke_rounded_rect(
            &mut self,
            r: ScreenRect,
            radius: f32,
            thickness: f32,
            rgb: u32,
            alpha: f32,
        ) {
            if r.is_empty() {
                return;
            }
            let half_t = thickness * 0.5;
            let cx = r.x as f32 + r.width as f32 * 0.5;
            let cy = r.y as f32 + r.height as f32 * 0.5;
            let hx = (r.width as f32 * 0.5 - half_t).max(0.5);
            let hy = (r.height as f32 * 0.5 - half_t).max(0.5);
            let rad = (radius - half_t).max(0.0).min(hx).min(hy);

            let pad = (half_t.ceil() as i32) + 2;
            let min_x = (r.x - pad).max(0);
            let max_x = (r.right() + pad).min(self.w - 1);
            let min_y = (r.y - pad).max(0);
            let max_y = (r.bottom() + pad).min(self.h - 1);

            for y in min_y..=max_y {
                let py = (y as f32 + 0.5 - cy).abs();
                for x in min_x..=max_x {
                    let px = (x as f32 + 0.5 - cx).abs();
                    let sd = sd_rounded_box(px, py, hx, hy, rad).abs();
                    let cov = (half_t + 0.5 - sd).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(x, y, rgb, cov * alpha);
                    }
                }
            }
        }

        fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, rgb: u32, alpha: f32) {
            let pad = radius.ceil() as i32 + 2;
            let min_x = (cx as i32 - pad).max(0);
            let max_x = (cx as i32 + pad).min(self.w - 1);
            let min_y = (cy as i32 - pad).max(0);
            let max_y = (cy as i32 + pad).min(self.h - 1);
            for y in min_y..=max_y {
                let dy = y as f32 + 0.5 - cy;
                for x in min_x..=max_x {
                    let dx = x as f32 + 0.5 - cx;
                    let d = (dx * dx + dy * dy).sqrt() - radius;
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(x, y, rgb, cov * alpha);
                    }
                }
            }
        }

        fn stroke_circle(
            &mut self,
            cx: f32,
            cy: f32,
            radius: f32,
            thickness: f32,
            rgb: u32,
            alpha: f32,
        ) {
            let half_t = thickness * 0.5;
            let pad = (radius + half_t).ceil() as i32 + 2;
            let min_x = (cx as i32 - pad).max(0);
            let max_x = (cx as i32 + pad).min(self.w - 1);
            let min_y = (cy as i32 - pad).max(0);
            let max_y = (cy as i32 + pad).min(self.h - 1);
            for y in min_y..=max_y {
                let dy = y as f32 + 0.5 - cy;
                for x in min_x..=max_x {
                    let dx = x as f32 + 0.5 - cx;
                    let d = ((dx * dx + dy * dy).sqrt() - radius).abs();
                    let cov = (half_t + 0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(x, y, rgb, cov * alpha);
                    }
                }
            }
        }

        fn stroke_ellipse(
            &mut self,
            cx: f32,
            cy: f32,
            rx: f32,
            ry: f32,
            thickness: f32,
            rgb: u32,
            alpha: f32,
        ) {
            let half_t = thickness * 0.5;
            let pad_x = (rx + half_t).ceil() as i32 + 2;
            let pad_y = (ry + half_t).ceil() as i32 + 2;
            let min_x = (cx as i32 - pad_x).max(0);
            let max_x = (cx as i32 + pad_x).min(self.w - 1);
            let min_y = (cy as i32 - pad_y).max(0);
            let max_y = (cy as i32 + pad_y).min(self.h - 1);
            let inv_rx2 = 1.0 / (rx * rx);
            let inv_ry2 = 1.0 / (ry * ry);

            for y in min_y..=max_y {
                let py = y as f32 + 0.5 - cy;
                for x in min_x..=max_x {
                    let px = x as f32 + 0.5 - cx;
                    let f = px * px * inv_rx2 + py * py * inv_ry2 - 1.0;
                    let gx = 2.0 * px * inv_rx2;
                    let gy = 2.0 * py * inv_ry2;
                    let grad = (gx * gx + gy * gy).sqrt();
                    let dist = if grad > 1e-4 {
                        (f / grad).abs()
                    } else {
                        rx.min(ry)
                    };
                    let cov = (half_t + 0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(x, y, rgb, cov * alpha);
                    }
                }
            }
        }

        fn draw_aa_line(
            &mut self,
            x0: f32,
            y0: f32,
            x1: f32,
            y1: f32,
            thickness: f32,
            rgb: u32,
            alpha: f32,
        ) {
            let radius = thickness * 0.5;
            let pad = radius.ceil() as i32 + 2;
            let min_x = (x0.min(x1).floor() as i32 - pad).max(0);
            let max_x = (x0.max(x1).ceil() as i32 + pad).min(self.w - 1);
            let min_y = (y0.min(y1).floor() as i32 - pad).max(0);
            let max_y = (y0.max(y1).ceil() as i32 + pad).min(self.h - 1);

            let abx = x1 - x0;
            let aby = y1 - y0;
            let ab_len2 = abx * abx + aby * aby;

            for y in min_y..=max_y {
                let py = y as f32 + 0.5;
                for x in min_x..=max_x {
                    let px = x as f32 + 0.5;
                    let t = if ab_len2 > 1e-6 {
                        (((px - x0) * abx + (py - y0) * aby) / ab_len2).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let cx = x0 + abx * t;
                    let cy = y0 + aby * t;
                    let d = ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt();
                    let cov = (radius + 0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        self.blend_px(x, y, rgb, cov * alpha);
                    }
                }
            }
        }

        fn draw_arc(
            &mut self,
            cx: f32,
            cy: f32,
            radius: f32,
            start_rad: f32,
            end_rad: f32,
            thickness: f32,
            rgb: u32,
            alpha: f32,
        ) {
            let steps = 14;
            let mut prev = (
                cx + radius * start_rad.cos(),
                cy + radius * start_rad.sin(),
            );
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let ang = start_rad + (end_rad - start_rad) * t;
                let cur = (cx + radius * ang.cos(), cy + radius * ang.sin());
                self.draw_aa_line(prev.0, prev.1, cur.0, cur.1, thickness, rgb, alpha);
                prev = cur;
            }
        }
    }

    #[inline]
    fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
        let qx = px - (hx - r);
        let qy = py - (hy - r);
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        let inside = qx.max(qy).min(0.0);
        outside + inside - r
    }

    fn paint_primary_toolbar_bgra(
        ui: &mut UiPainter<'_>,
        tb: ScreenRect,
        buttons: &[ToolbarButton],
        active_tool: AnnotationTool,
        hovered_btn: Option<usize>,
        can_undo: bool,
        can_redo: bool,
    ) {
        // Subtle drop shadow
        ui.fill_rounded_rect(
            ScreenRect::new(tb.x, tb.y + 3, tb.width, tb.height),
            12.0,
            0x000000,
            0.32,
        );
        // Main dark glass pill
        ui.fill_rounded_rect(tb, 11.0, TOOLBAR_BG_RGB, 0.96);
        ui.stroke_rounded_rect(tb, 11.0, 1.0, TOOLBAR_BORDER_RGB, 1.0);

        // Two subtle vertical dividers (before Undo idx 12, and before OCR idx 14)
        for &div_idx in &[12usize, 14usize] {
            if let Some(btn) = buttons.get(div_idx) {
                let dx = btn.rect.x - (DIVIDER_EXTRA / 2) - 1;
                ui.fill_rounded_rect(
                    ScreenRect::new(dx, tb.y + 11, 1, tb.height - 22),
                    0.5,
                    DIVIDER_RGB,
                    0.9,
                );
            }
        }

        for (idx, btn) in buttons.iter().enumerate() {
            let is_active = matches!(btn.action, ToolbarAction::Tool(t) if t == active_tool);
            let is_hover = hovered_btn == Some(idx);
            let is_copy = btn.action == ToolbarAction::Copy;
            let is_cancel = btn.action == ToolbarAction::Cancel;
            let is_disabled = (btn.action == ToolbarAction::Undo && !can_undo)
                || (btn.action == ToolbarAction::Redo && !can_redo);

            // Button background pill
            if is_copy {
                let fill = if is_hover {
                    EMERALD_HOVER_RGB
                } else {
                    EMERALD_RGB
                };
                ui.fill_rounded_rect(btn.rect, 8.0, fill, 1.0);
            } else if is_active {
                ui.fill_rounded_rect(btn.rect, 8.0, ACCENT_BLUE_RGB, 1.0);
            } else if is_hover && !is_disabled {
                let hover_bg = if is_cancel {
                    DANGER_RED_RGB
                } else {
                    BTN_HOVER_RGB
                };
                ui.fill_rounded_rect(btn.rect, 8.0, hover_bg, 0.95);
            }

            // Icon foreground color
            let icon_rgb = if is_copy || is_active {
                WHITE_RGB
            } else if is_disabled {
                ICON_DISABLED_RGB
            } else if is_cancel {
                if is_hover { WHITE_RGB } else { DANGER_RED_RGB }
            } else if btn.action == ToolbarAction::ScrollCapture {
                if is_hover { WHITE_RGB } else { TECH_BLUE_RGB }
            } else if btn.action == ToolbarAction::Ocr {
                if is_hover { WHITE_RGB } else { VIOLET_RGB }
            } else if btn.action == ToolbarAction::Pin {
                if is_hover { WHITE_RGB } else { TECH_BLUE_RGB }
            } else if is_hover {
                WHITE_RGB
            } else {
                ICON_IDLE_RGB
            };

            let cx = btn.rect.x as f32 + btn.rect.width as f32 * 0.5;
            let cy = btn.rect.y as f32 + btn.rect.height as f32 * 0.5;
            draw_toolbar_icon(ui, btn.action, cx, cy, icon_rgb, is_active);
        }
    }

    fn draw_toolbar_icon(
        ui: &mut UiPainter<'_>,
        action: ToolbarAction,
        cx: f32,
        cy: f32,
        rgb: u32,
        is_active: bool,
    ) {
        match action {
            ToolbarAction::Tool(AnnotationTool::Select) => {
                // Crisp pointer cursor arrow
                ui.draw_aa_line(cx - 5.5, cy - 7.5, cx - 5.5, cy + 5.5, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx - 5.5, cy - 7.5, cx + 5.5, cy + 1.5, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx - 5.5, cy + 5.5, cx - 1.2, cy + 2.2, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx - 1.2, cy + 2.2, cx + 5.5, cy + 1.5, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx - 0.8, cy + 2.4, cx + 2.8, cy + 7.5, 2.0, rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::Rect) => {
                // Hollow crisp rounded rectangle
                let r = ScreenRect::new((cx - 8.5) as i32, (cy - 6.5) as i32, 17, 13);
                ui.stroke_rounded_rect(r, 2.5, 1.9, rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::Ellipse) => {
                // Hollow antialiased ellipse
                ui.stroke_ellipse(cx, cy, 8.5, 6.3, 1.9, rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::Line) => {
                // Crisp diagonal line with subtle endpoint dots
                ui.draw_aa_line(cx - 7.0, cy + 6.5, cx + 7.0, cy - 6.5, 2.1, rgb, 1.0);
                ui.fill_circle(cx - 7.0, cy + 6.5, 2.0, rgb, 1.0);
                ui.fill_circle(cx + 7.0, cy - 6.5, 2.0, rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::Arrow) => {
                // Diagonal arrow pointing top-right
                ui.draw_aa_line(cx - 7.0, cy + 7.0, cx + 6.0, cy - 6.0, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx + 6.5, cy - 6.5, cx + 0.5, cy - 6.5, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx + 6.5, cy - 6.5, cx + 6.5, cy - 0.5, 2.0, rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::Pen) => {
                // Angled pencil + nib + subtle underline curve
                ui.draw_aa_line(cx - 5.0, cy + 5.0, cx + 5.5, cy - 5.5, 3.0, rgb, 1.0);
                ui.draw_aa_line(cx - 7.5, cy + 7.5, cx - 4.5, cy + 4.5, 1.6, rgb, 1.0);
                ui.draw_aa_line(cx - 7.5, cy + 7.5, cx + 5.5, cy + 7.5, 1.5, rgb, 0.55);
            }
            ToolbarAction::Tool(AnnotationTool::Highlighter) => {
                // Translucent wide highlight ribbon + chisel marker tip
                ui.draw_aa_line(cx - 7.5, cy + 5.5, cx + 7.5, cy + 5.5, 4.5, rgb, 0.42);
                ui.draw_aa_line(cx - 3.0, cy + 3.0, cx + 5.0, cy - 5.5, 4.2, rgb, 1.0);
                ui.draw_aa_line(cx - 6.5, cy + 5.5, cx - 2.5, cy + 2.5, 2.4, rgb, 0.9);
            }
            ToolbarAction::Tool(AnnotationTool::Mosaic) => {
                // 3×3 checkerboard grid
                let cell = 4;
                let step = 5;
                let ox = (cx - 7.0).round() as i32;
                let oy = (cy - 7.0).round() as i32;
                for row in 0..3 {
                    for col in 0..3 {
                        let a = if (row + col) % 2 == 0 { 0.98 } else { 0.30 };
                        ui.fill_rounded_rect(
                            ScreenRect::new(ox + col * step, oy + row * step, cell, cell),
                            1.0,
                            rgb,
                            a,
                        );
                    }
                }
            }
            ToolbarAction::Tool(AnnotationTool::Blur) => {
                // Gaussian blur droplet + concentric soft halo
                ui.draw_aa_line(cx, cy - 7.8, cx - 5.2, cy + 0.5, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx, cy - 7.8, cx + 5.2, cy + 0.5, 1.9, rgb, 1.0);
                ui.draw_arc(cx, cy + 1.8, 5.4, -0.25, 3.39, 1.9, rgb, 1.0);
                ui.fill_circle(cx, cy + 2.2, 2.4, rgb, 0.45);
            }
            ToolbarAction::Tool(AnnotationTool::Spotlight) => {
                // Focus corner brackets + bright spotlight core
                let s = 7.5;
                let k = 3.2;
                ui.draw_aa_line(cx - s, cy - s, cx - s + k, cy - s, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx - s, cy - s, cx - s, cy - s + k, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx + s, cy - s, cx + s - k, cy - s, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx + s, cy - s, cx + s, cy - s + k, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx - s, cy + s, cx - s + k, cy + s, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx - s, cy + s, cx - s, cy + s - k, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx + s, cy + s, cx + s - k, cy + s, 1.8, rgb, 0.85);
                ui.draw_aa_line(cx + s, cy + s, cx + s, cy + s - k, 1.8, rgb, 0.85);
                ui.fill_circle(cx, cy, 3.4, rgb, 0.95);
            }
            ToolbarAction::Tool(AnnotationTool::StepBadge) => {
                // Filled badge circle with crisp "1" inside
                ui.fill_circle(cx, cy, 8.5, rgb, 1.0);
                let num_rgb = if is_active {
                    ACCENT_BLUE_RGB
                } else {
                    TOOLBAR_BG_RGB
                };
                // Draw "1"
                ui.draw_aa_line(cx, cy - 4.2, cx, cy + 4.2, 2.0, num_rgb, 1.0);
                ui.draw_aa_line(cx - 2.4, cy - 2.2, cx, cy - 4.2, 1.7, num_rgb, 1.0);
                ui.draw_aa_line(cx - 2.5, cy + 4.2, cx + 2.5, cy + 4.2, 1.6, num_rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::Text) => {
                // Crisp capital "T" with subtle serifs
                ui.draw_aa_line(cx - 6.5, cy - 6.5, cx + 6.5, cy - 6.5, 2.1, rgb, 1.0);
                ui.draw_aa_line(cx - 6.5, cy - 6.5, cx - 6.5, cy - 4.0, 1.7, rgb, 1.0);
                ui.draw_aa_line(cx + 6.5, cy - 6.5, cx + 6.5, cy - 4.0, 1.7, rgb, 1.0);
                ui.draw_aa_line(cx, cy - 6.5, cx, cy + 7.0, 2.1, rgb, 1.0);
                ui.draw_aa_line(cx - 3.0, cy + 7.0, cx + 3.0, cy + 7.0, 1.8, rgb, 1.0);
            }
            ToolbarAction::Undo => {
                // Left-curved undo arrow
                ui.draw_arc(cx + 1.0, cy + 2.2, 5.2, -1.57, 1.35, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - 6.0, cy - 3.0, cx + 1.0, cy - 3.0, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - 6.5, cy - 3.0, cx - 2.5, cy - 6.8, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - 6.5, cy - 3.0, cx - 2.5, cy + 0.8, 1.9, rgb, 1.0);
            }
            ToolbarAction::Redo => {
                // Right-curved redo arrow (mirror of Undo)
                ui.draw_arc(cx - 1.0, cy + 2.2, 5.2, 1.79, 4.71, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - 1.0, cy - 3.0, cx + 6.0, cy - 3.0, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx + 6.5, cy - 3.0, cx + 2.5, cy - 6.8, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx + 6.5, cy - 3.0, cx + 2.5, cy + 0.8, 1.9, rgb, 1.0);
            }
            ToolbarAction::ScrollCapture => {
                // Vertical scroll page outline + downward scroll arrow
                let r = ScreenRect::new((cx - 6.5) as i32, (cy - 7.5) as i32, 13, 15);
                ui.stroke_rounded_rect(r, 2.5, 1.8, rgb, 1.0);
                ui.draw_aa_line(cx, cy - 3.8, cx, cy + 3.8, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx, cy + 4.2, cx - 3.2, cy + 1.0, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx, cy + 4.2, cx + 3.2, cy + 1.0, 1.9, rgb, 1.0);
            }
            ToolbarAction::Ocr => {
                // 4 corner scan brackets + horizontal laser scan line
                let s = 7.2;
                let k = 3.5;
                // TL
                ui.draw_aa_line(cx - s, cy - s, cx - s + k, cy - s, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - s, cy - s, cx - s, cy - s + k, 1.9, rgb, 1.0);
                // TR
                ui.draw_aa_line(cx + s, cy - s, cx + s - k, cy - s, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx + s, cy - s, cx + s, cy - s + k, 1.9, rgb, 1.0);
                // BL
                ui.draw_aa_line(cx - s, cy + s, cx - s + k, cy + s, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - s, cy + s, cx - s, cy + s - k, 1.9, rgb, 1.0);
                // BR
                ui.draw_aa_line(cx + s, cy + s, cx + s - k, cy + s, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx + s, cy + s, cx + s, cy + s - k, 1.9, rgb, 1.0);
                // Center scan bar
                ui.draw_aa_line(cx - 5.2, cy, cx + 5.2, cy, 1.8, rgb, 0.95);
            }
            ToolbarAction::Pin => {
                // Pushpin icon
                ui.draw_aa_line(cx - 0.5, cy - 7.5, cx + 6.5, cy - 0.5, 2.2, rgb, 1.0);
                ui.draw_aa_line(cx + 0.5, cy - 4.5, cx - 3.5, cy - 0.5, 2.2, rgb, 1.0);
                ui.draw_aa_line(cx + 3.5, cy - 1.5, cx - 0.5, cy + 2.5, 2.2, rgb, 1.0);
                ui.draw_aa_line(cx - 5.0, cy - 1.5, cx + 1.0, cy + 4.5, 2.2, rgb, 1.0);
                ui.draw_aa_line(cx - 2.0, cy + 1.5, cx - 7.2, cy + 6.8, 1.9, rgb, 1.0);
            }
            ToolbarAction::Save => {
                // Download tray + downward arrow
                ui.draw_aa_line(cx, cy - 7.0, cx, cy + 2.2, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx, cy + 2.8, cx - 3.8, cy - 1.0, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx, cy + 2.8, cx + 3.8, cy - 1.0, 2.0, rgb, 1.0);
                ui.draw_aa_line(cx - 6.8, cy + 3.5, cx - 6.8, cy + 7.0, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx - 6.8, cy + 7.0, cx + 6.8, cy + 7.0, 1.9, rgb, 1.0);
                ui.draw_aa_line(cx + 6.8, cy + 3.5, cx + 6.8, cy + 7.0, 1.9, rgb, 1.0);
            }
            ToolbarAction::Cancel => {
                // Crisp × cross
                ui.draw_aa_line(cx - 5.8, cy - 5.8, cx + 5.8, cy + 5.8, 2.2, rgb, 1.0);
                ui.draw_aa_line(cx + 5.8, cy - 5.8, cx - 5.8, cy + 5.8, 2.2, rgb, 1.0);
            }
            ToolbarAction::Copy => {
                // Bold crisp checkmark ✓
                ui.draw_aa_line(cx - 6.5, cy + 0.5, cx - 1.5, cy + 5.5, 2.4, rgb, 1.0);
                ui.draw_aa_line(cx - 1.5, cy + 5.5, cx + 7.0, cy - 5.2, 2.4, rgb, 1.0);
            }
            ToolbarAction::Tool(AnnotationTool::None) => {}
        }
    }

    fn paint_secondary_toolbar_bgra(
        ui: &mut UiPainter<'_>,
        sub: ScreenRect,
        buttons: &[SecondaryButton],
        style: AnnotationStyle,
        hovered_sub: Option<usize>,
    ) {
        // Subtle drop shadow
        ui.fill_rounded_rect(
            ScreenRect::new(sub.x, sub.y + 2, sub.width, sub.height),
            10.0,
            0x000000,
            0.28,
        );
        ui.fill_rounded_rect(sub, 9.0, TOOLBAR_BG_RGB, 0.96);
        ui.stroke_rounded_rect(sub, 9.0, 1.0, TOOLBAR_BORDER_RGB, 1.0);

        // Dividers between toggle pills -> 3 size dots -> 8 color swatches
        let first_size_idx = buttons
            .iter()
            .position(|b| matches!(b.item, SecondaryItem::Size(_)));
        if let Some(s_idx) = first_size_idx {
            if s_idx > 0 {
                let dx = buttons[s_idx].rect.x - 7;
                ui.fill_rounded_rect(
                    ScreenRect::new(dx, sub.y + 9, 1, sub.height - 18),
                    0.5,
                    DIVIDER_RGB,
                    0.9,
                );
            }
        }
        if let Some(first_color) = buttons
            .iter()
            .find(|b| matches!(b.item, SecondaryItem::Color(_)))
        {
            let dx = first_color.rect.x - 7;
            ui.fill_rounded_rect(
                ScreenRect::new(dx, sub.y + 9, 1, sub.height - 18),
                0.5,
                DIVIDER_RGB,
                0.9,
            );
        }

        for (idx, btn) in buttons.iter().enumerate() {
            let cx = btn.rect.x as f32 + btn.rect.width as f32 * 0.5;
            let cy = btn.rect.y as f32 + btn.rect.height as f32 * 0.5;
            let is_hover = hovered_sub == Some(idx);

            match btn.item {
                SecondaryItem::ToggleFilled
                | SecondaryItem::ToggleDashed
                | SecondaryItem::ToggleCornerRadius => {
                    let is_active = match btn.item {
                        SecondaryItem::ToggleFilled => style.filled,
                        SecondaryItem::ToggleDashed => style.dashed,
                        SecondaryItem::ToggleCornerRadius => style.corner_radius > 0,
                        _ => false,
                    };
                    if is_active {
                        ui.fill_rounded_rect(btn.rect, 6.0, ACCENT_BLUE_RGB, 0.95);
                    } else if is_hover {
                        ui.fill_rounded_rect(btn.rect, 6.0, BTN_HOVER_RGB, 0.95);
                        ui.stroke_rounded_rect(btn.rect, 6.0, 1.0, TOOLBAR_BORDER_RGB, 0.9);
                    } else {
                        ui.fill_rounded_rect(btn.rect, 6.0, 0x232834, 0.85);
                        ui.stroke_rounded_rect(btn.rect, 6.0, 1.0, TOOLBAR_BORDER_RGB, 0.7);
                    }
                }
                SecondaryItem::Size(size) => {
                    let is_selected = style.size == size;
                    if is_selected {
                        ui.fill_rounded_rect(btn.rect, 6.0, BTN_HOVER_RGB, 1.0);
                        ui.stroke_rounded_rect(btn.rect, 6.0, 1.0, ACCENT_BLUE_RGB, 0.9);
                    } else if is_hover {
                        ui.fill_rounded_rect(btn.rect, 6.0, BTN_HOVER_RGB, 0.75);
                    }
                    let dot_r = match size {
                        StrokeSize::Small => 3.0,
                        StrokeSize::Medium => 5.0,
                        StrokeSize::Large => 7.2,
                    };
                    let dot_rgb = if is_selected {
                        ACCENT_BLUE_RGB
                    } else if is_hover {
                        WHITE_RGB
                    } else {
                        ICON_IDLE_RGB
                    };
                    ui.fill_circle(cx, cy, dot_r, dot_rgb, 1.0);
                }
                SecondaryItem::Color(color) => {
                    let is_selected = style.color == color;
                    let swatch_r = if is_selected { 7.5 } else { 7.0 };
                    if is_selected {
                        ui.stroke_circle(cx, cy, 9.8, 2.0, WHITE_RGB, 1.0);
                    } else if is_hover {
                        ui.stroke_circle(cx, cy, 9.2, 1.3, WHITE_RGB, 0.55);
                    }
                    ui.fill_circle(cx, cy, swatch_r, color, 1.0);
                    // Add subtle outline on very dark or pure white swatches for legibility
                    if color == DARK_INK_RGB {
                        ui.stroke_circle(cx, cy, swatch_r, 1.0, 0x475569, 0.9);
                    } else if color == WHITE_RGB {
                        ui.stroke_circle(cx, cy, swatch_r, 0.9, 0x94A3B8, 0.65);
                    }
                }
            }
        }
    }

    fn draw_dashed_rect_ui(ui: &mut UiPainter<'_>, r: ScreenRect, rgb: u32) {
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        let dash = 5;
        let gap = 4;
        let step = dash + gap;

        // Top & bottom edges
        let mut x = r.x;
        while x < r.right() {
            let x_end = (x + dash).min(r.right());
            ui.draw_aa_line(x as f32, r.y as f32, x_end as f32, r.y as f32, 1.5, rgb, 0.95);
            ui.draw_aa_line(
                x as f32,
                r.bottom() as f32,
                x_end as f32,
                r.bottom() as f32,
                1.5,
                rgb,
                0.95,
            );
            x += step;
        }
        // Left & right edges
        let mut y = r.y;
        while y < r.bottom() {
            let y_end = (y + dash).min(r.bottom());
            ui.draw_aa_line(r.x as f32, y as f32, r.x as f32, y_end as f32, 1.5, rgb, 0.95);
            ui.draw_aa_line(
                r.right() as f32,
                y as f32,
                r.right() as f32,
                y_end as f32,
                1.5,
                rgb,
                0.95,
            );
            y += step;
        }
    }

    fn paint_loupe_bgra(
        ui: &mut UiPainter<'_>,
        lr: ScreenRect,
        frame: &CapturedFrame,
        cursor_x: i32,
        cursor_y: i32,
    ) {
        // Drop shadow + dark card shell
        ui.fill_rounded_rect(
            ScreenRect::new(lr.x, lr.y + 3, lr.width, lr.height),
            9.0,
            0x000000,
            0.38,
        );
        ui.fill_rounded_rect(lr, 8.0, BADGE_BG_RGB, 0.96);
        ui.stroke_rounded_rect(lr, 8.0, 1.2, TOOLBAR_BORDER_RGB, 1.0);

        // 120×120 magnified pixel grid (15×15 cells @ 8×8 px each)
        let view_x = lr.x + LOUPE_PAD;
        let view_y = lr.y + LOUPE_PAD;
        let cells = LOUPE_VIEW_SIZE / LOUPE_ZOOM; // 15
        let half_cells = cells / 2; // 7

        for gy in 0..cells {
            let sy = cursor_y + (gy - half_cells);
            let py0 = view_y + gy * LOUPE_ZOOM;
            for gx in 0..cells {
                let sx = cursor_x + (gx - half_cells);
                let px0 = view_x + gx * LOUPE_ZOOM;
                let (r, g, b) = frame.pixel_rgb(sx, sy).unwrap_or((18, 22, 30));
                let rgb = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
                for dy in 0..LOUPE_ZOOM {
                    for dx in 0..LOUPE_ZOOM {
                        let is_grid = dx == 0 || dy == 0;
                        ui.blend_px(px0 + dx, py0 + dy, rgb, 1.0);
                        if is_grid {
                            ui.blend_px(px0 + dx, py0 + dy, 0x000000, 0.22);
                        }
                    }
                }
            }
        }

        // Centered Electric Blue crosshair spanning the 120×120 magnifier
        let center_x = view_x + half_cells * LOUPE_ZOOM;
        let center_y = view_y + half_cells * LOUPE_ZOOM;
        let mid_x = center_x + LOUPE_ZOOM / 2;
        let mid_y = center_y + LOUPE_ZOOM / 2;

        // Horizontal & vertical crosshair arms outside center cell
        for x in view_x..view_x + LOUPE_VIEW_SIZE {
            if x < center_x || x >= center_x + LOUPE_ZOOM {
                ui.blend_px(x, mid_y, ACCENT_BLUE_RGB, 0.85);
            }
        }
        for y in view_y..view_y + LOUPE_VIEW_SIZE {
            if y < center_y || y >= center_y + LOUPE_ZOOM {
                ui.blend_px(mid_x, y, ACCENT_BLUE_RGB, 0.85);
            }
        }

        // Highlight box around the exact center pixel cell
        let cell_rect = ScreenRect::new(center_x, center_y, LOUPE_ZOOM, LOUPE_ZOOM);
        ui.stroke_rounded_rect(cell_rect, 0.5, 1.5, ACCENT_BLUE_RGB, 1.0);
        // Inner border around the 120×120 viewport
        ui.stroke_rounded_rect(
            ScreenRect::new(view_x, view_y, LOUPE_VIEW_SIZE, LOUPE_VIEW_SIZE),
            2.0,
            1.0,
            TOOLBAR_BORDER_RGB,
            0.9,
        );
    }

    fn estimate_tooltip_width(text: &str) -> i32 {
        let mut units = 0i32;
        for ch in text.chars() {
            units += if ch.is_ascii() { 7 } else { 13 };
        }
        (units + 20).clamp(48, 180)
    }

    #[inline]
    fn unpack_lparam(lparam: LPARAM) -> (i32, i32) {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    fn selection_handles(r: ScreenRect) -> [(i32, i32); 8] {
        let mx = r.x + r.width / 2;
        let my = r.y + r.height / 2;
        [
            (r.x, r.y),              // 0: TL
            (mx, r.y),               // 1: T
            (r.right(), r.y),        // 2: TR
            (r.right(), my),         // 3: R
            (r.right(), r.bottom()), // 4: BR
            (mx, r.bottom()),        // 5: B
            (r.x, r.bottom()),       // 6: BL
            (r.x, my),               // 7: L
        ]
    }

    fn hit_test_handles(r: ScreenRect, x: i32, y: i32) -> Option<usize> {
        let pad = HANDLE_HALF + 3;
        for (idx, (hx, hy)) in selection_handles(r).iter().enumerate() {
            if (x - hx).abs() <= pad && (y - hy).abs() <= pad {
                return Some(idx);
            }
        }
        None
    }

    fn cursor_for_selection_handle(handle_idx: usize) -> PCWSTR {
        match handle_idx {
            0 | 4 => IDC_SIZENWSE, // TL / BR
            2 | 6 => IDC_SIZENESW, // TR / BL
            1 | 5 => IDC_SIZENS,   // T / B
            3 | 7 => IDC_SIZEWE,   // R / L
            _ => IDC_ARROW,
        }
    }

    fn resolve_overlay_cursor(st: &OverlayState, x: i32, y: i32) -> PCWSTR {
        match st.drag_op {
            DragOp::Selecting { .. } | DragOp::Annotating => return IDC_CROSS,
            DragOp::Moving { .. } | DragOp::MovingAnnotation { .. } => return IDC_SIZEALL,
            DragOp::Resizing { handle_idx, .. } => return cursor_for_selection_handle(handle_idx),
            DragOp::EditingHandle { .. } => return IDC_SIZENWSE,
            DragOp::None => {}
        }

        // Toolbar / secondary bar buttons -> hand; bar background -> normal arrow
        if st.toolbar_buttons.iter().any(|b| b.rect.contains(x, y))
            || st.secondary_buttons.iter().any(|b| b.rect.contains(x, y))
        {
            return IDC_HAND;
        }
        if st.toolbar_rect.is_some_and(|r| r.contains(x, y))
            || st.secondary_rect.is_some_and(|r| r.contains(x, y))
        {
            return IDC_ARROW;
        }

        let Some(sel) = st.selection else {
            return IDC_CROSS;
        };

        // 8 selection resize handles
        if let Some(handle_idx) = hit_test_handles(sel, x, y) {
            return cursor_for_selection_handle(handle_idx);
        }

        if sel.contains(x, y) {
            match st.active_tool {
                AnnotationTool::None => IDC_SIZEALL,
                AnnotationTool::Select => {
                    if let Some(ann) = st.annotations.selected() {
                        if ann.hit_test_handle(x, y).is_some() {
                            return IDC_SIZENWSE;
                        }
                    }
                    if st.annotations.items().iter().any(|a| a.hit_test(x, y)) {
                        IDC_SIZEALL
                    } else {
                        IDC_ARROW
                    }
                }
                AnnotationTool::Text => IDC_IBEAM,
                _ => IDC_CROSS,
            }
        } else {
            // Outside active selection during edit phase -> normal arrow pointer
            IDC_ARROW
        }
    }

    fn fill_rect_bgra(buf: &mut [u8], fw: usize, fh: usize, r: ScreenRect, rgb: u32) {
        let cr = r.clamp_to_bounds(fw as i32, fh as i32);
        let red = ((rgb >> 16) & 0xFF) as u8;
        let grn = ((rgb >> 8) & 0xFF) as u8;
        let blu = (rgb & 0xFF) as u8;
        for y in cr.y..cr.bottom() {
            for x in cr.x..cr.right() {
                let idx = (y as usize * fw + x as usize) * 4;
                buf[idx] = blu;
                buf[idx + 1] = grn;
                buf[idx + 2] = red;
                buf[idx + 3] = 255;
            }
        }
    }

    fn draw_rect_border_bgra(
        buf: &mut [u8],
        fw: usize,
        fh: usize,
        r: ScreenRect,
        thickness: i32,
        rgb: u32,
    ) {
        let t = thickness.max(1);
        fill_rect_bgra(buf, fw, fh, ScreenRect::new(r.x, r.y, r.width, t), rgb);
        fill_rect_bgra(
            buf,
            fw,
            fh,
            ScreenRect::new(r.x, r.bottom() - t, r.width, t),
            rgb,
        );
        fill_rect_bgra(buf, fw, fh, ScreenRect::new(r.x, r.y, t, r.height), rgb);
        fill_rect_bgra(
            buf,
            fw,
            fh,
            ScreenRect::new(r.right() - t, r.y, t, r.height),
            rgb,
        );
    }
}
