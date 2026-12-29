//! Win32 Always On Top service thread (PowerToys-grade 0ms tracking & unpinning):
//! - `RegisterHotKey` on a pure blocking `GetMessageW` loop (zero polling / zero sleep)
//! - Per-window targeted `SetWinEventHook` (only hooks the exact `pid`/`tid` of pinned
//!   windows, eliminating system-wide child-control event floods!)
//! - Pure-translation zero-redraw fast path: moving a pinned window calls a single
//!   `SetWindowPos(..., SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW)` (< 0.05 ms);
//!   DIB + `UpdateLayeredWindow` only runs when size or border style actually changes.
//! - Instant unpin: hides & destroys border first, restores `HWND_NOTOPMOST`, unhooks
//!   per-window WinEventHooks, and plays optional chime asynchronously.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::PinnedWindowInfo;
use crate::config::AlwaysOnTopConfig;

#[cfg(target_os = "windows")]
const WM_ONTOP_TOGGLE_FG: u32 = 0x8001; // WM_APP + 1
#[cfg(target_os = "windows")]
const WM_ONTOP_RELOAD_CFG: u32 = 0x8002; // WM_APP + 2
#[cfg(target_os = "windows")]
const WM_ONTOP_UNPIN_HWND: u32 = 0x8003; // WM_APP + 3

/// Live handle to the Always On Top Win32 service thread.
pub struct OnTopServiceHandle {
    thread_id: Arc<AtomicU32>,
    join_handle: Option<JoinHandle<()>>,
}

