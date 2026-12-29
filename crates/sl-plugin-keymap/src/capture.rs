//! Native Win32 `WH_KEYBOARD_LL` interactive key-capture engine (PowerToys-style).
//!
//! - Temporarily pauses active keymap remapping via a shared `capture_active: Arc<AtomicBool>`
//!   so existing rules (e.g. `Caps Lock -> Esc`) never interfere with recording.
//! - Swallows captured keystrokes (returns non-zero from `WH_KEYBOARD_LL`) so recording
//!   `Win`, `Alt`, or `Caps Lock` never pops the Start menu, activates menu bars, or toggles Caps.
//! - Accurately distinguishes Left/Right modifiers (`Ctrl (Left)` / `Ctrl (Right)`, etc.).
//! - Finalizes cleanly once all held keys are released, automatically unhooking and
//!   restoring normal keyboard operation on finish, cancel, or drop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};

use flume::Receiver;

use crate::model::{
    KeyCombo, KeyModifiers, ModifierSide, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL,
    VK_RMENU, VK_RSHIFT, VK_RWIN, is_modifier_vk, vk_to_name,
};

/// Real-time update streamed from the capture hook to the Settings UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureUpdate {
    /// Live keycap pills to render immediately (e.g. `["Alt (Left)", "Shift (Left)", "A"]`).
    pub keycaps: Vec<String>,
    /// Validated `KeyCombo` once a single key, single modifier, or combo has been formed.
    pub combo: Option<KeyCombo>,
    /// `true` once the user releases the keys and this capture session is locked & finished.
    pub finalized: bool,
}

/// Pure, OS-agnostic key-capture state machine (fully unit-testable).
#[derive(Debug, Default)]
pub struct KeyCaptureState {
    held_mods: Vec<u16>,
    held_primary: Option<u16>,
    recorded_combo: Option<KeyCombo>,
    single_mod_candidate: Option<u16>,
    saw_multiple_mods: bool,
    finished: bool,
}

impl KeyCaptureState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Process one raw virtual-key press/release during capture mode.
    pub fn on_key_event(&mut self, vk: u16, is_key_up: bool) -> Option<CaptureUpdate> {
        if self.finished {
            return None;
        }

        if is_modifier_vk(vk) {
            if !is_key_up {
                if !self.held_mods.contains(&vk) {
                    self.held_mods.push(vk);
                }
                if self.held_mods.len() > 1 {
                    self.saw_multiple_mods = true;
                } else if self.recorded_combo.is_none() && !self.saw_multiple_mods {
                    self.single_mod_candidate = Some(vk);
                }

                // If we haven't recorded a primary key yet, stream live modifier keycaps.
                if self.recorded_combo.is_none() {
                    let keycaps = self.current_modifier_keycaps();
                    let combo = if self.held_mods.len() == 1 && !self.saw_multiple_mods {
                        Some(KeyCombo::single(vk))
                    } else {
                        None
                    };
                    return Some(CaptureUpdate {
                        keycaps,
                        combo,
                        finalized: false,
                    });
                }
                return None;
            } else {
                self.held_mods.retain(|&m| m != vk);
                return self.check_finalize();
            }
        }

        // Non-modifier primary key
        if !is_key_up {
            self.held_primary = Some(vk);
            let mods = self.modifiers_from_held();
            let combo = KeyCombo::combo(mods, vk);
            self.recorded_combo = Some(combo);
            self.single_mod_candidate = None;
            return Some(CaptureUpdate {
                keycaps: combo.keycap_labels(),
                combo: Some(combo),
                finalized: false,
            });
        } else {
            if self.held_primary == Some(vk) {
                self.held_primary = None;
            }
            self.check_finalize()
        }
    }

    fn check_finalize(&mut self) -> Option<CaptureUpdate> {
        // Wait until all physically pressed keys are released so no stray Alt/Win UP leaks!
        if !self.held_mods.is_empty() || self.held_primary.is_some() {
            return None;
        }

        if let Some(combo) = self.recorded_combo {
            self.finished = true;
            return Some(CaptureUpdate {
                keycaps: combo.keycap_labels(),
                combo: Some(combo),
                finalized: true,
            });
        }

        if !self.saw_multiple_mods {
            if let Some(mod_vk) = self.single_mod_candidate.take() {
                let combo = KeyCombo::single(mod_vk);
                self.finished = true;
                return Some(CaptureUpdate {
                    keycaps: combo.keycap_labels(),
                    combo: Some(combo),
                    finalized: true,
                });
            }
        }

        // User pressed multiple modifiers without a primary key and released all -> reset & keep listening.
        self.saw_multiple_mods = false;
        self.single_mod_candidate = None;
        Some(CaptureUpdate {
            keycaps: Vec::new(),
            combo: None,
            finalized: false,
        })
    }

    fn modifiers_from_held(&self) -> KeyModifiers {
        let mut mods = KeyModifiers::NONE;
        for &m in &self.held_mods {
            match m {
                VK_LCONTROL => mods.ctrl = Some(ModifierSide::Left),
                VK_RCONTROL => mods.ctrl = Some(ModifierSide::Right),
                VK_LMENU => mods.alt = Some(ModifierSide::Left),
                VK_RMENU => mods.alt = Some(ModifierSide::Right),
                VK_LSHIFT => mods.shift = Some(ModifierSide::Left),
                VK_RSHIFT => mods.shift = Some(ModifierSide::Right),
                VK_LWIN => mods.win = Some(ModifierSide::Left),
                VK_RWIN => mods.win = Some(ModifierSide::Right),
                _ => {}
            }
        }
        mods
    }

    fn current_modifier_keycaps(&self) -> Vec<String> {
        let mods = self.modifiers_from_held();
        let labels = mods.keycap_labels();
        if !labels.is_empty() {
            labels
        } else {
            self.held_mods.iter().map(|&vk| vk_to_name(vk)).collect()
        }
    }
}

