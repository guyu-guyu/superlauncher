//! Desktop Pin-to-Screen native Win32 topmost window (`WS_POPUP | WS_EX_TOPMOST |
//! WS_EX_TOOLWINDOW | WS_EX_LAYERED`) with `2px` Electric Blue `#4F8CFF` border.
//!
//! Supported interactions:
//! - Left-drag to move
//! - Mouse wheel to zoom (`25% ~ 300%`)
//! - `Ctrl + Wheel` to adjust opacity (`20% ~ 100%`)
//! - `0` to reset zoom (`100%`) and opacity (`100%`)
//! - `H` to toggle edge-collapsed pill mode (`240×32` bar; double-click or `H` to expand)
//! - `Alt + T` to toggle click-through mode (`WS_EX_TRANSPARENT`, `65%` opacity, cyan dashed border)
//! - `K` to toggle in-pin secondary crop mode (drag selection, `Enter` or double-click to crop, `Esc` to cancel)
//! - Right-click for native Win32 context menu
//! - `Ctrl + C` to copy full-resolution image (`PNG` + `CF_DIBV5`)
//! - `Ctrl + S` to save full-resolution PNG to `save_dir`
//! - `O` to run Windows native offline OCR and copy text
//! - `Esc` or Left double-click (when expanded and not cropping) to close (saved to closed-pin history)

use std::path::PathBuf;

/// Payload used to spawn a new desktop pin window.
pub struct PinRequest {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub screen_x: Option<i32>,
    pub screen_y: Option<i32>,
    pub save_dir: PathBuf,
    pub auto_copy_on_save: bool,
}

#[cfg(target_os = "windows")]
pub mod win_pin {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
        CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint,
        FF_SWISS, FW_MEDIUM, FillRect, HALFTONE, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
        SRCCOPY, ScreenToClient, SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode,
        SetTextColor, StretchDIBits, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_NUMPAD0,
        VK_RETURN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CS_DBLCLKS, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DestroyWindow, GWL_EXSTYLE, GetCursorPos, GetSystemMetrics, GetWindowLongW, GetWindowRect,
        HWND_TOPMOST, IDC_CROSS, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
        LWA_ALPHA, LoadCursorW, MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
        RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetForegroundWindow,
        SetLayeredWindowAttributes, SetWindowLongW, SetWindowPos, ShowWindow, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
        WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
        WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::PinRequest;
    use crate::capture::{save_rgba_png_to_dir, write_image_to_clipboard, write_text_to_clipboard};
    use crate::config::{OcrEngineKind, ScreenshotConfig};
    use crate::ocr_win::recognize_rgba_structured;

    const PIN_CLASS_NAME: PCWSTR = w!("SuperLauncherPinWindow");
    const BORDER_PX: i32 = 2;
    const COLLAPSED_W: i32 = 240;
    const COLLAPSED_H: i32 = 32;
    const MIN_CROP_PX: u32 = 8;
    const MAX_CLOSED_HISTORY: usize = 10;

    /// Electric Blue `#4F8CFF` in Win32 `COLORREF` (`0x00BBGGRR`).
    const BORDER_COLORREF: COLORREF = COLORREF(0x00FF_8C4F);
    /// Cyan `#38BDF8` for click-through dashed border.
    const CLICK_THROUGH_BORDER_COLORREF: COLORREF = COLORREF(0x00F8_BD38);
    /// Dark slate `#0F172A` for dashed border gaps & hint pill background.
    const DARK_SLATE_COLORREF: COLORREF = COLORREF(0x002A_170F);
    /// Collapsed pill background `#1E293B`.
    const COLLAPSED_BG_COLORREF: COLORREF = COLORREF(0x003B_291E);
    /// Light text `#F8FAFC`.
    const LIGHT_TEXT_COLORREF: COLORREF = COLORREF(0x00FC_FAF8);
    /// Amber `#F59E0B` for crop mode border and selection outline.
    const CROP_AMBER_COLORREF: COLORREF = COLORREF(0x000B_9EF5);
    /// Subtle white `#FFFFFF` inner highlight for crop rectangle.
    const WHITE_COLORREF: COLORREF = COLORREF(0x00FF_FFFF);

    // Context menu command IDs
    const IDM_COPY: usize = 1001;
    const IDM_SAVE: usize = 1002;
    const IDM_OCR: usize = 1003;
    const IDM_CROP: usize = 1004;
    const IDM_CLICK_THROUGH: usize = 1005;
    const IDM_COLLAPSE: usize = 1006;
    const IDM_RESET_ZOOM: usize = 1007;
    const IDM_RESTORE_CLOSED: usize = 1008;
    const IDM_CLOSE_CURRENT: usize = 1009;
    const IDM_CLOSE_ALL: usize = 1010;
    const IDM_EDIT_IN_OVERLAY: usize = 1011;
    const IDM_SPLIT_IMAGE: usize = 1012;

    type EditHandler = Arc<dyn Fn(u32, u32, Vec<u8>) + Send + Sync>;

    const RESIZE_EDGE_PX: i32 = 8;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PinResizeEdge {
        None,
        Left,
        Right,
        Top,
        Bottom,
        TopLeft,
        TopRight,
        BottomLeft,
        BottomRight,
    }

    fn hit_test_resize_edge(cx: i32, cy: i32, win_w: i32, win_h: i32) -> PinResizeEdge {
        let near_l = cx <= RESIZE_EDGE_PX;
        let near_r = cx >= win_w - RESIZE_EDGE_PX;
        let near_t = cy <= RESIZE_EDGE_PX;
        let near_b = cy >= win_h - RESIZE_EDGE_PX;
        match (near_l, near_r, near_t, near_b) {
            (true, _, true, _) => PinResizeEdge::TopLeft,
            (_, true, true, _) => PinResizeEdge::TopRight,
            (true, _, _, true) => PinResizeEdge::BottomLeft,
            (_, true, _, true) => PinResizeEdge::BottomRight,
            (true, _, _, _) => PinResizeEdge::Left,
            (_, true, _, _) => PinResizeEdge::Right,
            (_, _, true, _) => PinResizeEdge::Top,
            (_, _, _, true) => PinResizeEdge::Bottom,
            _ => PinResizeEdge::None,
        }
    }

