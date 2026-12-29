//! Win32 window styling helpers (Win11 rounded corners, matching border color,
//! acrylic backdrop, topmost/toolwindow flags, reliable show/hide & foreground focus).

/// Query Windows user theme preference from
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
///
/// Returns `true` for dark mode (`AppsUseLightTheme == 0`), `false` for light mode (`1`),
/// and defaults to `true` if the registry key cannot be read or on non-Windows platforms.
pub fn system_prefers_dark_theme() -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use std::mem::size_of;
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW,
        };
        use windows_core::w;

        let mut value: u32 = 0;
        let mut size: u32 = size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        if status == ERROR_SUCCESS {
            value == 0
        } else {
            true
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

/// Dynamically update Win11 DWM immersive dark mode and 1px native window border color
/// (`#2A2F3A` in dark mode, `#D0D7E2` in light mode).
pub fn apply_window_theme(hwnd_raw: isize, is_dark: bool) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use std::mem::size_of;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);

        let dark: i32 = if is_dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );

        // COLORREF is 0x00BBGGRR: dark `#2A2F3A` -> 0x003A_2F2A, light `#D0D7E2` -> 0x00E2_D7D0
        let border_color: u32 = if is_dark { 0x003A_2F2A } else { 0x00E2_D7D0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd_raw, is_dark);
    }
}

/// Configure the launcher HWND with dark title/backdrop, Win11 native 8px rounded
/// corners (`DWMWCP_ROUND`), crisp native 1px border (`#2A2F3A`), transient acrylic
/// blur, topmost z-order, and tool-window flag (hides taskbar icon).
pub fn configure_launcher_window(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use std::mem::size_of;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR,
            DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND,
            DwmSetWindowAttribute,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SetWindowLongPtrW, SetWindowPos, WS_EX_TOOLWINDOW,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);

        // Dark mode attribute
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );

        // Native Windows 11 rounded corners (8px radius, hardware antialiased)
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        // Native 1px Win11 border matching `#2A2F3A` (COLORREF is 0x00BBGGRR)
        let border_color: u32 = 0x003A_2F2A;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );

        // Transient acrylic backdrop on Windows 11 (22H2+)
        let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const c_void,
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );

        // Hide from taskbar (tray-only)
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | WS_EX_TOOLWINDOW.0 as isize);

        // Keep topmost
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );

        apply_app_window_icon(hwnd_raw);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Configure the standalone built-in mini terminal HWND with dark mode, Win11 native
/// rounded corners (`DWMWCP_ROUND`), `#2A2F3A` native border, and acrylic backdrop
/// (without forcing topmost or hiding from Alt+Tab).
pub fn configure_terminal_window(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use std::mem::size_of;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{
            DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR,
            DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMSBT_TRANSIENTWINDOW, DWMWCP_ROUND,
            DwmSetWindowAttribute,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);

        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const c_void,
            size_of::<i32>() as u32,
        );

        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let border_color: u32 = 0x003A_2F2A;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );

        let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const c_void,
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );

        apply_app_window_icon(hwnd_raw);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Attach the executable's embedded brand `.ico` (resource ID 1) to `hwnd_raw`
/// via `WM_SETICON` (`ICON_BIG` 32x32 + `ICON_SMALL` 16x16) so taskbar and Alt+Tab
/// display the SuperLauncher brand icon.
pub fn apply_app_window_icon(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, SendMessageW,
            WM_SETICON,
        };
        use windows_core::PCWSTR;

        let Ok(hmodule) = GetModuleHandleW(None) else {
            return;
        };
        let hinstance = HINSTANCE(hmodule.0);
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let res_id = PCWSTR(1usize as *const u16);

        if let Ok(big_icon) = LoadImageW(
            Some(hinstance),
            res_id,
            IMAGE_ICON,
            32,
            32,
            LR_SHARED | LR_DEFAULTSIZE,
        ) {
            if !big_icon.is_invalid() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(big_icon.0 as isize)),
                );
            }
        }

        if let Ok(small_icon) =
            LoadImageW(Some(hinstance), res_id, IMAGE_ICON, 16, 16, LR_SHARED)
        {
            if !small_icon.is_invalid() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(small_icon.0 as isize)),
                );
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Show a normal (non-topmost) window such as the built-in terminal and bring it to foreground.
pub fn show_and_focus_normal_window(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, SW_SHOW, SetForegroundWindow,
            ShowWindow,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);
        let fg = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let cur_tid = GetCurrentThreadId();

        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(fg_tid, cur_tid, true).as_bool();

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, false);
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Show the launcher window and reliably bring it to the foreground with keyboard focus.
pub fn show_and_focus_window(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId, HWND_TOPMOST, SW_SHOW, SWP_NOMOVE,
            SWP_NOSIZE, SetForegroundWindow, SetWindowPos, ShowWindow,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);
        let fg = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let cur_tid = GetCurrentThreadId();

        let attached = fg_tid != 0 && fg_tid != cur_tid
            && AttachThreadInput(fg_tid, cur_tid, true).as_bool();

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE,
        );
        let _ = SetForegroundWindow(hwnd);

        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, false);
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Hide the launcher window asynchronously without triggering synchronous WndProc re-entry.
pub fn hide_window(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindowAsync};

        let hwnd = HWND(hwnd_raw as *mut c_void);
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Initiate native Windows caption drag asynchronously (`PostMessageW`) so users
/// can drag the frameless launcher panel without blocking or re-entering WndProc.
pub fn begin_window_drag(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
        use windows::Win32::UI::WindowsAndMessaging::{HTCAPTION, PostMessageW, WM_NCLBUTTONDOWN};

        let hwnd = HWND(hwnd_raw as *mut c_void);
        let _ = ReleaseCapture();
        let _ = PostMessageW(
            Some(hwnd),
            WM_NCLBUTTONDOWN,
            WPARAM(HTCAPTION as usize),
            LPARAM(0),
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = hwnd_raw;
    }
}

