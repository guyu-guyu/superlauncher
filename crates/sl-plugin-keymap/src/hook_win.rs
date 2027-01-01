//! Windows low-level keyboard hook (`WH_KEYBOARD_LL`) thread with lock-free `ArcSwap`
//! rule lookup, foreground `HWND -> (exe_name, is_fullscreen)` caching, and `SendInput`
//! injection tagged with `INJECTED_EXTRA_INFO`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use arc_swap::ArcSwap;

use crate::engine::CompiledKeymapTable;

/// Live handle to the `WH_KEYBOARD_LL` background thread.
pub struct KeyboardHookHandle {
    thread_id: Arc<AtomicU32>,
    join_handle: Option<JoinHandle<()>>,
}

impl KeyboardHookHandle {
    pub fn spawn(
        table: Arc<ArcSwap<CompiledKeymapTable>>,
        capture_active: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);

        let join_handle = thread::Builder::new()
            .name("sl-plugin-keymap-hook".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                win_impl::run_hook_loop(table, capture_active, tid_bg);

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (table, capture_active, tid_bg);
                }
            })?;

        Ok(Self {
            thread_id,
            join_handle: Some(join_handle),
        })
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

impl Drop for KeyboardHookHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use arc_swap::ArcSwap;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
    };
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetThreadPriority,
        THREAD_PRIORITY_HIGHEST,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GWL_STYLE, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, HHOOK, KBDLLHOOKSTRUCT, MSG, PBT_APMRESUMEAUTOMATIC,
        PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, RegisterClassW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, UnregisterClassW, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
        WM_POWERBROADCAST, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_WTSSESSION_CHANGE, WNDCLASSW,
        WS_CAPTION, WS_THICKFRAME, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT,
        WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    use crate::engine::{
        CompiledKeymapTable, HookDecision, INJECTED_EXTRA_INFO, InjectedKey, KeymapEngineState,
    };
    use crate::model::is_extended_vk;

    const SESSION_WND_CLASS: PCWSTR = w!("SuperLauncherKeymapSessionWnd");

    struct ForegroundCache {
        hwnd: isize,
        exe_name: String,
        is_fullscreen: bool,
        updated_at: Instant,
    }

    struct HookThreadContext {
        table: Arc<ArcSwap<CompiledKeymapTable>>,
        capture_active: Arc<AtomicBool>,
        state: KeymapEngineState,
        fg_cache: Option<ForegroundCache>,
        hook: Option<HHOOK>,
    }

    thread_local! {
        static HOOK_CTX: RefCell<Option<HookThreadContext>> = const { RefCell::new(None) };
    }

    pub fn run_hook_loop(
        table: Arc<ArcSwap<CompiledKeymapTable>>,
        capture_active: Arc<AtomicBool>,
        thread_id_slot: Arc<AtomicU32>,
    ) {
        unsafe {
            let tid = GetCurrentThreadId();
            thread_id_slot.store(tid, Ordering::SeqCst);

            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);

            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) {
                Ok(h) => h,
                Err(err) => {
                    log::warn!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {err}");
                    thread_id_slot.store(0, Ordering::SeqCst);
                    return;
                }
            };

            HOOK_CTX.with(|slot| {
                *slot.borrow_mut() = Some(HookThreadContext {
                    table,
                    capture_active,
                    state: KeymapEngineState::new(),
                    fg_cache: None,
                    hook: Some(hook),
                });
            });

            // Hidden top-level window to receive WM_WTSSESSION_CHANGE (lock/unlock)
            // and WM_POWERBROADCAST (sleep/resume) on this hook thread.
            let session_hwnd = create_session_window();
            if let Some(hwnd) = session_hwnd {
                if let Err(err) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
                    log::warn!("WTSRegisterSessionNotification failed: {err}");
                }
            }

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if let Some(hwnd) = session_hwnd {
                let _ = WTSUnRegisterSessionNotification(hwnd);
                let _ = DestroyWindow(hwnd);
                if let Ok(hinstance) = GetModuleHandleW(None) {
                    let _ = UnregisterClassW(SESSION_WND_CLASS, Some(hinstance.into()));
                }
            }

            let active_hook = HOOK_CTX.with(|slot| {
                slot.borrow_mut().take().and_then(|ctx| ctx.hook)
            });
            if let Some(h) = active_hook {
                let _ = UnhookWindowsHookEx(h);
            }
            thread_id_slot.store(0, Ordering::SeqCst);
        }
    }

    unsafe fn create_session_window() -> Option<HWND> {
        unsafe {
            let hinstance = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(session_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: SESSION_WND_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            match CreateWindowExW(
                Default::default(),
                SESSION_WND_CLASS,
                w!("SuperLauncherKeymapSessionListener"),
                Default::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            ) {
                Ok(hwnd) => Some(hwnd),
                Err(err) => {
                    log::warn!("Failed to create keymap session listener window: {err}");
                    None
                }
            }
        }
    }

    unsafe extern "system" fn session_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_WTSSESSION_CHANGE => {
                let event = wparam.0 as u32;
                let reset_only = matches!(
                    event,
                    WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT
                );
                let reset_and_rehook = matches!(
                    event,
                    WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT
                );
                if reset_only || reset_and_rehook {
                    reset_state_and_maybe_rehook(reset_and_rehook, "session change");
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                let event = wparam.0 as u32;
                if event == PBT_APMSUSPEND {
                    reset_state_and_maybe_rehook(false, "power suspend");
                } else if matches!(event, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                    reset_state_and_maybe_rehook(true, "power resume");
                }
                LRESULT(1)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn reset_state_and_maybe_rehook(rehook: bool, reason: &str) {
        let old_hook = HOOK_CTX.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(ctx) = borrow.as_mut() else {
                return None;
            };
            ctx.state.reset();
            ctx.fg_cache = None;
            if rehook { ctx.hook.take() } else { None }
        });

        if !rehook {
            return;
        }

        unsafe {
            if let Some(old) = old_hook {
                let _ = UnhookWindowsHookEx(old);
            }
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) {
                Ok(new_hook) => {
                    HOOK_CTX.with(|slot| {
                        if let Some(ctx) = slot.borrow_mut().as_mut() {
                            ctx.hook = Some(new_hook);
                        } else {
                            let _ = UnhookWindowsHookEx(new_hook);
                        }
                    });
                    log::info!("Re-installed WH_KEYBOARD_LL hook after {reason}");
                }
                Err(err) => {
                    log::warn!("Failed to re-install WH_KEYBOARD_LL hook after {reason}: {err}");
                }
            }
        }
    }

    unsafe extern "system" fn ll_keyboard_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code < 0 {
            return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
        }

        let msg = wparam.0 as u32;
        let is_key_up = match msg {
            WM_KEYDOWN | WM_SYSKEYDOWN => false,
            WM_KEYUP | WM_SYSKEYUP => true,
            _ => {
                return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
            }
        };

        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let vk = kb.vkCode as u16;
        let extra = kb.dwExtraInfo;

        if extra == INJECTED_EXTRA_INFO {
            return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
        }

        let decision = HOOK_CTX.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(ctx) = borrow.as_mut() else {
                return HookDecision::PassThrough;
            };

            // Pause normal remapping while interactive key capture is active!
            if ctx.capture_active.load(Ordering::SeqCst) {
                ctx.state.reset();
                return HookDecision::PassThrough;
            }

            // Reconcile any modifiers whose KEYUP was lost (e.g. Win+L lock screen,
            // Ctrl+Alt+Del, UAC, or elevated window focus under UIPI).
            if !is_key_up {
                ctx.state.reconcile_modifiers(|mod_vk| unsafe {
                    (GetAsyncKeyState(mod_vk as i32) as u16 & 0x8000) != 0
                });
            }

            let table = ctx.table.load();
            let (fg_exe, fg_fullscreen) = query_foreground_cached(&mut ctx.fg_cache);
            ctx.state
                .process_key(vk, is_key_up, extra, &fg_exe, fg_fullscreen, &table)
        });

        match decision {
            HookDecision::PassThrough => unsafe {
                CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam)
            },
            HookDecision::SuppressAndInject(events) => {
                if !events.is_empty() {
                    send_injected_keys(&events);
                }
                LRESULT(1)
            }
        }
    }

    fn send_injected_keys(events: &[InjectedKey]) {
        let mut inputs: Vec<INPUT> = Vec::with_capacity(events.len());
        for ev in events {
            let mut flags = windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0);
            if ev.is_key_up {
                flags |= KEYEVENTF_KEYUP;
            }
            if is_extended_vk(ev.vk) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(ev.vk),
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: INJECTED_EXTRA_INFO,
                    },
                },
            });
        }

        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn query_foreground_cached(cache: &mut Option<ForegroundCache>) -> (String, bool) {
        let hwnd = unsafe { GetForegroundWindow() };
        let raw_hwnd = hwnd.0 as isize;
        if raw_hwnd == 0 {
            return (String::new(), false);
        }

        if let Some(c) = cache.as_ref() {
            if c.hwnd == raw_hwnd && c.updated_at.elapsed() < Duration::from_millis(150) {
                return (c.exe_name.clone(), c.is_fullscreen);
            }
        }

        let exe_name = query_exe_name(hwnd);
        let is_fullscreen = is_window_fullscreen(hwnd);

        *cache = Some(ForegroundCache {
            hwnd: raw_hwnd,
            exe_name: exe_name.clone(),
            is_fullscreen,
            updated_at: Instant::now(),
        });

        (exe_name, is_fullscreen)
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

    fn is_window_fullscreen(hwnd: HWND) -> bool {
        unsafe {
            // Skip desktop & shell windows
            let mut class_buf = [0u16; 128];
            let len = GetClassNameW(hwnd, &mut class_buf);
            if len > 0 {
                let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
                if matches!(
                    class_name.as_str(),
                    "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                ) {
                    return false;
                }
            }

            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return false;
            }
            let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if mon.is_invalid() {
                return false;
            }
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return false;
            }

            let covers_monitor = rect.left <= mi.rcMonitor.left
                && rect.top <= mi.rcMonitor.top
                && rect.right >= mi.rcMonitor.right
                && rect.bottom >= mi.rcMonitor.bottom;
            if !covers_monitor {
                return false;
            }

            // Borderless / exclusive fullscreen apps typically lack WS_CAPTION | WS_THICKFRAME.
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
            let has_thickframe = (style & WS_THICKFRAME.0) == WS_THICKFRAME.0;
            !has_caption && !has_thickframe
        }
    }
}
