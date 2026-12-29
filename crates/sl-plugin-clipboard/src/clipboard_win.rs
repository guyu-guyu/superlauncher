//! High-fidelity Windows clipboard listener, writer, `CF_HDROP` files support,
//! optional `Win + V` takeover (`WH_KEYBOARD_LL`), privacy filter, and auto-paste.
//!
//! Architecture:
//! - Only spawns a dedicated background thread when the plugin is enabled.
//! - Creates a hidden `HWND_MESSAGE` window and calls `AddClipboardFormatListener`
//!   (zero polling, instant `WM_CLIPBOARDUPDATE` delivery).
//! - Registers the configurable global hotkey (default `Alt+V`) on the same message loop.
//! - When `takeover_win_v == true`, installs a lightweight `WH_KEYBOARD_LL` hook on the
//!   same thread to intercept `Win + V` (injecting dummy `0xFF` to suppress Start Menu)
//!   and immediately unhooks when disabled or unloaded.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};

use crate::config::ClipboardConfig;
use crate::store::{ClipboardEntry, ClipboardStore};

/// Events emitted by the clipboard background service to the GPUI app.
#[derive(Debug, Clone)]
pub enum ClipboardEvent {
    /// Global hotkey (`Alt+V` or intercepted `Win+V`) pressed -> pop up clipboard window at cursor.
    OpenPanel,
    /// A new or bumped entry was saved to SQLite -> refresh UI if clipboard window is open.
    HistoryChanged,
}

/// Anti-loop guard recording the content hash we just wrote to the clipboard so
/// our own `WM_CLIPBOARDUPDATE` callback does not re-ingest it.
#[derive(Default)]
pub struct SelfWriteGuard {
    last: Mutex<Option<(String, Instant)>>,
}

impl SelfWriteGuard {
    pub fn mark_written(&self, content_hash: &str) {
        *self.last.lock().expect("self write guard lock") =
            Some((content_hash.to_string(), Instant::now()));
    }

    pub fn is_recent_self_write(&self, content_hash: &str) -> bool {
        let guard = self.last.lock().expect("self write guard lock");
        match guard.as_ref() {
            Some((h, ts)) => h == content_hash && ts.elapsed() < Duration::from_millis(1500),
            None => false,
        }
    }
}

/// Construct a standard Windows `DROPFILES` (`CF_HDROP`) memory buffer containing
/// a 20-byte header (`fWide = 1`) followed by UTF-16LE null-terminated paths and
/// a double-null terminator.
pub fn build_dropfiles_bytes(paths: &[String]) -> Vec<u8> {
    const DROPFILES_HEADER_LEN: usize = 20;
    let mut utf16: Vec<u16> = Vec::new();
    for p in paths {
        let trimmed = p.trim();
        if trimmed.is_empty() {
            continue;
        }
        utf16.extend(trimmed.encode_utf16());
        utf16.push(0);
    }
    utf16.push(0); // double-null terminator

    let mut buf = vec![0u8; DROPFILES_HEADER_LEN + utf16.len() * 2];
    // pFiles = 20 (u32 LE)
    buf[0..4].copy_from_slice(&(DROPFILES_HEADER_LEN as u32).to_le_bytes());
    // pt.x = 0, pt.y = 0, fNC = 0 (bytes 4..16 are already 0)
    // fWide = 1 (u32 LE at offset 16)
    buf[16..20].copy_from_slice(&1u32.to_le_bytes());

    let mut off = DROPFILES_HEADER_LEN;
    for unit in utf16 {
        buf[off..off + 2].copy_from_slice(&unit.to_le_bytes());
        off += 2;
    }
    buf
}

