//! Native Win32 interactive OCR & QR preview window (`960 × 620`).
//!
//! Spawns a dedicated short-lived thread with its own Win32 message loop so it
//! never blocks the screenshot service thread. Displays the captured image with
//! clickable/draggable OCR line bounding boxes and QR highlights on the left,
//! and an editable multiline text pane with layout toggles, TXT export, and
//! clipboard actions on the right.

use std::path::PathBuf;

use crate::config::ScreenshotConfig;
use crate::ocr_win::OcrScanResult;

/// Spawn a non-blocking interactive OCR & QR preview window on a dedicated thread.
pub fn spawn_ocr_preview_window(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    result: OcrScanResult,
    save_dir: PathBuf,
    config: ScreenshotConfig,
) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::thread::Builder::new()
            .name("sl-ocr-preview".into())
            .spawn(move || {
                win_ocr_window::run_window(width, height, rgba, result, save_dir, config);
            });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (width, height, rgba, result, save_dir, config);
    }
}

#[cfg(target_os = "windows")]
mod win_ocr_window {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
        EndPaint, FF_SWISS, FW_BOLD, FW_MEDIUM, FW_NORMAL, FillRect, FrameRect, GetDC,
        GetDeviceCaps, HALFTONE, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGPIXELSY, LineTo,
        MoveToEx, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SRCCOPY,
        SelectObject, SetBkColor, SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor,
        StretchDIBits, TRANSPARENT, UpdateWindow,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_ESCAPE,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, GetMessageW, GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, HMENU,
        IDC_ARROW, IDC_CROSS, IDC_HAND, LoadCursorW, MSG, MoveWindow, PostMessageW, PostQuitMessage,
        RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SW_SHOWNORMAL, SendMessageW, SetCursor,
        SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFONT, WM_SIZE,
        WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    use crate::ai_ocr::{AiConvertMode, run_ai_convert};
    use crate::capture::write_text_to_clipboard;
    use crate::config::ScreenshotConfig;
    use crate::ocr_win::OcrScanResult;

    const OCR_WINDOW_CLASS: PCWSTR = w!("SuperLauncherOcrPreviewWindow");
    const WM_OCR_AI_DONE: u32 = 0x800A; // WM_APP + 10
    const INITIAL_W: i32 = 960;
    const INITIAL_H: i32 = 620;
    const HEADER_H: i32 = 48;
    const LEFT_PANE_TARGET_W: i32 = 490;
    const RIGHT_TOP_H: i32 = 44;
    const FOOTER_H: i32 = 52;
    const EDIT_CTRL_ID: isize = 2001;

    // Standard Win32 constants for borderless window dragging & EDIT control.
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const HTCAPTION: usize = 2;
    const ES_MULTILINE: u32 = 0x0004;
    const ES_AUTOVSCROLL: u32 = 0x0040;
    const ES_WANTRETURN: u32 = 0x1000;
    const EN_CHANGE: u16 = 0x0300;

