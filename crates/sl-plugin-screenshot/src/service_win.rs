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
use crate::history::ScreenshotHistoryStore;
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
#[cfg(target_os = "windows")]
const WM_SHOT_REPEAT_LAST: u32 = 0x8027;
#[cfg(target_os = "windows")]
const WM_SHOT_FOCUSED_WINDOW: u32 = 0x8028;
#[cfg(target_os = "windows")]
const WM_SHOT_ACTIVE_MONITOR: u32 = 0x8029;
#[cfg(target_os = "windows")]
const WM_SHOT_DELAY_3: u32 = 0x802A;
#[cfg(target_os = "windows")]
const WM_SHOT_DELAY_5: u32 = 0x802B;
#[cfg(target_os = "windows")]
const WM_SHOT_RESTORE_PIN: u32 = 0x802C;
#[cfg(target_os = "windows")]
const WM_SHOT_DISABLE_CLICK_THROUGH: u32 = 0x802D;
#[cfg(target_os = "windows")]
const WM_SHOT_EDIT_HISTORY: u32 = 0x802E;
#[cfg(target_os = "windows")]
const WM_SHOT_SCROLL_CAPTURE: u32 = 0x802F;
#[cfg(target_os = "windows")]
const WM_SHOT_EDIT_CLIPBOARD: u32 = 0x8030;
#[cfg(target_os = "windows")]
const WM_SHOT_RECORD_CAPTURE: u32 = 0x8031;
#[cfg(target_os = "windows")]
const WM_SHOT_GLOBAL_CANVAS: u32 = 0x8032;
#[cfg(target_os = "windows")]
const WM_SHOT_OPEN_COLLAGE: u32 = 0x8033;
#[cfg(target_os = "windows")]
const WM_SHOT_OPEN_SPLIT_CLIPBOARD: u32 = 0x8034;

/// Live handle to the Screenshot Win32 hotkey & pin-window service thread.
pub struct ScreenshotServiceHandle {
    thread_id: Arc<AtomicU32>,
    pending_pins: Arc<Mutex<Vec<PinRequest>>>,
    pending_edits: Arc<Mutex<Vec<(u32, u32, Vec<u8>)>>>,
    join_handle: Option<JoinHandle<()>>,
}

impl ScreenshotServiceHandle {
    pub fn spawn(
        config: Arc<Mutex<ScreenshotConfig>>,
        pin_count: Arc<AtomicUsize>,
        history: Arc<ScreenshotHistoryStore>,
    ) -> anyhow::Result<Self> {
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);
        let overlay_active = Arc::new(AtomicBool::new(false));
        let pending_pins: Arc<Mutex<Vec<PinRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let pending_edits: Arc<Mutex<Vec<(u32, u32, Vec<u8>)>>> = Arc::new(Mutex::new(Vec::new()));

        let pins_bg = Arc::clone(&pending_pins);
        let edits_bg = Arc::clone(&pending_edits);