/// Active native key-capture session. Dropping or calling `cancel()` immediately
/// tears down the temporary `WH_KEYBOARD_LL` hook and unpauses normal keymapping.
pub struct KeyCaptureSession {
    capture_active: Arc<AtomicBool>,
    thread_id: Arc<AtomicU32>,
    join_handle: Option<JoinHandle<()>>,
}

impl KeyCaptureSession {
    pub fn start(capture_active: Arc<AtomicBool>) -> anyhow::Result<(Self, Receiver<CaptureUpdate>)> {
        let (tx, rx) = flume::unbounded::<CaptureUpdate>();
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);
        let active_bg = Arc::clone(&capture_active);

        capture_active.store(true, Ordering::SeqCst);

        let join_handle = thread::Builder::new()
            .name("sl-keymap-capture".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                win_impl::run_capture_loop(tx, tid_bg, active_bg);

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (tx, tid_bg);
                    active_bg.store(false, Ordering::SeqCst);
                }
            })?;

        Ok((
            Self {
                capture_active,
                thread_id,
                join_handle: Some(join_handle),
            },
            rx,
        ))
    }

    /// Cancel the active capture immediately and restore normal keyboard behavior.
    pub fn cancel(&mut self) {
        self.capture_active.store(false, Ordering::SeqCst);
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

impl Drop for KeyCaptureSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use flume::Sender;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, PostQuitMessage,
        SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
        WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    use super::{CaptureUpdate, KeyCaptureState};
    use crate::engine::INJECTED_EXTRA_INFO;

    struct CaptureCtx {
        state: KeyCaptureState,
        tx: Sender<CaptureUpdate>,
    }

    thread_local! {
        static CAPTURE_CTX: RefCell<Option<CaptureCtx>> = const { RefCell::new(None) };
    }

    pub fn run_capture_loop(
        tx: Sender<CaptureUpdate>,
        thread_id_slot: Arc<AtomicU32>,
        capture_active: Arc<AtomicBool>,
    ) {
        unsafe {
            let tid = GetCurrentThreadId();
            thread_id_slot.store(tid, Ordering::SeqCst);
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);

            CAPTURE_CTX.with(|slot| {
                *slot.borrow_mut() = Some(CaptureCtx {
                    state: KeyCaptureState::new(),
                    tx,
                });
            });

            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(capture_keyboard_proc), None, 0)
            {
                Ok(h) => h,
                Err(err) => {
                    log::warn!("KeyCapture SetWindowsHookExW failed: {err}");
                    CAPTURE_CTX.with(|slot| *slot.borrow_mut() = None);
                    capture_active.store(false, Ordering::SeqCst);
                    thread_id_slot.store(0, Ordering::SeqCst);
                    return;
                }
            };

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {}

            let _ = UnhookWindowsHookEx(hook);
            CAPTURE_CTX.with(|slot| *slot.borrow_mut() = None);
            capture_active.store(false, Ordering::SeqCst);
            thread_id_slot.store(0, Ordering::SeqCst);
        }
    }

    unsafe extern "system" fn capture_keyboard_proc(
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
        if kb.dwExtraInfo == INJECTED_EXTRA_INFO {
            return unsafe { CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam) };
        }

        let vk = kb.vkCode as u16;
        let finalized = CAPTURE_CTX.with(|slot| {
            let mut borrow = slot.borrow_mut();
            let Some(ctx) = borrow.as_mut() else {
                return false;
            };
            if let Some(update) = ctx.state.on_key_event(vk, is_key_up) {
                let done = update.finalized;
                let _ = ctx.tx.send(update);
                return done;
            }
            false
        });

        if finalized {
            unsafe { PostQuitMessage(0) };
        }

        // Always swallow the captured key so Win/Alt/CapsLock never trigger OS actions!
        LRESULT(1)
    }
}
