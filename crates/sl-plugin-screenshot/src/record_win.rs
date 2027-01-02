//! Pure-Rust screen recording core (GIF / MP4 via ffmpeg) and native Win32
//! Region Recording HUD (`区域录屏浮窗`).
//!
//! Creates two lightweight topmost Win32 tool windows on the calling thread:
//! 1. **Recording Frame Overlay** (`WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED |
//!    WS_EX_TRANSPARENT`): draws a 3px (DPI-scaled) `#EF4444` glowing red border around
//!    the target region with a magenta `LWA_COLORKEY` transparent interior so mouse and
//!    keyboard events pass straight through to the recorded application.
//! 2. **Floating Recording Control Bar** (`420 × 46` logical px, DPI-scaled, `#1C1F26`
//!    dark bar with `#2E3543` border and Win11 rounded corners, draggable): displays
//!    3-2-1 countdown or live pulsing red dot + `MM:SS · N 帧`, `GIF / MP4` format toggle,
//!    `点击特效` toggle, `暂停 / 继续` (`Space`), `完成保存` (`Enter`), and `取消` (`Esc`).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use image::codecs::gif::{GifEncoder, Repeat};
use image::imageops::FilterType;
use image::{Delay, Frame, RgbaImage};

use crate::capture::ScreenRect;
use crate::config::default_save_dir;

/// Maximum width (in pixels) for GIF encoding to keep encoding fast and memory-safe.
pub const MAX_GIF_WIDTH: u32 = 1280;

/// Maximum number of frames buffered in RAM during a single recording session.
pub const MAX_RECORDED_FRAMES: usize = 600;

/// Supported output container formats for screen recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordFormat {
    #[default]
    Gif,
    Mp4,
}

impl RecordFormat {
    /// File extension without leading dot.
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Gif => "gif",
            Self::Mp4 => "mp4",
        }
    }

    /// Short uppercase label for HUD display.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Gif => "GIF",
            Self::Mp4 => "MP4",
        }
    }
}

/// Configuration options for a region screen recording session.
#[derive(Debug, Clone)]
pub struct RecordOptions {
    /// Target capture frame rate (frames per second, e.g. 12).
    pub fps: u8,
    /// Desired output format (`Gif` or `Mp4`).
    pub format: RecordFormat,
    /// Whether to stamp translucent click ripples onto frames when mouse buttons are pressed.
    pub show_cursor_clicks: bool,
    /// Countdown seconds before recording begins (`0` starts immediately).
    pub countdown_secs: u8,
    /// Target directory where recordings are saved.
    pub save_dir: PathBuf,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            fps: 12,
            format: RecordFormat::Gif,
            show_cursor_clicks: true,
            countdown_secs: 3,
            save_dir: default_save_dir(),
        }
    }
}

/// A single captured RGBA8 frame with its inter-frame display duration in milliseconds.
#[derive(Debug, Clone)]
pub struct RecordedFrame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

/// Safely slice `frames[start_idx..end_idx]` with clamped bounds.
/// Returns an empty slice if `start_idx >= end_idx` or `start_idx >= frames.len()`.
pub fn trim_frames(
    frames: &[RecordedFrame],
    start_idx: usize,
    end_idx: usize,
) -> &[RecordedFrame] {
    let len = frames.len();
    let start = start_idx.min(len);
    let end = end_idx.min(len);
    if start >= end {
        &frames[0..0]
    } else {
        &frames[start..end]
    }
}