    fn cursor_for_resize_edge(edge: PinResizeEdge) -> PCWSTR {
        match edge {
            PinResizeEdge::TopLeft | PinResizeEdge::BottomRight => IDC_SIZENWSE,
            PinResizeEdge::TopRight | PinResizeEdge::BottomLeft => IDC_SIZENESW,
            PinResizeEdge::Left | PinResizeEdge::Right => IDC_SIZEWE,
            PinResizeEdge::Top | PinResizeEdge::Bottom => IDC_SIZENS,
            PinResizeEdge::None => IDC_SIZEALL,
        }
    }

    struct PinState {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        bgra_topdown: Vec<u8>,
        scale_pct: i32,
        opacity_pct: i32,
        save_dir: PathBuf,
        auto_copy_on_save: bool,
        dragging: bool,
        drag_offset_x: i32,
        drag_offset_y: i32,
        resizing: PinResizeEdge,
        resize_orig_rect: RECT,
        resize_start_pt: POINT,
        click_through: bool,
        pre_click_through_opacity: Option<i32>,
        collapsed: bool,
        crop_mode: bool,
        crop_dragging: bool,
        crop_start: Option<(i32, i32)>,
        crop_end: Option<(i32, i32)>,
    }

    struct PinRegistry {
        windows: HashMap<isize, PinState>,
        counter: Option<Arc<AtomicUsize>>,
        closed_history: Vec<PinRequest>,
        edit_handler: Option<EditHandler>,
        config: Option<Arc<Mutex<ScreenshotConfig>>>,
    }

    thread_local! {
        static PIN_REG: RefCell<PinRegistry> = RefCell::new(PinRegistry {
            windows: HashMap::new(),
            counter: None,
            closed_history: Vec::new(),
            edit_handler: None,
            config: None,
        });
    }

    /// Provide live access to the shared [`ScreenshotConfig`] so pin windows can respect
    /// OCR engine selection, AI settings, and export format.
    pub fn set_config(config: Arc<Mutex<ScreenshotConfig>>) {
        PIN_REG.with(|reg| {
            reg.borrow_mut().config = Some(config);
        });
    }

    fn current_config() -> ScreenshotConfig {
        PIN_REG.with(|reg| {
            reg.borrow()
                .config
                .as_ref()
                .and_then(|c| c.lock().ok().map(|g| g.clone()))
                .unwrap_or_default()
        })
    }

    /// Register a callback invoked when the user requests to edit a pinned image in the full
    /// annotation overlay (`E` key or context menu `贴图内标注 (E)`).
    pub fn set_edit_handler<F>(handler: F)
    where
        F: Fn(u32, u32, Vec<u8>) + Send + Sync + 'static,
    {
        PIN_REG.with(|reg| {
            reg.borrow_mut().edit_handler = Some(Arc::new(handler));
        });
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

    fn opacity_pct_to_alpha(opacity_pct: i32) -> u8 {
        ((opacity_pct.clamp(20, 100) as u32 * 255) / 100).clamp(51, 255) as u8
    }

    fn scaled_window_dims(width: u32, height: u32, scale_pct: i32) -> (i32, i32) {
        let img_w = ((width as i64 * scale_pct as i64) / 100).max(24) as i32;
        let img_h = ((height as i64 * scale_pct as i64) / 100).max(24) as i32;
        (img_w + BORDER_PX * 2, img_h + BORDER_PX * 2)
    }

    pub fn init_pin_class(counter: Arc<AtomicUsize>) {
        PIN_REG.with(|reg| {
            reg.borrow_mut().counter = Some(counter);
        });
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let cursor = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(pin_wnd_proc),
                hInstance: hinst.into(),
                hCursor: cursor,
                lpszClassName: PIN_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        }
    }

    pub fn create_pin_window(req: PinRequest) {
        if req.width == 0
            || req.height == 0
            || req.rgba.len() != (req.width * req.height * 4) as usize
        {
            return;
        }

        let bgra_topdown = rgba_to_bgra_topdown(&req.rgba);

        let win_w = req.width as i32 + BORDER_PX * 2;
        let win_h = req.height as i32 + BORDER_PX * 2;
        let (x, y) = match (req.screen_x, req.screen_y) {
            (Some(sx), Some(sy)) => (sx - BORDER_PX, sy - BORDER_PX),
            _ => unsafe {
                let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
                let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
                ((sw - win_w) / 2, (sh - win_h) / 2)
            },
        };

        let hwnd = unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
            let Ok(hwnd) = CreateWindowExW(
                ex_style,
                PIN_CLASS_NAME,
                w!("SuperLauncher Pin"),
                WS_POPUP,
                x,
                y,
                win_w,
                win_h,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                return;
            };
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            hwnd
        };

        let state = PinState {
            width: req.width,
            height: req.height,
            rgba: req.rgba,
            bgra_topdown,
            scale_pct: 100,
            opacity_pct: 100,
            save_dir: req.save_dir,
            auto_copy_on_save: req.auto_copy_on_save,
            dragging: false,
            drag_offset_x: 0,
            drag_offset_y: 0,
            resizing: PinResizeEdge::None,
            resize_orig_rect: RECT::default(),
            resize_start_pt: POINT::default(),
            click_through: false,
            pre_click_through_opacity: None,
            collapsed: false,
            crop_mode: false,
            crop_dragging: false,
            crop_start: None,
            crop_end: None,
        };

        PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            r.windows.insert(hwnd.0 as isize, state);
            if let Some(c) = &r.counter {
                c.store(r.windows.len(), Ordering::SeqCst);
            }
        });

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    pub fn close_all_pin_windows() {
        let hwnds: Vec<HWND> = PIN_REG.with(|reg| {
            reg.borrow()
                .windows
                .keys()
                .map(|&raw| HWND(raw as *mut _))
                .collect()
        });
        for hwnd in hwnds {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            r.windows.clear();
            if let Some(c) = &r.counter {
                c.store(0, Ordering::SeqCst);
            }
        });
    }

    /// Disables click-through (`WS_EX_TRANSPARENT`) on every open pin window and restores opacity.
    pub fn disable_all_click_through() {
        let targets: Vec<(HWND, i32)> = PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            let mut out = Vec::new();
            for (&raw, st) in r.windows.iter_mut() {
                if st.click_through {
                    st.click_through = false;
                    if let Some(prev) = st.pre_click_through_opacity.take() {
                        st.opacity_pct = prev.clamp(20, 100);
                    }
                    out.push((HWND(raw as *mut _), st.opacity_pct));
                }
            }
            out
        });

        for (hwnd, opacity_pct) in targets {
            unsafe {
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                let new_ex = ex & !(WS_EX_TRANSPARENT.0 as i32);
                SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex);
                let _ = SetLayeredWindowAttributes(
                    hwnd,
                    COLORREF(0),
                    opacity_pct_to_alpha(opacity_pct),
                    LWA_ALPHA,
                );
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    /// Restores the most recently closed pin window from the thread-local history stack.
    pub fn restore_last_closed_pin() -> bool {
        let next = PIN_REG.with(|reg| reg.borrow_mut().closed_history.pop());
        if let Some(req) = next {
            create_pin_window(req);
            true
        } else {
            false
        }
    }

    /// Returns the number of closed pin windows currently available to restore.
    pub fn closed_pin_count() -> usize {
        PIN_REG.with(|reg| reg.borrow().closed_history.len())
    }

    fn toggle_click_through(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        let updated = PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            let st = r.windows.get_mut(&raw)?;
            st.click_through = !st.click_through;
            if st.click_through {
                st.crop_mode = false;
                st.crop_dragging = false;
                st.crop_start = None;
                st.crop_end = None;
                if st.opacity_pct > 75 {
                    st.pre_click_through_opacity = Some(st.opacity_pct);
                    st.opacity_pct = 65;
                } else {
                    st.pre_click_through_opacity = None;
                }
            } else if let Some(prev) = st.pre_click_through_opacity.take() {
                st.opacity_pct = prev.clamp(20, 100);
            }
            Some((st.click_through, st.opacity_pct))
        });

        if let Some((enabled, opacity_pct)) = updated {
            unsafe {
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                let new_ex = if enabled {
                    ex | (WS_EX_TRANSPARENT.0 as i32)
                } else {
                    ex & !(WS_EX_TRANSPARENT.0 as i32)
                };
                SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex);
                let _ = SetLayeredWindowAttributes(
                    hwnd,
                    COLORREF(0),
                    opacity_pct_to_alpha(opacity_pct),
                    LWA_ALPHA,
                );
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn toggle_collapse(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        let new_dims = PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            let st = r.windows.get_mut(&raw)?;
            st.collapsed = !st.collapsed;
            if st.collapsed {
                st.crop_mode = false;
                st.crop_dragging = false;
                st.crop_start = None;
                st.crop_end = None;
                Some((COLLAPSED_W, COLLAPSED_H))
            } else {
                Some(scaled_window_dims(st.width, st.height, st.scale_pct))
            }
        });

        if let Some((nw, nh)) = new_dims {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    nw,
                    nh,
                    SWP_NOMOVE | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn reset_zoom_and_opacity(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        let reset_info = PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            let st = r.windows.get_mut(&raw)?;
            let was_collapsed = st.collapsed;
            st.collapsed = false;
            st.scale_pct = 100;
            st.opacity_pct = 100;
            st.pre_click_through_opacity = None;
            let (nw, nh) = scaled_window_dims(st.width, st.height, 100);
            Some((nw, nh, was_collapsed))
        });

        if let Some((nw, nh, was_collapsed)) = reset_info {
            unsafe {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                if was_collapsed {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        nw,
                        nh,
                        SWP_NOMOVE | SWP_NOACTIVATE,
                    );
                } else {
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let cx = (rc.left + rc.right) / 2;
                    let cy = (rc.top + rc.bottom) / 2;
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        cx - nw / 2,
                        cy - nh / 2,
                        nw,
                        nh,
                        SWP_NOACTIVATE,
                    );
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    fn toggle_crop_mode(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        let expand_dims = PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            let st = r.windows.get_mut(&raw)?;
            if st.crop_mode {
                st.crop_mode = false;
                st.crop_dragging = false;
                st.crop_start = None;
                st.crop_end = None;
                None
            } else {
                st.crop_mode = true;
                st.crop_dragging = false;
                st.crop_start = None;
                st.crop_end = None;
                if st.collapsed {
                    st.collapsed = false;
                    Some(scaled_window_dims(st.width, st.height, st.scale_pct))
                } else {
                    None
                }
            }
        });

        unsafe {
            if let Some((nw, nh)) = expand_dims {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    nw,
                    nh,
                    SWP_NOMOVE | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn normalized_crop_client_rect(
        start: (i32, i32),
        end: (i32, i32),
        win_w: i32,
        win_h: i32,
    ) -> RECT {
        let min_x = BORDER_PX;
        let min_y = BORDER_PX;
        let max_x = (win_w - BORDER_PX).max(min_x);
        let max_y = (win_h - BORDER_PX).max(min_y);
        let x0 = start.0.min(end.0).clamp(min_x, max_x);
        let y0 = start.1.min(end.1).clamp(min_y, max_y);
        let x1 = start.0.max(end.0).clamp(min_x, max_x);
        let y1 = start.1.max(end.1).clamp(min_y, max_y);
        RECT {
            left: x0,
            top: y0,
            right: x1,
            bottom: y1,
        }
    }

    fn map_client_crop_to_source(
        sel: RECT,
        dst_w: i32,
        dst_h: i32,
        src_w: u32,
        src_h: u32,
    ) -> Option<(u32, u32, u32, u32)> {
        if dst_w <= 0 || dst_h <= 0 || src_w == 0 || src_h == 0 {
            return None;
        }
        let rx0 = (sel.left - BORDER_PX).clamp(0, dst_w) as u64;
        let ry0 = (sel.top - BORDER_PX).clamp(0, dst_h) as u64;
        let rx1 = (sel.right - BORDER_PX).clamp(0, dst_w) as u64;
        let ry1 = (sel.bottom - BORDER_PX).clamp(0, dst_h) as u64;
        if rx1 <= rx0 || ry1 <= ry0 {
            return None;
        }

        let sx0 = ((rx0 * src_w as u64) / dst_w as u64).min(src_w as u64) as u32;
        let sy0 = ((ry0 * src_h as u64) / dst_h as u64).min(src_h as u64) as u32;
        let sx1 = ((rx1 * src_w as u64).div_ceil(dst_w as u64)).min(src_w as u64) as u32;
        let sy1 = ((ry1 * src_h as u64).div_ceil(dst_h as u64)).min(src_h as u64) as u32;
        let cw = sx1.saturating_sub(sx0);
        let ch = sy1.saturating_sub(sy0);
        if cw < MIN_CROP_PX || ch < MIN_CROP_PX {
            return None;
        }
        Some((sx0, sy0, cw, ch))
    }

    fn confirm_crop(hwnd: HWND) -> bool {
        let raw = hwnd.0 as isize;
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut rc);
        }
        let win_w = (rc.right - rc.left).max(1);
        let win_h = (rc.bottom - rc.top).max(1);
        let dst_w = (win_w - BORDER_PX * 2).max(1);
        let dst_h = (win_h - BORDER_PX * 2).max(1);

        let resize_target = PIN_REG.with(|reg| {
            let mut r = reg.borrow_mut();
            let st = r.windows.get_mut(&raw)?;
            if !st.crop_mode {
                return None;
            }
            let (start, end) = (st.crop_start?, st.crop_end?);
            let sel = normalized_crop_client_rect(start, end, win_w, win_h);
            let (sx, sy, cw, ch) =
                map_client_crop_to_source(sel, dst_w, dst_h, st.width, st.height)?;

            let mut cropped_rgba = Vec::with_capacity((cw * ch * 4) as usize);
            let row_stride = (st.width * 4) as usize;
            let x_byte_start = (sx * 4) as usize;
            let x_byte_end = ((sx + cw) * 4) as usize;
            for row in sy..(sy + ch) {
                let row_off = row as usize * row_stride;
                cropped_rgba.extend_from_slice(&st.rgba[row_off + x_byte_start..row_off + x_byte_end]);
            }

            st.bgra_topdown = rgba_to_bgra_topdown(&cropped_rgba);
            st.rgba = cropped_rgba;
            st.width = cw;
            st.height = ch;
            st.crop_mode = false;
            st.crop_dragging = false;
            st.crop_start = None;
            st.crop_end = None;

            let (nw, nh) = scaled_window_dims(st.width, st.height, st.scale_pct);
            let new_x = rc.left + sel.left - BORDER_PX;
            let new_y = rc.top + sel.top - BORDER_PX;
            Some((new_x, new_y, nw, nh))
        });

        if let Some((nx, ny, nw, nh)) = resize_target {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    nx,
                    ny,
                    nw,
                    nh,
                    SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            true
        } else {
            false
        }
    }

    fn copy_pin_image(raw: isize) {
        let payload = PIN_REG.with(|reg| {
            reg.borrow()
                .windows
                .get(&raw)
                .map(|st| (st.width, st.height, st.rgba.clone()))
        });
        if let Some((w, h, rgba)) = payload {
            if let Err(err) = write_image_to_clipboard(&rgba, w, h) {
                log::warn!("Pin window copy failed: {err}");
            }
        }
    }

    fn save_pin_image(raw: isize) {
        let payload = PIN_REG.with(|reg| {
            reg.borrow().windows.get(&raw).map(|st| {
                (
                    st.width,
                    st.height,
                    st.rgba.clone(),
                    st.save_dir.clone(),
                    st.auto_copy_on_save,
                )
            })
        });
        if let Some((w, h, rgba, dir, auto_copy)) = payload {
            match save_rgba_png_to_dir(&rgba, w, h, &dir) {
                Ok(path) => {
                    log::info!("Saved pinned screenshot to {}", path.display());
                    if auto_copy {
                        let _ = write_image_to_clipboard(&rgba, w, h);
                    }
                }
                Err(err) => log::warn!("Pin window save failed: {err}"),
            }
        }
    }

    fn run_pin_ocr(raw: isize) {
        let payload = PIN_REG.with(|reg| {
            reg.borrow()
                .windows
                .get(&raw)
                .map(|st| (st.width, st.height, st.rgba.clone(), st.save_dir.clone()))
        });
        if let Some((w, h, rgba, dir)) = payload {
            let cfg = current_config();
            let _ = std::thread::Builder::new()
                .name("sl-pin-ocr".into())
                .spawn(move || {
                    let scan_res = if cfg.ocr_engine == OcrEngineKind::PaddleOcrHttp
                        && !cfg.paddle_ocr_url.trim().is_empty()
                    {
                        match crate::ai_ocr::run_paddle_ocr_http(
                            &rgba,
                            w,
                            h,
                            &cfg.paddle_ocr_url,
                        ) {
                            Ok(scan) => Ok(scan),
                            Err(err) => {
                                log::warn!(
                                    "Pin PaddleOCR HTTP failed, falling back to Windows native OCR: {err}"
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
                            crate::ocr_window_win::spawn_ocr_preview_window(
                                w, h, rgba, scan, dir, cfg,
                            );
                        }
                        Err(err) => {
                            log::warn!("Pin OCR failed: {err}");
                        }
                    }
                });
        }
    }

    fn split_pin_image(raw: isize) {
        let payload = PIN_REG.with(|reg| {
            reg.borrow()
                .windows
                .get(&raw)
                .map(|st| (st.width, st.height, st.rgba.clone(), st.save_dir.clone()))
        });
        if let Some((w, h, rgba, dir)) = payload {
            let cfg = current_config();
            crate::image_tools::spawn_split_window(w, h, rgba, dir, cfg.export_format);
        }
    }

    fn edit_pin_in_overlay(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        let payload = PIN_REG.with(|reg| {
            let r = reg.borrow();
            let handler = r.edit_handler.as_ref().map(Arc::clone)?;
            let st = r.windows.get(&raw)?;
            Some((handler, st.width, st.height, st.rgba.clone()))
        });
        if let Some((handler, w, h, rgba)) = payload {
            handler(w, h, rgba);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    fn show_context_menu(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        let menu_state = PIN_REG.with(|reg| {
            let r = reg.borrow();
            let st = r.windows.get(&raw)?;
            Some((
                st.click_through,
                st.collapsed,
                st.crop_mode,
                !r.closed_history.is_empty(),
            ))
        });
        let Some((click_through, collapsed, crop_mode, has_closed)) = menu_state else {
            return;
        };

        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_COPY, w!("复制原图 (Ctrl+C)"));
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_SAVE, w!("保存为 PNG (Ctrl+S)"));
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_OCR, w!("OCR 识别文字 (O)"));
            let crop_flags = if crop_mode {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(hmenu, crop_flags, IDM_CROP, w!("二次裁剪 (K)"));
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_EDIT_IN_OVERLAY, w!("贴图内标注 (E)"));
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_SPLIT_IMAGE, w!("图片切图 (Split)"));
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            let ct_flags = if click_through {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(hmenu, ct_flags, IDM_CLICK_THROUGH, w!("开启鼠标穿透 (Alt+T)"));

            let collapse_flags = if collapsed {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(hmenu, collapse_flags, IDM_COLLAPSE, w!("贴边收起 / 展开 (H)"));
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_RESET_ZOOM, w!("重置为 100% 缩放 (0)"));

            let restore_flags = if has_closed {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED | MF_DISABLED
            };
            let _ = AppendMenuW(hmenu, restore_flags, IDM_RESTORE_CLOSED, w!("恢复上次关闭的贴图"));
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            let _ = AppendMenuW(hmenu, MF_STRING, IDM_CLOSE_CURRENT, w!("关闭当前贴图 (Esc)"));
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_CLOSE_ALL, w!("关闭全部贴图"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = DestroyMenu(hmenu);

            match cmd.0 as usize {
                IDM_COPY => copy_pin_image(raw),
                IDM_SAVE => save_pin_image(raw),
                IDM_OCR => run_pin_ocr(raw),
                IDM_CROP => toggle_crop_mode(hwnd),
                IDM_EDIT_IN_OVERLAY => edit_pin_in_overlay(hwnd),
                IDM_SPLIT_IMAGE => split_pin_image(raw),
                IDM_CLICK_THROUGH => toggle_click_through(hwnd),
                IDM_COLLAPSE => toggle_collapse(hwnd),
                IDM_RESET_ZOOM => reset_zoom_and_opacity(hwnd),
                IDM_RESTORE_CLOSED => {
                    let _ = restore_last_closed_pin();
                }
                IDM_CLOSE_CURRENT => {
                    let _ = DestroyWindow(hwnd);
                }
                IDM_CLOSE_ALL => close_all_pin_windows(),
                _ => {}
            }
        }
    }

    unsafe fn draw_solid_border(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        win_w: i32,
        win_h: i32,
        color: COLORREF,
    ) {
        unsafe {
            let brush = CreateSolidBrush(color);
            let top_rc = RECT {
                left: 0,
                top: 0,
                right: win_w,
                bottom: BORDER_PX,
            };
            let bot_rc = RECT {
                left: 0,
                top: (win_h - BORDER_PX).max(0),
                right: win_w,
                bottom: win_h,
            };
            let left_rc = RECT {
                left: 0,
                top: 0,
                right: BORDER_PX,
                bottom: win_h,
            };
            let right_rc = RECT {
                left: (win_w - BORDER_PX).max(0),
                top: 0,
                right: win_w,
                bottom: win_h,
            };
            let _ = FillRect(hdc, &top_rc, brush);
            let _ = FillRect(hdc, &bot_rc, brush);
            let _ = FillRect(hdc, &left_rc, brush);
            let _ = FillRect(hdc, &right_rc, brush);
            let _ = DeleteObject(brush.into());
        }
    }

    unsafe fn draw_dashed_cyan_border(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        win_w: i32,
        win_h: i32,
    ) {
        unsafe {
            // Dark base behind dashes so gaps remain clearly visible on any background
            draw_solid_border(hdc, win_w, win_h, DARK_SLATE_COLORREF);

            let cyan_brush = CreateSolidBrush(CLICK_THROUGH_BORDER_COLORREF);
            let dash = 10;
            let stride = 15;

            // Top & bottom edges
            let mut x = 0;
            while x < win_w {
                let x_end = (x + dash).min(win_w);
                let top_seg = RECT {
                    left: x,
                    top: 0,
                    right: x_end,
                    bottom: BORDER_PX,
                };
                let bot_seg = RECT {
                    left: x,
                    top: (win_h - BORDER_PX).max(0),
                    right: x_end,
                    bottom: win_h,
                };
                let _ = FillRect(hdc, &top_seg, cyan_brush);
                let _ = FillRect(hdc, &bot_seg, cyan_brush);
                x += stride;
            }

            // Left & right edges
            let mut y = 0;
            while y < win_h {
                let y_end = (y + dash).min(win_h);
                let left_seg = RECT {
                    left: 0,
                    top: y,
                    right: BORDER_PX,
                    bottom: y_end,
                };
                let right_seg = RECT {
                    left: (win_w - BORDER_PX).max(0),
                    top: y,
                    right: win_w,
                    bottom: y_end,
                };
                let _ = FillRect(hdc, &left_seg, cyan_brush);
                let _ = FillRect(hdc, &right_seg, cyan_brush);
                y += stride;
            }

            let _ = DeleteObject(cyan_brush.into());
        }
    }

    unsafe fn draw_ui_text(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        text: &str,
        mut rect: RECT,
        color: COLORREF,
        font_height: i32,
        centered: bool,
    ) {
        unsafe {
            let font = CreateFontW(
                font_height,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Microsoft YaHei UI"),
            );
            let old_font = SelectObject(hdc, font.into());
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, color);
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let flags = if centered {
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
            } else {
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
            };
            let _ = DrawTextW(hdc, &mut wide, &mut rect, flags);
            SelectObject(hdc, old_font);
            let _ = DeleteObject(font.into());
        }
    }

    unsafe fn draw_rect_outline(
        hdc: windows::Win32::Graphics::Gdi::HDC,
        rc: RECT,
        thickness: i32,
        color: COLORREF,
    ) {
        if rc.right <= rc.left || rc.bottom <= rc.top {
            return;
        }
        unsafe {
            let brush = CreateSolidBrush(color);
            let top = RECT {
                left: rc.left,
                top: rc.top,
                right: rc.right,
                bottom: (rc.top + thickness).min(rc.bottom),
            };
            let bot = RECT {
                left: rc.left,
                top: (rc.bottom - thickness).max(rc.top),
                right: rc.right,
                bottom: rc.bottom,
            };
            let left = RECT {
                left: rc.left,
                top: rc.top,
                right: (rc.left + thickness).min(rc.right),
                bottom: rc.bottom,
            };
            let right = RECT {
                left: (rc.right - thickness).max(rc.left),
                top: rc.top,
                right: rc.right,
                bottom: rc.bottom,
            };
            let _ = FillRect(hdc, &top, brush);
            let _ = FillRect(hdc, &bot, brush);
            let _ = FillRect(hdc, &left, brush);
            let _ = FillRect(hdc, &right, brush);
            let _ = DeleteObject(brush.into());
        }
    }

    unsafe extern "system" fn pin_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let raw = hwnd.0 as isize;
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_SETCURSOR => {
                let cursor_id = PIN_REG.with(|reg| {
                    let r = reg.borrow();
                    let st = r.windows.get(&raw)?;
                    if st.collapsed {
                        return Some(IDC_SIZEALL);
                    }
                    if st.crop_mode {
                        return Some(IDC_CROSS);
                    }
                    if st.resizing != PinResizeEdge::None {
                        return Some(cursor_for_resize_edge(st.resizing));
                    }
                    let mut pt = POINT::default();
                    let mut rc = RECT::default();
                    if unsafe { GetCursorPos(&mut pt) }.is_ok()
                        && unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok()
                    {
                        let cx = pt.x - rc.left;
                        let cy = pt.y - rc.top;
                        let edge = hit_test_resize_edge(cx, cy, rc.right - rc.left, rc.bottom - rc.top);
                        return Some(cursor_for_resize_edge(edge));
                    }
                    Some(IDC_SIZEALL)
                });
                if let Some(cid) = cursor_id {
                    unsafe {
                        if let Ok(cur) = LoadCursorW(None, cid) {
                            SetCursor(Some(cur));
                        }
                    }
                    return LRESULT(1);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_PAINT => {
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let win_w = (rc.right - rc.left).max(1);
                    let win_h = (rc.bottom - rc.top).max(1);

                    PIN_REG.with(|reg| {
                        let r = reg.borrow();
                        let Some(st) = r.windows.get(&raw) else {
                            return;
                        };

                        if st.click_through {
                            draw_dashed_cyan_border(hdc, win_w, win_h);
                        } else if st.crop_mode {
                            draw_solid_border(hdc, win_w, win_h, CROP_AMBER_COLORREF);
                        } else {
                            draw_solid_border(hdc, win_w, win_h, BORDER_COLORREF);
                        }

                        if st.collapsed {
                            let inner = RECT {
                                left: BORDER_PX,
                                top: BORDER_PX,
                                right: (win_w - BORDER_PX).max(BORDER_PX),
                                bottom: (win_h - BORDER_PX).max(BORDER_PX),
                            };
                            let bg_brush = CreateSolidBrush(COLLAPSED_BG_COLORREF);
                            let _ = FillRect(hdc, &inner, bg_brush);
                            let _ = DeleteObject(bg_brush.into());

                            let text_rc = RECT {
                                left: inner.left + 8,
                                top: inner.top,
                                right: (inner.right - 8).max(inner.left + 8),
                                bottom: inner.bottom,
                            };
                            draw_ui_text(
                                hdc,
                                "已收起贴图 · 双击或按 H 展开",
                                text_rc,
                                LIGHT_TEXT_COLORREF,
                                -12,
                                true,
                            );
                            return;
                        }

                        // Blit image scaled inside border
                        let dst_w = (win_w - BORDER_PX * 2).max(1);
                        let dst_h = (win_h - BORDER_PX * 2).max(1);
                        let bmi = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: st.width as i32,
                                biHeight: -(st.height as i32), // top-down
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB.0,
                                ..Default::default()
                            },
                            ..Default::default()
                        };
                        SetStretchBltMode(hdc, HALFTONE);
                        let _ = SetBrushOrgEx(hdc, 0, 0, None);
                        let _ = StretchDIBits(
                            hdc,
                            BORDER_PX,
                            BORDER_PX,
                            dst_w,
                            dst_h,
                            0,
                            0,
                            st.width as i32,
                            st.height as i32,
                            Some(st.bgra_topdown.as_ptr().cast()),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );

                        // In-pin crop mode overlay
                        if st.crop_mode {
                            let mut hint = String::from("裁剪模式：拖拽选区 · Enter 确认 · Esc 取消");
                            if let (Some(start), Some(end)) = (st.crop_start, st.crop_end) {
                                let sel = normalized_crop_client_rect(start, end, win_w, win_h);
                                if sel.right - sel.left >= 2 && sel.bottom - sel.top >= 2 {
                                    draw_rect_outline(hdc, sel, 2, CROP_AMBER_COLORREF);
                                    let inner_sel = RECT {
                                        left: sel.left + 2,
                                        top: sel.top + 2,
                                        right: sel.right - 2,
                                        bottom: sel.bottom - 2,
                                    };
                                    draw_rect_outline(hdc, inner_sel, 1, WHITE_COLORREF);
                                    if let Some((_, _, cw, ch)) = map_client_crop_to_source(
                                        sel, dst_w, dst_h, st.width, st.height,
                                    ) {
                                        hint = format!("选区 {cw}×{ch} · Enter 确认 · Esc 取消");
                                    }
                                }
                            }

                            let bar_w = (dst_w.min(260)).max(120);
                            let bar_h = 22.min(dst_h);
                            if bar_h >= 16 {
                                let bar_rc = RECT {
                                    left: BORDER_PX + 4,
                                    top: BORDER_PX + 4,
                                    right: (BORDER_PX + 4 + bar_w).min(win_w - BORDER_PX),
                                    bottom: (BORDER_PX + 4 + bar_h).min(win_h - BORDER_PX),
                                };
                                let pill_brush = CreateSolidBrush(DARK_SLATE_COLORREF);
                                let _ = FillRect(hdc, &bar_rc, pill_brush);
                                let _ = DeleteObject(pill_brush.into());
                                draw_rect_outline(hdc, bar_rc, 1, CROP_AMBER_COLORREF);

                                let text_rc = RECT {
                                    left: bar_rc.left + 6,
                                    top: bar_rc.top,
                                    right: (bar_rc.right - 6).max(bar_rc.left + 6),
                                    bottom: bar_rc.bottom,
                                };
                                draw_ui_text(
                                    hdc,
                                    &hint,
                                    text_rc,
                                    LIGHT_TEXT_COLORREF,
                                    -11,
                                    false,
                                );
                            }
                        }
                    });
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                unsafe {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let win_w = (rc.right - rc.left).max(1);
                    let win_h = (rc.bottom - rc.top).max(1);

                    let mut client_pt = pt;
                    let _ = ScreenToClient(hwnd, &mut client_pt);

                    let started_crop = PIN_REG.with(|reg| {
                        let mut r = reg.borrow_mut();
                        let Some(st) = r.windows.get_mut(&raw) else {
                            return false;
                        };
                        if st.crop_mode && !st.collapsed {
                            let cx = client_pt.x.clamp(BORDER_PX, (win_w - BORDER_PX).max(BORDER_PX));
                            let cy = client_pt.y.clamp(BORDER_PX, (win_h - BORDER_PX).max(BORDER_PX));
                            st.crop_dragging = true;
                            st.crop_start = Some((cx, cy));
                            st.crop_end = Some((cx, cy));
                            true
                        } else if !st.collapsed {
                            let edge = hit_test_resize_edge(client_pt.x, client_pt.y, win_w, win_h);
                            if edge != PinResizeEdge::None {
                                st.resizing = edge;
                                st.resize_orig_rect = rc;
                                st.resize_start_pt = pt;
                                st.dragging = false;
                            } else {
                                st.resizing = PinResizeEdge::None;
                                st.dragging = true;
                                st.drag_offset_x = pt.x - rc.left;
                                st.drag_offset_y = pt.y - rc.top;
                            }
                            false
                        } else {
                            st.resizing = PinResizeEdge::None;
                            st.dragging = true;
                            st.drag_offset_x = pt.x - rc.left;
                            st.drag_offset_y = pt.y - rc.top;
                            false
                        }
                    });
                    SetCapture(hwnd);
                    if started_crop {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let mode = PIN_REG.with(|reg| {
                    reg.borrow().windows.get(&raw).map(|st| {
                        (
                            st.crop_mode && st.crop_dragging,
                            st.resizing,
                            st.resize_orig_rect,
                            st.resize_start_pt,
                            st.width,
                            st.height,
                            st.dragging,
                            st.drag_offset_x,
                            st.drag_offset_y,
                        )
                    })
                });
                if let Some((
                    crop_drag,
                    resize_edge,
                    orig_rc,
                    start_pt,
                    src_w,
                    src_h,
                    win_drag,
                    ox,
                    oy,
                )) = mode
                {
                    if crop_drag {
                        unsafe {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            let _ = ScreenToClient(hwnd, &mut pt);
                            let mut rc = RECT::default();
                            let _ = GetWindowRect(hwnd, &mut rc);
                            let win_w = (rc.right - rc.left).max(1);
                            let win_h = (rc.bottom - rc.top).max(1);
                            let cx = pt.x.clamp(BORDER_PX, (win_w - BORDER_PX).max(BORDER_PX));
                            let cy = pt.y.clamp(BORDER_PX, (win_h - BORDER_PX).max(BORDER_PX));
                            PIN_REG.with(|reg| {
                                if let Some(st) = reg.borrow_mut().windows.get_mut(&raw) {
                                    st.crop_end = Some((cx, cy));
                                }
                            });
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else if resize_edge != PinResizeEdge::None {
                        unsafe {
                            let mut pt = POINT::default();
                            if GetCursorPos(&mut pt).is_ok() && src_w > 0 && src_h > 0 {
                                let dx = pt.x - start_pt.x;
                                let dy = pt.y - start_pt.y;
                                let orig_img_w = (orig_rc.right - orig_rc.left - BORDER_PX * 2).max(24);
                                let orig_img_h = (orig_rc.bottom - orig_rc.top - BORDER_PX * 2).max(24);

                                let target_scale_f = match resize_edge {
                                    PinResizeEdge::Left => (orig_img_w - dx) as f64 / src_w as f64,
                                    PinResizeEdge::Right => (orig_img_w + dx) as f64 / src_w as f64,
                                    PinResizeEdge::Top => (orig_img_h - dy) as f64 / src_h as f64,
                                    PinResizeEdge::Bottom => (orig_img_h + dy) as f64 / src_h as f64,
                                    PinResizeEdge::TopLeft => {
                                        let sx = (orig_img_w - dx) as f64 / src_w as f64;
                                        let sy = (orig_img_h - dy) as f64 / src_h as f64;
                                        if dx.abs() >= dy.abs() { sx } else { sy }
                                    }
                                    PinResizeEdge::TopRight => {
                                        let sx = (orig_img_w + dx) as f64 / src_w as f64;
                                        let sy = (orig_img_h - dy) as f64 / src_h as f64;
                                        if dx.abs() >= dy.abs() { sx } else { sy }
                                    }
                                    PinResizeEdge::BottomLeft => {
                                        let sx = (orig_img_w - dx) as f64 / src_w as f64;
                                        let sy = (orig_img_h + dy) as f64 / src_h as f64;
                                        if dx.abs() >= dy.abs() { sx } else { sy }
                                    }
                                    PinResizeEdge::BottomRight => {
                                        let sx = (orig_img_w + dx) as f64 / src_w as f64;
                                        let sy = (orig_img_h + dy) as f64 / src_h as f64;
                                        if dx.abs() >= dy.abs() { sx } else { sy }
                                    }
                                    PinResizeEdge::None => 1.0,
                                };

                                let new_pct = ((target_scale_f * 100.0).round() as i32).clamp(25, 300);
                                let (nw, nh) = scaled_window_dims(src_w, src_h, new_pct);

                                let nx = match resize_edge {
                                    PinResizeEdge::Left
                                    | PinResizeEdge::TopLeft
                                    | PinResizeEdge::BottomLeft => orig_rc.right - nw,
                                    PinResizeEdge::Top | PinResizeEdge::Bottom => {
                                        (orig_rc.left + orig_rc.right - nw) / 2
                                    }
                                    _ => orig_rc.left,
                                };
                                let ny = match resize_edge {
                                    PinResizeEdge::Top
                                    | PinResizeEdge::TopLeft
                                    | PinResizeEdge::TopRight => orig_rc.bottom - nh,
                                    PinResizeEdge::Left | PinResizeEdge::Right => {
                                        (orig_rc.top + orig_rc.bottom - nh) / 2
                                    }
                                    _ => orig_rc.top,
                                };

                                PIN_REG.with(|reg| {
                                    if let Some(st) = reg.borrow_mut().windows.get_mut(&raw) {
                                        st.scale_pct = new_pct;
                                    }
                                });
                                let _ = SetWindowPos(
                                    hwnd,
                                    Some(HWND_TOPMOST),
                                    nx,
                                    ny,
                                    nw,
                                    nh,
                                    SWP_NOACTIVATE,
                                );
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    } else if win_drag {
                        unsafe {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                pt.x - ox,
                                pt.y - oy,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                            );
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let was_crop_drag = PIN_REG.with(|reg| {
                    let mut r = reg.borrow_mut();
                    let Some(st) = r.windows.get_mut(&raw) else {
                        return false;
                    };
                    st.dragging = false;
                    st.resizing = PinResizeEdge::None;
                    let cd = st.crop_dragging;
                    st.crop_dragging = false;
                    cd
                });
                unsafe {
                    let _ = ReleaseCapture();
                    if was_crop_drag {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let state_flags = PIN_REG.with(|reg| {
                    reg.borrow()
                        .windows
                        .get(&raw)
                        .map(|st| (st.collapsed, st.crop_mode))
                });
                match state_flags {
                    Some((true, _)) => {
                        toggle_collapse(hwnd);
                    }
                    Some((false, true)) => {
                        let _ = confirm_crop(hwnd);
                    }
                    _ => unsafe {
                        let _ = DestroyWindow(hwnd);
                    },
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                show_context_menu(hwnd);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as i32;
                let step = if delta > 0 { 10 } else { -10 };
                let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };

                if ctrl_down {
                    // Ctrl + Wheel: adjust opacity 20% ~ 100%
                    let new_alpha = PIN_REG.with(|reg| {
                        let mut r = reg.borrow_mut();
                        let st = r.windows.get_mut(&raw)?;
                        st.opacity_pct = (st.opacity_pct + step).clamp(20, 100);
                        Some(opacity_pct_to_alpha(st.opacity_pct))
                    });
                    if let Some(alpha) = new_alpha {
                        unsafe {
                            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                        }
                    }
                } else {
                    // Wheel: smooth zoom 25% ~ 300% centered on current window center
                    let new_dims = PIN_REG.with(|reg| {
                        let mut r = reg.borrow_mut();
                        let st = r.windows.get_mut(&raw)?;
                        if st.collapsed {
                            return None;
                        }
                        st.scale_pct = (st.scale_pct + step).clamp(25, 300);
                        Some(scaled_window_dims(st.width, st.height, st.scale_pct))
                    });
                    if let Some((nw, nh)) = new_dims {
                        unsafe {
                            let mut rc = RECT::default();
                            let _ = GetWindowRect(hwnd, &mut rc);
                            let cx = (rc.left + rc.right) / 2;
                            let cy = (rc.top + rc.bottom) / 2;
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                cx - nw / 2,
                                cy - nh / 2,
                                nw,
                                nh,
                                SWP_NOACTIVATE,
                            );
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_SYSKEYDOWN => {
                let vk = wparam.0 as u16;
                let alt_down = (lparam.0 & (1 << 29)) != 0
                    || unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
                if alt_down && vk == b'T' as u16 {
                    toggle_click_through(hwnd);
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                let alt_down = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };

                if alt_down && vk == b'T' as u16 {
                    toggle_click_through(hwnd);
                    return LRESULT(0);
                }

                if vk == VK_ESCAPE.0 {
                    let cancelled_crop = PIN_REG.with(|reg| {
                        let mut r = reg.borrow_mut();
                        let Some(st) = r.windows.get_mut(&raw) else {
                            return false;
                        };
                        if st.crop_mode {
                            st.crop_mode = false;
                            st.crop_dragging = false;
                            st.crop_start = None;
                            st.crop_end = None;
                            true
                        } else {
                            false
                        }
                    });
                    if cancelled_crop {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    } else {
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
                    return LRESULT(0);
                }

                if vk == VK_RETURN.0 {
                    if confirm_crop(hwnd) {
                        return LRESULT(0);
                    }
                }

                if ctrl_down && vk == b'C' as u16 {
                    copy_pin_image(raw);
                    return LRESULT(0);
                }
                if ctrl_down && vk == b'S' as u16 {
                    save_pin_image(raw);
                    return LRESULT(0);
                }
                if !ctrl_down && !alt_down && vk == b'O' as u16 {
                    run_pin_ocr(raw);
                    return LRESULT(0);
                }
                if !ctrl_down && !alt_down && vk == b'K' as u16 {
                    toggle_crop_mode(hwnd);
                    return LRESULT(0);
                }
                if !ctrl_down && !alt_down && vk == b'E' as u16 {
                    edit_pin_in_overlay(hwnd);
                    return LRESULT(0);
                }
                if !ctrl_down && !alt_down && vk == b'H' as u16 {
                    toggle_collapse(hwnd);
                    return LRESULT(0);
                }
                if !ctrl_down && !alt_down && (vk == b'0' as u16 || vk == VK_NUMPAD0.0) {
                    reset_zoom_and_opacity(hwnd);
                    return LRESULT(0);
                }

                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DESTROY => {
                let mut rc = RECT::default();
                let has_rect = unsafe { GetWindowRect(hwnd, &mut rc).is_ok() };
                PIN_REG.with(|reg| {
                    let mut r = reg.borrow_mut();
                    if let Some(st) = r.windows.remove(&raw) {
                        let req = PinRequest {
                            width: st.width,
                            height: st.height,
                            rgba: st.rgba,
                            screen_x: has_rect.then_some(rc.left + BORDER_PX),
                            screen_y: has_rect.then_some(rc.top + BORDER_PX),
                            save_dir: st.save_dir,
                            auto_copy_on_save: st.auto_copy_on_save,
                        };
                        r.closed_history.push(req);
                        if r.closed_history.len() > MAX_CLOSED_HISTORY {
                            r.closed_history.remove(0);
                        }
                    }
                    if let Some(c) = &r.counter {
                        c.store(r.windows.len(), Ordering::SeqCst);
                    }
                });
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}