        let join_handle = thread::Builder::new()
            .name("sl-plugin-screenshot-svc".into())
            .spawn(move || {
                #[cfg(target_os = "windows")]
                win_svc::run_service_loop(
                    config,
                    pin_count,
                    history,
                    overlay_active,
                    pins_bg,
                    edits_bg,
                    tid_bg,
                );

                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (
                        config,
                        pin_count,
                        history,
                        overlay_active,
                        pins_bg,
                        edits_bg,
                        tid_bg,
                    );
                }
            })?;

        Ok(Self {
            thread_id,
            pending_pins,
            pending_edits,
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

    pub fn notify_create_pin(&self, req: PinRequest) {
        self.pending_pins.lock().expect("pending pins lock").push(req);
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_CREATE_PIN,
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

    pub fn notify_repeat_last(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_REPEAT_LAST,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_focused_window(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_FOCUSED_WINDOW,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_active_monitor(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_ACTIVE_MONITOR,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_delayed_capture(&self, secs: u8) {
        #[cfg(target_os = "windows")]
        let msg = if secs >= 5 {
            WM_SHOT_DELAY_5
        } else if secs > 0 {
            WM_SHOT_DELAY_3
        } else {
            WM_SHOT_CAPTURE
        };
        #[cfg(not(target_os = "windows"))]
        let msg = {
            let _ = secs;
            0
        };
        self.post_msg(msg);
    }

    pub fn notify_restore_last_pin(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_RESTORE_PIN,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_disable_click_through(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_DISABLE_CLICK_THROUGH,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_edit_image(&self, width: u32, height: u32, rgba: Vec<u8>) {
        self.pending_edits
            .lock()
            .expect("pending edits lock")
            .push((width, height, rgba));
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_EDIT_HISTORY,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_scroll_capture(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_SCROLL_CAPTURE,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_edit_clipboard(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_EDIT_CLIPBOARD,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_record_capture(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_RECORD_CAPTURE,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_global_canvas(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_GLOBAL_CANVAS,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_open_collage(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_OPEN_COLLAGE,
            #[cfg(not(target_os = "windows"))]
            0,
        );
    }

    pub fn notify_open_split_clipboard(&self) {
        self.post_msg(
            #[cfg(target_os = "windows")]
            WM_SHOT_OPEN_SPLIT_CLIPBOARD,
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
        WM_SHOT_ACTIVE_MONITOR, WM_SHOT_CAPTURE, WM_SHOT_CLOSE_ALL_PINS, WM_SHOT_CREATE_PIN,
        WM_SHOT_DELAY_3, WM_SHOT_DELAY_5, WM_SHOT_DISABLE_CLICK_THROUGH, WM_SHOT_EDIT_CLIPBOARD,
        WM_SHOT_EDIT_HISTORY, WM_SHOT_FOCUSED_WINDOW, WM_SHOT_GLOBAL_CANVAS, WM_SHOT_OCR,
        WM_SHOT_OPEN_COLLAGE, WM_SHOT_OPEN_SPLIT_CLIPBOARD, WM_SHOT_PIN_CLIPBOARD,
        WM_SHOT_RECORD_CAPTURE, WM_SHOT_RELOAD_CFG, WM_SHOT_REPEAT_LAST, WM_SHOT_RESTORE_PIN,
        WM_SHOT_SCROLL_CAPTURE,
    };
    use crate::capture::read_image_from_clipboard;
    use crate::config::{ScreenshotConfig, parse_hotkey_spec};
    use crate::history::ScreenshotHistoryStore;
    use crate::overlay_win::{CaptureMode, OverlayOutcome, run_capture_overlay};
    use crate::pin_win::{PinRequest, win_pin};
    use crate::record_win::RecordOptions;

    const HK_ID_CAPTURE: i32 = 301;
    const HK_ID_PIN: i32 = 302;
    const HK_ID_OCR: i32 = 303;
    const HK_ID_REPEAT_LAST: i32 = 304;
    const HK_ID_SCROLL: i32 = 305;
    const HK_ID_RECORD: i32 = 306;
    const HK_ID_CANVAS: i32 = 307;

    struct RegisteredHotkeys {
        capture: bool,
        pin: bool,
        ocr: bool,
        repeat_last: bool,
        scroll: bool,
        record: bool,
        canvas: bool,
    }

    pub fn run_service_loop(
        config: Arc<Mutex<ScreenshotConfig>>,
        pin_count: Arc<AtomicUsize>,
        history: Arc<ScreenshotHistoryStore>,
        overlay_active: Arc<AtomicBool>,
        pending_pins: Arc<Mutex<Vec<PinRequest>>>,
        pending_edits: Arc<Mutex<Vec<(u32, u32, Vec<u8>)>>>,
        thread_id_slot: Arc<AtomicU32>,
    ) {
        unsafe {
            let tid = GetCurrentThreadId();
            thread_id_slot.store(tid, Ordering::SeqCst);

            win_pin::init_pin_class(Arc::clone(&pin_count));
            win_pin::set_config(Arc::clone(&config));
            let edits_for_pin = Arc::clone(&pending_edits);
            win_pin::set_edit_handler(move |width, height, rgba| {
                edits_for_pin
                    .lock()
                    .expect("pending edits lock")
                    .push((width, height, rgba));
                let _ = PostThreadMessageW(tid, WM_SHOT_EDIT_HISTORY, WPARAM(0), LPARAM(0));
            });

            let mut hotkeys = RegisteredHotkeys {
                capture: false,
                pin: false,
                ocr: false,
                repeat_last: false,
                scroll: false,
                record: false,
                canvas: false,
            };
            reregister_hotkeys(&config, &mut hotkeys);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                match msg.message {
                    WM_HOTKEY => match msg.wParam.0 as i32 {
                        HK_ID_CAPTURE => {
                            let delay = config
                                .lock()
                                .expect("screenshot config lock")
                                .capture_delay_secs;
                            let mode = if delay > 0 {
                                CaptureMode::Delayed(delay)
                            } else {
                                CaptureMode::Normal
                            };
                            spawn_overlay_thread(
                                mode,
                                &config,
                                &history,
                                &overlay_active,
                                &pending_pins,
                                tid,
                            );
                        }
                        HK_ID_OCR => spawn_overlay_thread(
                            CaptureMode::DirectOcr,
                            &config,
                            &history,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        ),
                        HK_ID_PIN => pin_from_clipboard(&config),
                        HK_ID_REPEAT_LAST => spawn_overlay_thread(
                            CaptureMode::RepeatLast,
                            &config,
                            &history,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        ),
                        HK_ID_SCROLL => spawn_overlay_thread(
                            CaptureMode::ScrollSelect,
                            &config,
                            &history,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        ),
                        HK_ID_RECORD => spawn_overlay_thread(
                            CaptureMode::RecordSelect,
                            &config,
                            &history,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        ),
                        HK_ID_CANVAS => spawn_canvas_thread(&overlay_active),
                        _ => {}
                    },
                    WM_SHOT_CAPTURE => {
                        let delay = config
                            .lock()
                            .expect("screenshot config lock")
                            .capture_delay_secs;
                        let mode = if delay > 0 {
                            CaptureMode::Delayed(delay)
                        } else {
                            CaptureMode::Normal
                        };
                        spawn_overlay_thread(
                            mode,
                            &config,
                            &history,
                            &overlay_active,
                            &pending_pins,
                            tid,
                        );
                    }
                    WM_SHOT_OCR => spawn_overlay_thread(
                        CaptureMode::DirectOcr,
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_REPEAT_LAST => spawn_overlay_thread(
                        CaptureMode::RepeatLast,
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_FOCUSED_WINDOW => spawn_overlay_thread(
                        CaptureMode::FocusedWindow,
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_ACTIVE_MONITOR => spawn_overlay_thread(
                        CaptureMode::ActiveMonitor,
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_DELAY_3 => spawn_overlay_thread(
                        CaptureMode::Delayed(3),
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_DELAY_5 => spawn_overlay_thread(
                        CaptureMode::Delayed(5),
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_EDIT_HISTORY => {
                        let next_img = {
                            let mut guard = pending_edits.lock().expect("pending edits lock");
                            guard.pop()
                        };
                        if let Some((width, height, rgba)) = next_img {
                            spawn_overlay_thread(
                                CaptureMode::EditImage {
                                    width,
                                    height,
                                    rgba,
                                },
                                &config,
                                &history,
                                &overlay_active,
                                &pending_pins,
                                tid,
                            );
                        }
                    }
                    WM_SHOT_SCROLL_CAPTURE => spawn_overlay_thread(
                        CaptureMode::ScrollSelect,
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_RECORD_CAPTURE => spawn_overlay_thread(
                        CaptureMode::RecordSelect,
                        &config,
                        &history,
                        &overlay_active,
                        &pending_pins,
                        tid,
                    ),
                    WM_SHOT_GLOBAL_CANVAS => spawn_canvas_thread(&overlay_active),
                    WM_SHOT_OPEN_COLLAGE => {
                        let cfg = config.lock().expect("screenshot config lock").clone();
                        crate::image_tools::spawn_collage_window(
                            Arc::clone(&history),
                            cfg.resolved_save_dir(),
                            cfg.export_format,
                        );
                    }
                    WM_SHOT_OPEN_SPLIT_CLIPBOARD => match read_image_from_clipboard() {
                        Ok((w, h, rgba)) => {
                            let cfg = config.lock().expect("screenshot config lock").clone();
                            crate::image_tools::spawn_split_window(
                                w,
                                h,
                                rgba,
                                cfg.resolved_save_dir(),
                                cfg.export_format,
                            );
                        }
                        Err(err) => {
                            log::info!("Split clipboard image skipped: {err}");
                        }
                    },
                    WM_SHOT_EDIT_CLIPBOARD => match read_image_from_clipboard() {
                        Ok((width, height, rgba)) => {
                            pending_edits
                                .lock()
                                .expect("pending edits lock")
                                .push((width, height, rgba));
                            let _ = PostThreadMessageW(
                                tid,
                                WM_SHOT_EDIT_HISTORY,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        Err(err) => {
                            log::info!("Edit clipboard image skipped: {err}");
                        }
                    },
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
                    WM_SHOT_RESTORE_PIN => {
                        let _ = win_pin::restore_last_closed_pin();
                    }
                    WM_SHOT_DISABLE_CLICK_THROUGH => {
                        win_pin::disable_all_click_through();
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
        hotkeys.repeat_last =
            register_one(HK_ID_REPEAT_LAST, &cfg.repeat_last_hotkey, "repeat_last");
        hotkeys.scroll = register_one(HK_ID_SCROLL, &cfg.scroll_hotkey, "scroll");
        hotkeys.record = register_one(HK_ID_RECORD, &cfg.record_hotkey, "record");
        hotkeys.canvas = register_one(HK_ID_CANVAS, &cfg.canvas_hotkey, "canvas");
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
            if hotkeys.repeat_last {
                let _ = UnregisterHotKey(None, HK_ID_REPEAT_LAST);
                hotkeys.repeat_last = false;
            }
            if hotkeys.scroll {
                let _ = UnregisterHotKey(None, HK_ID_SCROLL);
                hotkeys.scroll = false;
            }
            if hotkeys.record {
                let _ = UnregisterHotKey(None, HK_ID_RECORD);
                hotkeys.record = false;
            }
            if hotkeys.canvas {
                let _ = UnregisterHotKey(None, HK_ID_CANVAS);
                hotkeys.canvas = false;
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

    fn spawn_canvas_thread(overlay_active: &Arc<AtomicBool>) {
        if overlay_active
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let active_flag = Arc::clone(overlay_active);
        let spawn_res = std::thread::Builder::new()
            .name("sl-screenshot-canvas".into())
            .spawn(move || {
                crate::canvas_win::run_global_canvas();
                active_flag.store(false, Ordering::SeqCst);
            });
        if spawn_res.is_err() {
            overlay_active.store(false, Ordering::SeqCst);
        }
    }

    fn spawn_overlay_thread(
        mode: CaptureMode,
        config: &Arc<Mutex<ScreenshotConfig>>,
        history: &Arc<ScreenshotHistoryStore>,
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
        let history_arc = Arc::clone(history);

        let spawn_res = std::thread::Builder::new()
            .name("sl-screenshot-overlay".into())
            .spawn(move || {
                let mut current_mode = mode;
                loop {
                    let outcome = run_capture_overlay(
                        current_mode,
                        cfg.clone(),
                        Arc::clone(&history_arc),
                    );
                    match outcome {
                        OverlayOutcome::Pin(req) => {
                            pins_queue.lock().expect("pending pins lock").push(req);
                            unsafe {
                                let _ = PostThreadMessageW(
                                    service_tid,
                                    WM_SHOT_CREATE_PIN,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                            break;
                        }
                        OverlayOutcome::StartScroll {
                            region_local,
                            origin_x,
                            origin_y,
                        } => {
                            if let Some((w, h, rgba)) = crate::scroll_win::run_scrolling_capture(
                                region_local,
                                origin_x,
                                origin_y,
                            ) {
                                if let Err(err) = history_arc.record_rgba("长截图", w, h, &rgba) {
                                    log::warn!(
                                        "Failed to record scrolling capture history: {err}"
                                    );
                                }
                                current_mode = CaptureMode::EditImage {
                                    width: w,
                                    height: h,
                                    rgba,
                                };
                                continue;
                            }
                            break;
                        }
                        OverlayOutcome::StartRecord {
                            region_local,
                            origin_x,
                            origin_y,
                        } => {
                            let _ = crate::record_win::run_region_recording(
                                region_local,
                                origin_x,
                                origin_y,
                                RecordOptions {
                                    save_dir: cfg.resolved_save_dir(),
                                    ..Default::default()
                                },
                            );
                            break;
                        }
                        _ => break,
                    }
                }
                active_flag.store(false, Ordering::SeqCst);
            });

        if spawn_res.is_err() {
            overlay_active.store(false, Ordering::SeqCst);
        }
    }
}