/// Stamp a crisp translucent click ripple ring around `(cx, cy)` onto an RGBA8 buffer.
///
/// Uses cyan (`#38BDF8`) for left clicks (`is_right == false`) and amber (`#F59E0B`) for
/// right clicks (`is_right == true`). Out-of-bounds coordinates are clipped safely.
pub fn draw_click_ripple_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    is_right: bool,
) {
    if width == 0 || height == 0 {
        return;
    }
    let expected_len = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if rgba.len() < expected_len {
        return;
    }

    let (sr, sg, sb): (f32, f32, f32) = if is_right {
        (0xF5 as f32, 0x9E as f32, 0x0B as f32) // #F59E0B amber
    } else {
        (0x38 as f32, 0xBD as f32, 0xF8 as f32) // #38BDF8 cyan
    };

    const OUTER_R: f32 = 18.0;
    const RING_INNER_R: f32 = 14.0;
    const DOT_R: f32 = 3.0;
    const BOUND: i32 = 20;

    let min_x = (cx - BOUND).max(0);
    let max_x = (cx + BOUND).min(width as i32 - 1);
    let min_y = (cy - BOUND).max(0);
    let max_y = (cy + BOUND).min(height as i32 - 1);

    if min_x > max_x || min_y > max_y {
        return;
    }

    for y in min_y..=max_y {
        let dy = (y - cy) as f32;
        for x in min_x..=max_x {
            let dx = (x - cx) as f32;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > OUTER_R + 1.0 {
                continue;
            }

            let alpha = if dist <= DOT_R {
                0.88
            } else if dist < RING_INNER_R - 0.5 {
                0.18
            } else if dist <= OUTER_R {
                // Crisp outer ring with 1px smooth edges.
                let edge_in = ((dist - (RING_INNER_R - 0.5)) / 1.0).clamp(0.0, 1.0);
                let edge_out = ((OUTER_R + 0.5 - dist) / 1.0).clamp(0.0, 1.0);
                0.85 * edge_in.min(edge_out)
            } else {
                let edge_out = ((OUTER_R + 1.0 - dist) / 1.0).clamp(0.0, 1.0);
                0.45 * edge_out
            };

            if alpha <= 0.001 {
                continue;
            }

            let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
            let inv = 1.0 - alpha;
            rgba[idx] = (sr * alpha + (rgba[idx] as f32) * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = (sg * alpha + (rgba[idx + 1] as f32) * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = (sb * alpha + (rgba[idx + 2] as f32) * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
}

/// Encode `frames` (`width × height` RGBA8) to an infinitely looping GIF89a at `out_path`.
///
/// Automatically downscales frames proportionally if `width > MAX_GIF_WIDTH` (1280px) so
/// encoding remains fast and memory-safe.
pub fn encode_frames_to_gif(
    frames: &[RecordedFrame],
    width: u32,
    height: u32,
    out_path: &Path,
) -> Result<()> {
    if frames.is_empty() {
        return Err(anyhow!("没有可编码的录屏帧"));
    }
    if width == 0 || height == 0 {
        return Err(anyhow!("录屏尺寸无效: {width}x{height}"));
    }

    let expected_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);

    let (target_w, target_h) = if width > MAX_GIF_WIDTH {
        let scaled_h = ((height as u64) * (MAX_GIF_WIDTH as u64) / (width as u64)).max(1) as u32;
        (MAX_GIF_WIDTH, scaled_h)
    } else {
        (width, height)
    };
    let needs_resize = target_w != width || target_h != height;

    let file = File::create(out_path)
        .with_context(|| format!("无法创建 GIF 文件: {}", out_path.display()))?;
    let writer = BufWriter::new(file);
    let mut encoder = GifEncoder::new_with_speed(writer, 10);
    encoder
        .set_repeat(Repeat::Infinite)
        .context("设置 GIF 循环模式失败")?;

    for (i, f) in frames.iter().enumerate() {
        if f.rgba.len() < expected_bytes {
            return Err(anyhow!(
                "第 {i} 帧 RGBA 缓冲长度不足: 期望 {expected_bytes}, 实际 {}",
                f.rgba.len()
            ));
        }
        let raw = if f.rgba.len() == expected_bytes {
            f.rgba.clone()
        } else {
            f.rgba[..expected_bytes].to_vec()
        };
        let img = RgbaImage::from_raw(width, height, raw)
            .ok_or_else(|| anyhow!("无法构造第 {i} 帧 RgbaImage ({width}x{height})"))?;
        let final_img = if needs_resize {
            image::imageops::resize(&img, target_w, target_h, FilterType::Triangle)
        } else {
            img
        };
        let delay = Delay::from_numer_denom_ms(f.delay_ms.max(20), 1);
        let gif_frame = Frame::from_parts(final_img, 0, 0, delay);
        encoder
            .encode_frame(gif_frame)
            .with_context(|| format!("编码第 {i} 帧 GIF 失败"))?;
    }

    Ok(())
}

/// Encode `frames` (`width × height` RGBA8) to H.264 MP4 via external `ffmpeg`.
///
/// Spawns `ffmpeg` without a console window on Windows (`CREATE_NO_WINDOW = 0x08000000`).
/// Returns a clear error when `ffmpeg` is missing so callers can fall back to GIF.
pub fn encode_frames_to_mp4_via_ffmpeg(
    frames: &[RecordedFrame],
    width: u32,
    height: u32,
    fps: u8,
    out_path: &Path,
) -> Result<()> {
    if frames.is_empty() {
        return Err(anyhow!("没有可编码的录屏帧"));
    }
    if width == 0 || height == 0 {
        return Err(anyhow!("录屏尺寸无效: {width}x{height}"));
    }

    let safe_fps = fps.max(1);
    let expected_bytes = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &format!("{width}x{height}"),
        "-r",
        &safe_fps.to_string(),
        "-i",
        "-",
        // Pad odd dimensions by 1px so yuv420p / libx264 never rejects arbitrary selections.
        "-vf",
        "pad=ceil(iw/2)*2:ceil(ih/2)*2",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
    ])
    .arg(out_path)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| anyhow!("ffmpeg 不可用（请确认已安装并加入 PATH）: {err}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        for (i, f) in frames.iter().enumerate() {
            if f.rgba.len() < expected_bytes {
                return Err(anyhow!(
                    "第 {i} 帧 RGBA 缓冲长度不足: 期望 {expected_bytes}, 实际 {}",
                    f.rgba.len()
                ));
            }
            if let Err(err) = stdin.write_all(&f.rgba[..expected_bytes]) {
                // Break so we can collect ffmpeg's stderr for a meaningful diagnostic.
                log::warn!("写入 ffmpeg stdin 在第 {i} 帧中止: {err}");
                break;
            }
        }
        let _ = stdin.flush();
    }

    let output = child
        .wait_with_output()
        .context("等待 ffmpeg 进程结束失败")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr.chars().rev().take(300).collect::<String>().chars().rev().collect();
        return Err(anyhow!(
            "ffmpeg 导出 MP4 失败 (exit={}): {}",
            output.status,
            tail.trim()
        ));
    }

    Ok(())
}

/// Persist recorded frames to `opts.save_dir` as `SuperLauncher_Rec_{ms}.gif` or `.mp4`.
///
/// If `RecordFormat::Mp4` is requested but `ffmpeg` is unavailable or fails, automatically
/// falls back to encoding `.gif` so the user's recording is never lost.
pub fn save_recording(
    frames: &[RecordedFrame],
    width: u32,
    height: u32,
    opts: &RecordOptions,
) -> Result<PathBuf> {
    if frames.is_empty() {
        return Err(anyhow!("没有录屏帧可保存"));
    }

    std::fs::create_dir_all(&opts.save_dir)
        .with_context(|| format!("无法创建录屏保存目录: {}", opts.save_dir.display()))?;

    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    match opts.format {
        RecordFormat::Mp4 => {
            let mp4_path = opts.save_dir.join(format!("SuperLauncher_Rec_{ms}.mp4"));
            match encode_frames_to_mp4_via_ffmpeg(frames, width, height, opts.fps, &mp4_path) {
                Ok(()) => Ok(mp4_path),
                Err(err) => {
                    log::warn!("MP4 导出失败，自动回退为 GIF: {err}");
                    let _ = std::fs::remove_file(&mp4_path);
                    let gif_path = opts.save_dir.join(format!("SuperLauncher_Rec_{ms}.gif"));
                    encode_frames_to_gif(frames, width, height, &gif_path)?;
                    Ok(gif_path)
                }
            }
        }
        RecordFormat::Gif => {
            let gif_path = opts.save_dir.join(format!("SuperLauncher_Rec_{ms}.gif"));
            encode_frames_to_gif(frames, width, height, &gif_path)?;
            Ok(gif_path)
        }
    }
}