/// Pure coordinate calculation for positioning a popup window near the mouse cursor
/// while clamping all four edges strictly inside the monitor's work area (`rcWork`).
#[allow(clippy::too_many_arguments)]
pub fn clamp_popup_to_work_area(
    cursor_x: i32,
    cursor_y: i32,
    win_w: i32,
    win_h: i32,
    work_left: i32,
    work_top: i32,
    work_right: i32,
    work_bottom: i32,
    margin: i32,
) -> (i32, i32) {
    let min_x = work_left + margin;
    let min_y = work_top + margin;
    let max_x = (work_right - margin - win_w).max(min_x);
    let max_y = (work_bottom - margin - win_h).max(min_y);

    // Slight natural offset from the cursor so the pointer lands near the top-left of the panel
    let desired_x = cursor_x - 24;
    let desired_y = cursor_y + 12;

    let clamped_x = desired_x.clamp(min_x, max_x);
    let clamped_y = desired_y.clamp(min_y, max_y);
    (clamped_x, clamped_y)
}

/// Move `hwnd_raw` near the current mouse cursor on the nearest monitor's work area,
/// clamping all four edges so the window never overflows off-screen or behind the taskbar.
pub fn position_window_at_cursor(hwnd_raw: isize, fallback_w: i32, fallback_h: i32) {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use std::mem::size_of;
        use windows::Win32::Foundation::{HWND, POINT, RECT};
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            GetCursorPos, GetWindowRect, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE, SetWindowPos,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return;
        }

        let mut rect = RECT::default();
        let (win_w, win_h) = if GetWindowRect(hwnd, &mut rect).is_ok()
            && (rect.right - rect.left) > 0
            && (rect.bottom - rect.top) > 0
        {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (fallback_w.max(100), fallback_h.max(100))
        };

        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return;
        }

        let work = mi.rcWork;
        let (x, y) = clamp_popup_to_work_area(
            pt.x,
            pt.y,
            win_w,
            win_h,
            work.left,
            work.top,
            work.right,
            work.bottom,
            8,
        );

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd_raw, fallback_w, fallback_h);
    }
}

#[cfg(test)]
mod tests {
    use super::clamp_popup_to_work_area;

    #[test]
    fn clamp_popup_keeps_window_inside_work_area_on_all_edges() {
        // 1920x1040 work area (40px taskbar at bottom), 420x600 compact clipboard window
        // 1. Center of screen -> stays near cursor
        let (x, y) = clamp_popup_to_work_area(800, 300, 420, 600, 0, 0, 1920, 1040, 8);
        assert_eq!((x, y), (776, 312));

        // 2. Bottom-right corner -> clamped strictly inside right & bottom edges
        let (x, y) = clamp_popup_to_work_area(1910, 1030, 420, 600, 0, 0, 1920, 1040, 8);
        assert_eq!(x, 1920 - 8 - 420);
        assert_eq!(y, 1040 - 8 - 600);
        assert!(x + 420 <= 1920 - 8);
        assert!(y + 600 <= 1040 - 8);

        // 3. Top-left corner -> clamped to margin
        let (x, y) = clamp_popup_to_work_area(0, 0, 420, 600, 0, 0, 1920, 1040, 8);
        assert_eq!((x, y), (8, 12));

        // 4. Secondary monitor on the left (negative coordinates)
        let (x, y) = clamp_popup_to_work_area(-50, 900, 420, 600, -1920, 0, 0, 1040, 8);
        assert_eq!(x, -8 - 420);
        assert_eq!(y, 1040 - 8 - 600);
    }
}
