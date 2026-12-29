//! Global hotkey listener thread backed by Win32 `RegisterHotKey`,
//! with live dynamic hot-reload (`HotkeyHandle::update_hotkey`) requiring zero restart.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Result, anyhow};
use flume::Sender;

use crate::PlatformEvent;

const HOTKEY_ID_TOGGLE: i32 = 1;

#[cfg(target_os = "windows")]
const WM_HOTKEY_RELOAD: u32 = 0x8001; // WM_APP + 1

/// Win32 `RegisterHotKey` modifier flags.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

type AckSlot = Arc<Mutex<Option<Sender<Result<()>>>>>;

/// Handle to the background global hotkey listener thread.
pub struct HotkeyHandle {
    thread_id: Arc<AtomicU32>,
    current_spec: Arc<Mutex<String>>,
    pending_ack: AckSlot,
    join_handle: Option<JoinHandle<()>>,
}

impl HotkeyHandle {
    /// Spawn the background thread listening for `Alt+Space` (or configured hotkey string).
    ///
    /// Even if the initial hotkey fails to register or is empty, the listener thread stays
    /// alive so subsequent [`Self::update_hotkey`] calls take effect immediately.
    pub fn spawn(hotkey_spec: &str, tx: Sender<PlatformEvent>) -> Self {
        let thread_id = Arc::new(AtomicU32::new(0));
        let thread_id_bg = Arc::clone(&thread_id);
        let current_spec = Arc::new(Mutex::new(hotkey_spec.trim().to_string()));
        let current_spec_bg = Arc::clone(&current_spec);
        let pending_ack: AckSlot = Arc::new(Mutex::new(None));
        let pending_ack_bg = Arc::clone(&pending_ack);
        let (ready_tx, ready_rx) = flume::bounded::<()>(1);

        let join_handle = thread::Builder::new()
            .name("sl-hotkey".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                run_hotkey_loop(
                    current_spec_bg,
                    pending_ack_bg,
                    tx,
                    thread_id_bg,
                    ready_tx,
                );

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (current_spec_bg, pending_ack_bg, tx, thread_id_bg);
                    let _ = ready_tx.send(());
                }
            })
            .ok();

        // Wait briefly for the Win32 message queue to be created so immediate
        // `update_hotkey` calls right after `spawn` never race with thread startup.
        let _ = ready_rx.recv_timeout(Duration::from_millis(500));

        Self {
            thread_id,
            current_spec,
            pending_ack,
            join_handle,
        }
    }

    /// Return the currently configured hotkey spec string.
    pub fn current_hotkey(&self) -> String {
        self.current_spec
            .lock()
            .expect("hotkey spec lock")
            .clone()
    }

    /// Dynamically unregister the previous global hotkey and register `new_spec`
    /// on the running listener thread without restarting the application.
    ///
    /// Passing an empty string `""` unregisters the hotkey cleanly (unbound).
    pub fn update_hotkey(&self, new_spec: &str) -> Result<()> {
        let trimmed = new_spec.trim().to_string();
        if !trimmed.is_empty() {
            // Validate syntax before mutating shared state.
            parse_hotkey_spec(&trimmed)?;
        }

        *self.current_spec.lock().expect("hotkey spec lock") = trimmed;

        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

            let tid = self.thread_id.load(Ordering::SeqCst);
            if tid == 0 {
                return Err(anyhow!("hotkey listener thread is not running"));
            }

            let (ack_tx, ack_rx) = flume::bounded::<Result<()>>(1);
            *self.pending_ack.lock().expect("hotkey ack lock") = Some(ack_tx);

            unsafe {
                PostThreadMessageW(tid, WM_HOTKEY_RELOAD, WPARAM(0), LPARAM(0))
                    .map_err(|e| anyhow!("PostThreadMessageW(WM_HOTKEY_RELOAD) failed: {e}"))?;
            }

            match ack_rx.recv_timeout(Duration::from_secs(1)) {
                Ok(res) => res,
                Err(_) => Ok(()),
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(())
        }
    }

    /// Ask the hotkey message loop thread to quit cleanly.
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