/// Run the interactive Win32 Region Recording HUD for `region_local` (relative to
/// `(virtual_origin_x, virtual_origin_y)`).
///
/// Returns `Some(saved_path)` when the user finishes and saves (`完成保存` or `Enter`),
/// or `None` if cancelled (`取消` or `Esc`) or if encoding fails.
pub fn run_region_recording(
    region_local: ScreenRect,
    virtual_origin_x: i32,
    virtual_origin_y: i32,
    opts: RecordOptions,
) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        win_record::run_region_recording_impl(region_local, virtual_origin_x, virtual_origin_y, opts)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (region_local, virtual_origin_x, virtual_origin_y, opts);
        None
    }
}

#[cfg(target_os = "windows")]
mod win_record {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
        CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
        DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
        DeleteObject, DrawTextW, Ellipse, EndPaint, FF_DONTCARE, FF_SWISS, FW_MEDIUM, FW_SEMIBOLD,
        FillRect, GetDC, GetDeviceCaps, GetMonitorInfoW, HDC, InvalidateRect, LOGPIXELSY,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
        PS_SOLID, ReleaseDC, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
        TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON, VK_RETURN,
        VK_SPACE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowRect, HWND_TOPMOST, IDC_ARROW,
        IDC_HAND, KillTimer, LWA_COLORKEY, LoadCursorW, MSG, RegisterClassW, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW, SW_SHOWNOACTIVATE,
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetLayeredWindowAttributes, SetTimer,
        SetWindowPos, ShowWindow, TranslateMessage, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    use super::{
        MAX_RECORDED_FRAMES, RecordFormat, RecordOptions, RecordedFrame, draw_click_ripple_rgba,
        save_recording,
    };
    use crate::capture::ScreenRect;

    const FRAME_CLASS_NAME: PCWSTR = w!("SuperLauncherRecordFrame");
    const BAR_CLASS_NAME: PCWSTR = w!("SuperLauncherRecordBar");

    const BORDER_PX: i32 = 3;
    const BASE_BAR_W: i32 = 420;
    const BASE_BAR_H: i32 = 46;
    const BASE_BAR_GAP: i32 = 12;

    const FONT_UI: PCWSTR = w!("Microsoft YaHei UI");
    const FONT_MONO: PCWSTR = w!("Consolas");

    const TIMER_TICK_ID: usize = 1;
    const COUNTDOWN_TICK_MS: u32 = 100;

    // Color palette (Win32 COLORREF is 0x00BBGGRR)
    const COLORKEY_MAGENTA: COLORREF = COLORREF(0x00FF_00FF);
    const REC_RED: COLORREF = COLORREF(0x0044_44EF); // #EF4444
    const REC_RED_DIM: COLORREF = COLORREF(0x0026_2699); // dimmed pulse red
    const AMBER: COLORREF = COLORREF(0x000B_9EF5); // #F59E0B
    const CYAN_ACCENT: COLORREF = COLORREF(0x00F8_BD38); // #38BDF8
    const SAVE_GREEN: COLORREF = COLORREF(0x005E_C522); // #22C55E
    const SAVE_GREEN_HOVER: COLORREF = COLORREF(0x0074_DE38); // #38DE74
    const CARD_BG: COLORREF = COLORREF(0x0026_1F1C); // #1C1F26
    const CARD_BORDER: COLORREF = COLORREF(0x0043_352E); // #2E3543
    const PILL_BG: COLORREF = COLORREF(0x0036_2D27); // #272D36
    const PILL_HOVER: COLORREF = COLORREF(0x0044_3932); // #323944
    const PILL_ACTIVE_BG: COLORREF = COLORREF(0x004D_3926); // subtle tinted active pill
    const CANCEL_HOVER: COLORREF = COLORREF(0x003B_2B45); // subtle red-tinted hover
    const TEXT_PRIMARY: COLORREF = COLORREF(0x00F6_F4F3); // #F3F4F6
    const TEXT_SECONDARY: COLORREF = COLORREF(0x00AF_A39C); // #9CA3AF

    #[inline]
    fn sc(val: i32, scale: f32) -> i32 {
        ((val as f32) * scale).round() as i32
    }

