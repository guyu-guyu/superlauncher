//! Full-Screen Live Transparent Global Drawing Canvas (`SuperLauncherGlobalCanvas`)
//! + Compact HiDPI-Scaled Floating Control Toolbar (`SuperLauncherGlobalCanvasToolbar`).
//!
//! Snow-Shot-style live desktop annotation without freezing the screen:
//! - **Window 1 (Full Virtual Desktop Canvas)**: `WS_POPUP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED`
//!   with `LWA_COLORKEY` on near-black `(1, 1, 1)` (`COLORREF(0x0001_0101)`), double-buffered 32-bit
//!   top-down DIB compositing `AnnotationStack` + live draft via `composite_annotations_bgra`.
//!   Any drawn pixel that lands on `(1, 1, 1)` is clamped to `(2, 2, 2)` so strokes remain 100% opaque.
//! - **Window 2 (Floating Control Toolbar)**: `WS_POPUP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` owned by
//!   the canvas window so it always floats above it, positioned top-center on the primary monitor with
//!   Windows 11 rounded corners (`DWMWCP_ROUND`), `#1C1F26` dark glass, HiDPI scaling, drag-move by
//!   left-edge handle or empty bar space, and **always clickable** even in click-through mode.
//! - **Click-Through Presentation Mode (`Alt+T` or toolbar toggle)**: toggles `WS_EX_TRANSPARENT`
//!   on the canvas window so mouse clicks pass straight through to live applications underneath while
//!   annotations stay visible on screen.

/// Launch the modal Full-Screen Live Transparent Drawing Canvas on the calling thread.
///
/// Blocks until the user exits (`Esc` or toolbar `退出 (Esc)`), then destroys both windows,
/// releases all GDI resources, and drains any stale `WM_QUIT`.
pub fn run_global_canvas() {
    #[cfg(target_os = "windows")]
    {
        win_canvas::run_global_canvas_win();
    }
}

#[cfg(target_os = "windows")]
mod win_canvas {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr;

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
        CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
        DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
        Ellipse, EndPaint, FF_SWISS, FW_MEDIUM, FW_SEMIBOLD, FillRect, GetDC, GetDeviceCaps,
        HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGPIXELSY, LineTo, MoveToEx,
        OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SRCCOPY, SelectObject,
        SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, HOT_KEY_MODIFIERS, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus,
        UnregisterHotKey, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GWL_EXSTYLE, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongW, HWND_TOPMOST,
        IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, LWA_COLORKEY, LoadCursorW, MSG,
        PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
        SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetCursor,
        SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongW, SetWindowPos, ShowWindow,
        TranslateMessage, WM_CHAR, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN,
        WM_SETCURSOR, WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use crate::annotate::{
        Annotation, AnnotationStack, AnnotationStyle, AnnotationTool, DEFAULT_HIGHLIGHTER_ALPHA,
        PALETTE_COLORS, StrokeSize, composite_annotations_bgra,
    };

    const CANVAS_CLASS_NAME: PCWSTR = w!("SuperLauncherGlobalCanvas");
    const TOOLBAR_CLASS_NAME: PCWSTR = w!("SuperLauncherGlobalCanvasToolbar");

    /// Near-black `(1, 1, 1)` transparent color key — 100% transparent to the live desktop with zero fringe.
    const COLORKEY_CR: COLORREF = COLORREF(0x0001_0101);
    /// Untouched BGRA pixel sentinel: RGB `(1, 1, 1)` with alpha `0`.
    const BG_PIXEL_U32: u32 = 0x0001_0101;
    /// Drawn BGRA pixel that landed on `(1, 1, 1)` with alpha `255` -> clamped to `(2, 2, 2)` opaque.
    const DRAWN_COLORKEY_U32: u32 = 0xFF01_0101;
    const DRAWN_CLAMPED_U32: u32 = 0xFF02_0202;

    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const HTCAPTION: usize = 2;

    const HK_ID_CLICK_THROUGH: i32 = 0x6A11;
    const MOD_ALT_NOREPEAT: HOT_KEY_MODIFIERS = HOT_KEY_MODIFIERS(0x0001 | 0x4000);

    #[inline]
    const fn rgb_cr(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }

    #[inline]
    const fn hex_to_cr(rgb: u32) -> COLORREF {
        let r = ((rgb >> 16) & 0xFF) as u8;
        let g = ((rgb >> 8) & 0xFF) as u8;
        let b = (rgb & 0xFF) as u8;
        rgb_cr(r, g, b)
    }

    // Dark glass toolbar palette (`#1C1F26`)
    const COL_BAR_BG: COLORREF = rgb_cr(0x1C, 0x1F, 0x26);
    const COL_BAR_BORDER: COLORREF = rgb_cr(0x2E, 0x35, 0x43);
    const COL_DIVIDER: COLORREF = rgb_cr(0x33, 0x3B, 0x4A);
    const COL_GRIP_DOT: COLORREF = rgb_cr(0x64, 0x74, 0x8B);
    const COL_BTN_IDLE: COLORREF = rgb_cr(0x23, 0x28, 0x33);
    const COL_BTN_HOVER: COLORREF = rgb_cr(0x2E, 0x36, 0x46);
    const COL_ACCENT_BLUE: COLORREF = rgb_cr(0x4F, 0x8C, 0xFF);
    const COL_CYAN_PILL_BG: COLORREF = rgb_cr(0x06, 0xB6, 0xD4);
    const COL_CYAN_PILL_BORDER: COLORREF = rgb_cr(0x38, 0xBD, 0xF8);
    const COL_CYAN_PILL_TEXT: COLORREF = rgb_cr(0x08, 0x12, 0x1E);
    const COL_EXIT_HOVER_BG: COLORREF = rgb_cr(0x4C, 0x1D, 0x24);
    const COL_EXIT_HOVER_BORDER: COLORREF = rgb_cr(0xEF, 0x44, 0x44);
    const COL_TEXT_PRIMARY: COLORREF = rgb_cr(0xF1, 0xF5, 0xF9);
    const COL_TEXT_IDLE: COLORREF = rgb_cr(0xCB, 0xD5, 0xE1);
    const COL_TEXT_DISABLED: COLORREF = rgb_cr(0x52, 0x5C, 0x6E);
    const COL_WHITE: COLORREF = rgb_cr(0xFF, 0xFF, 0xFF);