impl Drop for HotkeyHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Parse a global hotkey spec such as `"Alt+Space"`, `"Ctrl+Shift+A"`, `"Win+Ctrl+T"`,
/// or standalone function keys `"F1"`..`"F12"` into `(win32_modifiers | MOD_NOREPEAT, virtual_key)`.
///
/// Case-insensitive, whitespace-tolerant, and normalizes left/right modifier forms
/// (e.g. `"Alt (Left) + Space"` -> `(MOD_NOREPEAT | MOD_ALT, VK_SPACE)`).
pub fn parse_hotkey_spec(spec: &str) -> Result<(u32, u32)> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(anyhow!("热键不能为空"));
    }

    // Standalone function key (F1..=F24) is valid without modifiers.
    if parts.len() == 1 {
        if let Some(vk) = parse_function_key_vk(parts[0]) {
            return Ok((MOD_NOREPEAT, vk));
        }
        return Err(anyhow!("热键必须包含至少一个修饰键和主键（如 Alt+Space），或使用功能键 F1~F12"));
    }

    let mut mods: u32 = MOD_NOREPEAT;
    for &part in &parts[..parts.len() - 1] {
        match part.to_ascii_lowercase().as_str() {
            "alt" | "alt (left)" | "alt (right)" | "lalt" | "ralt" | "menu" => mods |= MOD_ALT,
            "ctrl" | "control" | "ctrl (left)" | "ctrl (right)" | "lctrl" | "rctrl" => {
                mods |= MOD_CONTROL
            }
            "shift" | "shift (left)" | "shift (right)" | "lshift" | "rshift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" | "win (left)" | "win (right)" | "lwin" | "rwin" => {
                mods |= MOD_WIN
            }
            other => return Err(anyhow!("未知的修饰键: {other}")),
        }
    }

    if mods == MOD_NOREPEAT {
        return Err(anyhow!("热键缺少有效修饰键"));
    }

    let key = parts[parts.len() - 1];
    let vk = parse_hotkey_vk(key).ok_or_else(|| anyhow!("无法识别的主按键: {key}"))?;
    Ok((mods, vk))
}

fn parse_function_key_vk(raw: &str) -> Option<u32> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with('f') && lower.len() >= 2 && lower.len() <= 3 {
        let num: u32 = lower[1..].parse().ok()?;
        if (1..=24).contains(&num) {
            return Some(0x70 + (num - 1));
        }
    }
    None
}

