//! Lightweight Win32 background service thread for `sl-plugin-screenshot`:
//! - Registers global hotkeys (`Alt+A` region capture, `Alt+S` pin clipboard image,
//!   `Alt+O` region OCR) on a pure blocking `GetMessageW` loop (0% idle CPU, 0 MB frame memory).
//! - Owns all active desktop pin windows (`pin_win`) so they stay responsive and are
//!   cleanly destroyed on `close_all_pins()` or `on_unload()`.
//! - Launches the fullscreen capture overlay on a short-lived dedicated thread, preventing
//!   re-entrant overlay opens via `AtomicBool`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::config::ScreenshotConfig;
use crate::pin_win::PinRequest;

#[cfg(target_os = "windows")]
const WM_SHOT_RELOAD_CFG: u32 = 0x8021; // WM_APP + 33
#[cfg(target_os = "windows")]
const WM_SHOT_CAPTURE: u32 = 0x8022;
#[cfg(target_os = "windows")]
const WM_SHOT_OCR: u32 = 0x8023;
#[cfg(target_os = "windows")]
const WM_SHOT_PIN_CLIPBOARD: u32 = 0x8024;
#[cfg(target_os = "windows")]
const WM_SHOT_CREATE_PIN: u32 = 0x8025;
#[cfg(target_os = "windows")]
const WM_SHOT_CLOSE_ALL_PINS: u32 = 0x8026;

/// Live handle to the Screenshot Win32 hotkey & pin-window service thread.
pub struct ScreenshotServiceHandle {
    thread_id: Arc<AtomicU32>,
    join_handle: Option<JoinHandle<()>>,
}

