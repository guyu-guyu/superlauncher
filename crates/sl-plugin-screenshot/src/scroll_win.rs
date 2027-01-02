//! Pure-Rust vertical image stitcher and native Win32 Scrolling Capture HUD
//! (`04 · 滚动长截图实时拼接面板`).
//!
//! Creates two lightweight topmost Win32 tool windows on the calling thread:
//! 1. **Target Frame Overlay** (`WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED |
//!    WS_EX_TRANSPARENT`): draws a 3px `#4F8CFF` glowing frame around the capture region
//!    with a magenta `LWA_COLORKEY` transparent interior so mouse wheel events pass
//!    straight through to the underlying scrollable application.
//! 2. **Live Stitch Preview Sidebar** (`296 × 510` logical px, DPI-scaled, `#1C1F26` dark
//!    card with `#2E3543` border and Win11 rounded corners): mode toggle (`自动滚动` /
//!    `手动滚轮`), live `HALFTONE` thumbnail preview of the stitched long image, pixel
//!    dimensions, status line, and `暂停 / 继续`, `完成编辑`, `取消` buttons.

use crate::capture::ScreenRect;

/// Maximum vertical height (in pixels) allowed for a stitched scrolling capture.
pub const MAX_STITCH_HEIGHT: u32 = 16_384;

/// Mean absolute per-channel difference threshold below which two frames are considered identical.
const DUPLICATE_DIFF_THRESHOLD: f32 = 2.5;
/// Mean absolute per-channel difference threshold below which a template strip match is accepted.
const MATCH_DIFF_THRESHOLD: f32 = 12.0;
/// Horizontal pixel subsampling stride for fast template matching.
const SAMPLE_X_STRIDE: usize = 4;

/// Result of attempting to append a newly captured viewport frame to a [`ScrollStitcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchOutcome {
    /// Overlap was found and `added_rows` newly revealed bottom rows were appended.
    Appended { added_rows: u32 },
    /// The incoming frame was virtually identical to the current bottom viewport (or scrolled up).
    Duplicate,
    /// No strong overlap was found (e.g. user scrolled > 1 page); frame was appended cleanly.
    NoOverlapAppended { added_rows: u32 },
    /// The stitched image has already reached [`MAX_STITCH_HEIGHT`].
    MaxHeightReached,
}

/// Pure-Rust incremental vertical RGBA8 image stitcher.
pub struct ScrollStitcher {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    frame_count: usize,
}

