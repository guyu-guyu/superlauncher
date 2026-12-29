//! Smart desktop window boundary detection for zero-latency magnetic hover snapping.
//!
//! Enumerates all visible top-level windows in Z-Order (front to back) using
//! `EnumWindows` + `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` right before
//! freezing the screen, excluding cloaked UWP windows, minimized windows, desktop
//! shells, and SuperLauncher's own windows.

use crate::capture::ScreenRect;

/// A visible top-level window snapshot in virtual-frame local coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedWindow {
    pub rect: ScreenRect,
    pub title: String,
}

/// Hit-test a list of Z-order sorted windows (front-to-back) and return the topmost
/// window rectangle containing `(x, y)`.
pub fn hit_test_window(windows: &[DetectedWindow], x: i32, y: i32) -> Option<ScreenRect> {
    windows
        .iter()
        .find(|w| w.rect.contains(x, y))
        .map(|w| w.rect)
}

/// Enumerate all visible desktop windows in Z-order, converted to virtual-frame local coordinates.
pub fn enumerate_visible_windows(
    origin_x: i32,
    origin_y: i32,
    frame_w: i32,
    frame_h: i32,
) -> Vec<DetectedWindow> {
    #[cfg(target_os = "windows")]
    {
        win_detect::enumerate(origin_x, origin_y, frame_w, frame_h)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (origin_x, origin_y, frame_w, frame_h);
        Vec::new()
    }
}

#[cfg(target_os = "windows")]
mod win_detect {
    use std::ffi::c_void;

    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        WS_EX_TOOLWINDOW,
    };
    use windows::core::BOOL;

    use super::DetectedWindow;
    use crate::capture::ScreenRect;

    struct EnumCtx {
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
        own_pid: u32,
        results: Vec<DetectedWindow>,
    }

    pub fn enumerate(
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
    ) -> Vec<DetectedWindow> {
        let mut ctx = EnumCtx {
            origin_x,
            origin_y,
            frame_w,
            frame_h,
            own_pid: std::process::id(),
            results: Vec::with_capacity(48),
        };
        unsafe {
            let _ = EnumWindows(
                Some(enum_proc),
                LPARAM((&mut ctx as *mut EnumCtx) as isize),
            );
        }
        ctx.results
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == ctx.own_pid {
                return BOOL(1);
            }

            // Skip invisible UWP/virtual-desktop cloaked windows
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }

            // Skip pure tool windows unless they are taskbar
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let mut class_buf = [0u16; 128];
            let cls_len = GetClassNameW(hwnd, &mut class_buf);
            let cls = if cls_len > 0 {
                String::from_utf16_lossy(&class_buf[..cls_len as usize])
            } else {
                String::new()
            };

            if matches!(
                cls.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Windows.UI.Core.CoreWindow"
                    | "SuperLauncherScreenshotOverlay"
                    | "SuperLauncherPinWindow"
                    | "SuperLauncherOnTopBorderClass"
            ) {
                return BOOL(1);
            }

            if (ex_style & WS_EX_TOOLWINDOW.0) != 0
                && !matches!(cls.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
            {
                return BOOL(1);
            }

            let mut rect = RECT::default();
            let dwm_ok = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut RECT).cast::<c_void>(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok();
            if !dwm_ok || rect.right <= rect.left || rect.bottom <= rect.top {
                if GetWindowRect(hwnd, &mut rect).is_err() {
                    return BOOL(1);
                }
            }

            let local = ScreenRect::new(
                rect.left - ctx.origin_x,
                rect.top - ctx.origin_y,
                rect.right - rect.left,
                rect.bottom - rect.top,
            )
            .clamp_to_bounds(ctx.frame_w, ctx.frame_h);

            if local.width < 24 || local.height < 24 {
                return BOOL(1);
            }

            let title_len = GetWindowTextLengthW(hwnd);
            let title = if title_len > 0 {
                let mut buf = vec![0u16; (title_len + 1) as usize];
                let copied = GetWindowTextW(hwnd, &mut buf);
                String::from_utf16_lossy(&buf[..copied as usize])
            } else {
                cls
            };

            ctx.results.push(DetectedWindow { rect: local, title });
        }
        BOOL(1)
    }
}