impl ScreenshotServiceHandle {
    pub fn spawn(
        config: Arc<Mutex<ScreenshotConfig>>,
        pin_count: Arc<AtomicUsize>,
    ) -> anyhow::Result<Self> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);
        let overlay_active = Arc::new(AtomicBool::new(false));
        let pending_pins: Arc<Mutex<Vec<PinRequest>>> = Arc::new(Mutex::new(Vec::new()));

        let join_handle = thread::Builder::new()
            .name("sl-plugin-screenshot-svc".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                win_svc::run_service_loop(
                    config,
                    pin_count,
                    overlay_active,
                    pending_pins,
                    tid_bg,
                );

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (config, pin_count, overlay_active, pending_pins, tid_bg);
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
            WM_SHOT_RELOAD_CFG,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_capture(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_CAPTURE,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_ocr_capture(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_OCR,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_pin_clipboard(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_PIN_CLIPBOARD,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_close_all_pins(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_CLOSE_ALL_PINS,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    fn post_msg(&self, msg: u32) {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

            let tid = self.thread_id.load(Ordering::SeqCst);
            if tid != 0 {
                unsafe {
                    let _ = PostThreadMessageW(tid, msg, WPARAM(0), LPARAM(0));
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = msg;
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

impl Drop for ScreenshotServiceHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
mod win_svc {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage, WM_HOTKEY,
    };

    use super::{
        WM_SHOT_CAPTURE, WM_SHOT_CLOSE_ALL_PINS, WM_SHOT_CREATE_PIN, WM_SHOT_OCR,
        WM_SHOT_PIN_CLIPBOARD, WM_SHOT_RELOAD_CFG,
    };
    use crate::capture::read_image_from_clipboard;
    use crate::config::{ScreenshotConfig, parse_hotkey_spec};
    use crate::overlay_win::{CaptureMode, OverlayOutcome, run_capture_overlay};
    use crate::pin_win::{PinRequest, win_pin};

    const HK_ID_CAPTURE: i32 = 301;
    const HK_ID_PIN: i32 = 302;
    const HK_ID_OCR: i32 = 303;

    struct RegisteredHotkeys {
        capture: bool,
        pin: bool,
        ocr: bool,
    }

    pub fn run_service_loop(
        config: Arc<Mutex<ScreenshotConfig>>,
        pin_count: Arc<AtomicUsize>,
        overlay_active: Arc<AtomicBool>,
        pending_pins: Arc<Mutex<Vec<PinRequest>>>,
        thread_id_slot: Arc<AtomicU32>,
    ) {
        unsafe {
            let tid = GetCurrentThreadId();
            thread_id_slot.store(tid, Ordering::SeqCst);

            win_pin::init_pin_class(Arc::clone(&pin_count));

            let mut hotkeys = RegisteredHotkeys {
                capture: false,
                pin: false,
                ocr: false,
            };
            reregister_hotkeys(&config, &mut hotkeys);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                match msg.message {
                    WM_HOTKEY => match msg.wParam.0 as i32 {
                        HK_ID_CAPTURE => spawn_overlay_thread(
                            CaptureMode::Normal,
                            &config,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        ),
                        HK_ID_OCR => spawn_overlay_thread(
                            CaptureMode::DirectOcr,
                            &config,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        ),
                        HK_ID_PIN => pin_from_clipboard(&config),
                        _ => {}
                    },
                    WM_SHOT_CAPTURE => spawn_overlay_thread(
                        CaptureMode::Normal,
                        &config,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_OCR => spawn_overlay_thread(
                        CaptureMode::DirectOcr,
                        &config,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_PIN_CLIPBOARD => pin_from_clipboard(&config),
                    WM_SHOT_CREATE_PIN => {
                        let reqs: Vec<PinRequest> = {
                            let mut guard = pending_pins.lock().expect("pending pins lock");
                            guard.drain(..).collect()
                        };
                        for req in reqs {
                            win_pin::create_pin_window(req);
                        }
                    }
                    WM_SHOT_CLOSE_ALL_PINS => {
                        win_pin::close_all_pin_windows();
                    }
                    WM_SHOT_RELOAD_CFG => {
                        reregister_hotkeys(&config, &mut hotkeys);
                    }
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }

            // Cleanup all desktop pin windows & hotkeys immediately on unload/exit!
            win_pin::close_all_pin_windows();
            unregister_all(&mut hotkeys);
            thread_id_slot.store(0, Ordering::SeqCst);
        }
    }

    fn reregister_hotkeys(
        config: &Arc<Mutex<ScreenshotConfig>>,
        hotkeys: &mut RegisteredHotkeys,
    ) {
        unregister_all(hotkeys);
        let cfg = config.lock().expect("screenshot config lock").clone();
        hotkeys.capture = register_one(HK_ID_CAPTURE, &cfg.capture_hotkey, "capture");
        hotkeys.pin = register_one(HK_ID_PIN, &cfg.pin_hotkey, "pin");
        hotkeys.ocr = register_one(HK_ID_OCR, &cfg.ocr_hotkey, "ocr");
    }

    fn unregister_all(hotkeys: &mut RegisteredHotkeys) {
        unsafe {
            if hotkeys.capture {
                let _ = UnregisterHotKey(None, HK_ID_CAPTURE);
                hotkeys.capture = false;
            }
            if hotkeys.pin {
                let _ = UnregisterHotKey(None, HK_ID_PIN);
                hotkeys.pin = false;
            }
            if hotkeys.ocr {
                let _ = UnregisterHotKey(None, HK_ID_OCR);
                hotkeys.ocr = false;
            }
        }
    }

    fn register_one(id: i32, spec: &str, label: &str) -> bool {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return false;
        }
        match parse_hotkey_spec(trimmed) {
            Ok((mods, vk)) => match unsafe {
                RegisterHotKey(None, id, HOT_KEY_MODIFIERS(mods), vk)
            } {
                Ok(()) => true,
                Err(err) => {
                    log::warn!("Screenshot RegisterHotKey({label}='{trimmed}') failed: {err}");
                    false
                }
            },
            Err(err) => {
                log::warn!("Screenshot invalid hotkey({label}='{trimmed}'): {err}");
                false
            }
        }
    }

    fn pin_from_clipboard(config: &Arc<Mutex<ScreenshotConfig>>) {
        match read_image_from_clipboard() {
            Ok((w, h, rgba)) => {
                let cfg = config.lock().expect("screenshot config lock").clone();
                win_pin::create_pin_window(PinRequest {
                    width: w,
                    height: h,
                    rgba,
                    screen_x: None,
                    screen_y: None,
                    save_dir: cfg.resolved_save_dir(),
                    auto_copy_on_save: cfg.auto_copy_on_save,
                });
            }
            Err(err) => {
                log::info!("Pin from clipboard skipped: {err}");
            }
        }
    }

    fn spawn_overlay_thread(
        mode: CaptureMode,
        config: &Arc<Mutex<ScreenshotConfig>>,
        overlay_active: &Arc<AtomicBool>,
        pending_pins: &Arc<Mutex<Vec<PinRequest>>>,
        service_tid: u32,
    ) {
        if overlay_active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let cfg = config.lock().expect("screenshot config lock").clone();
        let active_flag = Arc::clone(overlay_active);
        let pins_queue = Arc::clone(pending_pins);

        let spawn_res = std::thread::Builder::new()
            .name("sl-screenshot-overlay".into())
            .spawn(move || {
                let outcome = run_capture_overlay(
                    mode,
                    cfg.smart_window_detect,
                    cfg.resolved_save_dir(),
                    cfg.auto_copy_on_save,
                );
                if let OverlayOutcome::Pin(req) = outcome {
                    pins_queue.lock().expect("pending pins lock").push(req);
                    unsafe {
                        let _ = PostThreadMessageW(
                            service_tid,
                            WM_SHOT_CREATE_PIN,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                active_flag.store(false, Ordering::SeqCst);
            });

        if spawn_res.is_err() {
            overlay_active.store(false, Ordering::SeqCst);
        }
    }
}