fn parse_hotkey_vk(raw: &str) -> Option<u32> {
    if let Some(fn_vk) = parse_function_key_vk(raw) {
        return Some(fn_vk);
    }
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "space" | "spacebar" => Some(0x20),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "printscreen" | "print screen" | "prtsc" | "snapshot" => Some(0x2C),
        "pause" => Some(0x13),
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        "insert" | "ins" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "page up" | "pgup" => Some(0x21),
        "pagedown" | "page down" | "pgdn" => Some(0x22),
        ";" | "semicolon" => Some(0xBA),
        "=" | "equal" => Some(0xBB),
        "," | "comma" => Some(0xBC),
        "-" | "minus" => Some(0xBD),
        "." | "period" => Some(0xBE),
        "/" | "slash" => Some(0xBF),
        "`" | "backtick" | "grave" => Some(0xC0),
        "[" | "lbracket" => Some(0xDB),
        "\\" | "backslash" => Some(0xDC),
        "]" | "rbracket" => Some(0xDD),
        "'" | "quote" => Some(0xDE),
        s if s.len() == 1 => {
            let ch = s.as_bytes()[0].to_ascii_uppercase();
            if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
                Some(ch as u32)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn run_hotkey_loop(
    current_spec: Arc<Mutex<String>>,
    pending_ack: AckSlot,
    tx: Sender<PlatformEvent>,
    thread_id_slot: Arc<AtomicU32>,
    ready_tx: Sender<()>,
) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, WM_HOTKEY,
    };

    unsafe {
        let tid = GetCurrentThreadId();
        // Force creation of this thread's Win32 message queue before publishing `tid`.
        let mut init_msg = MSG::default();
        let _ = PeekMessageW(&mut init_msg, None, 0, 0, PM_NOREMOVE);

        thread_id_slot.store(tid, Ordering::SeqCst);

        let mut registered = false;
        let initial_spec = current_spec.lock().expect("hotkey spec lock").clone();
        if let Err(err) = apply_registration(&initial_spec, &mut registered) {
            log::warn!("Initial RegisterHotKey('{initial_spec}') failed: {err}");
        }
        let _ = ready_tx.send(());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID_TOGGLE {
                if tx.send(PlatformEvent::ToggleMainPanel).is_err() {
                    break;
                }
            } else if msg.message == WM_HOTKEY_RELOAD {
                let spec = current_spec.lock().expect("hotkey spec lock").clone();
                let res = apply_registration(&spec, &mut registered);
                if let Err(ref err) = res {
                    log::warn!("Reload RegisterHotKey('{spec}') failed: {err}");
                }
                if let Some(ack) = pending_ack.lock().expect("hotkey ack lock").take() {
                    let _ = ack.send(res);
                }
            }
        }

        if registered {
            let _ = UnregisterHotKey(None, HOTKEY_ID_TOGGLE);
        }
        thread_id_slot.store(0, Ordering::SeqCst);
    }

    unsafe fn apply_registration(spec: &str, registered: &mut bool) -> Result<()> {
        if *registered {
            let _ = unsafe { UnregisterHotKey(None, HOTKEY_ID_TOGGLE) };
            *registered = false;
        }
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let (mods, vk) = parse_hotkey_spec(trimmed)?;
        unsafe { RegisterHotKey(None, HOTKEY_ID_TOGGLE, HOT_KEY_MODIFIERS(mods), vk) }
            .map_err(|err| anyhow!("注册全局热键 '{trimmed}' 失败（可能已被其他程序占用）: {err}"))?;
        *registered = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_left_right_and_function_key_hotkeys() {
        let (m, vk) = parse_hotkey_spec("Alt+Space").unwrap();
        assert_eq!(m, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(vk, 0x20);

        let (m2, vk2) = parse_hotkey_spec("Win (Left) + Ctrl (Left) + T").unwrap();
        assert_eq!(m2, MOD_NOREPEAT | MOD_WIN | MOD_CONTROL);
        assert_eq!(vk2, b'T' as u32);

        let (m3, vk3) = parse_hotkey_spec("ctrl + shift + a").unwrap();
        assert_eq!(m3, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);
        assert_eq!(vk3, b'A' as u32);

        let (m4, vk4) = parse_hotkey_spec("F1").unwrap();
        assert_eq!(m4, MOD_NOREPEAT);
        assert_eq!(vk4, 0x70);

        let (m5, vk5) = parse_hotkey_spec("Alt+PageUp").unwrap();
        assert_eq!(m5, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(vk5, 0x21);

        assert!(parse_hotkey_spec("").is_err());
        assert!(parse_hotkey_spec("A").is_err());
        assert!(parse_hotkey_spec("BadMod+A").is_err());
    }

    #[test]
    fn dynamic_hotkey_update_reregisters_and_clears_cleanly() {
        let (tx, _rx) = flume::unbounded();
        // Start with an empty hotkey so it never collides with a running app's Alt+Space
        let mut handle = HotkeyHandle::spawn("", tx);
        assert_eq!(handle.current_hotkey(), "");

        // Dynamically register an unlikely combo (Ctrl+Alt+Shift+F11)
        handle
            .update_hotkey("Ctrl+Alt+Shift+F11")
            .expect("register Ctrl+Alt+Shift+F11");
        assert_eq!(handle.current_hotkey(), "Ctrl+Alt+Shift+F11");

        // Dynamically switch to another combo (unregisters old, registers new)
        handle
            .update_hotkey("Ctrl+Alt+Shift+F12")
            .expect("re-register Ctrl+Alt+Shift+F12");
        assert_eq!(handle.current_hotkey(), "Ctrl+Alt+Shift+F12");

        // Invalid syntax must fail without tearing down the listener thread
        assert!(handle.update_hotkey("NotAValidKey").is_err());

        // Clear hotkey cleanly
        handle.update_hotkey("").expect("clear hotkey");
        assert_eq!(handle.current_hotkey(), "");

        handle.stop();
    }
}