    const QUICK_COLORS: [u32; 6] = [
        PALETTE_COLORS[0], // Red
        PALETTE_COLORS[1], // Orange
        PALETTE_COLORS[2], // Yellow
        PALETTE_COLORS[3], // Green
        PALETTE_COLORS[4], // Blue
        PALETTE_COLORS[5], // Purple
    ];

    const TOOLS: [(&str, AnnotationTool, i32); 8] = [
        ("画笔", AnnotationTool::Pen, 40),
        ("荧光笔", AnnotationTool::Highlighter, 52),
        ("箭头", AnnotationTool::Arrow, 40),
        ("直线", AnnotationTool::Line, 40),
        ("矩形", AnnotationTool::Rect, 40),
        ("椭圆", AnnotationTool::Ellipse, 40),
        ("序号", AnnotationTool::StepBadge, 40),
        ("文字", AnnotationTool::Text, 40),
    ];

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

    fn unpack_lparam(lparam: LPARAM) -> (i32, i32) {
        let x = (lparam.0 & 0xFFFF) as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    fn point_in_rect(rc: RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ToolbarHit {
        None,
        DragGrip,
        Tool(AnnotationTool),
        Color(u32),
        SizeToggle,
        Undo,
        Clear,
        ToggleClickThrough,
        Exit,
    }

    #[derive(Debug, Clone, Copy)]
    struct ToolbarButton {
        rect: RECT,
        hit: ToolbarHit,
        label: &'static str,
    }

    struct ToolbarLayout {
        width: i32,
        height: i32,
        grip_rect: RECT,
        dividers_x: [i32; 2],
        buttons: Vec<ToolbarButton>,
    }

    fn build_toolbar_layout(scale: f32) -> ToolbarLayout {
        let bar_h = sc(44, scale);
        let btn_h = sc(30, scale);
        let btn_y = (bar_h - btn_h) / 2;
        let gap = sc(4, scale);

        let mut x = sc(8, scale);
        let grip_w = sc(14, scale);
        let grip_rect = RECT {
            left: x,
            top: btn_y,
            right: x + grip_w,
            bottom: btn_y + btn_h,
        };
        x += grip_w + sc(6, scale);

        let mut buttons = Vec::with_capacity(20);

        // 8 drawing tool buttons
        for (idx, &(label, tool, logical_w)) in TOOLS.iter().enumerate() {
            let w = sc(logical_w, scale);
            buttons.push(ToolbarButton {
                rect: RECT {
                    left: x,
                    top: btn_y,
                    right: x + w,
                    bottom: btn_y + btn_h,
                },
                hit: ToolbarHit::Tool(tool),
                label,
            });
            x += w;
            if idx + 1 < TOOLS.len() {
                x += gap;
            }
        }

        // Divider 1
        x += sc(8, scale);
        let div1_x = x;
        x += sc(9, scale);

        // 6 quick color dots
        let dot_box = sc(22, scale);
        let dot_y = (bar_h - dot_box) / 2;
        let dot_gap = sc(3, scale);
        for (idx, &color) in QUICK_COLORS.iter().enumerate() {
            buttons.push(ToolbarButton {
                rect: RECT {
                    left: x,
                    top: dot_y,
                    right: x + dot_box,
                    bottom: dot_y + dot_box,
                },
                hit: ToolbarHit::Color(color),
                label: "",
            });
            x += dot_box;
            if idx + 1 < QUICK_COLORS.len() {
                x += dot_gap;
            }
        }

        // Size toggle (`小/中/大`)
        x += sc(6, scale);
        let size_w = sc(30, scale);
        buttons.push(ToolbarButton {
            rect: RECT {
                left: x,
                top: btn_y,
                right: x + size_w,
                bottom: btn_y + btn_h,
            },
            hit: ToolbarHit::SizeToggle,
            label: "中",
        });
        x += size_w;

        // Divider 2
        x += sc(8, scale);
        let div2_x = x;
        x += sc(9, scale);

        // Action buttons: 撤销, 清空, 穿透 (Alt+T), 退出 (Esc)
        let actions: [(&str, ToolbarHit, i32); 4] = [
            ("撤销", ToolbarHit::Undo, 42),
            ("清空", ToolbarHit::Clear, 42),
            ("穿透 (Alt+T)", ToolbarHit::ToggleClickThrough, 96),
            ("退出 (Esc)", ToolbarHit::Exit, 76),
        ];
        for (idx, &(label, hit, logical_w)) in actions.iter().enumerate() {
            let w = sc(logical_w, scale);
            buttons.push(ToolbarButton {
                rect: RECT {
                    left: x,
                    top: btn_y,
                    right: x + w,
                    bottom: btn_y + btn_h,
                },
                hit,
                label,
            });
            x += w;
            if idx + 1 < actions.len() {
                x += gap;
            }
        }

        let total_w = x + sc(10, scale);
        ToolbarLayout {
            width: total_w,
            height: bar_h,
            grip_rect,
            dividers_x: [div1_x, div2_x],
            buttons,
        }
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

    struct CanvasState {
        hwnd_canvas: HWND,
        hwnd_toolbar: HWND,
        width: i32,
        height: i32,
        dpi_scale: f32,
        mem_dc: HDC,
        hbm: HBITMAP,
        bits_ptr: *mut u8,
        font_ui: HFONT,
        font_bold: HFONT,
        active_tool: AnnotationTool,
        style: AnnotationStyle,
        annotations: AnnotationStack,
        draft_annotation: Option<Annotation>,
        text_draft: Option<TextDraft>,
        drawing: bool,
        click_through: bool,
        hotkey_registered: bool,
        toolbar_layout: ToolbarLayout,
        toolbar_hovered: ToolbarHit,
        closing: bool,
    }

    impl CanvasState {
        fn free_gdi(&mut self) {
            unsafe {
                if !self.font_ui.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.font_ui.0));
                    self.font_ui = HFONT::default();
                }
                if !self.font_bold.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.font_bold.0));
                    self.font_bold = HFONT::default();
                }
                if !self.hbm.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.hbm.0));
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

        fn cycle_stroke_size(&mut self) {
            let next = match self.style.size {
                StrokeSize::Small => StrokeSize::Medium,
                StrokeSize::Medium => StrokeSize::Large,
                StrokeSize::Large => StrokeSize::Small,
            };
            self.style.set_size(next);
            if let Some(td) = self.text_draft.as_mut() {
                td.font_size = next.font_size();
            }
        }

        fn set_color(&mut self, color: u32) {
            self.style.set_color(color);
            if let Some(td) = self.text_draft.as_mut() {
                td.color = color;
            }
        }

        fn paint_canvas_backbuffer(&mut self) {
            if self.bits_ptr.is_null() || self.width <= 0 || self.height <= 0 {
                return;
            }
            let pixel_count = (self.width as usize) * (self.height as usize);
            let byte_len = pixel_count * 4;

            // Fill offscreen 32-bit BGRA DIB with transparent color-key sentinel (1, 1, 1, A=0).
            unsafe {
                let u32_buf = std::slice::from_raw_parts_mut(self.bits_ptr as *mut u32, pixel_count);
                u32_buf.fill(BG_PIXEL_U32);
            }

            let bgra = unsafe { std::slice::from_raw_parts_mut(self.bits_ptr, byte_len) };
            let w = self.width as u32;
            let h = self.height as u32;

            if !self.annotations.is_empty() {
                composite_annotations_bgra(bgra, w, h, self.annotations.items(), 0, 0, None);
            }

            if let Some(draft) = self.draft_annotation.as_ref() {
                composite_annotations_bgra(bgra, w, h, std::slice::from_ref(draft), 0, 0, None);
            }

            if let Some(td) = self.text_draft.as_ref() {
                let preview = Annotation::Text {
                    x: td.x,
                    y: td.y,
                    text: format!("{}|", td.text),
                    color: td.color,
                    font_size: td.font_size,
                };
                composite_annotations_bgra(bgra, w, h, std::slice::from_ref(&preview), 0, 0, None);
            }

            // Clamp any drawn pixel (A == 255) that equals the (1, 1, 1) color key to (2, 2, 2)
            // so strokes and text are 100% opaque and never punch transparent holes.
            unsafe {
                let u32_buf = std::slice::from_raw_parts_mut(self.bits_ptr as *mut u32, pixel_count);
                for px in u32_buf.iter_mut() {
                    if *px == DRAWN_COLORKEY_U32 {
                        *px = DRAWN_CLAMPED_U32;
                    }
                }
            }
        }

        fn invalidate_canvas(&self) {
            if !self.hwnd_canvas.is_invalid() {
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd_canvas), None, false);
                }
            }
        }

        fn invalidate_toolbar(&self) {
            if !self.hwnd_toolbar.is_invalid() {
                unsafe {
                    let _ = InvalidateRect(Some(self.hwnd_toolbar), None, false);
                }
            }
        }

        fn invalidate_both(&self) {
            self.invalidate_canvas();
            self.invalidate_toolbar();
        }

        fn set_click_through(&mut self, enable: bool) {
            if self.click_through == enable {
                return;
            }
            self.click_through = enable;

            if enable {
                self.commit_text_draft();
                if self.drawing {
                    self.drawing = false;
                    self.draft_annotation = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }

            if !self.hwnd_canvas.is_invalid() {
                unsafe {
                    let ex = GetWindowLongW(self.hwnd_canvas, GWL_EXSTYLE);
                    let new_ex = if enable {
                        ex | (WS_EX_TRANSPARENT.0 as i32)
                    } else {
                        ex & !(WS_EX_TRANSPARENT.0 as i32)
                    };
                    let _ = SetWindowLongW(self.hwnd_canvas, GWL_EXSTYLE, new_ex);
                    let _ = SetWindowPos(
                        self.hwnd_canvas,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }

            if !self.hwnd_toolbar.is_invalid() {
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd_toolbar,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }

            if !enable && !self.hwnd_canvas.is_invalid() {
                unsafe {
                    let _ = SetForegroundWindow(self.hwnd_canvas);
                    let _ = SetFocus(Some(self.hwnd_canvas));
                }
            }

            self.invalidate_both();
        }

        fn toggle_click_through(&mut self) {
            let next = !self.click_through;
            self.set_click_through(next);
        }

        fn request_exit(&mut self) {
            if self.closing {
                return;
            }
            self.closing = true;
            if self.hotkey_registered && !self.hwnd_toolbar.is_invalid() {
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd_toolbar), HK_ID_CLICK_THROUGH);
                }
                self.hotkey_registered = false;
            }
            let tb = self.hwnd_toolbar;
            let cv = self.hwnd_canvas;
            self.hwnd_toolbar = HWND::default();
            self.hwnd_canvas = HWND::default();
            unsafe {
                if !tb.is_invalid() {
                    let _ = DestroyWindow(tb);
                }
                if !cv.is_invalid() {
                    let _ = DestroyWindow(cv);
                }
                PostQuitMessage(0);
            }
        }
    }

    thread_local! {
        static CANVAS_STATE: RefCell<Option<CanvasState>> = const { RefCell::new(None) };
    }

    fn create_ui_font(height: i32, weight: i32) -> HFONT {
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

    pub fn run_global_canvas_win() {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };

            let cross_cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
            let wc_canvas = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(canvas_wnd_proc),
                hInstance: hinst.into(),
                hCursor: cross_cursor,
                lpszClassName: CANVAS_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc_canvas);

            let arrow_cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc_toolbar = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(toolbar_wnd_proc),
                hInstance: hinst.into(),
                hCursor: arrow_cursor,
                lpszClassName: TOOLBAR_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc_toolbar);

            // Full virtual desktop bounds across all monitors
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let mut vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let mut vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 {
                vw = GetSystemMetrics(SM_CXSCREEN).max(640);
                vh = GetSystemMetrics(SM_CYSCREEN).max(480);
            }

            // Create offscreen 32-bit top-down DIB for the full virtual desktop canvas
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: vw,
                    biHeight: -vh, // top-down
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
                return;
            };
            SelectObject(mem_dc, HGDIOBJ(hbm.0));
            ReleaseDC(None, screen_dc);

            let dpi_scale = detect_dpi_scale();
            let toolbar_layout = build_toolbar_layout(dpi_scale);
            let font_ui = create_ui_font(-sc(12, dpi_scale), FW_MEDIUM.0 as i32);
            let font_bold = create_ui_font(-sc(12, dpi_scale), FW_SEMIBOLD.0 as i32);

            let mut state = CanvasState {
                hwnd_canvas: HWND::default(),
                hwnd_toolbar: HWND::default(),
                width: vw,
                height: vh,
                dpi_scale,
                mem_dc,
                hbm,
                bits_ptr: bits as *mut u8,
                font_ui,
                font_bold,
                active_tool: AnnotationTool::Pen,
                style: AnnotationStyle::default(),
                annotations: AnnotationStack::new(),
                draft_annotation: None,
                text_draft: None,
                drawing: false,
                click_through: false,
                hotkey_registered: false,
                toolbar_layout,
                toolbar_hovered: ToolbarHit::None,
                closing: false,
            };
            state.paint_canvas_backbuffer();

            let bar_w = state.toolbar_layout.width;
            let bar_h = state.toolbar_layout.height;

            CANVAS_STATE.with(|slot| *slot.borrow_mut() = Some(state));

            // Window 1: Full virtual desktop transparent layered canvas
            let Ok(hwnd_canvas) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                CANVAS_CLASS_NAME,
                w!("SuperLauncher Global Canvas"),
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
                CANVAS_STATE.with(|slot| {
                    if let Some(mut st) = slot.borrow_mut().take() {
                        st.free_gdi();
                    }
                });
                return;
            };
            let _ = SetLayeredWindowAttributes(hwnd_canvas, COLORKEY_CR, 255, LWA_COLORKEY);

            // Window 2: Compact HiDPI-scaled floating control toolbar at top-center of primary monitor
            let primary_w = GetSystemMetrics(SM_CXSCREEN).max(640);
            let bar_x = ((primary_w - bar_w) / 2).max(0);
            let bar_y = sc(18, dpi_scale);

            let Ok(hwnd_toolbar) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                TOOLBAR_CLASS_NAME,
                w!("SuperLauncher Global Canvas Toolbar"),
                WS_POPUP,
                bar_x,
                bar_y,
                bar_w,
                bar_h,
                Some(hwnd_canvas),
                None,
                Some(hinst.into()),
                None,
            ) else {
                let _ = DestroyWindow(hwnd_canvas);
                CANVAS_STATE.with(|slot| {
                    if let Some(mut st) = slot.borrow_mut().take() {
                        st.free_gdi();
                    }
                });
                return;
            };

            // Windows 11 dark mode & rounded corners on the floating toolbar
            let dark_mode: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd_toolbar,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_mode as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd_toolbar,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const _ as *const c_void,
                std::mem::size_of_val(&corner_pref) as u32,
            );

            // Register global Alt+T hotkey so presentation click-through can be toggled even while
            // another application underneath has keyboard focus.
            let hk_ok = RegisterHotKey(
                Some(hwnd_toolbar),
                HK_ID_CLICK_THROUGH,
                MOD_ALT_NOREPEAT,
                b'T' as u32,
            )
            .is_ok();

            CANVAS_STATE.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    st.hwnd_canvas = hwnd_canvas;
                    st.hwnd_toolbar = hwnd_toolbar;
                    st.hotkey_registered = hk_ok;
                }
            });

            // Drain any stale WM_QUIT left on this thread before entering the modal loop.
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}

            let _ = ShowWindow(hwnd_canvas, SW_SHOW);
            let _ = ShowWindow(hwnd_toolbar, SW_SHOW);
            let _ = SetForegroundWindow(hwnd_canvas);
            let _ = SetFocus(Some(hwnd_canvas));

            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Clean up windows, hotkeys, and GDI resources
            CANVAS_STATE.with(|slot| {
                if let Some(mut st) = slot.borrow_mut().take() {
                    if st.hotkey_registered && !st.hwnd_toolbar.is_invalid() {
                        let _ = UnregisterHotKey(Some(st.hwnd_toolbar), HK_ID_CLICK_THROUGH);
                    }
                    if !st.hwnd_toolbar.is_invalid() {
                        let _ = DestroyWindow(st.hwnd_toolbar);
                    }
                    if !st.hwnd_canvas.is_invalid() {
                        let _ = DestroyWindow(st.hwnd_canvas);
                    }
                    st.free_gdi();
                }
            });

            // Drain any trailing WM_QUIT so the calling thread's outer message loop stays healthy.
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
        }
    }

    fn handle_common_keydown(vk: u16) -> bool {
        let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift_down = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        let alt_down = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };

        CANVAS_STATE.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(st) = borrow.as_mut() else {
                return false;
            };

            if alt_down && vk == b'T' as u16 {
                st.toggle_click_through();
                return true;
            }

            if vk == VK_ESCAPE.0 {
                if st.text_draft.is_some() {
                    st.text_draft = None;
                    st.invalidate_canvas();
                    return true;
                }
                st.request_exit();
                return true;
            }

            // Shift+Enter inserts a newline inside an active multi-line text draft
            if vk == VK_RETURN.0 && shift_down && st.text_draft.is_some() {
                if let Some(td) = st.text_draft.as_mut() {
                    td.text.push('\n');
                }
                st.invalidate_canvas();
                return true;
            }

            if ctrl_down && !alt_down {
                if vk == b'Z' as u16 {
                    st.commit_text_draft();
                    if shift_down {
                        if st.annotations.redo().is_some() {
                            st.invalidate_both();
                        }
                    } else if st.annotations.undo().is_some() {
                        st.invalidate_both();
                    }
                    return true;
                }
                if vk == b'Y' as u16 {
                    st.commit_text_draft();
                    if st.annotations.redo().is_some() {
                        st.invalidate_both();
                    }
                    return true;
                }
            }

            // Press `C` (when not typing text) to clear all annotations
            if !ctrl_down && !alt_down && st.text_draft.is_none() && vk == b'C' as u16 {
                if !st.annotations.is_empty() || st.draft_annotation.is_some() {
                    st.annotations.clear();
                    st.draft_annotation = None;
                    st.drawing = false;
                    st.invalidate_both();
                }
                return true;
            }

            false
        })
    }

    unsafe extern "system" fn canvas_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),

            WM_SETCURSOR => {
                let cursor_id = CANVAS_STATE.with(|slot| {
                    let borrow = slot.borrow();
                    let Some(st) = borrow.as_ref() else {
                        return IDC_CROSS;
                    };
                    match st.active_tool {
                        AnnotationTool::Text => IDC_IBEAM,
                        AnnotationTool::StepBadge => IDC_HAND,
                        _ => IDC_CROSS,
                    }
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
                    CANVAS_STATE.with(|slot| {
                        if let Some(st) = slot.borrow_mut().as_mut() {
                            st.paint_canvas_backbuffer();
                            let _ = BitBlt(
                                hdc,
                                0,
                                0,
                                st.width,
                                st.height,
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

            WM_LBUTTONDOWN => {
                let (x, y) = unpack_lparam(lparam);
                CANVAS_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    if st.click_through {
                        return;
                    }

                    // Always keep focus on the canvas so keyboard shortcuts & WM_CHAR work.
                    unsafe {
                        let _ = SetFocus(Some(hwnd));
                    }

                    if st.active_tool == AnnotationTool::Text {
                        st.commit_text_draft();
                        st.text_draft = Some(TextDraft {
                            x,
                            y,
                            text: String::new(),
                            color: st.style.color,
                            font_size: st.style.size.font_size(),
                            pending_high_surrogate: None,
                        });
                        st.invalidate_both();
                        return;
                    }

                    st.commit_text_draft();

                    if st.active_tool == AnnotationTool::StepBadge {
                        let number = st.annotations.next_step_number();
                        st.annotations.push(Annotation::StepBadge {
                            x,
                            y,
                            number,
                            radius: st.style.size.badge_radius(),
                            bg_color: st.style.color,
                        });
                        st.invalidate_both();
                        return;
                    }

                    let color = st.style.color;
                    let thickness = st.style.size.stroke_thickness();
                    let draft = match st.active_tool {
                        AnnotationTool::Pen => Some(Annotation::Pen {
                            points: vec![(x, y)],
                            color,
                            thickness,
                        }),
                        AnnotationTool::Highlighter => Some(Annotation::Highlighter {
                            points: vec![(x, y)],
                            color,
                            thickness: st.style.size.highlighter_thickness(),
                            alpha: DEFAULT_HIGHLIGHTER_ALPHA,
                        }),
                        AnnotationTool::Arrow => Some(Annotation::Arrow {
                            x0: x,
                            y0: y,
                            x1: x,
                            y1: y,
                            color,
                            thickness,
                        }),
                        AnnotationTool::Line => Some(Annotation::Line {
                            x0: x,
                            y0: y,
                            x1: x,
                            y1: y,
                            color,
                            thickness,
                            dashed: false,
                        }),
                        AnnotationTool::Rect => Some(Annotation::Rect {
                            x0: x,
                            y0: y,
                            x1: x,
                            y1: y,
                            color,
                            thickness,
                            filled: false,
                            dashed: false,
                            corner_radius: 0,
                        }),
                        AnnotationTool::Ellipse => Some(Annotation::Ellipse {
                            x0: x,
                            y0: y,
                            x1: x,
                            y1: y,
                            color,
                            thickness,
                            filled: false,
                            dashed: false,
                        }),
                        _ => None,
                    };

                    if let Some(d) = draft {
                        st.draft_annotation = Some(d);
                        st.drawing = true;
                        unsafe {
                            SetCapture(hwnd);
                        }
                        st.invalidate_canvas();
                    }
                });
                LRESULT(0)
            }

            WM_MOUSEMOVE => {
                let (x, y) = unpack_lparam(lparam);
                let mut repaint = false;
                CANVAS_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    if !st.drawing {
                        return;
                    }
                    if let Some(draft) = st.draft_annotation.as_mut() {
                        match draft {
                            Annotation::Pen { points, .. }
                            | Annotation::Highlighter { points, .. } => {
                                if points.last() != Some(&(x, y)) {
                                    points.push((x, y));
                                    repaint = true;
                                }
                            }
                            Annotation::Arrow { x1, y1, .. }
                            | Annotation::Line { x1, y1, .. }
                            | Annotation::Rect { x1, y1, .. }
                            | Annotation::Ellipse { x1, y1, .. } => {
                                if *x1 != x || *y1 != y {
                                    *x1 = x;
                                    *y1 = y;
                                    repaint = true;
                                }
                            }
                            _ => {}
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

            WM_LBUTTONUP => {
                CANVAS_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    if !st.drawing {
                        return;
                    }
                    st.drawing = false;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if let Some(draft) = st.draft_annotation.take() {
                        st.annotations.push(draft);
                    }
                    st.invalidate_both();
                });
                LRESULT(0)
            }

            WM_RBUTTONDOWN => {
                CANVAS_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    if st.text_draft.is_some() {
                        st.commit_text_draft();
                        st.invalidate_both();
                    } else if st.drawing {
                        st.drawing = false;
                        st.draft_annotation = None;
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                        st.invalidate_canvas();
                    }
                });
                LRESULT(0)
            }

            WM_CHAR => {
                let code_unit = wparam.0 as u16;
                let changed = CANVAS_STATE.with(|slot| {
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
                                st.invalidate_toolbar();
                                true
                            }
                        }
                        0x1B => {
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

            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam.0 as u16;
                if handle_common_keydown(vk) {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_DESTROY => {
                CANVAS_STATE.with(|slot| {
                    if let Some(st) = slot.borrow_mut().as_mut() {
                        if !st.closing {
                            st.closing = true;
                            unsafe {
                                PostQuitMessage(0);
                            }
                        }
                    }
                });
                LRESULT(0)
            }

            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn hit_test_toolbar(layout: &ToolbarLayout, x: i32, y: i32) -> ToolbarHit {
        if point_in_rect(layout.grip_rect, x, y) {
            return ToolbarHit::DragGrip;
        }
        for btn in &layout.buttons {
            if point_in_rect(btn.rect, x, y) {
                return btn.hit;
            }
        }
        ToolbarHit::None
    }

    fn paint_toolbar(hwnd: HWND, hdc: HDC, st: &CanvasState) {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let cw = (rc.right - rc.left).max(1);
            let ch = (rc.bottom - rc.top).max(1);
            let s = st.dpi_scale;

            let mem_dc = CreateCompatibleDC(Some(hdc));
            let mem_bm = CreateCompatibleBitmap(hdc, cw, ch);
            let old_bm = SelectObject(mem_dc, HGDIOBJ(mem_bm.0));

            // 1. Background `#1C1F26` + subtle 1px border `#2E3543`
            let bg_brush = CreateSolidBrush(COL_BAR_BG);
            FillRect(mem_dc, &rc, bg_brush);
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));

            let border_pen = CreatePen(PS_SOLID, 1, COL_BAR_BORDER);
            let null_brush = CreateSolidBrush(COL_BAR_BG);
            let old_pen = SelectObject(mem_dc, HGDIOBJ(border_pen.0));
            let old_br = SelectObject(mem_dc, HGDIOBJ(null_brush.0));
            let corner = sc(10, s);
            let _ = RoundRect(mem_dc, 0, 0, cw, ch, corner, corner);
            SelectObject(mem_dc, old_pen);
            SelectObject(mem_dc, old_br);
            let _ = DeleteObject(HGDIOBJ(border_pen.0));
            let _ = DeleteObject(HGDIOBJ(null_brush.0));

            // 2. Left-edge drag grip (2×3 dots)
            let grip = st.toolbar_layout.grip_rect;
            let grip_brush = CreateSolidBrush(COL_GRIP_DOT);
            let grip_pen = CreatePen(PS_SOLID, 1, COL_GRIP_DOT);
            let old_p = SelectObject(mem_dc, HGDIOBJ(grip_pen.0));
            let old_b = SelectObject(mem_dc, HGDIOBJ(grip_brush.0));
            let dot_d = sc(3, s).max(2);
            let gx_mid = (grip.left + grip.right) / 2;
            let gy_mid = (grip.top + grip.bottom) / 2;
            let col_off = sc(3, s).max(2);
            let row_step = sc(5, s).max(4);
            for dx in [-col_off, col_off] {
                for dy in [-row_step, 0, row_step] {
                    let cx = gx_mid + dx;
                    let cy = gy_mid + dy;
                    let _ = Ellipse(
                        mem_dc,
                        cx - dot_d / 2,
                        cy - dot_d / 2,
                        cx - dot_d / 2 + dot_d,
                        cy - dot_d / 2 + dot_d,
                    );
                }
            }
            SelectObject(mem_dc, old_p);
            SelectObject(mem_dc, old_b);
            let _ = DeleteObject(HGDIOBJ(grip_pen.0));
            let _ = DeleteObject(HGDIOBJ(grip_brush.0));

            // 3. Vertical dividers
            let div_pen = CreatePen(PS_SOLID, 1, COL_DIVIDER);
            let old_p = SelectObject(mem_dc, HGDIOBJ(div_pen.0));
            let div_pad = sc(10, s);
            for &dx in &st.toolbar_layout.dividers_x {
                let _ = MoveToEx(mem_dc, dx, div_pad, None);
                let _ = LineTo(mem_dc, dx, ch - div_pad);
            }
            SelectObject(mem_dc, old_p);
            let _ = DeleteObject(HGDIOBJ(div_pen.0));

            // 4. Buttons & color dots
            SetBkMode(mem_dc, TRANSPARENT);
            let btn_radius = sc(6, s);

            for btn in &st.toolbar_layout.buttons {
                let hovered = st.toolbar_hovered == btn.hit;
                match btn.hit {
                    ToolbarHit::Color(hex) => {
                        let selected = st.style.color == hex;
                        let cx = (btn.rect.left + btn.rect.right) / 2;
                        let cy = (btn.rect.top + btn.rect.bottom) / 2;
                        let outer_r = sc(9, s);
                        let inner_r = if selected { sc(6, s) } else { sc(7, s) };

                        if selected || hovered {
                            let ring_col = if selected { COL_WHITE } else { COL_DIVIDER };
                            let r_pen = CreatePen(PS_SOLID, sc(2, s).max(1), ring_col);
                            let r_br = CreateSolidBrush(COL_BAR_BG);
                            let op = SelectObject(mem_dc, HGDIOBJ(r_pen.0));
                            let ob = SelectObject(mem_dc, HGDIOBJ(r_br.0));
                            let _ = Ellipse(
                                mem_dc,
                                cx - outer_r,
                                cy - outer_r,
                                cx + outer_r,
                                cy + outer_r,
                            );
                            SelectObject(mem_dc, op);
                            SelectObject(mem_dc, ob);
                            let _ = DeleteObject(HGDIOBJ(r_pen.0));
                            let _ = DeleteObject(HGDIOBJ(r_br.0));
                        }

                        let dot_cr = hex_to_cr(hex);
                        let d_pen = CreatePen(PS_SOLID, 1, dot_cr);
                        let d_br = CreateSolidBrush(dot_cr);
                        let op = SelectObject(mem_dc, HGDIOBJ(d_pen.0));
                        let ob = SelectObject(mem_dc, HGDIOBJ(d_br.0));
                        let _ = Ellipse(
                            mem_dc,
                            cx - inner_r,
                            cy - inner_r,
                            cx + inner_r,
                            cy + inner_r,
                        );
                        SelectObject(mem_dc, op);
                        SelectObject(mem_dc, ob);
                        let _ = DeleteObject(HGDIOBJ(d_pen.0));
                        let _ = DeleteObject(HGDIOBJ(d_br.0));
                    }

                    ToolbarHit::Tool(tool) => {
                        let active = st.active_tool == tool;
                        let (bg, border, fg, font) = if active {
                            (COL_ACCENT_BLUE, COL_ACCENT_BLUE, COL_WHITE, st.font_bold)
                        } else if hovered {
                            (COL_BTN_HOVER, COL_BAR_BORDER, COL_TEXT_PRIMARY, st.font_ui)
                        } else {
                            (COL_BAR_BG, COL_BAR_BG, COL_TEXT_IDLE, st.font_ui)
                        };
                        draw_pill_button(
                            mem_dc, btn.rect, bg, border, btn.label, fg, font, btn_radius,
                        );
                    }

                    ToolbarHit::SizeToggle => {
                        let label = match st.style.size {
                            StrokeSize::Small => "小",
                            StrokeSize::Medium => "中",
                            StrokeSize::Large => "大",
                        };
                        let bg = if hovered { COL_BTN_HOVER } else { COL_BTN_IDLE };
                        draw_pill_button(
                            mem_dc,
                            btn.rect,
                            bg,
                            COL_BAR_BORDER,
                            label,
                            COL_TEXT_PRIMARY,
                            st.font_bold,
                            btn_radius,
                        );
                    }

                    ToolbarHit::Undo => {
                        let enabled = st.annotations.can_undo();
                        let (bg, fg) = if !enabled {
                            (COL_BAR_BG, COL_TEXT_DISABLED)
                        } else if hovered {
                            (COL_BTN_HOVER, COL_TEXT_PRIMARY)
                        } else {
                            (COL_BAR_BG, COL_TEXT_IDLE)
                        };
                        draw_pill_button(
                            mem_dc, btn.rect, bg, bg, btn.label, fg, st.font_ui, btn_radius,
                        );
                    }

                    ToolbarHit::Clear => {
                        let enabled = !st.annotations.is_empty() || st.text_draft.is_some();
                        let (bg, fg) = if !enabled {
                            (COL_BAR_BG, COL_TEXT_DISABLED)
                        } else if hovered {
                            (COL_BTN_HOVER, COL_TEXT_PRIMARY)
                        } else {
                            (COL_BAR_BG, COL_TEXT_IDLE)
                        };
                        draw_pill_button(
                            mem_dc, btn.rect, bg, bg, btn.label, fg, st.font_ui, btn_radius,
                        );
                    }

                    ToolbarHit::ToggleClickThrough => {
                        let (bg, border, fg, font) = if st.click_through {
                            // Vibrant cyan active pill when click-through presentation mode is ON
                            (
                                COL_CYAN_PILL_BG,
                                COL_CYAN_PILL_BORDER,
                                COL_CYAN_PILL_TEXT,
                                st.font_bold,
                            )
                        } else if hovered {
                            (COL_BTN_HOVER, COL_BAR_BORDER, COL_TEXT_PRIMARY, st.font_ui)
                        } else {
                            (COL_BTN_IDLE, COL_BAR_BORDER, COL_TEXT_IDLE, st.font_ui)
                        };
                        draw_pill_button(
                            mem_dc, btn.rect, bg, border, btn.label, fg, font, btn_radius,
                        );
                    }

                    ToolbarHit::Exit => {
                        let (bg, border, fg) = if hovered {
                            (COL_EXIT_HOVER_BG, COL_EXIT_HOVER_BORDER, COL_WHITE)
                        } else {
                            (COL_BTN_IDLE, COL_BAR_BORDER, COL_TEXT_IDLE)
                        };
                        draw_pill_button(
                            mem_dc,
                            btn.rect,
                            bg,
                            border,
                            btn.label,
                            fg,
                            st.font_ui,
                            btn_radius,
                        );
                    }

                    ToolbarHit::None | ToolbarHit::DragGrip => {}
                }
            }

            let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bm);
            let _ = DeleteObject(HGDIOBJ(mem_bm.0));
            let _ = DeleteDC(mem_dc);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pill_button(
        hdc: HDC,
        rc: RECT,
        bg: COLORREF,
        border: COLORREF,
        text: &str,
        fg: COLORREF,
        font: HFONT,
        radius: i32,
    ) {
        unsafe {
            let pen = CreatePen(PS_SOLID, 1, border);
            let brush = CreateSolidBrush(bg);
            let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
            let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_p);
            SelectObject(hdc, old_b);
            let _ = DeleteObject(HGDIOBJ(pen.0));
            let _ = DeleteObject(HGDIOBJ(brush.0));

            let old_f = SelectObject(hdc, HGDIOBJ(font.0));
            SetTextColor(hdc, fg);
            let mut wide = to_wide_null(text);
            let wide_len = wide.len().saturating_sub(1);
            let mut draw_rc = rc;
            let _ = DrawTextW(
                hdc,
                &mut wide[..wide_len],
                &mut draw_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old_f);
        }
    }

    unsafe extern "system" fn toolbar_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),

            WM_SETCURSOR => {
                let hovered = CANVAS_STATE.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|st| st.toolbar_hovered)
                        .unwrap_or(ToolbarHit::None)
                });
                let cursor_id = match hovered {
                    ToolbarHit::DragGrip | ToolbarHit::None => IDC_SIZEALL,
                    _ => IDC_HAND,
                };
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
                    CANVAS_STATE.with(|slot| {
                        if let Some(st) = slot.borrow().as_ref() {
                            paint_toolbar(hwnd, hdc, st);
                        }
                    });
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }

            WM_MOUSEMOVE => {
                let (x, y) = unpack_lparam(lparam);
                let changed = CANVAS_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return false;
                    };
                    let hit = hit_test_toolbar(&st.toolbar_layout, x, y);
                    if hit != st.toolbar_hovered {
                        st.toolbar_hovered = hit;
                        true
                    } else {
                        false
                    }
                });
                if changed {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONDOWN => {
                let (x, y) = unpack_lparam(lparam);
                let hit = CANVAS_STATE.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|st| hit_test_toolbar(&st.toolbar_layout, x, y))
                        .unwrap_or(ToolbarHit::None)
                });

                // Drag toolbar by left-edge handle or any empty bar space
                if matches!(hit, ToolbarHit::DragGrip | ToolbarHit::None) {
                    unsafe {
                        let _ = ReleaseCapture();
                        let _ = SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            Some(WPARAM(HTCAPTION)),
                            Some(LPARAM(0)),
                        );
                    }
                    return LRESULT(0);
                }

                CANVAS_STATE.with(|slot| {
                    let mut borrow = slot.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };

                    match hit {
                        ToolbarHit::Tool(tool) => {
                            st.commit_text_draft();
                            st.active_tool = tool;
                            if st.click_through {
                                // Selecting a drawing tool while in click-through resumes drawing
                                st.set_click_through(false);
                            } else {
                                st.invalidate_both();
                            }
                        }
                        ToolbarHit::Color(hex) => {
                            st.set_color(hex);
                            st.invalidate_both();
                        }
                        ToolbarHit::SizeToggle => {
                            st.cycle_stroke_size();
                            st.invalidate_both();
                        }
                        ToolbarHit::Undo => {
                            st.commit_text_draft();
                            if st.annotations.undo().is_some() {
                                st.invalidate_both();
                            }
                        }
                        ToolbarHit::Clear => {
                            st.text_draft = None;
                            st.draft_annotation = None;
                            st.drawing = false;
                            st.annotations.clear();
                            st.invalidate_both();
                        }
                        ToolbarHit::ToggleClickThrough => {
                            st.toggle_click_through();
                        }
                        ToolbarHit::Exit => {
                            st.request_exit();
                        }
                        ToolbarHit::DragGrip | ToolbarHit::None => {}
                    }
                });
                LRESULT(0)
            }

            WM_HOTKEY => {
                if wparam.0 as i32 == HK_ID_CLICK_THROUGH {
                    CANVAS_STATE.with(|slot| {
                        if let Some(st) = slot.borrow_mut().as_mut() {
                            st.toggle_click_through();
                        }
                    });
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam.0 as u16;
                if handle_common_keydown(vk) {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_DESTROY => {
                CANVAS_STATE.with(|slot| {
                    if let Some(st) = slot.borrow_mut().as_mut() {
                        if !st.closing {
                            st.closing = true;
                            unsafe {
                                PostQuitMessage(0);
                            }
                        }
                    }
                });
                LRESULT(0)
            }

            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