    #[inline]
    const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }

    // Dark Slate palette matching OpenPencil prototype `03 · 交互式 OCR 划词预览与二维码识别`
    const COL_BG: COLORREF = rgb(0x14, 0x17, 0x1E);
    const COL_HEADER: COLORREF = rgb(0x1A, 0x1F, 0x2B);
    const COL_LEFT_PANE: COLORREF = rgb(0x0F, 0x13, 0x1A);
    const COL_EDIT_BG: COLORREF = rgb(0x0F, 0x13, 0x1A);
    const COL_BORDER: COLORREF = rgb(0x26, 0x2D, 0x3D);
    const COL_LINE_BOX: COLORREF = rgb(0x4F, 0x8C, 0xFF);
    const COL_LINE_SELECTED: COLORREF = rgb(0xA8, 0x55, 0xF7);
    const COL_QR_GREEN: COLORREF = rgb(0x22, 0xC5, 0x5E);
    const COL_QR_BG: COLORREF = rgb(0x14, 0x3A, 0x24);
    const COL_QR_BG_HOVER: COLORREF = rgb(0x1B, 0x4D, 0x30);
    const COL_PRIMARY: COLORREF = rgb(0x4F, 0x8C, 0xFF);
    const COL_PRIMARY_HOVER: COLORREF = rgb(0x63, 0x9B, 0xFF);
    const COL_BTN_BG: COLORREF = rgb(0x23, 0x2A, 0x3A);
    const COL_BTN_HOVER: COLORREF = rgb(0x2E, 0x37, 0x4C);
    const COL_CLOSE_HOVER: COLORREF = rgb(0x3B, 0x1D, 0x22);
    const COL_CLOSE_HOVER_BORDER: COLORREF = rgb(0x7F, 0x2D, 0x37);
    const COL_PILL_ACTIVE: COLORREF = rgb(0x2B, 0x3E, 0x63);
    const COL_TEXT: COLORREF = rgb(0xF1, 0xF5, 0xF9);
    const COL_TEXT_MUTED: COLORREF = rgb(0x94, 0xA3, 0xB8);
    const COL_WHITE: COLORREF = rgb(0xFF, 0xFF, 0xFF);

    #[inline]
    fn sc(px: i32, scale: f32) -> i32 {
        (px as f32 * scale).round() as i32
    }

    fn detect_dpi_scale() -> f32 {
        unsafe {
            let hdc = GetDC(None);
            let dpi = if hdc.is_invalid() {
                96
            } else {
                let d = GetDeviceCaps(Some(hdc), LOGPIXELSY);
                let _ = ReleaseDC(None, hdc);
                d
            };
            (dpi as f32 / 96.0).clamp(1.0, 2.5)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum HitZone {
        None,
        HeaderDrag,
        CloseButton,
        QrButton,
        CopyAllButton,
        PillPreserve,
        PillMerge,
        AiTranslate,
        AiMarkdown,
        AiTable,
        AiLatex,
        SaveTxtButton,
        CopyCloseButton,
        LeftPane,
    }

    #[derive(Default)]
    struct LayoutRects {
        client_w: i32,
        client_h: i32,
        left_pane_w: i32,
        header: RECT,
        left_pane: RECT,
        image_rect: RECT,
        #[allow(dead_code)]
        right_top: RECT,
        edit_card: RECT,
        edit_rect: RECT,
        footer: RECT,
        btn_close: RECT,
        btn_qr: Option<RECT>,
        btn_copy_all: RECT,
        pill_preserve: RECT,
        pill_merge: RECT,
        pill_ai_translate: RECT,
        pill_ai_markdown: RECT,
        pill_ai_table: RECT,
        pill_ai_latex: RECT,
        btn_save_txt: RECT,
        btn_copy_close: RECT,
    }

    struct OcrWindowState {
        dpi_scale: f32,
        img_width: u32,
        img_height: u32,
        rgba: Vec<u8>,
        bgra_topdown: Vec<u8>,
        result: OcrScanResult,
        save_dir: PathBuf,
        config: ScreenshotConfig,
        ai_result_slot: Arc<Mutex<Option<anyhow::Result<String>>>>,
        ai_busy: bool,
        active_ai_mode: Option<AiConvertMode>,
        selected_lines: Vec<bool>,
        preserve_layout: bool,
        dragging: bool,
        drag_start: (i32, i32),
        drag_curr: (i32, i32),
        hovered: HitZone,
        status_note: Option<String>,
        line_count: usize,
        char_count: usize,
        hwnd_edit: HWND,
        edit_bg_brush: HBRUSH,
        font_title: HFONT,
        font_ui: HFONT,
        font_small: HFONT,
        font_edit: HFONT,
        layout: LayoutRects,
    }

    impl Drop for OcrWindowState {
        fn drop(&mut self) {
            unsafe {
                if !self.edit_bg_brush.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.edit_bg_brush.0));
                }
                for f in [
                    self.font_title,
                    self.font_ui,
                    self.font_small,
                    self.font_edit,
                ] {
                    if !f.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(f.0));
                    }
                }
            }
        }
    }

    thread_local! {
        static OCR_WIN_STATE: RefCell<Option<OcrWindowState>> = const { RefCell::new(None) };
    }

    fn rgba_to_bgra_topdown(rgba: &[u8]) -> Vec<u8> {
        let mut bgra = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            bgra.push(px[2]);
            bgra.push(px[1]);
            bgra.push(px[0]);
            bgra.push(255);
        }
        bgra
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn point_in_rect(rc: RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    fn rects_intersect(a: RECT, b: RECT) -> bool {
        a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
    }

    fn normalize_rect(x0: i32, y0: i32, x1: i32, y1: i32) -> RECT {
        RECT {
            left: x0.min(x1),
            top: y0.min(y1),
            right: x0.max(x1),
            bottom: y0.max(y1),
        }
    }

    fn format_result_text(result: &OcrScanResult, preserve_layout: bool) -> String {
        let sep = if preserve_layout { "\r\n" } else { " " };
        let mut main_text = if !result.lines.is_empty() {
            result
                .lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join(sep)
        } else if !result.full_text.is_empty() {
            if preserve_layout {
                result.full_text.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                result
                    .full_text
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        } else {
            String::new()
        };

        if !result.qr_codes.is_empty() {
            let qr_block = result
                .qr_codes
                .iter()
                .map(|q| format!("[二维码] {}", q.content))
                .collect::<Vec<_>>()
                .join("\r\n");
            if main_text.is_empty() {
                main_text = qr_block;
            } else {
                main_text.push_str("\r\n\r\n");
                main_text.push_str(&qr_block);
            }
        }
        main_text
    }

    fn count_lines_and_chars(text: &str) -> (usize, usize) {
        let normalized = text.replace("\r\n", "\n");
        let char_count = normalized.chars().filter(|&c| c != '\n').count();
        let line_count = if normalized.trim().is_empty() {
            0
        } else {
            normalized.split('\n').count()
        };
        (line_count, char_count)
    }

    fn read_edit_text(hwnd_edit: HWND) -> String {
        if hwnd_edit.is_invalid() {
            return String::new();
        }
        unsafe {
            let len = GetWindowTextLengthW(hwnd_edit);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let copied = GetWindowTextW(hwnd_edit, &mut buf);
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    fn set_edit_text(hwnd_edit: HWND, text: &str) {
        if hwnd_edit.is_invalid() {
            return;
        }
        let wide = to_wide_null(text);
        unsafe {
            let _ = SetWindowTextW(hwnd_edit, PCWSTR(wide.as_ptr()));
        }
    }

    fn compute_layout(
        client_w: i32,
        client_h: i32,
        img_w: u32,
        img_h: u32,
        has_qr: bool,
        dpi_scale: f32,
    ) -> LayoutRects {
        let s = dpi_scale;
        let cw = client_w.max(sc(400, s));
        let ch = client_h.max(sc(300, s));
        let header_h = sc(HEADER_H, s);
        let right_top_h = sc(RIGHT_TOP_H, s);
        let footer_h = sc(FOOTER_H, s);
        let left_w = sc(LEFT_PANE_TARGET_W, s).min((cw - sc(300, s)).max(sc(220, s)));

        let header = RECT {
            left: 0,
            top: 0,
            right: cw,
            bottom: header_h,
        };
        let left_pane = RECT {
            left: 0,
            top: header_h,
            right: left_w,
            bottom: ch,
        };

        // Fit image inside left pane with padding & bottom hint strip.
        let pad = sc(16, s);
        let hint_strip = sc(24, s);
        let avail_w = (left_w - pad * 2).max(16);
        let avail_h = (ch - header_h - pad * 2 - hint_strip).max(16);
        let image_rect = if img_w > 0 && img_h > 0 {
            let scale_x = avail_w as f64 / img_w as f64;
            let scale_y = avail_h as f64 / img_h as f64;
            let scale = scale_x.min(scale_y);
            let dw = ((img_w as f64 * scale).round() as i32).clamp(1, avail_w);
            let dh = ((img_h as f64 * scale).round() as i32).clamp(1, avail_h);
            let ix = pad + (avail_w - dw) / 2;
            let iy = header_h + pad + (avail_h - dh) / 2;
            RECT {
                left: ix,
                top: iy,
                right: ix + dw,
                bottom: iy + dh,
            }
        } else {
            RECT {
                left: pad,
                top: header_h + pad,
                right: pad + avail_w,
                bottom: header_h + pad + avail_h,
            }
        };

        // Header buttons (right-aligned): [QR] [复制全部] [×]
        let close_sz = sc(28, s);
        let close_y = (header_h - close_sz) / 2;
        let btn_close = RECT {
            left: cw - sc(10, s) - close_sz,
            top: close_y,
            right: cw - sc(10, s),
            bottom: close_y + close_sz,
        };

        let btn_copy_all_w = sc(88, s);
        let btn_h = sc(30, s);
        let btn_y = (header_h - btn_h) / 2;
        let btn_copy_all = RECT {
            left: btn_close.left - sc(8, s) - btn_copy_all_w,
            top: btn_y,
            right: btn_close.left - sc(8, s),
            bottom: btn_y + btn_h,
        };

        let btn_qr = if has_qr {
            let qr_w = sc(186, s);
            Some(RECT {
                left: btn_copy_all.left - sc(10, s) - qr_w,
                top: btn_y,
                right: btn_copy_all.left - sc(10, s),
                bottom: btn_y + btn_h,
            })
        } else {
            None
        };

        // Right pane sections
        let rx = left_w + 1;
        let right_top = RECT {
            left: rx,
            top: header_h,
            right: cw,
            bottom: header_h + right_top_h,
        };

        let pill_y = header_h + sc(8, s);
        let pill_h = sc(28, s);
        let pill_w = sc(74, s);
        let pill_gap = sc(6, s);
        let pill_preserve = RECT {
            left: rx + sc(14, s),
            top: pill_y,
            right: rx + sc(14, s) + pill_w,
            bottom: pill_y + pill_h,
        };
        let pill_merge = RECT {
            left: pill_preserve.right + pill_gap,
            top: pill_y,
            right: pill_preserve.right + pill_gap + pill_w,
            bottom: pill_y + pill_h,
        };

        let ai_start_x = pill_merge.right + sc(12, s);
        let pill_ai_translate = RECT {
            left: ai_start_x,
            top: pill_y,
            right: ai_start_x + sc(52, s),
            bottom: pill_y + pill_h,
        };
        let pill_ai_markdown = RECT {
            left: pill_ai_translate.right + pill_gap,
            top: pill_y,
            right: pill_ai_translate.right + pill_gap + sc(44, s),
            bottom: pill_y + pill_h,
        };
        let pill_ai_table = RECT {
            left: pill_ai_markdown.right + pill_gap,
            top: pill_y,
            right: pill_ai_markdown.right + pill_gap + sc(52, s),
            bottom: pill_y + pill_h,
        };
        let pill_ai_latex = RECT {
            left: pill_ai_table.right + pill_gap,
            top: pill_y,
            right: pill_ai_table.right + pill_gap + sc(58, s),
            bottom: pill_y + pill_h,
        };

        let footer = RECT {
            left: rx,
            top: ch - footer_h,
            right: cw,
            bottom: ch,
        };

        let margin_x = sc(14, s);
        let edit_card = RECT {
            left: rx + margin_x,
            top: right_top.bottom + sc(4, s),
            right: (cw - margin_x).max(rx + sc(64, s)),
            bottom: (footer.top - sc(10, s)).max(right_top.bottom + sc(64, s)),
        };

        let edit_pad = sc(12, s);
        let edit_rect = RECT {
            left: edit_card.left + edit_pad,
            top: edit_card.top + edit_pad,
            right: (edit_card.right - edit_pad).max(edit_card.left + sc(24, s)),
            bottom: (edit_card.bottom - edit_pad).max(edit_card.top + sc(24, s)),
        };

        let fbtn_h = sc(32, s);
        let fbtn_y = footer.top + (footer_h - fbtn_h) / 2;
        let copy_close_w = sc(104, s);
        let save_txt_w = sc(88, s);
        let btn_copy_close = RECT {
            left: cw - margin_x - copy_close_w,
            top: fbtn_y,
            right: cw - margin_x,
            bottom: fbtn_y + fbtn_h,
        };
        let btn_save_txt = RECT {
            left: btn_copy_close.left - sc(10, s) - save_txt_w,
            top: fbtn_y,
            right: btn_copy_close.left - sc(10, s),
            bottom: fbtn_y + fbtn_h,
        };

        LayoutRects {
            client_w: cw,
            client_h: ch,
            left_pane_w: left_w,
            header,
            left_pane,
            image_rect,
            right_top,
            edit_card,
            edit_rect,
            footer,
            btn_close,
            btn_qr,
            btn_copy_all,
            pill_preserve,
            pill_merge,
            pill_ai_translate,
            pill_ai_markdown,
            pill_ai_table,
            pill_ai_latex,
            btn_save_txt,
            btn_copy_close,
        }
    }

    fn image_box_to_client_rect(
        img_rect: RECT,
        img_w: u32,
        img_h: u32,
        bx: i32,
        by: i32,
        bw: i32,
        bh: i32,
    ) -> RECT {
        if img_w == 0 || img_h == 0 {
            return RECT::default();
        }
        let dw = (img_rect.right - img_rect.left) as f64;
        let dh = (img_rect.bottom - img_rect.top) as f64;
        let sx = dw / img_w as f64;
        let sy = dh / img_h as f64;
        let left = img_rect.left + (bx as f64 * sx).floor() as i32;
        let top = img_rect.top + (by as f64 * sy).floor() as i32;
        let right = img_rect.left + ((bx + bw) as f64 * sx).ceil() as i32;
        let bottom = img_rect.top + ((by + bh) as f64 * sy).ceil() as i32;
        RECT {
            left,
            top,
            right: right.max(left + 2),
            bottom: bottom.max(top + 2),
        }
    }

    fn hit_test(layout: &LayoutRects, x: i32, y: i32) -> HitZone {
        if point_in_rect(layout.btn_close, x, y) {
            return HitZone::CloseButton;
        }
        if let Some(qr) = layout.btn_qr {
            if point_in_rect(qr, x, y) {
                return HitZone::QrButton;
            }
        }
        if point_in_rect(layout.btn_copy_all, x, y) {
            return HitZone::CopyAllButton;
        }
        if point_in_rect(layout.header, x, y) {
            return HitZone::HeaderDrag;
        }
        if point_in_rect(layout.pill_preserve, x, y) {
            return HitZone::PillPreserve;
        }
        if point_in_rect(layout.pill_merge, x, y) {
            return HitZone::PillMerge;
        }
        if point_in_rect(layout.pill_ai_translate, x, y) {
            return HitZone::AiTranslate;
        }
        if point_in_rect(layout.pill_ai_markdown, x, y) {
            return HitZone::AiMarkdown;
        }
        if point_in_rect(layout.pill_ai_table, x, y) {
            return HitZone::AiTable;
        }
        if point_in_rect(layout.pill_ai_latex, x, y) {
            return HitZone::AiLatex;
        }
        if point_in_rect(layout.btn_save_txt, x, y) {
            return HitZone::SaveTxtButton;
        }
        if point_in_rect(layout.btn_copy_close, x, y) {
            return HitZone::CopyCloseButton;
        }
        if point_in_rect(layout.left_pane, x, y) {
            return HitZone::LeftPane;
        }
        HitZone::None
    }

    unsafe fn create_ui_font(height: i32, weight: i32) -> HFONT {
        unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Microsoft YaHei UI"),
            )
        }
    }

    unsafe fn draw_round_box(hdc: HDC, rc: RECT, bg: COLORREF, border: COLORREF, radius: i32) {
        unsafe {
            let brush = CreateSolidBrush(bg);
            let pen = CreatePen(PS_SOLID, 1, border);
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_round_button(
        hdc: HDC,
        rc: RECT,
        bg: COLORREF,
        border: COLORREF,
        text: &str,
        text_color: COLORREF,
        font: HFONT,
        radius: i32,
    ) {
        unsafe {
            draw_round_box(hdc, rc, bg, border, radius);

            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, text_color);
            let mut text_rc = rc;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(
                hdc,
                &mut wide,
                &mut text_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            SelectObject(hdc, old_font);
        }
    }

    unsafe fn draw_colored_frame(hdc: HDC, rc: RECT, color: COLORREF, thickness: i32) {
        unsafe {
            let brush = CreateSolidBrush(color);
            for t in 0..thickness {
                let r = RECT {
                    left: rc.left + t,
                    top: rc.top + t,
                    right: (rc.right - t).max(rc.left + t + 1),
                    bottom: (rc.bottom - t).max(rc.top + t + 1),
                };
                FrameRect(hdc, &r, brush);
            }
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }

    unsafe fn draw_label(
        hdc: HDC,
        rc: RECT,
        text: &str,
        color: COLORREF,
        font: HFONT,
        align_center: bool,
    ) {
        unsafe {
            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, color);
            let mut r = rc;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let flags = if align_center {
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
            } else {
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
            };
            DrawTextW(hdc, &mut wide, &mut r, flags);
            SelectObject(hdc, old_font);
        }
    }

    fn selected_or_full_text(st: &OcrWindowState) -> (String, bool) {
        let sep = if st.preserve_layout { "\r\n" } else { " " };
        let selected: Vec<&str> = st
            .result
            .lines
            .iter()
            .zip(st.selected_lines.iter())
            .filter_map(|(line, &sel)| if sel { Some(line.text.as_str()) } else { None })
            .collect();
        if !selected.is_empty() {
            (selected.join(sep), true)
        } else {
            let edit_text = read_edit_text(st.hwnd_edit);
            if !edit_text.is_empty() {
                (edit_text, false)
            } else {
                (format_result_text(&st.result, st.preserve_layout), false)
            }
        }
    }

    fn save_text_to_dir(save_dir: &PathBuf, text: &str) -> anyhow::Result<PathBuf> {
        std::fs::create_dir_all(save_dir)?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let filename = format!("SuperLauncher_OCR_{ts}.txt");
        let path = save_dir.join(filename);
        let normalized = text.replace("\r\n", "\n");
        std::fs::write(&path, normalized.as_bytes())?;
        Ok(path)
    }

    fn handle_qr_action(hwnd: HWND, content: &str) -> String {
        let _ = write_text_to_clipboard(content);
        let lower = content.trim().to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let wide_url = to_wide_null(content.trim());
            unsafe {
                ShellExecuteW(
                    Some(hwnd),
                    w!("open"),
                    PCWSTR(wide_url.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
            "已打开并复制二维码".into()
        } else {
            "已复制二维码内容".into()
        }
    }

    pub fn run_window(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        result: OcrScanResult,
        save_dir: PathBuf,
        config: ScreenshotConfig,
    ) {
        let bgra_topdown = if width > 0
            && height > 0
            && rgba.len() == (width as usize).saturating_mul(height as usize).saturating_mul(4)
        {
            rgba_to_bgra_topdown(&rgba)
        } else {
            Vec::new()
        };

        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(ocr_wnd_proc),
                hInstance: hinst.into(),
                hCursor: cursor,
                lpszClassName: OCR_WINDOW_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let dpi_scale = detect_dpi_scale();
            let sw = GetSystemMetrics(SM_CXSCREEN).max(640);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(480);
            let init_w = sc(INITIAL_W, dpi_scale).min((sw as f32 * 0.9) as i32);
            let init_h = sc(INITIAL_H, dpi_scale).min((sh as f32 * 0.9) as i32);
            let x = (sw - init_w) / 2;
            let y = (sh - init_h) / 2;

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_APPWINDOW,
                OCR_WINDOW_CLASS,
                w!("SuperLauncher · OCR 识字与划词复制"),
                WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN,
                x,
                y,
                init_w,
                init_h,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                return;
            };

            // Enable dark mode & Windows 11 native rounded corners.
            let dark_mode: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_mode as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const _ as *const c_void,
                std::mem::size_of_val(&corner_pref) as u32,
            );

            let mut client_rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut client_rc);
            let layout = compute_layout(
                client_rc.right - client_rc.left,
                client_rc.bottom - client_rc.top,
                width,
                height,
                !result.qr_codes.is_empty(),
                dpi_scale,
            );

            let font_title = create_ui_font(-sc(16, dpi_scale), FW_BOLD.0 as i32);
            let font_ui = create_ui_font(-sc(13, dpi_scale), FW_MEDIUM.0 as i32);
            let font_small = create_ui_font(-sc(12, dpi_scale), FW_NORMAL.0 as i32);
            let font_edit = create_ui_font(-sc(14, dpi_scale), FW_NORMAL.0 as i32);
            let edit_bg_brush = CreateSolidBrush(COL_EDIT_BG);

            let edit_style = WS_CHILD
                | WS_VISIBLE
                | WINDOW_STYLE(ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN);

            let hwnd_edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                edit_style,
                layout.edit_rect.left,
                layout.edit_rect.top,
                (layout.edit_rect.right - layout.edit_rect.left).max(40),
                (layout.edit_rect.bottom - layout.edit_rect.top).max(40),
                Some(hwnd),
                Some(HMENU(EDIT_CTRL_ID as *mut c_void)),
                Some(hinst.into()),
                None,
            )
            .unwrap_or_default();

            if !hwnd_edit.is_invalid() {
                let _ = SendMessageW(
                    hwnd_edit,
                    WM_SETFONT,
                    Some(WPARAM(font_edit.0 as usize)),
                    Some(LPARAM(1)),
                );
            }

            let initial_text = format_result_text(&result, true);
            set_edit_text(hwnd_edit, &initial_text);
            let (line_count, char_count) = count_lines_and_chars(&initial_text);
            let selected_lines = vec![false; result.lines.len()];

            OCR_WIN_STATE.with(|cell| {
                *cell.borrow_mut() = Some(OcrWindowState {
                    dpi_scale,
                    img_width: width,
                    img_height: height,
                    rgba,
                    bgra_topdown,
                    result,
                    save_dir,
                    config,
                    ai_result_slot: Arc::new(Mutex::new(None)),
                    ai_busy: false,
                    active_ai_mode: None,
                    selected_lines,
                    preserve_layout: true,
                    dragging: false,
                    drag_start: (0, 0),
                    drag_curr: (0, 0),
                    hovered: HitZone::None,
                    status_note: None,
                    line_count,
                    char_count,
                    hwnd_edit,
                    edit_bg_brush,
                    font_title,
                    font_ui,
                    font_small,
                    font_edit,
                    layout,
                });
            });

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                // Intercept Esc globally across parent and child EDIT control to close cleanly.
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                    let _ = DestroyWindow(hwnd);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Ensure state and image buffers are dropped immediately on thread exit.
            OCR_WIN_STATE.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    fn paint_window(hwnd: HWND, hdc_screen: HDC) {
        OCR_WIN_STATE.with(|cell| {
            let borrow = cell.borrow();
            let Some(st) = borrow.as_ref() else {
                return;
            };

            let cw = st.layout.client_w.max(1);
            let ch = st.layout.client_h.max(1);
            let s = st.dpi_scale;
            let hdr_h = st.layout.header.bottom;
            let btn_radius = sc(8, s);
            let close_radius = sc(6, s);

            unsafe {
                let mem_dc = CreateCompatibleDC(Some(hdc_screen));
                let mem_bmp = CreateCompatibleBitmap(hdc_screen, cw, ch);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

                // 1. Base background
                let bg_brush = CreateSolidBrush(COL_BG);
                let full_rc = RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                };
                FillRect(mem_dc, &full_rc, bg_brush);
                let _ = DeleteObject(HGDIOBJ(bg_brush.0));

                // 2. Header bar (#1A1F2B)
                let hdr_brush = CreateSolidBrush(COL_HEADER);
                FillRect(mem_dc, &st.layout.header, hdr_brush);
                let _ = DeleteObject(HGDIOBJ(hdr_brush.0));

                // Header title + timing badge
                let title_rc = RECT {
                    left: sc(16, s),
                    top: 0,
                    right: sc(208, s),
                    bottom: hdr_h,
                };
                draw_label(
                    mem_dc,
                    title_rc,
                    "OCR 识字与划词预览",
                    COL_TEXT,
                    st.font_title,
                    false,
                );

                let badge_text = format!("Windows 离线引擎 · {}ms", st.result.elapsed_ms);
                let right_controls_left = st
                    .layout
                    .btn_qr
                    .map(|r| r.left)
                    .unwrap_or(st.layout.btn_copy_all.left);
                let badge_left = sc(196, s);
                let badge_right = sc(386, s).min(right_controls_left - sc(10, s));
                if badge_right > badge_left + sc(60, s) {
                    let badge_rc = RECT {
                        left: badge_left,
                        top: sc(11, s),
                        right: badge_right,
                        bottom: hdr_h - sc(11, s),
                    };
                    draw_round_button(
                        mem_dc,
                        badge_rc,
                        COL_BTN_BG,
                        COL_BORDER,
                        &badge_text,
                        COL_TEXT_MUTED,
                        st.font_small,
                        btn_radius,
                    );
                }

                // Optional green QR button
                if let Some(qr_rc) = st.layout.btn_qr {
                    let qr_bg = if st.hovered == HitZone::QrButton {
                        COL_QR_BG_HOVER
                    } else {
                        COL_QR_BG
                    };
                    draw_round_button(
                        mem_dc,
                        qr_rc,
                        qr_bg,
                        COL_QR_GREEN,
                        "检测到二维码 · 打开/复制",
                        COL_QR_GREEN,
                        st.font_small,
                        btn_radius,
                    );
                }

                // Copy All button
                let copy_all_bg = if st.hovered == HitZone::CopyAllButton {
                    COL_BTN_HOVER
                } else {
                    COL_BTN_BG
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_copy_all,
                    copy_all_bg,
                    COL_BORDER,
                    "复制全部",
                    COL_TEXT,
                    st.font_ui,
                    btn_radius,
                );

                // Custom Close button (×)
                let (close_bg, close_border, close_fg) = if st.hovered == HitZone::CloseButton {
                    (COL_CLOSE_HOVER, COL_CLOSE_HOVER_BORDER, COL_WHITE)
                } else {
                    (COL_HEADER, COL_HEADER, COL_TEXT_MUTED)
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_close,
                    close_bg,
                    close_border,
                    "×",
                    close_fg,
                    st.font_title,
                    close_radius,
                );

                // 3. Left pane (#0F131A)
                let left_brush = CreateSolidBrush(COL_LEFT_PANE);
                FillRect(mem_dc, &st.layout.left_pane, left_brush);
                let _ = DeleteObject(HGDIOBJ(left_brush.0));

                // Draw original image scaled to fit with HALFTONE
                if !st.bgra_topdown.is_empty() && st.img_width > 0 && st.img_height > 0 {
                    let ir = st.layout.image_rect;
                    let dst_w = (ir.right - ir.left).max(1);
                    let dst_h = (ir.bottom - ir.top).max(1);
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: st.img_width as i32,
                            biHeight: -(st.img_height as i32), // top-down DIB
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    SetStretchBltMode(mem_dc, HALFTONE);
                    let _ = SetBrushOrgEx(mem_dc, 0, 0, None);
                    StretchDIBits(
                        mem_dc,
                        ir.left,
                        ir.top,
                        dst_w,
                        dst_h,
                        0,
                        0,
                        st.img_width as i32,
                        st.img_height as i32,
                        Some(st.bgra_topdown.as_ptr() as *const c_void),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );

                    // Draw OCR line boxes (#4F8CFF unselected, #A855F7 selected)
                    for (idx, line) in st.result.lines.iter().enumerate() {
                        if line.width <= 0 || line.height <= 0 {
                            continue;
                        }
                        let box_rc = image_box_to_client_rect(
                            ir,
                            st.img_width,
                            st.img_height,
                            line.x,
                            line.y,
                            line.width,
                            line.height,
                        );
                        let is_selected = st.selected_lines.get(idx).copied().unwrap_or(false);
                        let color = if is_selected {
                            COL_LINE_SELECTED
                        } else {
                            COL_LINE_BOX
                        };
                        let thick = if is_selected { 2 } else { 1 };
                        draw_colored_frame(mem_dc, box_rc, color, thick);
                    }

                    // Draw QR code hit boxes (#22C55E)
                    for qr in &st.result.qr_codes {
                        if qr.bounds.is_empty() {
                            continue;
                        }
                        let qr_rc = image_box_to_client_rect(
                            ir,
                            st.img_width,
                            st.img_height,
                            qr.bounds.x,
                            qr.bounds.y,
                            qr.bounds.width,
                            qr.bounds.height,
                        );
                        draw_colored_frame(mem_dc, qr_rc, COL_QR_GREEN, 2);
                    }
                }

                // Draw drag selection marquee if actively dragging
                if st.dragging {
                    let drag_rc = normalize_rect(
                        st.drag_start.0,
                        st.drag_start.1,
                        st.drag_curr.0,
                        st.drag_curr.1,
                    );
                    if (drag_rc.right - drag_rc.left) > 3 || (drag_rc.bottom - drag_rc.top) > 3 {
                        draw_colored_frame(mem_dc, drag_rc, COL_LINE_SELECTED, 2);
                    }
                }

                // Bottom hint on left pane
                let selected_count = st.selected_lines.iter().filter(|&&s| s).count();
                let hint = if selected_count > 0 {
                    format!("已选 {selected_count} 行 · 右键或 Ctrl+C 复制选中行")
                } else {
                    "单击/拖选高亮行 · 右键或 Ctrl+C 复制 · Esc 关闭".into()
                };
                let hint_rc = RECT {
                    left: sc(12, s),
                    top: ch - sc(28, s),
                    right: st.layout.left_pane_w - sc(12, s),
                    bottom: ch - sc(4, s),
                };
                draw_label(mem_dc, hint_rc, &hint, COL_TEXT_MUTED, st.font_small, true);

                // 4. Right pane top toggle pills
                let (p_bg, p_border, p_fg) = if st.preserve_layout {
                    (COL_PILL_ACTIVE, COL_PRIMARY, COL_WHITE)
                } else if st.hovered == HitZone::PillPreserve {
                    (COL_BTN_HOVER, COL_BORDER, COL_TEXT)
                } else {
                    (COL_BTN_BG, COL_BORDER, COL_TEXT_MUTED)
                };
                draw_round_button(
                    mem_dc,
                    st.layout.pill_preserve,
                    p_bg,
                    p_border,
                    "保留排版",
                    p_fg,
                    st.font_small,
                    btn_radius,
                );

                let (m_bg, m_border, m_fg) = if !st.preserve_layout {
                    (COL_PILL_ACTIVE, COL_PRIMARY, COL_WHITE)
                } else if st.hovered == HitZone::PillMerge {
                    (COL_BTN_HOVER, COL_BORDER, COL_TEXT)
                } else {
                    (COL_BTN_BG, COL_BORDER, COL_TEXT_MUTED)
                };
                draw_round_button(
                    mem_dc,
                    st.layout.pill_merge,
                    m_bg,
                    m_border,
                    "合并换行",
                    m_fg,
                    st.font_small,
                    btn_radius,
                );

                // 4 sleek AI action pills: 翻译 | MD | 表格 | LaTeX
                let ai_pills = [
                    (
                        st.layout.pill_ai_translate,
                        HitZone::AiTranslate,
                        AiConvertMode::Translate,
                        "翻译",
                    ),
                    (
                        st.layout.pill_ai_markdown,
                        HitZone::AiMarkdown,
                        AiConvertMode::Markdown,
                        "MD",
                    ),
                    (
                        st.layout.pill_ai_table,
                        HitZone::AiTable,
                        AiConvertMode::Table,
                        "表格",
                    ),
                    (
                        st.layout.pill_ai_latex,
                        HitZone::AiLatex,
                        AiConvertMode::Latex,
                        "LaTeX",
                    ),
                ];
                for (rc, zone, mode, label) in ai_pills {
                    let is_active = st.active_ai_mode == Some(mode);
                    let (bg, border, fg) = if st.ai_busy && is_active {
                        (COL_PILL_ACTIVE, COL_LINE_SELECTED, COL_WHITE)
                    } else if st.hovered == zone {
                        (COL_BTN_HOVER, COL_LINE_SELECTED, COL_WHITE)
                    } else if is_active {
                        (COL_PILL_ACTIVE, COL_LINE_SELECTED, COL_TEXT)
                    } else {
                        (COL_BTN_BG, COL_BORDER, COL_TEXT_MUTED)
                    };
                    draw_round_button(mem_dc, rc, bg, border, label, fg, st.font_small, btn_radius);
                }

                // Rounded dark card wrapping the borderless EDIT control with inner padding
                draw_round_box(
                    mem_dc,
                    st.layout.edit_card,
                    COL_EDIT_BG,
                    COL_BORDER,
                    btn_radius,
                );

                // 5. Footer bar: stats + status + Save TXT + Copy & Close
                let stats_text = match &st.status_note {
                    Some(note) => format!("{} 行 · {} 字符  |  {}", st.line_count, st.char_count, note),
                    None => format!("{} 行 · {} 字符", st.line_count, st.char_count),
                };
                let stats_rc = RECT {
                    left: st.layout.footer.left + sc(14, s),
                    top: st.layout.footer.top,
                    right: (st.layout.btn_save_txt.left - sc(8, s))
                        .max(st.layout.footer.left + sc(40, s)),
                    bottom: st.layout.footer.bottom,
                };
                draw_label(
                    mem_dc,
                    stats_rc,
                    &stats_text,
                    COL_TEXT_MUTED,
                    st.font_small,
                    false,
                );

                let save_bg = if st.hovered == HitZone::SaveTxtButton {
                    COL_BTN_HOVER
                } else {
                    COL_BTN_BG
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_save_txt,
                    save_bg,
                    COL_BORDER,
                    "保存 TXT",
                    COL_TEXT,
                    st.font_ui,
                    btn_radius,
                );

                let cc_bg = if st.hovered == HitZone::CopyCloseButton {
                    COL_PRIMARY_HOVER
                } else {
                    COL_PRIMARY
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_copy_close,
                    cc_bg,
                    COL_PRIMARY,
                    "复制并关闭",
                    COL_WHITE,
                    st.font_ui,
                    btn_radius,
                );

                // Divider lines (header bottom, left/right vertical split, footer top)
                let div_pen = CreatePen(PS_SOLID, 1, COL_BORDER);
                let old_pen = SelectObject(mem_dc, HGDIOBJ(div_pen.0));
                let _ = MoveToEx(mem_dc, 0, hdr_h, None);
                let _ = LineTo(mem_dc, cw, hdr_h);
                let _ = MoveToEx(mem_dc, st.layout.left_pane_w, hdr_h, None);
                let _ = LineTo(mem_dc, st.layout.left_pane_w, ch);
                let _ = MoveToEx(mem_dc, st.layout.left_pane_w, st.layout.footer.top, None);
                let _ = LineTo(mem_dc, cw, st.layout.footer.top);
                SelectObject(mem_dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(div_pen.0));

                // Crisp 1px outer border around the borderless window client rect
                draw_colored_frame(mem_dc, full_rc, COL_BORDER, 1);

                // Blit offscreen buffer to screen (WS_CLIPCHILDREN keeps EDIT control flicker-free)
                let _ = BitBlt(hdc_screen, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);

                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                let _ = DeleteDC(mem_dc);
            }
            let _ = hwnd;
        });
    }

    unsafe extern "system" fn ocr_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),

            WM_SIZE => {
                let cw = (lparam.0 & 0xFFFF) as i16 as i32;
                let ch = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                OCR_WIN_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.layout = compute_layout(
                            cw,
                            ch,
                            st.img_width,
                            st.img_height,
                            !st.result.qr_codes.is_empty(),
                            st.dpi_scale,
                        );
                        if !st.hwnd_edit.is_invalid() {
                            let er = st.layout.edit_rect;
                            unsafe {
                                let _ = MoveWindow(
                                    st.hwnd_edit,
                                    er.left,
                                    er.top,
                                    (er.right - er.left).max(40),
                                    (er.bottom - er.top).max(40),
                                    true,
                                );
                            }
                        }
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }

            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let brush = OCR_WIN_STATE.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map(|st| st.edit_bg_brush)
                        .unwrap_or_default()
                });
                unsafe {
                    SetTextColor(hdc, COL_TEXT);
                    SetBkColor(hdc, COL_EDIT_BG);
                }
                LRESULT(brush.0 as isize)
            }

            WM_COMMAND => {
                let ctrl_id = (wparam.0 & 0xFFFF) as isize;
                let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if ctrl_id == EDIT_CTRL_ID && notify == EN_CHANGE {
                    OCR_WIN_STATE.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            let text = read_edit_text(st.hwnd_edit);
                            let (lines, chars) = count_lines_and_chars(&text);
                            st.line_count = lines;
                            st.char_count = chars;
                        }
                    });
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_SETCURSOR => {
                let hit_client = (lparam.0 & 0xFFFF) as u32 == 1; // HTCLIENT
                if hit_client {
                    let hovered = OCR_WIN_STATE.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .map(|st| st.hovered)
                            .unwrap_or(HitZone::None)
                    });
                    let cursor_id = match hovered {
                        HitZone::CloseButton
                        | HitZone::QrButton
                        | HitZone::CopyAllButton
                        | HitZone::PillPreserve
                        | HitZone::PillMerge
                        | HitZone::AiTranslate
                        | HitZone::AiMarkdown
                        | HitZone::AiTable
                        | HitZone::AiLatex
                        | HitZone::SaveTxtButton
                        | HitZone::CopyCloseButton => IDC_HAND,
                        HitZone::LeftPane => IDC_CROSS,
                        HitZone::HeaderDrag | HitZone::None => IDC_ARROW,
                    };
                    unsafe {
                        if let Ok(cur) = LoadCursorW(None, cursor_id) {
                            SetCursor(Some(cur));
                            return LRESULT(1);
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_MOUSEMOVE => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let needs_repaint = OCR_WIN_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return false;
                    };
                    if st.dragging {
                        st.drag_curr = (mx, my);
                        return true;
                    }
                    let new_hover = hit_test(&st.layout, mx, my);
                    if new_hover != st.hovered {
                        st.hovered = new_hover;
                        return true;
                    }
                    false
                });
                if needs_repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONDOWN => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

                let mut should_close = false;
                let mut should_repaint = false;
                let mut start_drag_move = false;

                OCR_WIN_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    match hit_test(&st.layout, mx, my) {
                        HitZone::CloseButton => {
                            should_close = true;
                        }
                        HitZone::HeaderDrag => {
                            start_drag_move = true;
                        }
                        HitZone::QrButton => {
                            if let Some(qr) = st.result.qr_codes.first() {
                                let content = qr.content.clone();
                                st.status_note = Some(handle_qr_action(hwnd, &content));
                                should_repaint = true;
                            }
                        }
                        HitZone::CopyAllButton => {
                            let text = read_edit_text(st.hwnd_edit);
                            let to_copy = if text.is_empty() {
                                format_result_text(&st.result, st.preserve_layout)
                            } else {
                                text
                            };
                            if !to_copy.is_empty() && write_text_to_clipboard(&to_copy).is_ok() {
                                st.status_note = Some("已复制全部".into());
                            }
                            should_repaint = true;
                        }
                        HitZone::PillPreserve => {
                            if !st.preserve_layout {
                                st.preserve_layout = true;
                                let formatted = format_result_text(&st.result, true);
                                set_edit_text(st.hwnd_edit, &formatted);
                                let (l, c) = count_lines_and_chars(&formatted);
                                st.line_count = l;
                                st.char_count = c;
                                st.status_note = None;
                                should_repaint = true;
                            }
                        }
                        HitZone::PillMerge => {
                            if st.preserve_layout {
                                st.preserve_layout = false;
                                let formatted = format_result_text(&st.result, false);
                                set_edit_text(st.hwnd_edit, &formatted);
                                let (l, c) = count_lines_and_chars(&formatted);
                                st.line_count = l;
                                st.char_count = c;
                                st.status_note = None;
                                should_repaint = true;
                            }
                        }
                        HitZone::AiTranslate
                        | HitZone::AiMarkdown
                        | HitZone::AiTable
                        | HitZone::AiLatex => {
                            let mode = match hit_test(&st.layout, mx, my) {
                                HitZone::AiTranslate => AiConvertMode::Translate,
                                HitZone::AiMarkdown => AiConvertMode::Markdown,
                                HitZone::AiTable => AiConvertMode::Table,
                                _ => AiConvertMode::Latex,
                            };
                            if !st.ai_busy {
                                st.ai_busy = true;
                                st.active_ai_mode = Some(mode);
                                st.status_note =
                                    Some(format!("正在调用 AI {}...", mode.label()));
                                let rgba = st.rgba.clone();
                                let w = st.img_width;
                                let h = st.img_height;
                                let current_edit_text = read_edit_text(st.hwnd_edit);
                                let cfg = st.config.clone();
                                let slot = Arc::clone(&st.ai_result_slot);
                                let hwnd_raw = hwnd.0 as isize;
                                let _ = std::thread::Builder::new()
                                    .name("sl-ocr-ai-convert".into())
                                    .spawn(move || {
                                        let res = run_ai_convert(
                                            &rgba,
                                            w,
                                            h,
                                            &current_edit_text,
                                            mode,
                                            &cfg,
                                        );
                                        if let Ok(mut guard) = slot.lock() {
                                            *guard = Some(res);
                                        }
                                        unsafe {
                                            let _ = PostMessageW(
                                                Some(HWND(hwnd_raw as *mut c_void)),
                                                WM_OCR_AI_DONE,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                        }
                                    });
                                should_repaint = true;
                            }
                        }
                        HitZone::SaveTxtButton => {
                            let text = read_edit_text(st.hwnd_edit);
                            match save_text_to_dir(&st.save_dir, &text) {
                                Ok(path) => {
                                    log::info!("Saved OCR text to {}", path.display());
                                    st.status_note = Some("已保存 TXT".into());
                                }
                                Err(err) => {
                                    log::warn!("Failed to save OCR text: {err}");
                                    st.status_note = Some("保存失败".into());
                                }
                            }
                            should_repaint = true;
                        }
                        HitZone::CopyCloseButton => {
                            let text = read_edit_text(st.hwnd_edit);
                            if !text.is_empty() {
                                let _ = write_text_to_clipboard(&text);
                            }
                            should_close = true;
                        }
                        HitZone::LeftPane => {
                            st.dragging = true;
                            st.drag_start = (mx, my);
                            st.drag_curr = (mx, my);
                            unsafe {
                                let _ = SetFocus(Some(hwnd));
                                SetCapture(hwnd);
                            }
                            should_repaint = true;
                        }
                        HitZone::None => {}
                    }
                });

                if should_close {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                } else if start_drag_move {
                    unsafe {
                        let _ = ReleaseCapture();
                        let _ = SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            Some(WPARAM(HTCAPTION)),
                            Some(LPARAM(0)),
                        );
                    }
                } else if should_repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONUP => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

                let handled = OCR_WIN_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return false;
                    };
                    if !st.dragging {
                        return false;
                    }
                    st.dragging = false;
                    st.drag_curr = (mx, my);
                    unsafe {
                        let _ = ReleaseCapture();
                    }

                    let dx = (mx - st.drag_start.0).abs();
                    let dy = (my - st.drag_start.1).abs();
                    let ir = st.layout.image_rect;

                    if dx > 4 || dy > 4 {
                        // Drag marquee: select all OCR lines intersecting the marquee rectangle.
                        let drag_rc = normalize_rect(st.drag_start.0, st.drag_start.1, mx, my);
                        for (idx, line) in st.result.lines.iter().enumerate() {
                            if line.width <= 0 || line.height <= 0 {
                                continue;
                            }
                            let box_rc = image_box_to_client_rect(
                                ir,
                                st.img_width,
                                st.img_height,
                                line.x,
                                line.y,
                                line.width,
                                line.height,
                            );
                            if let Some(slot) = st.selected_lines.get_mut(idx) {
                                *slot = rects_intersect(drag_rc, box_rc);
                            }
                        }
                    } else {
                        // Click: toggle clicked line box, or clear selection if clicking empty space.
                        let mut hit_idx = None;
                        for (idx, line) in st.result.lines.iter().enumerate() {
                            if line.width <= 0 || line.height <= 0 {
                                continue;
                            }
                            let box_rc = image_box_to_client_rect(
                                ir,
                                st.img_width,
                                st.img_height,
                                line.x,
                                line.y,
                                line.width,
                                line.height,
                            );
                            if point_in_rect(box_rc, mx, my) {
                                hit_idx = Some(idx);
                                break;
                            }
                        }
                        if let Some(idx) = hit_idx {
                            if let Some(slot) = st.selected_lines.get_mut(idx) {
                                *slot = !*slot;
                            }
                        } else {
                            for slot in st.selected_lines.iter_mut() {
                                *slot = false;
                            }
                        }
                    }
                    true
                });

                if handled {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_RBUTTONUP => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut repaint = false;
                OCR_WIN_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if point_in_rect(st.layout.left_pane, mx, my) {
                            let (text, from_selection) = selected_or_full_text(st);
                            if !text.is_empty() && write_text_to_clipboard(&text).is_ok() {
                                st.status_note = Some(if from_selection {
                                    "已复制选中行".into()
                                } else {
                                    "已复制全部".into()
                                });
                                repaint = true;
                            }
                        }
                    }
                });
                if repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                if ctrl_down && vk == b'C' as u16 {
                    let mut repaint = false;
                    OCR_WIN_STATE.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            let (text, from_selection) = selected_or_full_text(st);
                            if !text.is_empty() && write_text_to_clipboard(&text).is_ok() {
                                st.status_note = Some(if from_selection {
                                    "已复制选中行".into()
                                } else {
                                    "已复制全部".into()
                                });
                                repaint = true;
                            }
                        }
                    });
                    if repaint {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_OCR_AI_DONE => {
                OCR_WIN_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.ai_busy = false;
                        let outcome = st
                            .ai_result_slot
                            .lock()
                            .ok()
                            .and_then(|mut guard| guard.take());
                        if let Some(res) = outcome {
                            match res {
                                Ok(converted) => {
                                    let normalized = converted
                                        .replace("\r\n", "\n")
                                        .replace('\n', "\r\n");
                                    set_edit_text(st.hwnd_edit, &normalized);
                                    let (lines, chars) = count_lines_and_chars(&normalized);
                                    st.line_count = lines;
                                    st.char_count = chars;
                                    st.status_note = Some("AI 转换完成".into());
                                }
                                Err(err) => {
                                    st.status_note = Some(err.to_string());
                                }
                            }
                        }
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }

            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                paint_window(hwnd, hdc);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }

            WM_DESTROY => {
                OCR_WIN_STATE.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }

            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
