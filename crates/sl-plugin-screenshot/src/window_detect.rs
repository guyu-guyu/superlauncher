//! Smart desktop window & UI element boundary detection for zero-latency magnetic hover snapping.
//!
//! Enumerates all visible top-level windows in Z-Order (front to back) using
//! `EnumWindows` + `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` right before
//! freezing the screen, excluding cloaked UWP windows, minimized windows, desktop
//! shells, and SuperLauncher's own windows.
//!
//! Also provides Windows UI Automation (`IUIAutomation`) + `EnumChildWindows` element-level
//! detection with spatial caching and time-budgeted pre-capture collection.

use crate::capture::ScreenRect;

/// A visible top-level window (or UI element) snapshot in virtual-frame local coordinates.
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

#[inline]
fn rect_is_inside(inner: ScreenRect, outer: ScreenRect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

/// Hit-test Z-order sorted top-level `windows` and collected child `elements`.
///
/// - When `prefer_element` is `false`, returns [`hit_test_window(windows, x, y)`].
/// - When `prefer_element` is `true`, finds the topmost visible window containing `(x, y)`,
///   then returns the smallest non-empty element strictly inside that window containing `(x, y)`
///   (preventing elements from background windows from leaking through), falling back to the
///   frontmost window rect if no child element matches.
pub fn hit_test_best_rect(
    windows: &[DetectedWindow],
    elements: &[DetectedWindow],
    x: i32,
    y: i32,
    prefer_element: bool,
) -> Option<ScreenRect> {
    if !prefer_element {
        return hit_test_window(windows, x, y);
    }

    let front_win = hit_test_window(windows, x, y)?;
    elements
        .iter()
        .filter(|e| {
            !e.rect.is_empty() && e.rect.contains(x, y) && rect_is_inside(e.rect, front_win)
        })
        .min_by_key(|e| (e.rect.width as i64) * (e.rect.height as i64))
        .map(|e| e.rect)
        .or(Some(front_win))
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

/// Pre-capture UI element collector for the topmost `max_windows` visible windows.
///
/// Intended to be called immediately before freezing the screen (when the screenshot overlay
/// does not exist yet). Uses Windows UI Automation (`ElementFromHandle` + `FindAll`) with a
/// strict time budget and per-window element cap, supplemented by `EnumChildWindows` for
/// classic Win32 applications.
///
/// Returned rects are deduplicated, filtered to exclude tiny (`< 16×16`) and giant
/// window/full-screen duplicates, and sorted by smallest area first.
pub fn enumerate_ui_elements_for_top_windows(
    origin_x: i32,
    origin_y: i32,
    frame_w: i32,
    frame_h: i32,
    max_windows: usize,
) -> Vec<DetectedWindow> {
    if max_windows == 0 || frame_w <= 0 || frame_h <= 0 {
        return Vec::new();
    }
    #[cfg(target_os = "windows")]
    {
        win_detect::enumerate_ui_elements(origin_x, origin_y, frame_w, frame_h, max_windows)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (origin_x, origin_y, frame_w, frame_h, max_windows);
        Vec::new()
    }
}

/// Live UI Automation point-query detector with 6px spatial grid caching.
///
/// Initializes COM (`COINIT_APARTMENTTHREADED`, tolerating `RPC_E_CHANGED_MODE`) and
/// `CUIAutomation` on Windows, gracefully degrading to `None` if UIA is unavailable.
pub struct UiElementDetector {
    #[cfg(target_os = "windows")]
    uia: Option<windows::Win32::UI::Accessibility::IUIAutomation>,
    #[cfg(target_os = "windows")]
    com_initialized: bool,
    #[cfg(target_os = "windows")]
    own_pid: u32,
    last_cell: Option<(i32, i32)>,
    last_origin_frame: Option<(i32, i32, i32, i32)>,
    last_result: Option<ScreenRect>,
}

impl Default for UiElementDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl UiElementDetector {
    const CACHE_CELL_PX: i32 = 6;

    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        {
            let (uia, com_initialized) = win_detect::init_uia();
            Self {
                uia,
                com_initialized,
                own_pid: std::process::id(),
                last_cell: None,
                last_origin_frame: None,
                last_result: None,
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {
                last_cell: None,
                last_origin_frame: None,
                last_result: None,
            }
        }
    }

    /// Query the UI element under `(origin_x + local_x, origin_y + local_y)` via UI Automation.
    ///
    /// Rapid cursor moves within the same 6×6 px grid cell return the cached result immediately.
    /// Automatically skips elements belonging to our own process and ignores degenerate rects
    /// (`< 12×12` or full-screen desktop rects).
    pub fn detect_at(
        &mut self,
        local_x: i32,
        local_y: i32,
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
    ) -> Option<ScreenRect> {
        let cell = (
            local_x.div_euclid(Self::CACHE_CELL_PX),
            local_y.div_euclid(Self::CACHE_CELL_PX),
        );
        let origin_frame = (origin_x, origin_y, frame_w, frame_h);
        if self.last_cell == Some(cell) && self.last_origin_frame == Some(origin_frame) {
            return self.last_result;
        }

        #[cfg(target_os = "windows")]
        let result = self.uia.as_ref().and_then(|uia| {
            win_detect::detect_element_at(
                uia,
                self.own_pid,
                local_x,
                local_y,
                origin_x,
                origin_y,
                frame_w,
                frame_h,
            )
        });
        #[cfg(not(target_os = "windows"))]
        let result: Option<ScreenRect> = None;

        self.last_cell = Some(cell);
        self.last_origin_frame = Some(origin_frame);
        self.last_result = result;
        result
    }
}

#[cfg(target_os = "windows")]
impl Drop for UiElementDetector {
    fn drop(&mut self) {
        self.uia = None;
        if self.com_initialized {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod win_detect {
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, RPC_E_CHANGED_MODE};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Subtree};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumChildWindows, EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongW, GetWindowRect,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        WS_EX_TOOLWINDOW,
    };
    use windows::core::BOOL;

    use super::{DetectedWindow, rect_is_inside};
    use crate::capture::ScreenRect;

    const MAX_ELEMENTS_PER_WINDOW: usize = 250;
    const TOTAL_UIA_BUDGET: Duration = Duration::from_millis(60);

    struct WindowWithHwnd {
        hwnd: HWND,
        window: DetectedWindow,
    }

    struct EnumCtx {
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
        own_pid: u32,
        results: Vec<WindowWithHwnd>,
    }

    struct ComGuard {
        initialized: bool,
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.initialized {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    pub fn init_uia() -> (Option<IUIAutomation>, bool) {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let com_initialized = hr.is_ok();
            if !com_initialized && hr != RPC_E_CHANGED_MODE {
                return (None, false);
            }
            let uia = CoCreateInstance::<_, IUIAutomation>(
                &CUIAutomation,
                None,
                CLSCTX_INPROC_SERVER,
            )
            .ok();
            if uia.is_none() && com_initialized {
                CoUninitialize();
                return (None, false);
            }
            (uia, com_initialized)
        }
    }

    pub fn detect_element_at(
        uia: &IUIAutomation,
        own_pid: u32,
        local_x: i32,
        local_y: i32,
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
    ) -> Option<ScreenRect> {
        if frame_w <= 0 || frame_h <= 0 {
            return None;
        }
        unsafe {
            let pt = POINT {
                x: origin_x + local_x,
                y: origin_y + local_y,
            };
            let elem = uia.ElementFromPoint(pt).ok()?;
            let pid = elem.CurrentProcessId().ok()?;
            if pid <= 0 || pid as u32 == own_pid {
                return None;
            }
            let rect = elem.CurrentBoundingRectangle().ok()?;
            if rect.right <= rect.left || rect.bottom <= rect.top {
                return None;
            }
            let local = ScreenRect::new(
                rect.left - origin_x,
                rect.top - origin_y,
                rect.right - rect.left,
                rect.bottom - rect.top,
            )
            .clamp_to_bounds(frame_w, frame_h);

            if local.width < 12 || local.height < 12 {
                return None;
            }
            if local.width >= frame_w && local.height >= frame_h {
                return None;
            }
            Some(local)
        }
    }

    #[inline]
    fn intersect_rect(a: ScreenRect, b: ScreenRect) -> ScreenRect {
        let left = a.x.max(b.x);
        let top = a.y.max(b.y);
        let right = a.right().min(b.right());
        let bottom = a.bottom().min(b.bottom());
        ScreenRect::new(left, top, (right - left).max(0), (bottom - top).max(0))
    }

    fn enumerate_with_hwnds(
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
    ) -> Vec<WindowWithHwnd> {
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

    pub fn enumerate(
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
    ) -> Vec<DetectedWindow> {
        enumerate_with_hwnds(origin_x, origin_y, frame_w, frame_h)
            .into_iter()
            .map(|w| w.window)
            .collect()
    }

    pub fn enumerate_ui_elements(
        origin_x: i32,
        origin_y: i32,
        frame_w: i32,
        frame_h: i32,
        max_windows: usize,
    ) -> Vec<DetectedWindow> {
        let start = Instant::now();
        let top_windows = enumerate_with_hwnds(origin_x, origin_y, frame_w, frame_h);
        if top_windows.is_empty() {
            return Vec::new();
        }

        let (uia, com_initialized) = init_uia();
        let _com_guard = ComGuard {
            initialized: com_initialized,
        };
        let true_cond = uia
            .as_ref()
            .and_then(|u| unsafe { u.CreateTrueCondition().ok() });

        let mut seen: HashSet<(i32, i32, i32, i32)> = HashSet::with_capacity(256);
        let mut results: Vec<DetectedWindow> = Vec::with_capacity(256);

        let limit = top_windows.len().min(max_windows);
        for idx in 0..limit {
            if start.elapsed() >= TOTAL_UIA_BUDGET {
                break;
            }
            let win = &top_windows[idx];
            let higher_windows = &top_windows[..idx];
            let win_rect = win.window.rect;
            let mut collected_for_window: usize = 0;

            let mut try_push = |raw: RECT, collected: &mut usize| {
                if raw.right <= raw.left || raw.bottom <= raw.top {
                    return;
                }
                let clamped = ScreenRect::new(
                    raw.left - origin_x,
                    raw.top - origin_y,
                    raw.right - raw.left,
                    raw.bottom - raw.top,
                )
                .clamp_to_bounds(frame_w, frame_h);
                let local = intersect_rect(clamped, win_rect);

                if local.width < 16 || local.height < 16 {
                    return;
                }
                if local.width >= frame_w && local.height >= frame_h {
                    return;
                }
                if local.width >= win_rect.width - 2 && local.height >= win_rect.height - 2 {
                    return;
                }
                // Drop elements completely occluded by a higher Z-order window.
                if higher_windows
                    .iter()
                    .any(|hw| rect_is_inside(local, hw.window.rect))
                {
                    return;
                }

                if seen.insert((local.x, local.y, local.width, local.height)) {
                    results.push(DetectedWindow {
                        rect: local,
                        title: win.window.title.clone(),
                    });
                    *collected += 1;
                }
            };

            // 1. UI Automation subtree query
            if let (Some(uia_ref), Some(cond)) = (uia.as_ref(), true_cond.as_ref()) {
                unsafe {
                    if let Ok(root) = uia_ref.ElementFromHandle(win.hwnd) {
                        if let Ok(found) = root.FindAll(TreeScope_Subtree, cond) {
                            if let Ok(len) = found.Length() {
                                let count = (len.max(0) as usize).min(MAX_ELEMENTS_PER_WINDOW);
                                for i in 0..count {
                                    if (i & 15) == 0 && start.elapsed() >= TOTAL_UIA_BUDGET {
                                        break;
                                    }
                                    if let Ok(elem) = found.GetElement(i as i32) {
                                        if let Ok(raw) = elem.CurrentBoundingRectangle() {
                                            try_push(raw, &mut collected_for_window);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 2. Win32 EnumChildWindows fallback / supplement for classic Win32 apps
            if collected_for_window < MAX_ELEMENTS_PER_WINDOW
                && start.elapsed() < TOTAL_UIA_BUDGET
            {
                let mut child_rects: Vec<RECT> = Vec::new();
                struct ChildCtx<'a> {
                    rects: &'a mut Vec<RECT>,
                    cap: usize,
                }
                let mut cctx = ChildCtx {
                    rects: &mut child_rects,
                    cap: MAX_ELEMENTS_PER_WINDOW.saturating_sub(collected_for_window),
                };

                unsafe extern "system" fn child_enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
                    let ctx = unsafe { &mut *(lparam.0 as *mut ChildCtx<'_>) };
                    if ctx.rects.len() >= ctx.cap {
                        return BOOL(0);
                    }
                    unsafe {
                        if !IsWindowVisible(hwnd).as_bool() {
                            return BOOL(1);
                        }
                        let mut rect = RECT::default();
                        if GetWindowRect(hwnd, &mut rect).is_ok()
                            && rect.right > rect.left
                            && rect.bottom > rect.top
                        {
                            ctx.rects.push(rect);
                        }
                    }
                    BOOL(1)
                }

                unsafe {
                    let _ = EnumChildWindows(
                        Some(win.hwnd),
                        Some(child_enum_proc),
                        LPARAM((&mut cctx as *mut ChildCtx<'_>) as isize),
                    );
                }

                for raw in child_rects {
                    try_push(raw, &mut collected_for_window);
                }
            }
        }

        // Drop COM objects before `_com_guard` runs `CoUninitialize`.
        drop(true_cond);
        drop(uia);

        // Smallest area first so hit-testing naturally picks the most specific control.
        results.sort_by_key(|w| (w.rect.width as i64) * (w.rect.height as i64));
        results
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

            ctx.results.push(WindowWithHwnd {
                hwnd,
                window: DetectedWindow { rect: local, title },
            });
        }
        BOOL(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dw(x: i32, y: i32, w: i32, h: i32, title: &str) -> DetectedWindow {
        DetectedWindow {
            rect: ScreenRect::new(x, y, w, h),
            title: title.to_string(),
        }
    }

    #[test]
    fn hit_test_best_rect_prefers_smallest_child_element_in_front_window() {
        let windows = vec![
            dw(100, 100, 500, 400, "Front"),
            dw(0, 0, 1000, 800, "Back"),
        ];
        // Intentionally unsorted (large panel before small button)
        let elements = vec![
            dw(120, 120, 300, 200, "Panel"),
            dw(140, 140, 80, 32, "Button"),
        ];

        let hit = hit_test_best_rect(&windows, &elements, 160, 155, true);
        assert_eq!(hit, Some(ScreenRect::new(140, 140, 80, 32)));
    }

    #[test]
    fn hit_test_best_rect_never_leaks_background_window_element() {
        let windows = vec![
            dw(100, 100, 300, 250, "Front"),
            dw(0, 0, 800, 600, "Back"),
        ];
        // Element belongs to "Back" and extends outside "Front" (x: 50..250, y: 50..250)
        let elements = vec![dw(50, 50, 200, 200, "BackPanel")];

        // Hovering inside "Front" at (150, 150) must NOT pick BackPanel; falls back to Front.
        let hit_front = hit_test_best_rect(&windows, &elements, 150, 150, true);
        assert_eq!(hit_front, Some(ScreenRect::new(100, 100, 300, 250)));

        // Hovering on the exposed part of "Back" at (75, 75) DOES pick BackPanel.
        let hit_back = hit_test_best_rect(&windows, &elements, 75, 75, true);
        assert_eq!(hit_back, Some(ScreenRect::new(50, 50, 200, 200)));
    }

    #[test]
    fn hit_test_best_rect_prefer_element_false_returns_top_level_window() {
        let windows = vec![
            dw(100, 100, 500, 400, "Front"),
            dw(0, 0, 1000, 800, "Back"),
        ];
        let elements = vec![dw(140, 140, 80, 32, "Button")];

        let hit = hit_test_best_rect(&windows, &elements, 160, 155, false);
        assert_eq!(hit, Some(ScreenRect::new(100, 100, 500, 400)));
    }

    #[test]
    fn hit_test_best_rect_falls_back_to_window_when_no_element_matches() {
        let windows = vec![dw(100, 100, 500, 400, "Front")];
        let elements = vec![dw(140, 140, 80, 32, "Button")];

        let hit = hit_test_best_rect(&windows, &elements, 450, 450, true);
        assert_eq!(hit, Some(ScreenRect::new(100, 100, 500, 400)));
    }

    #[test]
    fn hit_test_best_rect_returns_none_outside_all_windows() {
        let windows = vec![dw(100, 100, 200, 200, "Front")];
        let elements = vec![dw(10, 10, 50, 50, "Orphan")];

        assert_eq!(hit_test_best_rect(&windows, &elements, 25, 25, true), None);
        assert_eq!(hit_test_best_rect(&windows, &elements, 25, 25, false), None);
    }
}