impl ScrollStitcher {
    /// Initialize the stitcher with the first captured viewport frame (`RGBA8`, top-down).
    pub fn new(width: u32, height: u32, mut first_frame_rgba: Vec<u8>) -> Self {
        let clamped_h = height.min(MAX_STITCH_HEIGHT);
        let expected_len = (width as usize)
            .saturating_mul(clamped_h as usize)
            .saturating_mul(4);
        if first_frame_rgba.len() > expected_len {
            first_frame_rgba.truncate(expected_len);
        } else if first_frame_rgba.len() < expected_len {
            first_frame_rgba.resize(expected_len, 255);
        }
        Self {
            width,
            height: clamped_h,
            rgba: first_frame_rgba,
            frame_count: if width > 0 && clamped_h > 0 { 1 } else { 0 },
        }
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    #[inline]
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Consume the stitcher and return `(width, height, rgba)`.
    pub fn into_rgba(self) -> (u32, u32, Vec<u8>) {
        (self.width, self.height, self.rgba)
    }

    /// Compare `frame_rgba` (`self.width × frame_h`, top-down RGBA8) against the bottom of
    /// the current stitched image and append only the newly revealed rows.
    pub fn append_frame(&mut self, frame_rgba: &[u8], frame_h: u32) -> StitchOutcome {
        if self.width == 0 || frame_h == 0 {
            return StitchOutcome::Duplicate;
        }
        let row_bytes = (self.width as usize) * 4;
        let needed_bytes = (frame_h as usize).saturating_mul(row_bytes);
        if frame_rgba.len() < needed_bytes {
            return StitchOutcome::Duplicate;
        }
        if self.height >= MAX_STITCH_HEIGHT {
            return StitchOutcome::MaxHeightReached;
        }

        // 1. Check whether the new frame is virtually identical to the last `frame_h` rows.
        if self.height >= frame_h {
            let prev_start_row = (self.height - frame_h) as usize;
            let dup_diff = mean_band_diff_rgb(
                &self.rgba,
                prev_start_row,
                frame_rgba,
                0,
                self.width as usize,
                frame_h as usize,
            );
            if dup_diff < DUPLICATE_DIFF_THRESHOLD {
                return StitchOutcome::Duplicate;
            }
        }

        // 2. Pick a template strip near the bottom of the current stitched image,
        //    skipping a bottom 8% margin to avoid sticky footers.
        let bottom_margin = ((frame_h as f32) * 0.08).round() as u32;
        let strip_h = 48u32.min(frame_h / 4).max(1);

        let can_match = self.height >= bottom_margin.saturating_add(strip_h)
            && frame_h > bottom_margin.saturating_add(strip_h);

        if can_match {
            let template_end_in_stitched = self.height - bottom_margin;
            let template_start_in_stitched = template_end_in_stitched - strip_h;
            let template_bottom_in_prev = frame_h - bottom_margin;

            let max_y = frame_h - strip_h;
            let mut best_y = 0u32;
            let mut best_diff = f32::MAX;

            for y in 0..=max_y {
                let diff = mean_band_diff_rgb(
                    &self.rgba,
                    template_start_in_stitched as usize,
                    frame_rgba,
                    y as usize,
                    self.width as usize,
                    strip_h as usize,
                );
                if diff < best_diff {
                    best_diff = diff;
                    best_y = y;
                    if best_diff < 0.5 {
                        break;
                    }
                }
            }

            if best_diff < MATCH_DIFF_THRESHOLD {
                let match_bottom_in_new = best_y + strip_h;
                if template_bottom_in_prev > match_bottom_in_new {
                    let scroll_delta = template_bottom_in_prev - match_bottom_in_new;
                    let remaining = MAX_STITCH_HEIGHT - self.height;
                    let added_rows = scroll_delta.min(remaining);
                    if added_rows == 0 {
                        return StitchOutcome::MaxHeightReached;
                    }

                    let src_start_row = (frame_h - scroll_delta) as usize;
                    let src_start_byte = src_start_row * row_bytes;
                    let src_end_byte = src_start_byte + (added_rows as usize) * row_bytes;
                    self.rgba
                        .extend_from_slice(&frame_rgba[src_start_byte..src_end_byte]);
                    self.height += added_rows;
                    self.frame_count += 1;
                    return StitchOutcome::Appended { added_rows };
                } else {
                    // Matched at the same or lower position (no downward scroll).
                    return StitchOutcome::Duplicate;
                }
            }
        }

        // 3. No strong overlap found (e.g. user scrolled > 1 page at once): append cleanly.
        let remaining = MAX_STITCH_HEIGHT - self.height;
        let added_rows = frame_h.min(remaining);
        if added_rows == 0 {
            return StitchOutcome::MaxHeightReached;
        }
        let copy_bytes = (added_rows as usize) * row_bytes;
        self.rgba.extend_from_slice(&frame_rgba[..copy_bytes]);
        self.height += added_rows;
        self.frame_count += 1;
        StitchOutcome::NoOverlapAppended { added_rows }
    }
}

/// Compute mean absolute RGB channel difference between two horizontal bands of height `rows`,
/// subsampling every [`SAMPLE_X_STRIDE`]th pixel horizontally for speed.
fn mean_band_diff_rgb(
    buf_a: &[u8],
    start_row_a: usize,
    buf_b: &[u8],
    start_row_b: usize,
    width: usize,
    rows: usize,
) -> f32 {
    if width == 0 || rows == 0 {
        return 0.0;
    }
    let row_bytes = width * 4;
    let mut total_diff: u64 = 0;
    let mut sample_channels: u64 = 0;

    for r in 0..rows {
        let off_a = (start_row_a + r) * row_bytes;
        let off_b = (start_row_b + r) * row_bytes;
        let mut x = 0;
        while x < width {
            let pa = off_a + x * 4;
            let pb = off_b + x * 4;
            total_diff += buf_a[pa].abs_diff(buf_b[pb]) as u64;
            total_diff += buf_a[pa + 1].abs_diff(buf_b[pb + 1]) as u64;
            total_diff += buf_a[pa + 2].abs_diff(buf_b[pb + 2]) as u64;
            sample_channels += 3;
            x += SAMPLE_X_STRIDE;
        }
    }

    if sample_channels == 0 {
        0.0
    } else {
        (total_diff as f32) / (sample_channels as f32)
    }
}

/// Run the interactive Win32 Scrolling Capture HUD for `region_local` (relative to
/// `(virtual_origin_x, virtual_origin_y)`). Returns `Some((width, height, rgba))` when
/// the user clicks `完成编辑`, or `None` if cancelled (`取消` or `Esc`).
pub fn run_scrolling_capture(
    region_local: ScreenRect,
    virtual_origin_x: i32,
    virtual_origin_y: i32,
) -> Option<(u32, u32, Vec<u8>)> {
    #[cfg(target_os = "windows")]
    {
        win_scroll::run_scrolling_capture_impl(region_local, virtual_origin_x, virtual_origin_y)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (region_local, virtual_origin_x, virtual_origin_y);
        None
    }
}

#[cfg(target_os = "windows")]
mod win_scroll {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr;

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
        CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
        DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
        DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FF_SWISS, FW_MEDIUM, FW_NORMAL,
        FW_SEMIBOLD, FillRect, GetDC, GetDeviceCaps, GetMonitorInfoW, HALFTONE, HDC,
        InvalidateRect, LOGPIXELSY, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SRCCOPY, SelectObject,
        SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchDIBits, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        ReleaseCapture, SendInput, SetCapture, VK_ESCAPE, VK_RETURN, VK_SPACE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, GetSystemMetrics, GetWindowRect, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
        KillTimer, LWA_COLORKEY, LoadCursorW, MSG, RegisterClassW,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW,
        SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetCursorPos,
        SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
        WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{ScrollStitcher, StitchOutcome};
    use crate::capture::ScreenRect;

    const FRAME_CLASS_NAME: PCWSTR = w!("SuperLauncherScrollFrame");
    const SIDEBAR_CLASS_NAME: PCWSTR = w!("SuperLauncherScrollSidebar");

    const BORDER_PX: i32 = 3;
    const BASE_SIDEBAR_W: i32 = 296;
    const BASE_SIDEBAR_H: i32 = 510;
    const BASE_SIDEBAR_GAP: i32 = 16;

    const FONT_UI: PCWSTR = w!("Microsoft YaHei UI");
    const FONT_MONO: PCWSTR = w!("Consolas");

    #[inline]
    fn sc(val: i32, scale: f32) -> i32 {
        ((val as f32) * scale).round() as i32
    }