/// Parse a Windows `DROPFILES` (`CF_HDROP`) memory buffer back into file paths.
pub fn parse_dropfiles_bytes(data: &[u8]) -> Result<Vec<String>> {
    if data.len() < 20 {
        return Err(anyhow!("DROPFILES buffer too short: {} bytes", data.len()));
    }
    let p_files = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let f_wide = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) != 0;
    if p_files < 20 || p_files > data.len() {
        return Err(anyhow!("invalid DROPFILES pFiles offset: {p_files}"));
    }
    let payload = &data[p_files..];
    let mut paths = Vec::new();

    if f_wide {
        let mut units = Vec::with_capacity(payload.len() / 2);
        for chunk in payload.chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let mut start = 0usize;
        for (i, &u) in units.iter().enumerate() {
            if u == 0 {
                if i == start {
                    break; // double-null terminator
                }
                paths.push(String::from_utf16_lossy(&units[start..i]));
                start = i + 1;
            }
        }
    } else {
        let mut start = 0usize;
        for (i, &b) in payload.iter().enumerate() {
            if b == 0 {
                if i == start {
                    break;
                }
                paths.push(String::from_utf8_lossy(&payload[start..i]).into_owned());
                start = i + 1;
            }
        }
    }

    Ok(paths)
}

#[cfg(target_os = "windows")]
const WM_CLIP_RELOAD_CFG: u32 = 0x8011; // WM_APP + 17

/// Live handle to the Windows clipboard listener, hotkey & optional `Win+V` hook thread.
pub struct ClipboardServiceHandle {
    thread_id: Arc<AtomicU32>,
    join_handle: Option<JoinHandle<()>>,
}

impl ClipboardServiceHandle {
    pub fn spawn(
        config: Arc<Mutex<ClipboardConfig>>,
        store: Arc<ClipboardStore>,
        self_write: Arc<SelfWriteGuard>,
        event_tx: flume::Sender<ClipboardEvent>,
    ) -> Result<Self> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);

        let join_handle = thread::Builder::new()
            .name("sl-plugin-clipboard-svc".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                win_impl::run_service_loop(config, store, self_write, event_tx, tid_bg);

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (config, store, self_write, event_tx, tid_bg);
                }
            })?;

        Ok(Self {
            thread_id,
            join_handle: Some(join_handle),
        })
    }

    pub fn notify_reload_config(&self) {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

            let tid = self.thread_id.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, WM_CLIP_RELOAD_CFG, WPARAM(0), LPARAM(0));
                }
            }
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

impl Drop for ClipboardServiceHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Write a stored [`ClipboardEntry`] back to the Windows system clipboard.
///
/// - For `Image` (when `!plain_only`): writes both registered `"PNG"` format and
///   `CF_DIBV5` preserving the full 32-bit Alpha channel.
/// - For `Files` (when `!plain_only`): writes standard `CF_HDROP` (`DROPFILES`).
/// - For text / rich text (or `plain_only`): writes `CF_UNICODETEXT` (+ decompressed
///   `"HTML Format"` and `"Rich Text Format"` when `!plain_only`).
pub fn write_entry_to_clipboard(
    entry: &ClipboardEntry,
    plain_only: bool,
    self_write: &SelfWriteGuard,
) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        win_impl::write_entry(entry, plain_only, self_write)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (entry, plain_only, self_write);
        Ok(())
    }
}

/// Spawn a short-lived background thread (~55ms delay) that simulates `Ctrl+V`
/// via Win32 `SendInput` after the clipboard popup hides and focus returns to the target app.
pub fn send_ctrl_v_paste() {
    #[cfg(target_os = "windows")]
    {
        let _ = thread::Builder::new()
            .name("sl-clipboard-autopaste".into())
            .spawn(|| {
                thread::sleep(Duration::from_millis(55));
                win_impl::send_ctrl_v_sync();
            });
    }
}

