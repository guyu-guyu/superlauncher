//! Desktop Pin-to-Screen native Win32 topmost window (`WS_POPUP | WS_EX_TOPMOST |
//! WS_EX_TOOLWINDOW | WS_EX_LAYERED`) with `2px` Electric Blue `#4F8CFF` border.
//!
//! Supported interactions:
//! - Left-drag to move
//! - Mouse wheel to zoom (`25% ~ 300%`)
//! - `Ctrl + Wheel` to adjust opacity (`20% ~ 100%`)
//! - `Ctrl + C` to copy full-resolution image (`PNG` + `CF_DIBV5`)
//! - `Ctrl + S` to save full-resolution PNG to `save_dir`
//! - `O` to run Windows native offline OCR and copy text
//! - `Esc` or Left double-click to close and free pixel buffers immediately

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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateSolidBrush, DIB_RGB_COLORS,
        DeleteObject, EndPaint, FillRect, HALFTONE, InvalidateRect, PAINTSTRUCT, SRCCOPY,
        SetBrushOrgEx, SetStretchBltMode, StretchDIBits,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetSystemMetrics,
        GetWindowRect, HWND_TOPMOST, IDC_SIZEALL, LWA_ALPHA, LoadCursorW, RegisterClassW,
        SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
        SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_DESTROY, WM_ERASEBKGND,
        WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
        WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::PinRequest;
    use crate::capture::{save_rgba_png_to_dir, write_image_to_clipboard, write_text_to_clipboard};
    use crate::ocr_win::recognize_rgba_offline;

    const PIN_CLASS_NAME: PCWSTR = w!("SuperLauncherPinWindow");
    const BORDER_PX: i32 = 2;
    /// Electric Blue `#4F8CFF` in Win32 `COLORREF` (`0x00BBGGRR`).
    const BORDER_COLORREF: COLORREF = COLORREF(0x00FF_8C4F);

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
    }

    struct PinRegistry {
        windows: HashMap<isize, PinState>,
        counter: Option<Arc<AtomicUsize>>,
    }

    thread_local! {
        static PIN_REG: RefCell<PinRegistry> = RefCell::new(PinRegistry {
            windows: HashMap::new(),
            counter: None,
        });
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
        if req.width == 0 || req.height == 0 || req.rgba.len() != (req.width * req.height * 4) as usize {
            return;
        }

        let mut bgra_topdown = Vec::with_capacity(req.rgba.len());
        for px in req.rgba.chunks_exact(4) {
            bgra_topdown.push(px[2]);
            bgra_topdown.push(px[1]);
            bgra_topdown.push(px[0]);
            bgra_topdown.push(255);
        }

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

    unsafe extern "system" fn pin_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let raw = hwnd.0 as isize;
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rc);
                    let win_w = (rc.right - rc.left).max(1);
                    let win_h = (rc.bottom - rc.top).max(1);

                    // Draw 2px Electric Blue border
                    let border_brush = CreateSolidBrush(BORDER_COLORREF);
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
                    let _ = FillRect(hdc, &top_rc, border_brush);
                    let _ = FillRect(hdc, &bot_rc, border_brush);
                    let _ = FillRect(hdc, &left_rc, border_brush);
                    let _ = FillRect(hdc, &right_rc, border_brush);
                    let _ = DeleteObject(border_brush.into());

                    // Blit image scaled inside border
                    let dst_w = (win_w - BORDER_PX * 2).max(1);
                    let dst_h = (win_h - BORDER_PX * 2).max(1);
                    PIN_REG.with(|reg| {
                        if let Some(st) = reg.borrow().windows.get(&raw) {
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
                    PIN_REG.with(|reg| {
                        if let Some(st) = reg.borrow_mut().windows.get_mut(&raw) {
                            st.dragging = true;
                            st.drag_offset_x = pt.x - rc.left;
                            st.drag_offset_y = pt.y - rc.top;
                        }
                    });
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let drag_info = PIN_REG.with(|reg| {
                    reg.borrow()
                        .windows
                        .get(&raw)
                        .and_then(|st| st.dragging.then_some((st.drag_offset_x, st.drag_offset_y)))
                });
                if let Some((ox, oy)) = drag_info {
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
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                PIN_REG.with(|reg| {
                    if let Some(st) = reg.borrow_mut().windows.get_mut(&raw) {
                        st.dragging = false;
                    }
                });
                unsafe {
                    let _ = ReleaseCapture();
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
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
                        Some(((st.opacity_pct as u32 * 255) / 100).clamp(51, 255) as u8)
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
                        st.scale_pct = (st.scale_pct + step).clamp(25, 300);
                        let img_w = ((st.width as i64 * st.scale_pct as i64) / 100).max(24) as i32;
                        let img_h = ((st.height as i64 * st.scale_pct as i64) / 100).max(24) as i32;
                        Some((img_w + BORDER_PX * 2, img_h + BORDER_PX * 2))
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
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                if vk == VK_ESCAPE.0 {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                if ctrl_down && vk == b'C' as u16 {
                    let payload = PIN_REG.with(|reg| {
                        reg.borrow()
                            .windows
                            .get(&raw)
                            .map(|st| (st.width, st.height, st.rgba.clone()))
                    });
                    if let Some((w, h, rgba)) = payload {
                        if let Err(err) = write_image_to_clipboard(&rgba, w, h) {
                            log::warn!("Pin window Ctrl+C copy failed: {err}");
                        }
                    }
                    return LRESULT(0);
                }
                if ctrl_down && vk == b'S' as u16 {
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
                            Err(err) => log::warn!("Pin window Ctrl+S save failed: {err}"),
                        }
                    }
                    return LRESULT(0);
                }
                if !ctrl_down && vk == b'O' as u16 {
                    let payload = PIN_REG.with(|reg| {
                        reg.borrow()
                            .windows
                            .get(&raw)
                            .map(|st| (st.width, st.height, st.rgba.clone()))
                    });
                    if let Some((w, h, rgba)) = payload {
                        let _ = std::thread::Builder::new()
                            .name("sl-pin-ocr".into())
                            .spawn(move || match recognize_rgba_offline(&rgba, w, h) {
                                Ok(text) if !text.is_empty() => {
                                    let _ = write_text_to_clipboard(&text);
                                }
                                Ok(_) => {
                                    log::info!("Pin OCR completed: no text detected");
                                }
                                Err(err) => {
                                    log::warn!("Pin OCR failed: {err}");
                                }
                            });
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DESTROY => {
                PIN_REG.with(|reg| {
                    let mut r = reg.borrow_mut();
                    r.windows.remove(&raw);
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