impl OnTopServiceHandle {
    pub fn spawn(
        config: Arc<Mutex<AlwaysOnTopConfig>>,
        pinned_snapshot: Arc<Mutex<Vec<PinnedWindowInfo>>>,
    ) -> anyhow::Result<Self> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);

        let join_handle = thread::Builder::new()
            .name("sl-plugin-ontop-svc".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                win_impl::run_service_loop(config, pinned_snapshot, tid_bg);

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (config, pinned_snapshot, tid_bg);
                }
            })?;

        Ok(Self {
            thread_id,
            join_handle: Some(join_handle),
        })
    }

    pub fn notify_reload_config(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_ONTOP_RELOAD_CFG,
            #[cfg(not(target_os = "windows"))]
            0,
            0,
        );
    }

    pub fn notify_toggle_foreground(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_ONTOP_TOGGLE_FG,
            #[cfg(not(target_os = "windows"))]
            0,
            0,
        );
    }

    pub fn notify_unpin_window(&self, hwnd: isize) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_ONTOP_UNPIN_HWND,
            #[cfg(not(target_os = "windows"))]
            0,
            hwnd,
        );
    }

    fn post_msg(&self, msg: u32, lparam: isize) {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

            let tid = self.thread_id.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, msg, WPARAM(0), LPARAM(lparam));
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (msg, lparam);
        }
    }

    pub fn stop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

            let tid = self.thread_id.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
        }

        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for OnTopServiceHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use windows::Win32::Foundation::{
        COLORREF, CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        ReleaseDC, SelectObject,
    };
    use windows::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetThreadPriority,
        THREAD_PRIORITY_ABOVE_NORMAL,
    };
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_MINIMIZEEND,
        EVENT_SYSTEM_MINIMIZESTART, GetClassNameW, GetForegroundWindow, GetMessageW,
        GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindow, MB_OK, MSG, OBJID_WINDOW,
        RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOREDRAW,
        SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA,
        UpdateLayeredWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_HOTKEY,
        WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    use super::{WM_ONTOP_RELOAD_CFG, WM_ONTOP_TOGGLE_FG, WM_ONTOP_UNPIN_HWND};
    use crate::PinnedWindowInfo;
    use crate::border::render_rounded_border_bgra;
    use crate::config::{AlwaysOnTopConfig, parse_hotkey_spec};

    const HOTKEY_ID_ONTOP: i32 = 101;
    const BORDER_CLASS_NAME: PCWSTR = w!("SuperLauncherOnTopBorderClass");

    struct PinnedEntry {
        target: HWND,
        border: Option<HWND>,
        title: String,
        exe_name: String,
        last_rect: RECT,
        /// Cached `(border_w, border_h)` last painted via `UpdateLayeredWindow`.
        /// When only position changes, we skip DIB redraw and just `SetWindowPos`!
        painted_size: (i32, i32),
        /// Targeted WinEventHooks scoped strictly to this window's `(pid, tid)`.
        hooks: Vec<HWINEVENTHOOK>,
    }

    impl PinnedEntry {
        fn unhook_events(&mut self) {
            unsafe {
                for hook in self.hooks.drain(..) {
                    if !hook.is_invalid() {
                        let _ = UnhookWinEvent(hook);
                    }
                }
            }
        }
    }

    struct ServiceState {
        config: Arc<Mutex<AlwaysOnTopConfig>>,
        pinned_snapshot: Arc<Mutex<Vec<PinnedWindowInfo>>>,
        pinned: HashMap<isize, PinnedEntry>,
        hotkey_registered: bool,
    }

    thread_local! {
        static SVC_STATE: RefCell<Option<ServiceState>> = const { RefCell::new(None) };
    }

    pub fn run_service_loop(
        config: Arc<Mutex<AlwaysOnTopConfig>>,
        pinned_snapshot: Arc<Mutex<Vec<PinnedWindowInfo>>>,
        thread_id_slot: Arc<AtomicU32>,
    ) {
        unsafe {
            let tid = GetCurrentThreadId();
            thread_id_slot.store(tid, Ordering::SeqCst);
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);

            register_border_window_class();

            let mut state = ServiceState {
                config,
                pinned_snapshot,
                pinned: HashMap::new(),
                hotkey_registered: false,
            };
            reregister_hotkey(&mut state);

            SVC_STATE.with(|slot| *slot.borrow_mut() = Some(state));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                match msg.message {
                    WM_HOTKEY if msg.wParam.0 as i32 == HOTKEY_ID_ONTOP => {
                        SVC_STATE.with(|slot| {
                            if let Some(st) = slot.borrow_mut().as_mut() {
                                toggle_foreground_window(st);
                            }
                        });
                    }
                    WM_ONTOP_TOGGLE_FG => {
                        SVC_STATE.with(|slot| {
                            if let Some(st) = slot.borrow_mut().as_mut() {
                                toggle_foreground_window(st);
                            }
                        });
                    }
                    WM_ONTOP_RELOAD_CFG => {
                        SVC_STATE.with(|slot| {
                            if let Some(st) = slot.borrow_mut().as_mut() {
                                reregister_hotkey(st);
                                redraw_all_borders(st);
                            }
                        });
                    }
                    WM_ONTOP_UNPIN_HWND => {
                        let raw_hwnd = msg.lParam.0;
                        SVC_STATE.with(|slot| {
                            if let Some(st) = slot.borrow_mut().as_mut() {
                                unpin_hwnd(st, raw_hwnd);
                            }
                        });
                    }
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            // Restore all pinned windows to HWND_NOTOPMOST, unhook events, and destroy all borders!
            SVC_STATE.with(|slot| {
                if let Some(mut st) = slot.borrow_mut().take() {
                    unpin_all(&mut st);
                    if st.hotkey_registered {
                        let _ = UnregisterHotKey(None, HOTKEY_ID_ONTOP);
                    }
                }
            });

            thread_id_slot.store(0, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn win_event_proc(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        // Immediately filter out all child-control / cursor / caret / non-window events!
        if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.0.is_null() {
            return;
        }
        let raw = hwnd.0 as isize;
        SVC_STATE.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(st) = borrow.as_mut() else {
                return;
            };
            if !st.pinned.contains_key(&raw) {
                return;
            }
            match event {
                EVENT_OBJECT_LOCATIONCHANGE => {
                    sync_border_for_hwnd(st, raw, false);
                }
                EVENT_SYSTEM_MINIMIZESTART => {
                    if let Some(entry) = st.pinned.get(&raw) {
                        if let Some(border) = entry.border {
                            unsafe {
                                let _ = ShowWindow(border, SW_HIDE);
                            }
                        }
                    }
                }
                EVENT_SYSTEM_MINIMIZEEND => {
                    sync_border_for_hwnd(st, raw, true);
                }
                EVENT_OBJECT_DESTROY => {
                    if let Some(mut entry) = st.pinned.remove(&raw) {
                        entry.unhook_events();
                        if let Some(border) = entry.border {
                            unsafe {
                                let _ = ShowWindow(border, SW_HIDE);
                                let _ = DestroyWindow(border);
                            }
                        }
                        publish_snapshot(st);
                    }
                }
                _ => {}
            }
        });
    }

    fn install_window_hooks(hwnd: HWND) -> Vec<HWINEVENTHOOK> {
        unsafe {
            let mut pid: u32 = 0;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return Vec::new();
            }
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            let mut hooks = Vec::with_capacity(3);
            let h1 = SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(win_event_proc),
                pid,
                tid,
                flags,
            );
            if !h1.is_invalid() {
                hooks.push(h1);
            }
            let h2 = SetWinEventHook(
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_DESTROY,
                None,
                Some(win_event_proc),
                pid,
                tid,
                flags,
            );
            if !h2.is_invalid() {
                hooks.push(h2);
            }
            let h3 = SetWinEventHook(
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZEEND,
                None,
                Some(win_event_proc),
                pid,
                tid,
                flags,
            );
            if !h3.is_invalid() {
                hooks.push(h3);
            }
            hooks
        }
    }

    fn play_chime_async() {
        let _ = std::thread::Builder::new()
            .name("sl-ontop-beep".into())
            .spawn(|| unsafe {
                let _ = MessageBeep(MB_OK);
            });
    }

    fn reregister_hotkey(st: &mut ServiceState) {
        unsafe {
            if st.hotkey_registered {
                let _ = UnregisterHotKey(None, HOTKEY_ID_ONTOP);
                st.hotkey_registered = false;
            }
            let spec = st.config.lock().expect("ontop config lock").hotkey.clone();
            if spec.trim().is_empty() {
                return;
            }
            match parse_hotkey_spec(&spec) {
                Ok((mods, vk)) => {
                    match RegisterHotKey(None, HOTKEY_ID_ONTOP, HOT_KEY_MODIFIERS(mods), vk) {
                        Ok(()) => {
                            st.hotkey_registered = true;
                        }
                        Err(err) => {
                            log::warn!("AlwaysOnTop RegisterHotKey('{spec}') failed: {err}");
                        }
                    }
                }
                Err(err) => {
                    log::warn!("AlwaysOnTop invalid hotkey '{spec}': {err}");
                }
            }
        }
    }

    fn toggle_foreground_window(st: &mut ServiceState) {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() {
            return;
        }
        let raw = hwnd.0 as isize;

        // If already pinned by us -> unpin immediately (0ms)!
        if st.pinned.contains_key(&raw) {
            unpin_hwnd(st, raw);
            if st.config.lock().expect("ontop config lock").play_sound {
                play_chime_async();
            }
            return;
        }

        // Validate window: skip desktop, taskbar, own process, and excluded apps.
        let cfg = st.config.lock().expect("ontop config lock").clone();
        if !is_pinnable_window(hwnd, &cfg) {
            return;
        }

        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }

        let rect = get_visual_window_rect(hwnd);
        let (border, painted_size) = if cfg.show_border {
            create_and_paint_border(rect, &cfg)
        } else {
            (None, (0, 0))
        };

        let hooks = install_window_hooks(hwnd);
        let title = get_window_title(hwnd);
        let exe_name = query_exe_name(hwnd);

        st.pinned.insert(
            raw,
            PinnedEntry {
                target: hwnd,
                border,
                title,
                exe_name,
                last_rect: rect,
                painted_size,
                hooks,
            },
        );
        publish_snapshot(st);

        if cfg.play_sound {
            play_chime_async();
        }
    }

    fn unpin_hwnd(st: &mut ServiceState, raw: isize) {
        if let Some(mut entry) = st.pinned.remove(&raw) {
            // 1. Immediately hide & destroy border so visual feedback is 0ms!
            unsafe {
                if let Some(border) = entry.border.take() {
                    let _ = ShowWindow(border, SW_HIDE);
                    let _ = DestroyWindow(border);
                }
                // 2. Immediately restore target window to HWND_NOTOPMOST
                if IsWindow(Some(entry.target)).as_bool() {
                    let _ = SetWindowPos(
                        entry.target,
                        Some(HWND_NOTOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            // 3. Unhook this window's WinEventHooks
            entry.unhook_events();
            publish_snapshot(st);
        }
    }

    fn unpin_all(st: &mut ServiceState) {
        let keys: Vec<isize> = st.pinned.keys().copied().collect();
        for raw in keys {
            unpin_hwnd(st, raw);
        }
    }

    fn redraw_all_borders(st: &mut ServiceState) {
        let cfg = st.config.lock().expect("ontop config lock").clone();
        let keys: Vec<isize> = st.pinned.keys().copied().collect();
        let mut stale = Vec::new();

        for raw in keys {
            let Some(entry) = st.pinned.get_mut(&raw) else {
                continue;
            };
            if !unsafe { IsWindow(Some(entry.target)).as_bool() } {
                stale.push(raw);
                continue;
            }
            if !cfg.show_border {
                if let Some(border) = entry.border.take() {
                    unsafe {
                        let _ = ShowWindow(border, SW_HIDE);
                        let _ = DestroyWindow(border);
                    }
                }
                entry.painted_size = (0, 0);
                continue;
            }
            let rect = get_visual_window_rect(entry.target);
            entry.last_rect = rect;
            if let Some(border) = entry.border {
                entry.painted_size = paint_border_window(border, rect, &cfg);
            } else {
                let (b, sz) = create_and_paint_border(rect, &cfg);
                entry.border = b;
                entry.painted_size = sz;
            }
        }

        for raw in stale {
            if let Some(mut entry) = st.pinned.remove(&raw) {
                entry.unhook_events();
                if let Some(border) = entry.border {
                    unsafe {
                        let _ = ShowWindow(border, SW_HIDE);
                        let _ = DestroyWindow(border);
                    }
                }
            }
        }
        publish_snapshot(st);
    }

    fn sync_border_for_hwnd(st: &mut ServiceState, raw: isize, force_show: bool) {
        let cfg = st.config.lock().expect("ontop config lock").clone();
        let Some(entry) = st.pinned.get_mut(&raw) else {
            return;
        };
        if !unsafe { IsWindow(Some(entry.target)).as_bool() } {
            if let Some(mut removed) = st.pinned.remove(&raw) {
                removed.unhook_events();
                if let Some(border) = removed.border {
                    unsafe {
                        let _ = ShowWindow(border, SW_HIDE);
                        let _ = DestroyWindow(border);
                    }
                }
            }
            publish_snapshot(st);
            return;
        }
        if unsafe { IsIconic(entry.target).as_bool() } {
            if let Some(border) = entry.border {
                unsafe {
                    let _ = ShowWindow(border, SW_HIDE);
                }
            }
            return;
        }
        if !cfg.show_border {
            return;
        }

        let rect = get_visual_window_rect(entry.target);
        if !force_show && rects_equal(rect, entry.last_rect) {
            return;
        }
        entry.last_rect = rect;

        let thickness = cfg.clamped_thickness();
        let pad = thickness as i32;
        let x = rect.left - pad;
        let y = rect.top - pad;
        let w = (rect.right - rect.left) + pad * 2;
        let h = (rect.bottom - rect.top) + pad * 2;
        if w <= 2 || h <= 2 {
            return;
        }

        if let Some(border) = entry.border {
            if entry.painted_size == (w, h) {
                // PURE MOVE FAST PATH (< 0.05ms): zero allocation, zero DIB redraw!
                let mut flags = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW;
                if force_show {
                    flags |= SWP_SHOWWINDOW;
                }
                unsafe {
                    let _ = SetWindowPos(border, Some(HWND_TOPMOST), x, y, 0, 0, flags);
                }
            } else {
                // Size changed -> re-render DIB and UpdateLayeredWindow
                entry.painted_size = paint_border_window(border, rect, &cfg);
                if force_show {
                    unsafe {
                        let _ = ShowWindow(border, SW_SHOWNOACTIVATE);
                    }
                }
            }
        } else {
            let (b, sz) = create_and_paint_border(rect, &cfg);
            entry.border = b;
            entry.painted_size = sz;
        }
    }

    #[inline]
    fn rects_equal(a: RECT, b: RECT) -> bool {
        a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
    }

    fn publish_snapshot(st: &ServiceState) {
        let mut list: Vec<PinnedWindowInfo> = st
            .pinned
            .iter()
            .map(|(&hwnd, entry)| PinnedWindowInfo {
                hwnd,
                title: if entry.title.is_empty() {
                    entry.exe_name.clone()
                } else {
                    entry.title.clone()
                },
                exe_name: entry.exe_name.clone(),
            })
            .collect();
        list.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
        *st.pinned_snapshot.lock().expect("pinned snapshot lock") = list;
    }

    fn is_pinnable_window(hwnd: HWND, cfg: &AlwaysOnTopConfig) -> bool {
        unsafe {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == std::process::id() {
                return false;
            }

            let mut class_buf = [0u16; 128];
            let len = GetClassNameW(hwnd, &mut class_buf);
            if len > 0 {
                let cls = String::from_utf16_lossy(&class_buf[..len as usize]);
                if matches!(
                    cls.as_str(),
                    "Progman"
                        | "WorkerW"
                        | "Shell_TrayWnd"
                        | "Shell_SecondaryTrayWnd"
                        | "SuperLauncherOnTopBorderClass"
                ) {
                    return false;
                }
            }

            let exe = query_exe_name(hwnd);
            if cfg.is_excluded(&exe) {
                return false;
            }
            true
        }
    }

    fn get_visual_window_rect(hwnd: HWND) -> RECT {
        unsafe {
            let mut rect = RECT::default();
            let dwm_res = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut rect as *mut RECT).cast::<c_void>(),
                std::mem::size_of::<RECT>() as u32,
            );
            if dwm_res.is_ok() && rect.right > rect.left && rect.bottom > rect.top {
                return rect;
            }
            let _ = GetWindowRect(hwnd, &mut rect);
            rect
        }
    }

    fn get_window_title(hwnd: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let copied = GetWindowTextW(hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }

    fn query_exe_name(hwnd: HWND) -> String {
        unsafe {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return String::new();
            }
            let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return String::new();
            };
            let mut buf = [0u16; 512];
            let mut size = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                proc_handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(proc_handle);
            if !ok || size == 0 {
                return String::new();
            }
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            full.rsplit(['\\', '/']).next().unwrap_or("").to_string()
        }
    }

    fn register_border_window_class() {
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(border_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: BORDER_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        }
    }

    unsafe extern "system" fn border_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_and_paint_border(
        target_rect: RECT,
        cfg: &AlwaysOnTopConfig,
    ) -> (Option<HWND>, (i32, i32)) {
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return (None, (0, 0));
            };
            let ex_style = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST;
            let Ok(hwnd) = CreateWindowExW(
                ex_style,
                BORDER_CLASS_NAME,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                return (None, (0, 0));
            };

            let painted_size = paint_border_window(hwnd, target_rect, cfg);
            (Some(hwnd), painted_size)
        }
    }

    fn paint_border_window(
        border_hwnd: HWND,
        target_rect: RECT,
        cfg: &AlwaysOnTopConfig,
    ) -> (i32, i32) {
        let thickness = cfg.clamped_thickness();
        let pad = thickness as i32;
        let x = target_rect.left - pad;
        let y = target_rect.top - pad;
        let w = (target_rect.right - target_rect.left) + pad * 2;
        let h = (target_rect.bottom - target_rect.top) + pad * 2;
        if w <= 2 || h <= 2 {
            return (0, 0);
        }

        // Win11 standard window corner radius (~8px) + outer border thickness
        let radius = 8 + thickness;
        let bgra = render_rounded_border_bgra(
            w as u32,
            h as u32,
            thickness,
            radius,
            cfg.border_color,
        );

        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0);
            if let Ok(hbmp) = hbmp {
                if !bits_ptr.is_null() {
                    std::ptr::copy_nonoverlapping(
                        bgra.as_ptr(),
                        bits_ptr.cast::<u8>(),
                        bgra.len(),
                    );
                    let old_obj = SelectObject(mem_dc, hbmp.into());

                    let pt_dst = POINT { x, y };
                    let sz = SIZE { cx: w, cy: h };
                    let pt_src = POINT { x: 0, y: 0 };
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };

                    let _ = UpdateLayeredWindow(
                        border_hwnd,
                        Some(screen_dc),
                        Some(&pt_dst),
                        Some(&sz),
                        Some(mem_dc),
                        Some(&pt_src),
                        COLORREF(0),
                        Some(&blend),
                        ULW_ALPHA,
                    );

                    let _ = SetWindowPos(
                        border_hwnd,
                        Some(HWND_TOPMOST),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );

                    SelectObject(mem_dc, old_obj);
                }
                let _ = DeleteObject(hbmp.into());
            }

            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
        }

        (w, h)
    }
}