/// Map a Windows process executable name to a clean user-facing app name.
pub fn friendly_app_name(exe_name: &str) -> String {
    let base = exe_name
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim();
    if base.is_empty() {
        return "未知应用".into();
    }
    match base.to_ascii_lowercase().as_str() {
        "code.exe" => "VS Code".into(),
        "chrome.exe" => "Chrome".into(),
        "msedge.exe" => "Edge".into(),
        "firefox.exe" => "Firefox".into(),
        "brave.exe" => "Brave".into(),
        "arc.exe" => "Arc".into(),
        "windowsterminal.exe" | "wt.exe" => "Terminal".into(),
        "powershell.exe" | "pwsh.exe" => "PowerShell".into(),
        "cmd.exe" => "CMD".into(),
        "explorer.exe" => "Explorer".into(),
        "notepad.exe" => "记事本".into(),
        "notion.exe" => "Notion".into(),
        "obsidian.exe" => "Obsidian".into(),
        "wechat.exe" | "weixin.exe" => "微信".into(),
        "qq.exe" => "QQ".into(),
        "dingtalk.exe" => "钉钉".into(),
        "feishu.exe" | "lark.exe" => "飞书".into(),
        "winword.exe" => "Word".into(),
        "excel.exe" => "Excel".into(),
        "powerpnt.exe" => "PowerPoint".into(),
        "wps.exe" => "WPS".into(),
        "superlauncher.exe" => "SuperLauncher".into(),
        "snippingtool.exe" => "截图工具".into(),
        "pixpin.exe" => "PixPin".into(),
        "snipaste.exe" => "Snipaste".into(),
        "cursor.exe" => "Cursor".into(),
        "antigravity.exe" => "Antigravity".into(),
        "devenv.exe" => "Visual Studio".into(),
        "rider64.exe" => "Rider".into(),
        "clion64.exe" => "CLion".into(),
        _ => base
            .strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".EXE"))
            .unwrap_or(base)
            .to_string(),
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::path::Path;
    use std::ptr;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use anyhow::{Context, Result, anyhow};
    use windows::Win32::Foundation::{CloseHandle, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::{
        AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
        IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
        RemoveClipboardFormatListener, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
    use windows::Win32::System::Threading::{
        GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, RegisterHotKey, SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_CONTROL,
        VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, HHOOK, HWND_MESSAGE,
        KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, RegisterClassW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_CLIPBOARDUPDATE, WM_HOTKEY, WM_KEYDOWN,
        WM_SYSKEYDOWN, WNDCLASSW,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    use super::{
        ClipboardEvent, SelfWriteGuard, WM_CLIP_RELOAD_CFG, build_dropfiles_bytes,
        friendly_app_name,
    };
    use crate::config::{ClipboardConfig, parse_hotkey_spec};
    use crate::dib::{decode_png_to_rgba, dib_to_rgba, encode_rgba_to_png, rgba_to_dibv5};
    use crate::store::{
        ClipboardEntry, ClipboardKind, ClipboardStore, NewClipboardItem, classify_text,
        compress_lz4, decompress_lz4, sha256_hex, unix_now_secs,
    };

    const HOTKEY_ID_CLIPBOARD: i32 = 201;
    const LISTENER_CLASS_NAME: PCWSTR = w!("SuperLauncherClipboardListenerClass");
    const VK_DUMMY: u16 = 0xFF;

    struct Formats {
        png: u32,
        html: u32,
        rtf: u32,
        exclude_monitor: u32,
        viewer_ignore: u32,
        can_include_history: u32,
    }

    impl Formats {
        unsafe fn register() -> Self {
            unsafe {
                Self {
                    png: RegisterClipboardFormatW(w!("PNG")),
                    html: RegisterClipboardFormatW(w!("HTML Format")),
                    rtf: RegisterClipboardFormatW(w!("Rich Text Format")),
                    exclude_monitor: RegisterClipboardFormatW(w!(
                        "ExcludeClipboardContentFromMonitorProcessing"
                    )),
                    viewer_ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                    can_include_history: RegisterClipboardFormatW(w!(
                        "CanIncludeInClipboardHistory"
                    )),
                }
            }
        }
    }

    struct ServiceState {
        config: Arc<Mutex<ClipboardConfig>>,
        store: Arc<ClipboardStore>,
        self_write: Arc<SelfWriteGuard>,
        event_tx: flume::Sender<ClipboardEvent>,
        formats: Formats,
        hotkey_registered: bool,
        win_v_hook: Option<HHOOK>,
    }

    thread_local! {
        static CLIP_STATE: RefCell<Option<ServiceState>> = const { RefCell::new(None) };
    }

    pub fn run_service_loop(
        config: Arc<Mutex<ClipboardConfig>>,
        store: Arc<ClipboardStore>,
        self_write: Arc<SelfWriteGuard>,
        event_tx: flume::Sender<ClipboardEvent>,
        thread_id_slot: Arc<AtomicU32>,
    ) {
        unsafe {
            let tid = GetCurrentThreadId();
            thread_id_slot.store(tid, Ordering::SeqCst);

            let formats = Formats::register();
            let hwnd = match create_message_window() {
                Ok(h) => h,
                Err(err) => {
                    log::error!("Clipboard listener failed to create message window: {err}");
                    return;
                }
            };

            if let Err(err) = AddClipboardFormatListener(hwnd) {
                log::error!("AddClipboardFormatListener failed: {err}");
            }

            let mut state = ServiceState {
                config,
                store,
                self_write,
                event_tx,
                formats,
                hotkey_registered: false,
                win_v_hook: None,
            };
            reregister_hotkey(&mut state);
            sync_win_v_hook(&mut state);

            CLIP_STATE.with(|slot| *slot.borrow_mut() = Some(state));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                match msg.message {
                    WM_HOTKEY if msg.wParam.0 as i32 == HOTKEY_ID_CLIPBOARD => {
                        CLIP_STATE.with(|slot| {
                            if let Some(st) = slot.borrow().as_ref() {
                                let _ = st.event_tx.send(ClipboardEvent::OpenPanel);
                            }
                        });
                    }
                    WM_CLIP_RELOAD_CFG => {
                        CLIP_STATE.with(|slot| {
                            if let Some(st) = slot.borrow_mut().as_mut() {
                                reregister_hotkey(st);
                                sync_win_v_hook(st);
                            }
                        });
                    }
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            // Cleanup on WM_QUIT
            CLIP_STATE.with(|slot| {
                if let Some(mut st) = slot.borrow_mut().take() {
                    if let Some(hook) = st.win_v_hook.take() {
                        let _ = UnhookWindowsHookEx(hook);
                    }
                    if st.hotkey_registered {
                        let _ = UnregisterHotKey(None, HOTKEY_ID_CLIPBOARD);
                        st.hotkey_registered = false;
                    }
                }
            });
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = DestroyWindow(hwnd);
        }
    }

    unsafe fn sync_win_v_hook(state: &mut ServiceState) {
        unsafe {
            let want = state.config.lock().expect("clip cfg lock").takeover_win_v;
            if want && state.win_v_hook.is_none() {
                match SetWindowsHookExW(WH_KEYBOARD_LL, Some(win_v_hook_proc), None, 0) {
                    Ok(hook) => {
                        state.win_v_hook = Some(hook);
                        log::info!("Installed WH_KEYBOARD_LL hook to take over Win+V");
                    }
                    Err(err) => {
                        log::warn!("Failed to install Win+V takeover hook: {err}");
                    }
                }
            } else if !want {
                if let Some(hook) = state.win_v_hook.take() {
                    let _ = UnhookWindowsHookEx(hook);
                    log::info!("Uninstalled Win+V takeover hook");
                }
            }
        }
    }

    unsafe extern "system" fn win_v_hook_proc(
        n_code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe {
            if n_code == HC_ACTION as i32
                && (wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN)
            {
                let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
                if !injected && kb.vkCode == b'V' as u32 {
                    let win_down = (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                        || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0;
                    let ctrl_down = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    let alt_down = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                    let shift_down = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;

                    if win_down && !ctrl_down && !alt_down && !shift_down {
                        // Suppress Windows Start Menu on Win key release by injecting dummy 0xFF
                        send_dummy_key_suppress_start_menu();
                        CLIP_STATE.with(|slot| {
                            if let Some(st) = slot.borrow().as_ref() {
                                let _ = st.event_tx.send(ClipboardEvent::OpenPanel);
                            }
                        });
                        // Swallow 'V' so Explorer's native Win+V panel does not appear
                        return LRESULT(1);
                    }
                }
            }
            CallNextHookEx(None, n_code, wparam, lparam)
        }
    }

    unsafe fn send_dummy_key_suppress_start_menu() {
        unsafe {
            let make = |up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(VK_DUMMY),
                        wScan: 0,
                        dwFlags: if up {
                            KEYEVENTF_KEYUP
                        } else {
                            Default::default()
                        },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let inputs = [make(false), make(true)];
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    unsafe fn create_message_window() -> Result<HWND> {
        unsafe {
            let hinstance = GetModuleHandleW(None)?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(listener_wndproc),
                hInstance: hinstance.into(),
                lpszClassName: LISTENER_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                Default::default(),
                LISTENER_CLASS_NAME,
                w!("SuperLauncherClipboardListener"),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance.into()),
                None,
            )?;
            Ok(hwnd)
        }
    }

    unsafe extern "system" fn listener_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE {
            CLIP_STATE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    handle_clipboard_update(st);
                }
            });
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    unsafe fn reregister_hotkey(state: &mut ServiceState) {
        unsafe {
            if state.hotkey_registered {
                let _ = UnregisterHotKey(None, HOTKEY_ID_CLIPBOARD);
                state.hotkey_registered = false;
            }
            let spec = state.config.lock().expect("clip cfg lock").hotkey.clone();
            if spec.trim().is_empty() {
                return;
            }
            match parse_hotkey_spec(&spec) {
                Ok((mods, vk)) => {
                    if let Err(err) =
                        RegisterHotKey(None, HOTKEY_ID_CLIPBOARD, HOT_KEY_MODIFIERS(mods), vk)
                    {
                        log::warn!("Clipboard RegisterHotKey('{spec}') failed: {err}");
                    } else {
                        state.hotkey_registered = true;
                    }
                }
                Err(err) => {
                    log::warn!("Invalid clipboard hotkey spec '{spec}': {err}");
                }
            }
        }
    }

    fn handle_clipboard_update(state: &ServiceState) {
        let cfg = state.config.lock().expect("clip cfg lock").clone();
        let exe_name = foreground_process_exe().unwrap_or_default();
        if cfg.is_excluded(&exe_name) {
            return;
        }
        let source_app = friendly_app_name(&exe_name);

        if !open_clipboard_with_retry() {
            return;
        }

        let captured = unsafe {
            let res = capture_clipboard_locked(
                &state.formats,
                &cfg,
                &source_app,
                &state.store,
                &state.self_write,
            );
            let _ = CloseClipboard();
            res
        };

        if let Some(item) = captured {
            match state.store.insert_or_bump(item, cfg.clamped_max_items()) {
                Ok(_) => {
                    let _ = state.event_tx.send(ClipboardEvent::HistoryChanged);
                }
                Err(err) => {
                    log::warn!("Failed to persist captured clipboard entry: {err}");
                }
            }
        }
    }

    fn open_clipboard_with_retry() -> bool {
        for attempt in 0..5 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return true;
            }
            if attempt < 4 {
                thread::sleep(Duration::from_millis(15));
            }
        }
        false
    }

    unsafe fn capture_clipboard_locked(
        formats: &Formats,
        cfg: &ClipboardConfig,
        source_app: &str,
        store: &ClipboardStore,
        self_write: &SelfWriteGuard,
    ) -> Option<NewClipboardItem> {
        unsafe {
            // 1. Privacy / password-manager guard
            if cfg.ignore_sensitive && is_sensitive_clipboard(formats) {
                return None;
            }

            let now = unix_now_secs();

            // 2. Files capture (`CF_HDROP`) — checked before text so Explorer file copies
            //    classify cleanly as `Files`
            if let Some(file_paths) = read_clipboard_hdrop_files() {
                if !file_paths.is_empty() {
                    let mut hash_input = Vec::new();
                    hash_input.extend_from_slice(b"files:");
                    for p in &file_paths {
                        hash_input.extend_from_slice(p.to_ascii_lowercase().as_bytes());
                        hash_input.push(0);
                    }
                    let hash = sha256_hex(&hash_input);
                    if self_write.is_recent_self_write(&hash) {
                        return None;
                    }

                    let total_bytes: usize = file_paths
                        .iter()
                        .filter_map(|p| std::fs::metadata(p).ok())
                        .filter(|m| m.is_file())
                        .map(|m| m.len() as usize)
                        .sum();
                    let names: Vec<String> = file_paths
                        .iter()
                        .map(|p| {
                            Path::new(p)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or(p.as_str())
                                .to_string()
                        })
                        .collect();
                    return Some(NewClipboardItem {
                        kind: ClipboardKind::Files,
                        plain_text: names.join("\n"),
                        rich_html_lz4: None,
                        rich_rtf_lz4: None,
                        image_path: None,
                        image_width: None,
                        image_height: None,
                        file_paths,
                        byte_size: total_bytes,
                        content_hash: hash,
                        source_app: source_app.to_string(),
                        timestamp_secs: now,
                    });
                }
            }

            // 3. Image capture (PNG -> CF_DIBV5 -> CF_DIB)
            if let Some((png_bytes, width, height)) = read_clipboard_image_png(formats) {
                let hash = sha256_hex(&png_bytes);
                if self_write.is_recent_self_write(&hash) {
                    return None;
                }
                let filename = format!("{}.png", &hash[..24]);
                let img_path = store.images_dir().join(&filename);
                if !img_path.exists() {
                    if let Err(err) = std::fs::write(&img_path, &png_bytes) {
                        log::warn!("Failed to save clipboard image {}: {err}", img_path.display());
                        return None;
                    }
                }
                let display_name = format!("剪贴板截图_{}.png", &hash[..8]);
                return Some(NewClipboardItem {
                    kind: ClipboardKind::Image,
                    plain_text: display_name,
                    rich_html_lz4: None,
                    rich_rtf_lz4: None,
                    image_path: Some(img_path),
                    image_width: Some(width),
                    image_height: Some(height),
                    file_paths: Vec::new(),
                    byte_size: png_bytes.len(),
                    content_hash: hash,
                    source_app: source_app.to_string(),
                    timestamp_secs: now,
                });
            }

            // 4. Text / Code / Url / RichText capture
            if let Some(plain_text) = read_clipboard_unicode_text() {
                if plain_text.is_empty() {
                    return None;
                }
                let html_raw = if formats.html != 0 {
                    read_clipboard_bytes(formats.html)
                } else {
                    None
                };
                let rtf_raw = if formats.rtf != 0 {
                    read_clipboard_bytes(formats.rtf)
                } else {
                    None
                };
                let has_rich = html_raw.is_some() || rtf_raw.is_some();

                let mut hash_input = Vec::with_capacity(plain_text.len() + 16);
                hash_input.extend_from_slice(b"txt:");
                hash_input.extend_from_slice(plain_text.as_bytes());
                let hash = sha256_hex(&hash_input);
                if self_write.is_recent_self_write(&hash) {
                    return None;
                }

                let byte_size = plain_text.len()
                    + html_raw.as_ref().map_or(0, Vec::len)
                    + rtf_raw.as_ref().map_or(0, Vec::len);
                let rich_html_lz4 = html_raw.as_deref().map(compress_lz4);
                let rich_rtf_lz4 = rtf_raw.as_deref().map(compress_lz4);
                let kind = classify_text(&plain_text, has_rich, source_app);

                return Some(NewClipboardItem {
                    kind,
                    plain_text,
                    rich_html_lz4,
                    rich_rtf_lz4,
                    image_path: None,
                    image_width: None,
                    image_height: None,
                    file_paths: Vec::new(),
                    byte_size,
                    content_hash: hash,
                    source_app: source_app.to_string(),
                    timestamp_secs: now,
                });
            }

            None
        }
    }

    unsafe fn read_clipboard_hdrop_files() -> Option<Vec<String>> {
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() {
                return None;
            }
            let handle = GetClipboardData(CF_HDROP.0 as u32).ok()?;
            let hdrop = HDROP(handle.0);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            if count == 0 {
                return None;
            }
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if copied > 0 {
                    paths.push(String::from_utf16_lossy(&buf[..copied as usize]));
                }
            }
            Some(paths)
        }
    }

    unsafe fn is_sensitive_clipboard(formats: &Formats) -> bool {
        unsafe {
            if formats.exclude_monitor != 0
                && IsClipboardFormatAvailable(formats.exclude_monitor).is_ok()
            {
                return true;
            }
            if formats.viewer_ignore != 0
                && IsClipboardFormatAvailable(formats.viewer_ignore).is_ok()
            {
                return true;
            }
            if formats.can_include_history != 0
                && IsClipboardFormatAvailable(formats.can_include_history).is_ok()
            {
                if let Some(bytes) = read_clipboard_bytes(formats.can_include_history) {
                    if bytes.len() >= 4 {
                        let val = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                        if val == 0 {
                            return true;
                        }
                    }
                }
            }
            false
        }
    }

    unsafe fn read_clipboard_image_png(formats: &Formats) -> Option<(Vec<u8>, u32, u32)> {
        unsafe {
            if formats.png != 0 && IsClipboardFormatAvailable(formats.png).is_ok() {
                if let Some(png_bytes) = read_clipboard_bytes(formats.png) {
                    if let Ok((w, h, _)) = decode_png_to_rgba(&png_bytes) {
                        return Some((png_bytes, w, h));
                    }
                }
            }

            if IsClipboardFormatAvailable(CF_DIBV5.0 as u32).is_ok() {
                if let Some(dib_bytes) = read_clipboard_bytes(CF_DIBV5.0 as u32) {
                    if let Ok((w, h, rgba)) = dib_to_rgba(&dib_bytes) {
                        if let Ok(png_bytes) = encode_rgba_to_png(&rgba, w, h) {
                            return Some((png_bytes, w, h));
                        }
                    }
                }
            }

            if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
                if let Some(dib_bytes) = read_clipboard_bytes(CF_DIB.0 as u32) {
                    if let Ok((w, h, rgba)) = dib_to_rgba(&dib_bytes) {
                        if let Ok(png_bytes) = encode_rgba_to_png(&rgba, w, h) {
                            return Some((png_bytes, w, h));
                        }
                    }
                }
            }

            None
        }
    }

    unsafe fn read_clipboard_unicode_text() -> Option<String> {
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
                return None;
            }
            let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let max_u16 = GlobalSize(hglobal) / 2;
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(text)
        }
    }

    unsafe fn read_clipboard_bytes(format: u32) -> Option<Vec<u8>> {
        unsafe {
            let handle = GetClipboardData(format).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let size = GlobalSize(hglobal);
            if size == 0 {
                return None;
            }
            let ptr = GlobalLock(hglobal) as *const u8;
            if ptr.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
            let _ = GlobalUnlock(hglobal);
            Some(bytes)
        }
    }

    unsafe fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<()> {
        unsafe {
            let hglobal = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
                .context("GlobalAlloc failed for clipboard write")?;
            let dst = GlobalLock(hglobal) as *mut u8;
            if dst.is_null() {
                return Err(anyhow!("GlobalLock returned null"));
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            let _ = GlobalUnlock(hglobal);
            SetClipboardData(format, Some(windows::Win32::Foundation::HANDLE(hglobal.0)))
                .context("SetClipboardData failed")?;
            Ok(())
        }
    }

    pub fn write_entry(
        entry: &ClipboardEntry,
        plain_only: bool,
        self_write: &SelfWriteGuard,
    ) -> Result<()> {
        self_write.mark_written(&entry.content_hash);

        if !open_clipboard_with_retry() {
            return Err(anyhow!("无法打开系统剪贴板（被其他程序占用）"));
        }

        let res = unsafe {
            let inner = (|| -> Result<()> {
                EmptyClipboard().context("EmptyClipboard failed")?;

                // 1. Files (`CF_HDROP`)
                if entry.kind == ClipboardKind::Files && !plain_only && !entry.file_paths.is_empty()
                {
                    let drop_bytes = build_dropfiles_bytes(&entry.file_paths);
                    set_clipboard_bytes(CF_HDROP.0 as u32, &drop_bytes)?;
                    return Ok(());
                }

                // 2. Image (`PNG` + `CF_DIBV5`)
                if entry.kind == ClipboardKind::Image && !plain_only {
                    let img_path = entry
                        .image_path
                        .as_ref()
                        .ok_or_else(|| anyhow!("图片记录缺少文件路径"))?;
                    let png_bytes = std::fs::read(img_path)
                        .with_context(|| format!("读取图片失败: {}", img_path.display()))?;
                    let (w, h, rgba) = decode_png_to_rgba(&png_bytes)?;
                    let dibv5 = rgba_to_dibv5(&rgba, w, h)?;

                    let png_fmt = RegisterClipboardFormatW(w!("PNG"));
                    if png_fmt != 0 {
                        set_clipboard_bytes(png_fmt, &png_bytes)?;
                    }
                    set_clipboard_bytes(CF_DIBV5.0 as u32, &dibv5)?;
                    return Ok(());
                }

                // 3. Text / RichText / plain_only fallback
                let text = if entry.kind == ClipboardKind::Image {
                    entry
                        .image_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| entry.plain_text.clone())
                } else if entry.kind == ClipboardKind::Files && !entry.file_paths.is_empty() {
                    entry.file_paths.join("\r\n")
                } else {
                    entry.plain_text.clone()
                };

                let mut utf16: Vec<u16> = text.encode_utf16().collect();
                utf16.push(0);
                let byte_slice = std::slice::from_raw_parts(
                    utf16.as_ptr() as *const u8,
                    utf16.len() * 2,
                );
                set_clipboard_bytes(CF_UNICODETEXT.0 as u32, byte_slice)?;

                if !plain_only {
                    if let Some(html_lz4) = &entry.rich_html_lz4 {
                        if let Ok(html_bytes) = decompress_lz4(html_lz4) {
                            let fmt = RegisterClipboardFormatW(w!("HTML Format"));
                            if fmt != 0 {
                                let _ = set_clipboard_bytes(fmt, &html_bytes);
                            }
                        }
                    }
                    if let Some(rtf_lz4) = &entry.rich_rtf_lz4 {
                        if let Ok(rtf_bytes) = decompress_lz4(rtf_lz4) {
                            let fmt = RegisterClipboardFormatW(w!("Rich Text Format"));
                            if fmt != 0 {
                                let _ = set_clipboard_bytes(fmt, &rtf_bytes);
                            }
                        }
                    }
                }
                Ok(())
            })();
            let _ = CloseClipboard();
            inner
        };

        res
    }

    pub fn send_ctrl_v_sync() {
        unsafe {
            let make_key = |vk: VIRTUAL_KEY, key_up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: if key_up {
                            KEYEVENTF_KEYUP
                        } else {
                            Default::default()
                        },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };

            let inputs = [
                make_key(VK_CONTROL, false),
                make_key(VIRTUAL_KEY(b'V' as u16), false),
                make_key(VIRTUAL_KEY(b'V' as u16), true),
                make_key(VK_CONTROL, true),
            ];
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn foreground_process_exe() -> Option<String> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                proc,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(proc);
            if !ok || len == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            full.rsplit(['\\', '/']).next().map(String::from)
        }
    }
}