    fn detect_dpi_scale() -> f32 {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return 1.0;
            }
            let dpi_y = GetDeviceCaps(Some(screen_dc), LOGPIXELSY);
            ReleaseDC(None, screen_dc);
            if dpi_y <= 0 {
                1.0
            } else {
                (dpi_y as f32 / 96.0).clamp(1.0, 2.5)
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum BarHit {
        None,
        DragArea,
        FormatToggle,
        ClickEffectToggle,
        PauseResume,
        Save,
        Cancel,
    }

    struct RecordSession {
        screen_x: i32,
        screen_y: i32,
        region_w: u32,
        region_h: u32,
        scale: f32,
        opts: RecordOptions,
        frame_interval_ms: u32,
        countdown_until: Option<Instant>,
        recording_active: bool,
        paused: bool,
        capped: bool,
        elapsed_ms: u64,
        last_capture_at: Option<Instant>,
        frames: Vec<RecordedFrame>,
        accepted: bool,
        finished: bool,
        hover: BarHit,
        dragging: bool,
        drag_offset_x: i32,
        drag_offset_y: i32,
        frame_hwnd: HWND,
    }

    thread_local! {
        static SESSION: RefCell<Option<RecordSession>> = const { RefCell::new(None) };
    }

    fn rect_contains(rc: RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    // Control bar layout rectangles (scaled dynamically from 420 × 46 logical coordinates)
    fn rect_status(scale: f32) -> RECT {
        RECT {
            left: sc(10, scale),
            top: sc(6, scale),
            right: sc(132, scale),
            bottom: sc(40, scale),
        }
    }

    fn rect_btn_format(scale: f32) -> RECT {
        RECT {
            left: sc(134, scale),
            top: sc(8, scale),
            right: sc(174, scale),
            bottom: sc(38, scale),
        }
    }

    fn rect_btn_clicks(scale: f32) -> RECT {
        RECT {
            left: sc(179, scale),
            top: sc(8, scale),
            right: sc(241, scale),
            bottom: sc(38, scale),
        }
    }

    fn rect_btn_pause(scale: f32) -> RECT {
        RECT {
            left: sc(246, scale),
            top: sc(8, scale),
            right: sc(292, scale),
            bottom: sc(38, scale),
        }
    }

    fn rect_btn_save(scale: f32) -> RECT {
        RECT {
            left: sc(297, scale),
            top: sc(8, scale),
            right: sc(365, scale),
            bottom: sc(38, scale),
        }
    }

    fn rect_btn_cancel(scale: f32) -> RECT {
        RECT {
            left: sc(370, scale),
            top: sc(8, scale),
            right: sc(412, scale),
            bottom: sc(38, scale),
        }
    }

    fn hit_test_bar(x: i32, y: i32, scale: f32) -> BarHit {
        if rect_contains(rect_btn_format(scale), x, y) {
            BarHit::FormatToggle
        } else if rect_contains(rect_btn_clicks(scale), x, y) {
            BarHit::ClickEffectToggle
        } else if rect_contains(rect_btn_pause(scale), x, y) {
            BarHit::PauseResume
        } else if rect_contains(rect_btn_save(scale), x, y) {
            BarHit::Save
        } else if rect_contains(rect_btn_cancel(scale), x, y) {
            BarHit::Cancel
        } else if x >= 0 && y >= 0 && x < sc(BASE_BAR_W, scale) && y < sc(BASE_BAR_H, scale) {
            BarHit::DragArea
        } else {
            BarHit::None
        }
    }

    /// Capture the screen region `(screen_x, screen_y, w, h)` via `BitBlt(SRCCOPY | CAPTUREBLT)`
    /// into tightly packed top-down RGBA8 pixels.
    fn capture_region_rgba(screen_x: i32, screen_y: i32, w: u32, h: u32) -> Option<Vec<u8>> {
        if w == 0 || h == 0 {
            return None;
        }
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return None;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = ptr::null_mut();
            let hbm = match CreateDIBSection(
                Some(mem_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(h) => h,
                Err(_) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return None;
                }
            };

            let old = SelectObject(mem_dc, hbm.into());
            let blit_ok = BitBlt(
                mem_dc,
                0,
                0,
                w as i32,
                h as i32,
                Some(screen_dc),
                screen_x,
                screen_y,
                SRCCOPY | CAPTUREBLT,
            )
            .is_ok();

            let byte_len = (w as usize) * (h as usize) * 4;
            let mut rgba = Vec::new();
            if blit_ok && !bits.is_null() {
                let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
                rgba.resize(byte_len, 255);
                for (s, d) in src.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
                    d[0] = s[2]; // R
                    d[1] = s[1]; // G
                    d[2] = s[0]; // B
                    d[3] = 255; // A
                }
            }

            SelectObject(mem_dc, old);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);

            if rgba.is_empty() { None } else { Some(rgba) }
        }
    }

    /// Place the floating control bar centered below the target region, flipping above if
    /// near the bottom of the monitor work area.
    fn compute_bar_pos(
        screen_x: i32,
        screen_y: i32,
        w: i32,
        h: i32,
        bar_w: i32,
        bar_h: i32,
        gap: i32,
        margin: i32,
    ) -> (i32, i32) {
        unsafe {
            let center = POINT {
                x: screen_x + w / 2,
                y: screen_y + h / 2,
            };
            let hmon = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let bounds = if !hmon.is_invalid() && GetMonitorInfoW(hmon, &mut info).as_bool() {
                info.rcWork
            } else {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                RECT {
                    left: vx,
                    top: vy,
                    right: vx + vw,
                    bottom: vy + vh,
                }
            };

            let ideal_x = screen_x + (w - bar_w) / 2;
            let max_x = (bounds.right - bar_w - margin).max(bounds.left + margin);
            let x = ideal_x.clamp(bounds.left + margin, max_x);

            let below_y = screen_y + h + gap;
            let above_y = screen_y - bar_h - gap;
            let y = if below_y + bar_h <= bounds.bottom - margin {
                below_y
            } else if above_y >= bounds.top + margin {
                above_y
            } else {
                (bounds.bottom - bar_h - margin).max(bounds.top + margin)
            };

            (x, y)
        }
    }

    fn set_tick_timer(hwnd: HWND, interval_ms: u32) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_TICK_ID);
            let _ = SetTimer(Some(hwnd), TIMER_TICK_ID, interval_ms.max(20), None);
        }
    }

    fn finish_session(accepted: bool) {
        SESSION.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.accepted = accepted;
                st.finished = true;
            }
        });
    }

    pub fn run_region_recording_impl(
        region_local: ScreenRect,
        virtual_origin_x: i32,
        virtual_origin_y: i32,
        opts: RecordOptions,
    ) -> Option<PathBuf> {
        if region_local.is_empty() {
            return None;
        }
        let screen_x = virtual_origin_x + region_local.x;
        let screen_y = virtual_origin_y + region_local.y;
        let w = region_local.width as u32;
        let h = region_local.height as u32;

        let fps = opts.fps.clamp(1, 30);
        let frame_interval_ms = (1000 / (fps as u32)).max(33);
        let scale = detect_dpi_scale();
        let bar_w = sc(BASE_BAR_W, scale);
        let bar_h = sc(BASE_BAR_H, scale);
        let bar_gap = sc(BASE_BAR_GAP, scale);
        let bar_margin = sc(8, scale);
        let border_px = sc(BORDER_PX, scale).max(2);

        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;

            let frame_wc = WNDCLASSW {
                lpfnWndProc: Some(frame_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: FRAME_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&frame_wc);

            let bar_wc = WNDCLASSW {
                lpfnWndProc: Some(bar_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: BAR_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&bar_wc);

            // 1. Click-through glowing red recording border frame
            let frame_hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                FRAME_CLASS_NAME,
                w!("SuperLauncher Record Frame"),
                WS_POPUP,
                screen_x - border_px,
                screen_y - border_px,
                (w as i32) + border_px * 2,
                (h as i32) + border_px * 2,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;

            let _ = SetLayeredWindowAttributes(frame_hwnd, COLORKEY_MAGENTA, 0, LWA_COLORKEY);

            // 2. Compact floating dark control bar
            let (bx, by) = compute_bar_pos(
                screen_x,
                screen_y,
                w as i32,
                h as i32,
                bar_w,
                bar_h,
                bar_gap,
                bar_margin,
            );
            let bar_hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                BAR_CLASS_NAME,
                w!("区域录屏控制条"),
                WS_POPUP,
                bx,
                by,
                bar_w,
                bar_h,
                None,
                None,
                Some(hinst.into()),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(_) => {
                    let _ = DestroyWindow(frame_hwnd);
                    return None;
                }
            };

            // Enable Windows 11 native rounded corners on the floating control bar.
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                bar_hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner_pref as *const _) as *const c_void,
                std::mem::size_of_val(&corner_pref) as u32,
            );

            let countdown_until = if opts.countdown_secs > 0 {
                Some(Instant::now() + Duration::from_secs(opts.countdown_secs as u64))
            } else {
                None
            };
            let start_immediately = countdown_until.is_none();

            SESSION.with(|cell| {
                *cell.borrow_mut() = Some(RecordSession {
                    screen_x,
                    screen_y,
                    region_w: w,
                    region_h: h,
                    scale,
                    opts: RecordOptions { fps, ..opts },
                    frame_interval_ms,
                    countdown_until,
                    recording_active: start_immediately,
                    paused: false,
                    capped: false,
                    elapsed_ms: 0,
                    last_capture_at: None,
                    frames: Vec::new(),
                    accepted: false,
                    finished: false,
                    hover: BarHit::None,
                    dragging: false,
                    drag_offset_x: 0,
                    drag_offset_y: 0,
                    frame_hwnd,
                });
            });

            let _ = ShowWindow(frame_hwnd, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(bar_hwnd, SW_SHOW);
            let _ = InvalidateRect(Some(frame_hwnd), None, false);
            let _ = InvalidateRect(Some(bar_hwnd), None, false);

            let initial_timer_ms = if start_immediately {
                frame_interval_ms
            } else {
                COUNTDOWN_TICK_MS
            };
            set_tick_timer(bar_hwnd, initial_timer_ms);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                let done = SESSION.with(|cell| {
                    cell.borrow().as_ref().map(|s| s.finished).unwrap_or(true)
                });
                if done {
                    break;
                }
            }

            let _ = KillTimer(Some(bar_hwnd), TIMER_TICK_ID);
            let _ = DestroyWindow(bar_hwnd);
            let _ = DestroyWindow(frame_hwnd);
        }

        let session = SESSION.with(|cell| cell.borrow_mut().take())?;
        if !session.accepted || session.frames.is_empty() {
            return None;
        }

        match save_recording(
            &session.frames,
            session.region_w,
            session.region_h,
            &session.opts,
        ) {
            Ok(path) => Some(path),
            Err(err) => {
                log::error!("保存录屏失败: {err}");
                None
            }
        }
    }

    unsafe extern "system" fn frame_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);

                    let (scale, border_color) = SESSION.with(|cell| {
                        let borrow = cell.borrow();
                        if let Some(st) = borrow.as_ref() {
                            let color = if st.paused {
                                REC_RED_DIM
                            } else if st.countdown_until.is_some() {
                                AMBER
                            } else {
                                REC_RED
                            };
                            (st.scale, color)
                        } else {
                            (1.0, REC_RED)
                        }
                    });
                    let border_px = sc(BORDER_PX, scale).max(2);

                    let border_brush = CreateSolidBrush(border_color);
                    FillRect(hdc, &rc, border_brush);
                    let _ = DeleteObject(border_brush.into());

                    let inner = RECT {
                        left: rc.left + border_px,
                        top: rc.top + border_px,
                        right: (rc.right - border_px).max(rc.left + border_px),
                        bottom: (rc.bottom - border_px).max(rc.top + border_px),
                    };
                    let key_brush = CreateSolidBrush(COLORKEY_MAGENTA);
                    FillRect(hdc, &inner, key_brush);
                    let _ = DeleteObject(key_brush.into());

                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe extern "system" fn bar_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER => {
                if wparam.0 == TIMER_TICK_ID {
                    // Allow global Esc to cancel even when another window has focus.
                    let esc_down =
                        unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16) & 0x8000 } != 0;
                    if esc_down {
                        finish_session(false);
                        return LRESULT(0);
                    }
                    handle_record_tick(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    finish_session(false);
                    return LRESULT(0);
                } else if vk == VK_RETURN.0 {
                    finish_session(true);
                    return LRESULT(0);
                } else if vk == VK_SPACE.0 {
                    toggle_pause(hwnd);
                    return LRESULT(0);
                }
                LRESULT(0)
            }
            WM_SETCURSOR => {
                let is_interactive = SESSION.with(|cell| {
                    matches!(
                        cell.borrow().as_ref().map(|s| s.hover),
                        Some(
                            BarHit::FormatToggle
                                | BarHit::ClickEffectToggle
                                | BarHit::PauseResume
                                | BarHit::Save
                                | BarHit::Cancel
                        )
                    )
                });
                unsafe {
                    let cursor_id = if is_interactive { IDC_HAND } else { IDC_ARROW };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(cur));
                    }
                }
                LRESULT(1)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

                let drag_target = SESSION.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let st = borrow.as_mut()?;
                    if st.dragging {
                        let mut pt = POINT::default();
                        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                            return Some((pt.x - st.drag_offset_x, pt.y - st.drag_offset_y));
                        }
                    } else {
                        let new_hover = hit_test_bar(x, y, st.scale);
                        if new_hover != st.hover {
                            st.hover = new_hover;
                            unsafe {
                                let _ = InvalidateRect(Some(hwnd), None, false);
                            }
                        }
                    }
                    None
                });

                if let Some((nx, ny)) = drag_target {
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let scale = SESSION.with(|cell| {
                    cell.borrow().as_ref().map(|s| s.scale).unwrap_or(1.0)
                });
                let hit = hit_test_bar(x, y, scale);

                match hit {
                    BarHit::DragArea => {
                        SESSION.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                let mut pt = POINT::default();
                                let mut rc = RECT::default();
                                if unsafe { GetCursorPos(&mut pt) }.is_ok()
                                    && unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok()
                                {
                                    st.dragging = true;
                                    st.drag_offset_x = pt.x - rc.left;
                                    st.drag_offset_y = pt.y - rc.top;
                                    unsafe {
                                        SetCapture(hwnd);
                                    }
                                }
                            }
                        });
                    }
                    BarHit::FormatToggle => {
                        SESSION.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                st.opts.format = match st.opts.format {
                                    RecordFormat::Gif => RecordFormat::Mp4,
                                    RecordFormat::Mp4 => RecordFormat::Gif,
                                };
                            }
                        });
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    BarHit::ClickEffectToggle => {
                        SESSION.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                st.opts.show_cursor_clicks = !st.opts.show_cursor_clicks;
                            }
                        });
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                    BarHit::PauseResume => {
                        toggle_pause(hwnd);
                    }
                    BarHit::Save => {
                        finish_session(true);
                    }
                    BarHit::Cancel => {
                        finish_session(false);
                    }
                    BarHit::None => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                SESSION.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        if st.dragging {
                            st.dragging = false;
                            unsafe {
                                let _ = ReleaseCapture();
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_PAINT => {
                paint_bar(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_TICK_ID);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn toggle_pause(bar_hwnd: HWND) {
        let frame_hwnd = SESSION.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let st = borrow.as_mut()?;
            if st.countdown_until.is_some() || st.capped {
                return None;
            }
            st.paused = !st.paused;
            if !st.paused {
                st.last_capture_at = Some(Instant::now());
            }
            Some(st.frame_hwnd)
        });
        unsafe {
            let _ = InvalidateRect(Some(bar_hwnd), None, false);
            if let Some(fh) = frame_hwnd {
                let _ = InvalidateRect(Some(fh), None, false);
            }
        }
    }

    fn handle_record_tick(bar_hwnd: HWND) {
        enum TickAction {
            None,
            RepaintOnly,
            StartRecording {
                frame_interval_ms: u32,
                frame_hwnd: HWND,
            },
            Capture {
                sx: i32,
                sy: i32,
                w: u32,
                h: u32,
                show_clicks: bool,
                default_delay_ms: u32,
            },
        }

        let action = SESSION.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(st) = borrow.as_mut() else {
                return TickAction::None;
            };
            if st.finished {
                return TickAction::None;
            }

            if let Some(until) = st.countdown_until {
                if Instant::now() >= until {
                    st.countdown_until = None;
                    st.recording_active = true;
                    st.last_capture_at = Some(Instant::now());
                    return TickAction::StartRecording {
                        frame_interval_ms: st.frame_interval_ms,
                        frame_hwnd: st.frame_hwnd,
                    };
                } else {
                    return TickAction::RepaintOnly;
                }
            }

            if st.paused || st.capped || !st.recording_active {
                return TickAction::None;
            }

            if st.frames.len() >= MAX_RECORDED_FRAMES {
                st.capped = true;
                st.paused = true;
                return TickAction::RepaintOnly;
            }

            TickAction::Capture {
                sx: st.screen_x,
                sy: st.screen_y,
                w: st.region_w,
                h: st.region_h,
                show_clicks: st.opts.show_cursor_clicks,
                default_delay_ms: st.frame_interval_ms,
            }
        });

        match action {
            TickAction::None => {}
            TickAction::RepaintOnly => unsafe {
                let _ = InvalidateRect(Some(bar_hwnd), None, false);
            },
            TickAction::StartRecording {
                frame_interval_ms,
                frame_hwnd,
            } => {
                set_tick_timer(bar_hwnd, frame_interval_ms);
                unsafe {
                    let _ = InvalidateRect(Some(frame_hwnd), None, false);
                    let _ = InvalidateRect(Some(bar_hwnd), None, false);
                }
            }
            TickAction::Capture {
                sx,
                sy,
                w,
                h,
                show_clicks,
                default_delay_ms,
            } => {
                if let Some(mut rgba) = capture_region_rgba(sx, sy, w, h) {
                    if show_clicks {
                        let left_down =
                            unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16) & 0x8000 } != 0;
                        let right_down =
                            unsafe { (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16) & 0x8000 } != 0;
                        if left_down || right_down {
                            let mut pt = POINT::default();
                            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                                let cx = pt.x - sx;
                                let cy = pt.y - sy;
                                if cx >= 0 && cx < (w as i32) && cy >= 0 && cy < (h as i32) {
                                    draw_click_ripple_rgba(
                                        &mut rgba,
                                        w,
                                        h,
                                        cx,
                                        cy,
                                        right_down && !left_down,
                                    );
                                }
                            }
                        }
                    }

                    let now = Instant::now();
                    SESSION.with(|cell| {
                        if let Some(st) = cell.borrow_mut().as_mut() {
                            let delay_ms = st
                                .last_capture_at
                                .map(|prev| {
                                    let dt = now.duration_since(prev).as_millis() as u32;
                                    dt.clamp((default_delay_ms / 2).max(20), 1000)
                                })
                                .unwrap_or(default_delay_ms);
                            st.last_capture_at = Some(now);
                            st.elapsed_ms = st.elapsed_ms.saturating_add(delay_ms as u64);
                            st.frames.push(RecordedFrame { rgba, delay_ms });
                            if st.frames.len() >= MAX_RECORDED_FRAMES {
                                st.capped = true;
                                st.paused = true;
                            }
                        }
                    });

                    unsafe {
                        let _ = InvalidateRect(Some(bar_hwnd), None, false);
                    }
                }
            }
        }
    }

    fn paint_bar(hwnd: HWND) {
        let scale = SESSION.with(|cell| cell.borrow().as_ref().map(|s| s.scale).unwrap_or(1.0));
        let bar_w = sc(BASE_BAR_W, scale);
        let bar_h = sc(BASE_BAR_H, scale);

        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);

            // Double-buffer into a device-compatible bitmap for zero flicker and crisp ClearType text.
            let mem_dc = CreateCompatibleDC(Some(hdc));
            let hbm = CreateCompatibleBitmap(hdc, bar_w, bar_h);

            if !mem_dc.is_invalid() && !hbm.is_invalid() {
                let old_bm = SelectObject(mem_dc, hbm.into());
                render_bar_contents(mem_dc, scale);
                let _ = BitBlt(hdc, 0, 0, bar_w, bar_h, Some(mem_dc), 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bm);
                let _ = DeleteObject(hbm.into());
            } else {
                if !hbm.is_invalid() {
                    let _ = DeleteObject(hbm.into());
                }
                render_bar_contents(hdc, scale);
            }

            if !mem_dc.is_invalid() {
                let _ = DeleteDC(mem_dc);
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn render_bar_contents(hdc: HDC, scale: f32) {
        let bar_w = sc(BASE_BAR_W, scale);
        let bar_h = sc(BASE_BAR_H, scale);
        let border = sc(1, scale).max(1);
        let r_pill = sc(6, scale);

        unsafe {
            // Card background & border (#1C1F26 / #2E3543)
            let full_rc = RECT {
                left: 0,
                top: 0,
                right: bar_w,
                bottom: bar_h,
            };
            let border_brush = CreateSolidBrush(CARD_BORDER);
            FillRect(hdc, &full_rc, border_brush);
            let _ = DeleteObject(border_brush.into());

            let inner_rc = RECT {
                left: border,
                top: border,
                right: bar_w - border,
                bottom: bar_h - border,
            };
            let bg_brush = CreateSolidBrush(CARD_BG);
            FillRect(hdc, &inner_rc, bg_brush);
            let _ = DeleteObject(bg_brush.into());

            SESSION.with(|cell| {
                let borrow = cell.borrow();
                let Some(st) = borrow.as_ref() else {
                    return;
                };

                // Status indicator dot + countdown / live timer
                let status_rc = rect_status(scale);
                let dot_d = sc(8, scale).max(6);
                let dot_x = status_rc.left + sc(2, scale);
                let dot_y = (bar_h - dot_d) / 2;

                let (dot_color, status_text, use_mono) = if let Some(until) = st.countdown_until {
                    let rem_secs = until
                        .saturating_duration_since(Instant::now())
                        .as_secs_f32()
                        .ceil()
                        .max(1.0) as u32;
                    (AMBER, format!("倒计时 {rem_secs}s"), false)
                } else {
                    let total_secs = st.elapsed_ms / 1000;
                    let mins = total_secs / 60;
                    let secs = total_secs % 60;
                    let n = st.frames.len();
                    let dot = if st.paused {
                        AMBER
                    } else if (st.elapsed_ms / 500) % 2 == 0 {
                        REC_RED
                    } else {
                        REC_RED_DIM
                    };
                    (dot, format!("{mins:02}:{secs:02} · {n} 帧"), true)
                };

                draw_circle(hdc, dot_x, dot_y, dot_d, dot_color);
                draw_label(
                    hdc,
                    &status_text,
                    RECT {
                        left: dot_x + dot_d + sc(7, scale),
                        top: status_rc.top,
                        right: status_rc.right,
                        bottom: status_rc.bottom,
                    },
                    if st.countdown_until.is_some() {
                        AMBER
                    } else {
                        TEXT_PRIMARY
                    },
                    -sc(12, scale),
                    FW_SEMIBOLD.0 as i32,
                    if use_mono { FONT_MONO } else { FONT_UI },
                    DT_LEFT,
                );

                // Format toggle pill ("GIF" / "MP4")
                let fmt_rc = rect_btn_format(scale);
                let fmt_bg = if st.hover == BarHit::FormatToggle {
                    PILL_HOVER
                } else {
                    PILL_BG
                };
                draw_rounded_rect(hdc, fmt_rc, r_pill, fmt_bg, CARD_BORDER);
                draw_label(
                    hdc,
                    st.opts.format.label(),
                    fmt_rc,
                    CYAN_ACCENT,
                    -sc(11, scale),
                    FW_SEMIBOLD.0 as i32,
                    FONT_MONO,
                    DT_CENTER,
                );

                // Click ripple toggle pill ("点击特效")
                let click_rc = rect_btn_clicks(scale);
                let (click_bg, click_border, click_fg) = if st.opts.show_cursor_clicks {
                    (
                        if st.hover == BarHit::ClickEffectToggle {
                            PILL_HOVER
                        } else {
                            PILL_ACTIVE_BG
                        },
                        CYAN_ACCENT,
                        TEXT_PRIMARY,
                    )
                } else {
                    (
                        if st.hover == BarHit::ClickEffectToggle {
                            PILL_HOVER
                        } else {
                            PILL_BG
                        },
                        CARD_BORDER,
                        TEXT_SECONDARY,
                    )
                };
                draw_rounded_rect(hdc, click_rc, r_pill, click_bg, click_border);
                draw_label(
                    hdc,
                    "点击特效",
                    click_rc,
                    click_fg,
                    -sc(12, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                // Pause / Resume button ("暂停" / "继续")
                let pause_rc = rect_btn_pause(scale);
                let pause_bg = if st.hover == BarHit::PauseResume {
                    PILL_HOVER
                } else {
                    PILL_BG
                };
                draw_rounded_rect(hdc, pause_rc, r_pill, pause_bg, CARD_BORDER);
                draw_label(
                    hdc,
                    if st.paused { "继续" } else { "暂停" },
                    pause_rc,
                    TEXT_PRIMARY,
                    -sc(12, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                // Save button ("完成保存", green)
                let save_rc = rect_btn_save(scale);
                let save_bg = if st.hover == BarHit::Save {
                    SAVE_GREEN_HOVER
                } else {
                    SAVE_GREEN
                };
                draw_rounded_rect(hdc, save_rc, r_pill, save_bg, save_bg);
                draw_label(
                    hdc,
                    "完成保存",
                    save_rc,
                    TEXT_PRIMARY,
                    -sc(12, scale),
                    FW_SEMIBOLD.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );

                // Cancel button ("取消")
                let cancel_rc = rect_btn_cancel(scale);
                let cancel_bg = if st.hover == BarHit::Cancel {
                    CANCEL_HOVER
                } else {
                    PILL_BG
                };
                draw_rounded_rect(hdc, cancel_rc, r_pill, cancel_bg, CARD_BORDER);
                draw_label(
                    hdc,
                    "取消",
                    cancel_rc,
                    TEXT_SECONDARY,
                    -sc(12, scale),
                    FW_MEDIUM.0 as i32,
                    FONT_UI,
                    DT_CENTER,
                );
            });
        }
    }

    fn draw_circle(hdc: HDC, x: i32, y: i32, diameter: i32, color: COLORREF) {
        unsafe {
            let pen = CreatePen(PS_SOLID, 1, color);
            let brush = CreateSolidBrush(color);
            let old_pen = SelectObject(hdc, pen.into());
            let old_brush = SelectObject(hdc, brush.into());
            let _ = Ellipse(hdc, x, y, x + diameter, y + diameter);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(pen.into());
        }
    }

    fn draw_rounded_rect(hdc: HDC, rc: RECT, radius: i32, fill: COLORREF, stroke: COLORREF) {
        unsafe {
            let pen = CreatePen(PS_SOLID, 1, stroke);
            let brush = CreateSolidBrush(fill);
            let old_pen = SelectObject(hdc, pen.into());
            let old_brush = SelectObject(hdc, brush.into());
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(pen.into());
        }
    }

    fn draw_label(
        hdc: HDC,
        text: &str,
        mut rect: RECT,
        color: COLORREF,
        font_height: i32,
        weight: i32,
        face_name: PCWSTR,
        align: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let family = if face_name == FONT_MONO {
            FF_DONTCARE.0
        } else {
            FF_SWISS.0
        };
        unsafe {
            let font = CreateFontW(
                font_height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | family) as u32,
                face_name,
            );
            let old_font = SelectObject(hdc, font.into());
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, color);
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let flags = align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
            let _ = DrawTextW(hdc, &mut wide, &mut rect, flags);
            SelectObject(hdc, old_font);
            let _ = DeleteObject(font.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_frame(w: u32, h: u32, r: u8, g: u8, b: u8, delay_ms: u32) -> RecordedFrame {
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
        RecordedFrame { rgba, delay_ms }
    }

    #[test]
    fn trim_frames_bounds_and_slice() {
        let frames: Vec<RecordedFrame> = (0..5)
            .map(|i| make_solid_frame(4, 4, i * 40, 0, 0, 80))
            .collect();

        let mid = trim_frames(&frames, 1, 4);
        assert_eq!(mid.len(), 3);
        assert_eq!(mid[0].rgba[0], 40);
        assert_eq!(mid[2].rgba[0], 120);

        // Out-of-bounds end clamps to len
        let tail = trim_frames(&frames, 3, 99);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].rgba[0], 120);

        // Inverted or out-of-range start returns empty slice
        assert!(trim_frames(&frames, 4, 2).is_empty());
        assert!(trim_frames(&frames, 10, 20).is_empty());
        assert!(trim_frames(&frames, 2, 2).is_empty());
    }

    #[test]
    fn draw_click_ripple_modifies_ring_pixels() {
        let w = 64u32;
        let h = 64u32;
        let mut left_buf = vec![0u8; (w * h * 4) as usize];
        for px in left_buf.chunks_exact_mut(4) {
            px[3] = 255;
        }

        // Left-click cyan ripple (#38BDF8) centered at (32, 32)
        draw_click_ripple_rgba(&mut left_buf, w, h, 32, 32, false);
        // Pixel on the ring (r = 16 -> x = 48, y = 32) should have strong blue/cyan tint
        let ring_idx = ((32 * w + 48) * 4) as usize;
        assert!(left_buf[ring_idx + 2] > 180, "expected cyan blue channel > 180");
        assert!(left_buf[ring_idx + 1] > 120, "expected cyan green channel > 120");
        // Far corner pixel (0, 0) remains untouched black
        assert_eq!(&left_buf[0..4], &[0, 0, 0, 255]);

        // Right-click amber ripple (#F59E0B) centered at (32, 32)
        let mut right_buf = vec![0u8; (w * h * 4) as usize];
        for px in right_buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        draw_click_ripple_rgba(&mut right_buf, w, h, 32, 32, true);
        assert!(right_buf[ring_idx] > 180, "expected amber red channel > 180");
        assert!(
            right_buf[ring_idx] > right_buf[ring_idx + 2] + 100,
            "expected amber red >> blue"
        );
    }

    #[test]
    fn encode_frames_to_gif_writes_valid_gif89a() {
        let frames = vec![
            make_solid_frame(16, 12, 239, 68, 68, 80),
            make_solid_frame(16, 12, 56, 189, 248, 80),
        ];
        let tmp_path = std::env::temp_dir().join(format!(
            "sl_record_test_{}.gif",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));

        encode_frames_to_gif(&frames, 16, 12, &tmp_path).expect("encode gif");
        let bytes = std::fs::read(&tmp_path).expect("read generated gif");
        let _ = std::fs::remove_file(&tmp_path);

        assert!(bytes.len() > 20, "GIF output unexpectedly small");
        assert_eq!(&bytes[..6], b"GIF89a", "GIF header must be GIF89a");
    }
}