    fn detect_dpi_scale() -> f32 {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return 1.0;
            }
            let dpi_y = GetDeviceCaps(Some(screen_dc), LOGPIXELSY);
            ReleaseDC(None, screen_dc);
            if dpi_y <= 0 {
                1.0
            } else {
                (dpi_y as f32 / 96.0).clamp(1.0, 2.5)
            }
        }
    }

    const TIMER_TICK_ID: usize = 1;
    const AUTO_SCROLL_INTERVAL_MS: u32 = 420;
    const MANUAL_POLL_INTERVAL_MS: u32 = 280;
    const AUTO_SCROLL_WHEEL_DELTA: i32 = -360;
    const BOTTOM_DUPLICATE_LIMIT: u32 = 4;

    // Color palette (Win32 COLORREF is 0x00BBGGRR)
    const COLORKEY_MAGENTA: COLORREF = COLORREF(0x00FF_00FF);
    const ELECTRIC_BLUE: COLORREF = COLORREF(0x00FF_8C4F); // #4F8CFF
    const ELECTRIC_BLUE_HOVER: COLORREF = COLORREF(0x00FF_A26B); // #6BA2FF
    const CARD_BG: COLORREF = COLORREF(0x0026_1F1C); // #1C1F26
    const CARD_BORDER: COLORREF = COLORREF(0x0043_352E); // #2E3543
    const TRACK_BG: COLORREF = COLORREF(0x001C_1613); // #13161C
    const PREVIEW_BG: COLORREF = COLORREF(0x0018_1311); // #111318
    const BTN_SECONDARY_BG: COLORREF = COLORREF(0x0036_2D27); // #272D36
    const BTN_SECONDARY_HOVER: COLORREF = COLORREF(0x0044_3932); // #323944
    const BTN_CANCEL_HOVER: COLORREF = COLORREF(0x003B_2B45); // subtle red-tinted hover
    const TEXT_PRIMARY: COLORREF = COLORREF(0x00F6_F4F3); // #F3F4F6
    const TEXT_SECONDARY: COLORREF = COLORREF(0x00AF_A39C); // #9CA3AF
    const STATUS_GREEN: COLORREF = COLORREF(0x0099_D334); // #34D399

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SidebarHit {
        None,
        Header,
        ModeAuto,
        ModeManual,
        PauseResume,
        Finish,
        Cancel,
    }

    struct ScrollSession {
        screen_x: i32,
        screen_y: i32,
        region_w: u32,
        region_h: u32,
        scale: f32,
        stitcher: Option<ScrollStitcher>,
        auto_scroll: bool,
        paused: bool,
        reached_bottom: bool,
        dup_streak: u32,
        accepted: bool,
        finished: bool,
        hover: SidebarHit,
        dragging: bool,
        drag_offset_x: i32,
        drag_offset_y: i32,
    }

    thread_local! {
        static SESSION: RefCell<Option<ScrollSession>> = const { RefCell::new(None) };
    }

    fn rect_contains(rc: RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    // Sidebar layout rectangles (scaled dynamically from 296 × 510 logical coordinates)
    fn rect_mode_track(scale: f32) -> RECT {
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        let pad_x = sc(16, scale);
        RECT {
            left: pad_x,
            top: sc(50, scale),
            right: sb_w - pad_x,
            bottom: sc(86, scale),
        }
    }

    fn rect_mode_auto(scale: f32) -> RECT {
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        RECT {
            left: sc(20, scale),
            top: sc(54, scale),
            right: sb_w / 2 - sc(2, scale),
            bottom: sc(82, scale),
        }
    }

    fn rect_mode_manual(scale: f32) -> RECT {
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        RECT {
            left: sb_w / 2 + sc(2, scale),
            top: sc(54, scale),
            right: sb_w - sc(20, scale),
            bottom: sc(82, scale),
        }
    }

    fn rect_preview_box(scale: f32) -> RECT {
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        let pad_x = sc(16, scale);
        RECT {
            left: pad_x,
            top: sc(98, scale),
            right: sb_w - pad_x,
            bottom: sc(378, scale),
        }
    }

    fn rect_btn_pause(scale: f32) -> RECT {
        RECT {
            left: sc(16, scale),
            top: sc(450, scale),
            right: sc(90, scale),
            bottom: sc(492, scale),
        }
    }

    fn rect_btn_finish(scale: f32) -> RECT {
        RECT {
            left: sc(98, scale),
            top: sc(450, scale),
            right: sc(206, scale),
            bottom: sc(492, scale),
        }
    }

    fn rect_btn_cancel(scale: f32) -> RECT {
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        RECT {
            left: sc(214, scale),
            top: sc(450, scale),
            right: sb_w - sc(16, scale),
            bottom: sc(492, scale),
        }
    }

    fn hit_test_sidebar(x: i32, y: i32, scale: f32) -> SidebarHit {
        if rect_contains(rect_mode_auto(scale), x, y) {
            SidebarHit::ModeAuto
        } else if rect_contains(rect_mode_manual(scale), x, y) {
            SidebarHit::ModeManual
        } else if rect_contains(rect_btn_pause(scale), x, y) {
            SidebarHit::PauseResume
        } else if rect_contains(rect_btn_finish(scale), x, y) {
            SidebarHit::Finish
        } else if rect_contains(rect_btn_cancel(scale), x, y) {
            SidebarHit::Cancel
        } else if y >= 0 && y < sc(48, scale) {
            SidebarHit::Header
        } else {
            SidebarHit::None
        }
    }

    /// Capture the screen region `(screen_x, screen_y, w, h)` via `BitBlt(SRCCOPY | CAPTUREBLT)`
    /// into tightly packed top-down RGBA8 pixels.
    fn capture_region_rgba(screen_x: i32, screen_y: i32, w: u32, h: u32) -> Option<Vec<u8>> {
        if w == 0 || h == 0 {
            return None;
        }
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return None;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = ptr::null_mut();
            let hbm = match CreateDIBSection(
                Some(mem_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(h) => h,
                Err(_) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return None;
                }
            };

            let old = SelectObject(mem_dc, hbm.into());
            let blit_ok = BitBlt(
                mem_dc,
                0,
                0,
                w as i32,
                h as i32,
                Some(screen_dc),
                screen_x,
                screen_y,
                SRCCOPY | CAPTUREBLT,
            )
            .is_ok();

            let byte_len = (w as usize) * (h as usize) * 4;
            let mut rgba = Vec::new();
            if blit_ok && !bits.is_null() {
                let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
                rgba.resize(byte_len, 255);
                for (s, d) in src.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
                    d[0] = s[2]; // R
                    d[1] = s[1]; // G
                    d[2] = s[0]; // B
                    d[3] = 255; // A
                }
            }

            SelectObject(mem_dc, old);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);

            if rgba.is_empty() { None } else { Some(rgba) }
        }
    }

    /// Inject a downward mouse wheel event (`MOUSEEVENTF_WHEEL`, `-360`) at the center of the
    /// target capture region, unless the user is currently hovering over the sidebar HUD.
    fn inject_auto_scroll_wheel(
        screen_x: i32,
        screen_y: i32,
        region_w: u32,
        region_h: u32,
        sidebar_hwnd: HWND,
    ) {
        unsafe {
            let mut cursor = POINT::default();
            if GetCursorPos(&mut cursor).is_ok() {
                let mut sidebar_rc = RECT::default();
                if GetWindowRect(sidebar_hwnd, &mut sidebar_rc).is_ok()
                    && rect_contains(sidebar_rc, cursor.x, cursor.y)
                {
                    // Do not steal the cursor while the user is interacting with the sidebar.
                    return;
                }
                let in_region = cursor.x >= screen_x
                    && cursor.x < screen_x + region_w as i32
                    && cursor.y >= screen_y
                    && cursor.y < screen_y + region_h as i32;
                if !in_region {
                    let cx = screen_x + (region_w as i32) / 2;
                    let cy = screen_y + (region_h as i32) / 2;
                    let _ = SetCursorPos(cx, cy);
                }
            }

            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: AUTO_SCROLL_WHEEL_DELTA as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Compute the initial `(x, y)` screen coordinates for the sidebar, placing it to the
    /// right of `region` or flipping it to the left if near the right edge of the monitor.
    fn compute_sidebar_pos(
        screen_x: i32,
        screen_y: i32,
        w: i32,
        h: i32,
        sidebar_w: i32,
        sidebar_h: i32,
        sidebar_gap: i32,
        margin: i32,
    ) -> (i32, i32) {
        unsafe {
            let center = POINT {
                x: screen_x + w / 2,
                y: screen_y + h / 2,
            };
            let hmon = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let bounds = if !hmon.is_invalid() && GetMonitorInfoW(hmon, &mut info).as_bool() {
                info.rcWork
            } else {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                RECT {
                    left: vx,
                    top: vy,
                    right: vx + vw,
                    bottom: vy + vh,
                }
            };

            let right_candidate = screen_x + w + sidebar_gap;
            let left_candidate = screen_x - sidebar_w - sidebar_gap;
            let x = if right_candidate + sidebar_w <= bounds.right {
                right_candidate
            } else if left_candidate >= bounds.left {
                left_candidate
            } else {
                (bounds.right - sidebar_w - margin).max(bounds.left + margin)
            };

            let max_y = (bounds.bottom - sidebar_h - margin).max(bounds.top + margin);
            let y = screen_y.clamp(bounds.top + margin, max_y);
            (x, y)
        }
    }

    fn restart_timer(hwnd: HWND, auto_scroll: bool) {
        let interval = if auto_scroll {
            AUTO_SCROLL_INTERVAL_MS
        } else {
            MANUAL_POLL_INTERVAL_MS
        };
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_TICK_ID);
            let _ = SetTimer(Some(hwnd), TIMER_TICK_ID, interval, None);
        }
    }

    fn finish_session(accepted: bool) {
        SESSION.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.accepted = accepted;
                st.finished = true;
            }
        });
    }

    pub fn run_scrolling_capture_impl(
        region_local: ScreenRect,
        virtual_origin_x: i32,
        virtual_origin_y: i32,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if region_local.is_empty() {
            return None;
        }
        let screen_x = virtual_origin_x + region_local.x;
        let screen_y = virtual_origin_y + region_local.y;
        let w = region_local.width as u32;
        let h = region_local.height as u32;

        // Capture initial viewport frame before showing the HUD.
        let first_rgba = capture_region_rgba(screen_x, screen_y, w, h)?;
        let stitcher = ScrollStitcher::new(w, h, first_rgba);
        let scale = detect_dpi_scale();
        let sidebar_w = sc(BASE_SIDEBAR_W, scale);
        let sidebar_h = sc(BASE_SIDEBAR_H, scale);
        let sidebar_gap = sc(BASE_SIDEBAR_GAP, scale);
        let sidebar_margin = sc(8, scale);
        let border_px = sc(BORDER_PX, scale).max(2);

        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;

            let frame_wc = WNDCLASSW {
                lpfnWndProc: Some(frame_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: FRAME_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&frame_wc);

            let sidebar_wc = WNDCLASSW {
                lpfnWndProc: Some(sidebar_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: SIDEBAR_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&sidebar_wc);

            // 1. Target Frame Overlay (DPI-scaled glowing #4F8CFF border around region, click-through interior)
            let frame_hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                FRAME_CLASS_NAME,
                w!("SuperLauncher Scroll Target"),
                WS_POPUP,
                screen_x - border_px,
                screen_y - border_px,
                (w as i32) + border_px * 2,
                (h as i32) + border_px * 2,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;

            let _ = SetLayeredWindowAttributes(frame_hwnd, COLORKEY_MAGENTA, 0, LWA_COLORKEY);

            // 2. Live Stitch Preview Sidebar (DPI-scaled from 296 × 510 logical px)
            let (sb_x, sb_y) = compute_sidebar_pos(
                screen_x,
                screen_y,
                w as i32,
                h as i32,
                sidebar_w,
                sidebar_h,
                sidebar_gap,
                sidebar_margin,
            );
            let sidebar_hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                SIDEBAR_CLASS_NAME,
                w!("实时拼接预览"),
                WS_POPUP,
                sb_x,
                sb_y,
                sidebar_w,
                sidebar_h,
                None,
                None,
                Some(hinst.into()),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(_) => {
                    let _ = DestroyWindow(frame_hwnd);
                    return None;
                }
            };

            // Enable Windows 11 native rounded corners on the sidebar window.
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                sidebar_hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_pref as *const _) as *const c_void,
                std::mem::size_of_val(&corner_pref) as u32,
            );

            SESSION.with(|cell| {
                *cell.borrow_mut() = Some(ScrollSession {
                    screen_x,
                    screen_y,
                    region_w: w,
                    region_h: h,
                    scale,
                    stitcher: Some(stitcher),
                    auto_scroll: true,
                    paused: false,
                    reached_bottom: false,
                    dup_streak: 0,
                    accepted: false,
                    finished: false,
                    hover: SidebarHit::None,
                    dragging: false,
                    drag_offset_x: 0,
                    drag_offset_y: 0,
                });
            });

            let _ = ShowWindow(frame_hwnd, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(sidebar_hwnd, SW_SHOW);
            let _ = InvalidateRect(Some(frame_hwnd), None, false);
            let _ = InvalidateRect(Some(sidebar_hwnd), None, false);

            // Move cursor to center of target region and trigger the initial auto-scroll tick.
            let cx = screen_x + (w as i32) / 2;
            let cy = screen_y + (h as i32) / 2;
            let _ = SetCursorPos(cx, cy);
            inject_auto_scroll_wheel(screen_x, screen_y, w, h, sidebar_hwnd);
            restart_timer(sidebar_hwnd, true);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                let done = SESSION.with(|cell| {
                    cell.borrow().as_ref().map(|s| s.finished).unwrap_or(true)
                });
                if done {
                    break;
                }
            }

            // Clean up timers and destroy both windows before returning.
            let _ = KillTimer(Some(sidebar_hwnd), TIMER_TICK_ID);
            let _ = DestroyWindow(sidebar_hwnd);
            let _ = DestroyWindow(frame_hwnd);
        }

        SESSION.with(|cell| {
            let session = cell.borrow_mut().take()?;
            if session.accepted {
                session.stitcher.map(ScrollStitcher::into_rgba)
            } else {
                None
            }
        })
    }

    unsafe extern "system" fn frame_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = RECT::default();
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);

                    let scale = SESSION.with(|cell| {
                        cell.borrow().as_ref().map(|s| s.scale).unwrap_or(1.0)
                    });
                    let border_px = sc(BORDER_PX, scale).max(2);

                    let border_brush = CreateSolidBrush(ELECTRIC_BLUE);
                    FillRect(hdc, &rc, border_brush);
                    let _ = DeleteObject(border_brush.into());

                    let inner = RECT {
                        left: rc.left + border_px,
                        top: rc.top + border_px,
                        right: (rc.right - border_px).max(rc.left + border_px),
                        bottom: (rc.bottom - border_px).max(rc.top + border_px),
                    };
                    let key_brush = CreateSolidBrush(COLORKEY_MAGENTA);
                    FillRect(hdc, &inner, key_brush);
                    let _ = DeleteObject(key_brush.into());

                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe extern "system" fn sidebar_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER => {
                if wparam.0 == TIMER_TICK_ID {
                    // Allow global Esc press to cancel even when another window has keyboard focus.
                    let esc_down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16) & 0x8000 } != 0;
                    if esc_down {
                        finish_session(false);
                        return LRESULT(0);
                    }
                    handle_capture_tick(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    finish_session(false);
                    return LRESULT(0);
                } else if vk == VK_RETURN.0 {
                    finish_session(true);
                    return LRESULT(0);
                } else if vk == VK_SPACE.0 {
                    toggle_pause(hwnd);
                    return LRESULT(0);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let is_interactive = SESSION.with(|cell| {
                    matches!(
                        cell.borrow().as_ref().map(|s| s.hover),
                        Some(
                            SidebarHit::ModeAuto
                                | SidebarHit::ModeManual
                                | SidebarHit::PauseResume
                                | SidebarHit::Finish
                                | SidebarHit::Cancel
                        )
                    )
                });
                unsafe {
                    let cursor_id = if is_interactive { IDC_HAND } else { IDC_ARROW };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(cur));
                    }
                }
                LRESULT(1)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

                let drag_target = SESSION.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let st = borrow.as_mut()?;
                    if st.dragging {
                        let mut pt = POINT::default();
                        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                            return Some((pt.x - st.drag_offset_x, pt.y - st.drag_offset_y));
                        }
                    } else {
                        let new_hover = hit_test_sidebar(x, y, st.scale);
                        if new_hover != st.hover {
                            st.hover = new_hover;
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    None
                });

                if let Some((nx, ny)) = drag_target {
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let scale = SESSION.with(|cell| {
                    cell.borrow().as_ref().map(|s| s.scale).unwrap_or(1.0)
                });
                let hit = hit_test_sidebar(x, y, scale);

                match hit {
                    SidebarHit::Header => {
                        SESSION.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                let mut pt = POINT::default();
                                let mut rc = RECT::default();
                                if unsafe { GetCursorPos(&mut pt) }.is_ok()
                                    && unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok()
                                {
                                    st.dragging = true;
                                    st.drag_offset_x = pt.x - rc.left;
                                    st.drag_offset_y = pt.y - rc.top;
                                    unsafe {
                                        SetCapture(hwnd);
                                    }
                                }
                            }
                        });
                    }
                    SidebarHit::ModeAuto => {
                        set_scroll_mode(hwnd, true);
                    }
                    SidebarHit::ModeManual => {
                        set_scroll_mode(hwnd, false);
                    }
                    SidebarHit::PauseResume => {
                        toggle_pause(hwnd);
                    }
                    SidebarHit::Finish => {
                        finish_session(true);
                    }
                    SidebarHit::Cancel => {
                        finish_session(false);
                    }
                    SidebarHit::None => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                SESSION.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if st.dragging {
                            st.dragging = false;
                            unsafe {
                                let _ = ReleaseCapture();
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_PAINT => {
                paint_sidebar(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TICK_ID);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn set_scroll_mode(hwnd: HWND, auto_scroll: bool) {
        let changed = SESSION.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(st) = borrow.as_mut() else {
                return false;
            };
            if st.auto_scroll == auto_scroll {
                return false;
            }
            st.auto_scroll = auto_scroll;
            st.dup_streak = 0;
            if st.reached_bottom {
                st.reached_bottom = false;
                st.paused = false;
            }
            true
        });

        if changed {
            restart_timer(hwnd, auto_scroll);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn toggle_pause(hwnd: HWND) {
        SESSION.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                if st.paused {
                    st.paused = false;
                    st.reached_bottom = false;
                    st.dup_streak = 0;
                } else {
                    st.paused = true;
                }
            }
        });
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn handle_capture_tick(sidebar_hwnd: HWND) {
        let tick_info = SESSION.with(|cell| {
            let borrow = cell.borrow();
            let st = borrow.as_ref()?;
            if st.paused || st.finished {
                return None;
            }
            Some((
                st.screen_x,
                st.screen_y,
                st.region_w,
                st.region_h,
                st.auto_scroll,
            ))
        });

        let Some((sx, sy, w, h, auto_scroll)) = tick_info else {
            return;
        };

        if let Some(frame_rgba) = capture_region_rgba(sx, sy, w, h) {
            let mut should_scroll_next = false;

            SESSION.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if let Some(stitcher) = st.stitcher.as_mut() {
                        match stitcher.append_frame(&frame_rgba, h) {
                            StitchOutcome::Appended { .. }
                            | StitchOutcome::NoOverlapAppended { .. } => {
                                st.dup_streak = 0;
                                should_scroll_next = st.auto_scroll && !st.paused;
                            }
                            StitchOutcome::Duplicate => {
                                st.dup_streak = st.dup_streak.saturating_add(1);
                                if st.dup_streak >= BOTTOM_DUPLICATE_LIMIT {
                                    st.paused = true;
                                    st.reached_bottom = true;
                                    should_scroll_next = false;
                                } else {
                                    should_scroll_next = st.auto_scroll && !st.paused;
                                }
                            }
                            StitchOutcome::MaxHeightReached => {
                                st.paused = true;
                                st.reached_bottom = true;
                                should_scroll_next = false;
                            }
                        }
                    }
                }
            });

            unsafe {
                let _ = InvalidateRect(Some(sidebar_hwnd), None, false);
            }

            if auto_scroll && should_scroll_next {
                inject_auto_scroll_wheel(sx, sy, w, h, sidebar_hwnd);
            }
        }
    }

    fn paint_sidebar(hwnd: HWND) {
        let scale = SESSION.with(|cell| cell.borrow().as_ref().map(|s| s.scale).unwrap_or(1.0));
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        let sb_h = sc(BASE_SIDEBAR_H, scale);

        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);

            // Double-buffer into a device-compatible bitmap for zero flicker and crisp ClearType text.
            let mem_dc = CreateCompatibleDC(Some(hdc));
            let hbm = CreateCompatibleBitmap(hdc, sb_w, sb_h);

            if !mem_dc.is_invalid() && !hbm.is_invalid() {
                let old_bm = SelectObject(mem_dc, hbm.into());
                render_sidebar_contents(mem_dc, scale);
                let _ = BitBlt(hdc, 0, 0, sb_w, sb_h, Some(mem_dc), 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bm);
                let _ = DeleteObject(hbm.into());
            } else {
                if !hbm.is_invalid() {
                    let _ = DeleteObject(hbm.into());
                }
                render_sidebar_contents(hdc, scale);
            }

            if !mem_dc.is_invalid() {
                let _ = DeleteDC(mem_dc);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn render_sidebar_contents(hdc: HDC, scale: f32) {
        let sb_w = sc(BASE_SIDEBAR_W, scale);
        let sb_h = sc(BASE_SIDEBAR_H, scale);
        let border = sc(1, scale).max(1);
        let pad_x = sc(16, scale);
        let r_card = sc(8, scale);
        let r_btn = sc(6, scale);

        unsafe {
            // Card background & border (#1C1F26 / #2E3543)
            let full_rc = RECT {
                left: 0,
                top: 0,
                right: sb_w,
                bottom: sb_h,
            };
            let border_brush = CreateSolidBrush(CARD_BORDER);
            FillRect(hdc, &full_rc, border_brush);
            let _ = DeleteObject(border_brush.into());

            let inner_rc = RECT {
                left: border,
                top: border,
                right: sb_w - border,
                bottom: sb_h - border,
            };
            let bg_brush = CreateSolidBrush(CARD_BG);
            FillRect(hdc, &inner_rc, bg_brush);
            let _ = DeleteObject(bg_brush.into());

            SESSION.with(|cell| {
                let borrow = cell.borrow();
                let Some(st) = borrow.as_ref() else {
                    return;
                };

                let frame_count = st.stitcher.as_ref().map(|s| s.frame_count()).unwrap_or(0);
                let img_w = st.stitcher.as_ref().map(|s| s.width()).unwrap_or(st.region_w);
                let img_h = st.stitcher.as_ref().map(|s| s.height()).unwrap_or(st.region_h);

                // Header: "实时拼接预览" + "已拼接 N 帧"
                draw_label(
                    hdc,
                    "实时拼接预览",
                    RECT {
                        left: pad_x,
                        top: sc(14, scale),
                        right: sc(164, scale),
                        bottom: sc(42, scale),
                    },
                    TEXT_PRIMARY,
                    -sc(15, scale),
                    FW_SEMIBOLD.0 as i32,
                    FONT_UI,
                    DT_LEFT,
                );
                let count_label = format!("已拼接 {frame_count} 帧");
                draw_label(
                    hdc,
                    &count_label,
                    RECT {
                        left: sc(164, scale),
                        top: sc(14, scale),
                        right: sb_w - pad_x,
                        bottom: sc(42, scale),
                    },
                    ELECTRIC_BLUE,
                    -sc(13, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_RIGHT,
                );

                // Mode toggle track & buttons ("自动滚动" / "手动滚轮")
                draw_rounded_rect(hdc, rect_mode_track(scale), r_card, TRACK_BG, CARD_BORDER);

                let auto_rc = rect_mode_auto(scale);
                let auto_bg = if st.auto_scroll {
                    ELECTRIC_BLUE
                } else if st.hover == SidebarHit::ModeAuto {
                    BTN_SECONDARY_BG
                } else {
                    TRACK_BG
                };
                draw_rounded_rect(hdc, auto_rc, r_btn, auto_bg, auto_bg);
                draw_label(
                    hdc,
                    "自动滚动",
                    auto_rc,
                    if st.auto_scroll {
                        TEXT_PRIMARY
                    } else {
                        TEXT_SECONDARY
                    },
                    -sc(13, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                let manual_rc = rect_mode_manual(scale);
                let manual_bg = if !st.auto_scroll {
                    ELECTRIC_BLUE
                } else if st.hover == SidebarHit::ModeManual {
                    BTN_SECONDARY_BG
                } else {
                    TRACK_BG
                };
                draw_rounded_rect(hdc, manual_rc, r_btn, manual_bg, manual_bg);
                draw_label(
                    hdc,
                    "手动滚轮",
                    manual_rc,
                    if !st.auto_scroll {
                        TEXT_PRIMARY
                    } else {
                        TEXT_SECONDARY
                    },
                    -sc(13, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                // Live thumbnail preview box
                let pbox = rect_preview_box(scale);
                draw_rounded_rect(hdc, pbox, r_card, PREVIEW_BG, CARD_BORDER);

                if let Some(stitcher) = st.stitcher.as_ref() {
                    draw_stitch_preview(hdc, stitcher, pbox, scale);
                }

                // Total pixel dimensions ("{w} × {h} px")
                let dim_text = format!("{img_w} × {img_h} px");
                draw_label(
                    hdc,
                    &dim_text,
                    RECT {
                        left: pad_x,
                        top: sc(388, scale),
                        right: sb_w - pad_x,
                        bottom: sc(412, scale),
                    },
                    TEXT_PRIMARY,
                    -sc(14, scale),
                    FW_SEMIBOLD.0 as i32,
                    FONT_MONO,
                    DT_CENTER,
                );

                // Status line
                let (status_text, status_color) = if st.reached_bottom {
                    ("已到达底部，请点击完成", STATUS_GREEN)
                } else if st.paused {
                    ("已暂停", TEXT_SECONDARY)
                } else if st.auto_scroll {
                    ("正在自动滚动...", ELECTRIC_BLUE)
                } else {
                    ("请手动滚动滚轮...", ELECTRIC_BLUE)
                };
                draw_label(
                    hdc,
                    status_text,
                    RECT {
                        left: pad_x,
                        top: sc(414, scale),
                        right: sb_w - pad_x,
                        bottom: sc(438, scale),
                    },
                    status_color,
                    -sc(12, scale),
                    FW_NORMAL.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                // Bottom buttons: "暂停 / 继续", "完成编辑", "取消"
                let pause_rc = rect_btn_pause(scale);
                let pause_bg = if st.hover == SidebarHit::PauseResume {
                    BTN_SECONDARY_HOVER
                } else {
                    BTN_SECONDARY_BG
                };
                draw_rounded_rect(hdc, pause_rc, r_btn, pause_bg, CARD_BORDER);
                draw_label(
                    hdc,
                    if st.paused { "继续" } else { "暂停" },
                    pause_rc,
                    TEXT_PRIMARY,
                    -sc(13, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                let finish_rc = rect_btn_finish(scale);
                let finish_bg = if st.hover == SidebarHit::Finish {
                    ELECTRIC_BLUE_HOVER
                } else {
                    ELECTRIC_BLUE
                };
                draw_rounded_rect(hdc, finish_rc, r_btn, finish_bg, finish_bg);
                draw_label(
                    hdc,
                    "完成编辑",
                    finish_rc,
                    TEXT_PRIMARY,
                    -sc(13, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                let cancel_rc = rect_btn_cancel(scale);
                let cancel_bg = if st.hover == SidebarHit::Cancel {
                    BTN_CANCEL_HOVER
                } else {
                    BTN_SECONDARY_BG
                };
                draw_rounded_rect(hdc, cancel_rc, r_btn, cancel_bg, CARD_BORDER);
                draw_label(
                    hdc,
                    "取消",
                    cancel_rc,
                    TEXT_SECONDARY,
                    -sc(13, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );
            });
        }
    }

    /// Render the latest stitched strip cleanly inside `preview_box` using `StretchDIBits`
    /// with `HALFTONE` filtering.
    fn draw_stitch_preview(hdc: HDC, stitcher: &ScrollStitcher, preview_box: RECT, scale: f32) {
        let img_w = stitcher.width();
        let img_h = stitcher.height();
        if img_w == 0 || img_h == 0 {
            return;
        }

        let pad = sc(6, scale);
        let box_w = (preview_box.right - preview_box.left - pad * 2).max(1);
        let box_h = (preview_box.bottom - preview_box.top - pad * 2).max(1);

        // Fit width to `box_w`, showing the latest (bottom-most) slice if taller than `box_h`.
        let scale_w = (box_w as f32) / (img_w as f32);
        let scaled_total_h = ((img_h as f32) * scale_w).round().max(1.0) as i32;

        let (src_start_y, src_h, dst_w, dst_h) = if scaled_total_h <= box_h {
            (0u32, img_h, box_w, scaled_total_h)
        } else {
            let visible_src_h = (((box_h as f32) / scale_w).round() as u32).clamp(1, img_h);
            (img_h - visible_src_h, visible_src_h, box_w, box_h)
        };

        let dst_x = preview_box.left + pad + (box_w - dst_w) / 2;
        let dst_y = preview_box.top + pad;

        // Convert only the visible slice `[src_start_y .. src_start_y + src_h)` to top-down BGRA.
        let row_bytes = (img_w as usize) * 4;
        let start_byte = (src_start_y as usize) * row_bytes;
        let slice_bytes = (src_h as usize) * row_bytes;
        let rgba = stitcher.rgba();
        if start_byte + slice_bytes > rgba.len() {
            return;
        }

        let mut bgra = vec![0u8; slice_bytes];
        for (s, d) in rgba[start_byte..start_byte + slice_bytes]
            .chunks_exact(4)
            .zip(bgra.chunks_exact_mut(4))
        {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img_w as i32,
                biHeight: -(src_h as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        unsafe {
            let _ = SetStretchBltMode(hdc, HALFTONE);
            let _ = SetBrushOrgEx(hdc, 0, 0, None);
            let _ = StretchDIBits(
                hdc,
                dst_x,
                dst_y,
                dst_w,
                dst_h,
                0,
                0,
                img_w as i32,
                src_h as i32,
                Some(bgra.as_ptr().cast::<c_void>()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }

    fn draw_rounded_rect(
        hdc: HDC,
        rc: RECT,
        radius: i32,
        fill: COLORREF,
        stroke: COLORREF,
    ) {
        unsafe {
            let pen = CreatePen(PS_SOLID, 1, stroke);
            let brush = CreateSolidBrush(fill);
            let old_pen = SelectObject(hdc, pen.into());
            let old_brush = SelectObject(hdc, brush.into());
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(pen.into());
        }
    }

    fn draw_label(
        hdc: HDC,
        text: &str,
        mut rect: RECT,
        color: COLORREF,
        font_height: i32,
        weight: i32,
        face_name: PCWSTR,
        align: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let family = if face_name == FONT_MONO {
            FF_DONTCARE.0
        } else {
            FF_SWISS.0
        };
        unsafe {
            let font = CreateFontW(
                font_height,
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
                (DEFAULT_PITCH.0 | family) as u32,
                face_name,
            );
            let old_font = SelectObject(hdc, font.into());
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, color);
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let flags = align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
            let _ = DrawTextW(hdc, &mut wide, &mut rect, flags);
            SelectObject(hdc, old_font);
            let _ = DeleteObject(font.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a synthetic RGBA8 canvas where every row has a distinct color signature so
    /// template matching can resolve vertical offsets unambiguously.
    fn make_synthetic_canvas(width: u32, height: u32) -> Vec<u8> {
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
                // Non-repeating per-row hash-like pattern across R, G, B.
                let r = ((y.wrapping_mul(37).wrapping_add(x.wrapping_mul(3))) & 0xFF) as u8;
                let g = ((y.wrapping_mul(73).wrapping_add(19).wrapping_add(x)) & 0xFF) as u8;
                let b = ((y.wrapping_mul(131).wrapping_add(x.wrapping_mul(7))) & 0xFF) as u8;
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    fn slice_rows(canvas: &[u8], width: u32, start_row: u32, row_count: u32) -> Vec<u8> {
        let row_bytes = (width as usize) * 4;
        let start = (start_row as usize) * row_bytes;
        let end = start + (row_count as usize) * row_bytes;
        canvas[start..end].to_vec()
    }

    #[test]
    fn stitch_overlapping_frames_exact_height_and_pixels() {
        let width = 64u32;
        let frame_h = 100u32;
        let total_h = 260u32;
        let full = make_synthetic_canvas(width, total_h);

        let f1 = slice_rows(&full, width, 0, frame_h);
        let f2 = slice_rows(&full, width, 40, frame_h); // +40 rows
        let f3 = slice_rows(&full, width, 100, frame_h); // +60 rows
        let f4 = slice_rows(&full, width, 160, frame_h); // +60 rows

        let mut stitcher = ScrollStitcher::new(width, frame_h, f1);
        assert_eq!(stitcher.width(), width);
        assert_eq!(stitcher.height(), 100);
        assert_eq!(stitcher.frame_count(), 1);

        assert_eq!(
            stitcher.append_frame(&f2, frame_h),
            StitchOutcome::Appended { added_rows: 40 }
        );
        assert_eq!(
            stitcher.append_frame(&f3, frame_h),
            StitchOutcome::Appended { added_rows: 60 }
        );
        assert_eq!(
            stitcher.append_frame(&f4, frame_h),
            StitchOutcome::Appended { added_rows: 60 }
        );

        assert_eq!(stitcher.height(), total_h);
        assert_eq!(stitcher.frame_count(), 4);
        assert_eq!(stitcher.rgba(), full.as_slice());

        let (out_w, out_h, out_rgba) = stitcher.into_rgba();
        assert_eq!((out_w, out_h), (width, total_h));
        assert_eq!(out_rgba, full);
    }

    #[test]
    fn stitch_skips_duplicate_frames() {
        let width = 64u32;
        let frame_h = 100u32;
        let frame1 = make_synthetic_canvas(width, frame_h);

        let mut stitcher = ScrollStitcher::new(width, frame_h, frame1.clone());

        // Exact duplicate
        assert_eq!(stitcher.append_frame(&frame1, frame_h), StitchOutcome::Duplicate);
        assert_eq!(stitcher.height(), frame_h);
        assert_eq!(stitcher.frame_count(), 1);

        // Near-identical frame (+/- 1 channel jitter)
        let mut noisy = frame1.clone();
        for px in noisy.chunks_exact_mut(4) {
            px[0] = px[0].saturating_add(1);
            px[1] = px[1].saturating_sub(1);
        }
        assert_eq!(stitcher.append_frame(&noisy, frame_h), StitchOutcome::Duplicate);
        assert_eq!(stitcher.height(), frame_h);
        assert_eq!(stitcher.frame_count(), 1);
    }

    #[test]
    fn stitch_enforces_max_height() {
        let width = 16u32;
        let initial_h = MAX_STITCH_HEIGHT - 30;
        let initial = vec![20u8; (width as usize) * (initial_h as usize) * 4];
        let mut stitcher = ScrollStitcher::new(width, initial_h, initial);
        assert_eq!(stitcher.height(), MAX_STITCH_HEIGHT - 30);

        // Completely distinct non-overlapping frame of height 100 -> clamped to 30 rows
        let next_frame = vec![220u8; (width as usize) * 100 * 4];
        assert_eq!(
            stitcher.append_frame(&next_frame, 100),
            StitchOutcome::NoOverlapAppended { added_rows: 30 }
        );
        assert_eq!(stitcher.height(), MAX_STITCH_HEIGHT);
        assert_eq!(stitcher.frame_count(), 2);

        // Any subsequent frame must hit MaxHeightReached
        let extra_frame = vec![120u8; (width as usize) * 100 * 4];
        assert_eq!(
            stitcher.append_frame(&extra_frame, 100),
            StitchOutcome::MaxHeightReached
        );
        assert_eq!(stitcher.height(), MAX_STITCH_HEIGHT);
        assert_eq!(stitcher.frame_count(), 2);
    }
}
