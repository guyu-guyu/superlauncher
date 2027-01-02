//! Multi-monitor virtual desktop frame capture (`BitBlt(SRCCOPY | CAPTUREBLT)`),
//! lossless PNG + `CF_DIBV5` clipboard read/write, and PNG file saving.
//!
//! All full-screen frame buffers are owned strictly by the active capture overlay
//! and dropped immediately on exit (0 MB idle memory).

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use image::{
    ColorType, ImageEncoder, ImageFormat,
    codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
};

use crate::config::ExportFormat;

/// Axis-aligned integer rectangle in screen or virtual-frame local coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ScreenRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Construct a normalized (non-negative width/height) rectangle from two arbitrary corners.
    pub fn from_points(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        let left = x0.min(x1);
        let top = y0.min(y1);
        let right = x0.max(x1);
        let bottom = y0.max(y1);
        Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    #[inline]
    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    #[inline]
    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    #[inline]
    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    /// Clamp this rectangle to fit inside `[0..max_w, 0..max_h]`.
    pub fn clamp_to_bounds(self, max_w: i32, max_h: i32) -> Self {
        let left = self.x.clamp(0, max_w.max(0));
        let top = self.y.clamp(0, max_h.max(0));
        let right = self.right().clamp(left, max_w.max(0));
        let bottom = self.bottom().clamp(top, max_h.max(0));
        Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }
}

/// Frozen snapshot of the entire Windows virtual desktop (all monitors combined).
pub struct CapturedFrame {
    /// Virtual desktop left coordinate (may be negative when secondary monitor is left of primary).
    pub origin_x: i32,
    /// Virtual desktop top coordinate (may be negative when secondary monitor is above primary).
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    /// Top-down tightly packed 32-bit BGRA pixels (alpha = 255).
    pub bgra: Vec<u8>,
}

impl CapturedFrame {
    /// Capture the full virtual desktop into a 32-bit top-down BGRA buffer in milliseconds.
    pub fn capture_virtual_screen() -> Result<Self> {
        #[cfg(target_os = "windows")]
        {
            win_capture::capture_virtual_screen_gdi()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Err(anyhow!("screen capture is only supported on Windows"))
        }
    }

    /// Read RGB color at virtual-frame local coordinates `(x, y)`.
    pub fn pixel_rgb(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        if idx + 3 >= self.bgra.len() {
            return None;
        }
        Some((self.bgra[idx + 2], self.bgra[idx + 1], self.bgra[idx]))
    }

    /// Format RGB color at `(x, y)` as uppercase `#RRGGBB`.
    pub fn pixel_hex(&self, x: i32, y: i32) -> String {
        match self.pixel_rgb(x, y) {
            Some((r, g, b)) => format!("#{r:02X}{g:02X}{b:02X}"),
            None => "#000000".into(),
        }
    }

    /// Crop a local-coordinate [`ScreenRect`] into tightly packed RGBA8 pixels.
    pub fn crop_rgba(&self, rect: ScreenRect) -> Result<(u32, u32, Vec<u8>)> {
        let clamped = rect.clamp_to_bounds(self.width as i32, self.height as i32);
        if clamped.is_empty() {
            return Err(anyhow!("选区为空，无法裁剪图像"));
        }
        let cw = clamped.width as usize;
        let ch = clamped.height as usize;
        let src_w = self.width as usize;
        let mut rgba = vec![0u8; cw * ch * 4];

        for row in 0..ch {
            let src_y = clamped.y as usize + row;
            let src_row_off = (src_y * src_w + clamped.x as usize) * 4;
            let dst_row_off = row * cw * 4;
            for col in 0..cw {
                let s = src_row_off + col * 4;
                let d = dst_row_off + col * 4;
                rgba[d] = self.bgra[s + 2]; // R
                rgba[d + 1] = self.bgra[s + 1]; // G
                rgba[d + 2] = self.bgra[s]; // B
                rgba[d + 3] = 255; // A
            }
        }
        Ok((clamped.width as u32, clamped.height as u32, rgba))
    }

    /// Produce a dimmed BGRA copy (~48% brightness) used as the backdrop outside the selection.
    pub fn make_dimmed_bgra(&self) -> Vec<u8> {
        let mut out = self.bgra.clone();
        for px in out.chunks_exact_mut(4) {
            px[0] = ((px[0] as u16 * 115) >> 8) as u8;
            px[1] = ((px[1] as u16 * 115) >> 8) as u8;
            px[2] = ((px[2] as u16 * 115) >> 8) as u8;
            px[3] = 255;
        }
        out
    }
}

/// Encode RGBA8 pixels to lossless PNG bytes.
pub fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder
        .write_image(rgba, width, height, ColorType::Rgba8.into())
        .context("failed to encode PNG")?;
    Ok(out)
}

/// Encode RGBA8 pixels into the requested [`ExportFormat`] (`Png`, `Jpg`, or `Webp`).
pub fn encode_rgba_to_format(
    rgba: &[u8],
    width: u32,
    height: u32,
    format: ExportFormat,
) -> Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("image dimensions overflow"))?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(anyhow!("invalid RGBA buffer for {width}x{height}"));
    }

    match format {
        ExportFormat::Png => encode_rgba_to_png(rgba, width, height),
        ExportFormat::Jpg => {
            let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
            for px in rgba.chunks_exact(4) {
                rgb.push(px[0]);
                rgb.push(px[1]);
                rgb.push(px[2]);
            }
            let mut out = Vec::new();
            let encoder = JpegEncoder::new_with_quality(&mut out, 92);
            encoder
                .write_image(&rgb, width, height, ColorType::Rgb8.into())
                .context("failed to encode JPEG")?;
            Ok(out)
        }
        ExportFormat::Webp => {
            let mut out = Vec::new();
            let encoder = WebPEncoder::new_lossless(&mut out);
            encoder
                .write_image(rgba, width, height, ColorType::Rgba8.into())
                .context("failed to encode WebP")?;
            Ok(out)
        }
    }
}

/// Expand a filename template (without extension) using local time on Windows
/// (or UTC fallback on non-Windows) and sanitize illegal filename characters.
///
/// Supported placeholders:
/// `{YYYYMMDD}`, `{HHmmss}`, `{YYYY}`, `{MM}`, `{DD}`, `{W}`, `{H}`, `{timestamp}`.
pub fn format_filename_template(template: &str, width: u32, height: u32) -> String {
    let (year, month, day, hour, minute, second) = current_date_time_parts();
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let effective_template = if template.trim().is_empty() {
        "SuperLauncher_{YYYYMMDD}_{HHmmss}"
    } else {
        template.trim()
    };

    let yyyymmdd = format!("{year:04}{month:02}{day:02}");
    let hhmmss = format!("{hour:02}{minute:02}{second:02}");
    let yyyy = format!("{year:04}");
    let mm = format!("{month:02}");
    let dd = format!("{day:02}");
    let w_str = width.to_string();
    let h_str = height.to_string();
    let ts_str = timestamp_ms.to_string();

    let expanded = effective_template
        .replace("{YYYYMMDD}", &yyyymmdd)
        .replace("{HHmmss}", &hhmmss)
        .replace("{YYYY}", &yyyy)
        .replace("{MM}", &mm)
        .replace("{DD}", &dd)
        .replace("{W}", &w_str)
        .replace("{H}", &h_str)
        .replace("{timestamp}", &ts_str);

    let sanitized: String = expanded
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            other => other,
        })
        .collect();

    let trimmed = sanitized.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        format!("SuperLauncher_{timestamp_ms}")
    } else {
        trimmed.to_string()
    }
}

fn current_date_time_parts() -> (u16, u16, u16, u16, u16, u16) {
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        #[derive(Default)]
        struct SystemTimeWin {
            w_year: u16,
            w_month: u16,
            w_day_of_week: u16,
            w_day: u16,
            w_hour: u16,
            w_minute: u16,
            w_second: u16,
            w_milliseconds: u16,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        }

        let mut st = SystemTimeWin::default();
        unsafe {
            GetLocalTime(&mut st);
        }
        (
            st.w_year,
            st.w_month,
            st.w_day,
            st.w_hour,
            st.w_minute,
            st.w_second,
        )
    }

    #[cfg(not(target_os = "windows"))]
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        let rem = secs % 86_400;
        let hour = (rem / 3600) as u16;
        let minute = ((rem % 3600) / 60) as u16;
        let second = (rem % 60) as u16;

        // Howard Hinnant civil-from-days algorithm (UTC)
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = (y + if m <= 2 { 1 } else { 0 }) as u16;
        (year, m as u16, d as u16, hour, minute, second)
    }
}

/// Decode PNG bytes into `(width, height, rgba8_pixels)`.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let img = image::load(Cursor::new(png_bytes), ImageFormat::Png)
        .context("failed to decode PNG")?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Ok((w, h, img.into_raw()))
}

const BITMAPINFOHEADER_SIZE: usize = 40;
const BITMAPV4HEADER_SIZE: usize = 108;
const BITMAPV5HEADER_SIZE: usize = 124;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const LCS_SRGB: u32 = 0x7352_4742;
const LCS_GM_IMAGES: u32 = 4;

/// Encode tightly packed RGBA8 pixels into a Windows `CF_DIBV5` buffer preserving Alpha.
pub fn rgba_to_dibv5(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("image dimensions overflow"))?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(anyhow!("invalid RGBA buffer for {width}x{height}"));
    }

    let mut out = vec![0u8; BITMAPV5HEADER_SIZE + expected];
    put_u32(&mut out, 0, BITMAPV5HEADER_SIZE as u32);
    put_i32(&mut out, 4, width as i32);
    put_i32(&mut out, 8, height as i32); // bottom-up for maximum compatibility
    put_u16(&mut out, 12, 1);
    put_u16(&mut out, 14, 32);
    put_u32(&mut out, 16, BI_BITFIELDS);
    put_u32(&mut out, 20, expected as u32);
    put_i32(&mut out, 24, 3780);
    put_i32(&mut out, 28, 3780);
    put_u32(&mut out, 40, 0x00FF_0000);
    put_u32(&mut out, 44, 0x0000_FF00);
    put_u32(&mut out, 48, 0x0000_00FF);
    put_u32(&mut out, 52, 0xFF00_0000);
    put_u32(&mut out, 56, LCS_SRGB);
    put_u32(&mut out, 108, LCS_GM_IMAGES);

    let w = width as usize;
    let h = height as usize;
    for y in 0..h {
        let src_row = (h - 1 - y) * w * 4;
        let dst_row = BITMAPV5HEADER_SIZE + y * w * 4;
        for x in 0..w {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            out[d] = rgba[s + 2];
            out[d + 1] = rgba[s + 1];
            out[d + 2] = rgba[s];
            out[d + 3] = rgba[s + 3];
        }
    }
    Ok(out)
}

/// Decode a Windows `CF_DIBV5` or `CF_DIB` buffer into `(width, height, rgba8)`.
pub fn dib_to_rgba(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if data.len() < BITMAPINFOHEADER_SIZE {
        return Err(anyhow!("DIB buffer too short"));
    }
    let header_size = get_u32(data, 0) as usize;
    if header_size < BITMAPINFOHEADER_SIZE || header_size > data.len() {
        return Err(anyhow!("invalid DIB header size: {header_size}"));
    }
    let raw_w = get_i32(data, 4);
    let raw_h = get_i32(data, 8);
    if raw_w <= 0 || raw_h == 0 {
        return Err(anyhow!("invalid DIB dimensions: {raw_w}x{raw_h}"));
    }
    let width = raw_w as u32;
    let top_down = raw_h < 0;
    let height = raw_h.unsigned_abs();
    if width > 16384 || height > 16384 {
        return Err(anyhow!("DIB dimensions exceed safety limit"));
    }

    let bpp = get_u16(data, 14);
    let compression = get_u32(data, 16);
    let clr_used = get_u32(data, 32) as usize;

    let (r_mask, g_mask, b_mask, a_mask, pixel_offset) = if compression == BI_BITFIELDS {
        if header_size >= BITMAPV4HEADER_SIZE {
            (
                get_u32(data, 40),
                get_u32(data, 44),
                get_u32(data, 48),
                get_u32(data, 52),
                header_size,
            )
        } else if header_size == BITMAPINFOHEADER_SIZE && data.len() >= BITMAPINFOHEADER_SIZE + 12 {
            (
                get_u32(data, 40),
                get_u32(data, 44),
                get_u32(data, 48),
                0u32,
                BITMAPINFOHEADER_SIZE + 12,
            )
        } else {
            return Err(anyhow!("truncated BI_BITFIELDS masks"));
        }
    } else if compression == BI_RGB {
        let palette_bytes = if bpp <= 8 {
            let count = if clr_used > 0 { clr_used } else { 1usize << bpp };
            count * 4
        } else {
            clr_used * 4
        };
        let a_mask = if header_size >= BITMAPV4HEADER_SIZE {
            get_u32(data, 52)
        } else {
            0xFF00_0000
        };
        (
            0x00FF_0000,
            0x0000_FF00,
            0x0000_00FF,
            a_mask,
            header_size + palette_bytes,
        )
    } else {
        return Err(anyhow!("unsupported DIB compression: {compression}"));
    };

    if pixel_offset > data.len() {
        return Err(anyhow!("DIB pixel offset out of bounds"));
    }
    let pixels = &data[pixel_offset..];
    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![0u8; w * h * 4];

    match bpp {
        32 => {
            let row_stride = w * 4;
            if pixels.len() < row_stride * h {
                return Err(anyhow!("truncated 32bpp DIB data"));
            }
            let mut any_non_zero_alpha = false;
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = src_y * row_stride;
                let dst_row = y * w * 4;
                for x in 0..w {
                    let px_val = get_u32(pixels, src_row + x * 4);
                    let r = extract_channel(px_val, r_mask);
                    let g = extract_channel(px_val, g_mask);
                    let b = extract_channel(px_val, b_mask);
                    let a = if a_mask != 0 {
                        extract_channel(px_val, a_mask)
                    } else {
                        255
                    };
                    if a != 0 {
                        any_non_zero_alpha = true;
                    }
                    let d = dst_row + x * 4;
                    rgba[d] = r;
                    rgba[d + 1] = g;
                    rgba[d + 2] = b;
                    rgba[d + 3] = a;
                }
            }
            if !any_non_zero_alpha && compression == BI_RGB {
                for chunk in rgba.chunks_exact_mut(4) {
                    chunk[3] = 255;
                }
            }
        }
        24 => {
            let row_stride = (w * 3).div_ceil(4) * 4;
            if pixels.len() < row_stride * h {
                return Err(anyhow!("truncated 24bpp DIB data"));
            }
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = src_y * row_stride;
                let dst_row = y * w * 4;
                for x in 0..w {
                    let s = src_row + x * 3;
                    let d = dst_row + x * 4;
                    rgba[d] = pixels[s + 2];
                    rgba[d + 1] = pixels[s + 1];
                    rgba[d + 2] = pixels[s];
                    rgba[d + 3] = 255;
                }
            }
        }
        other => return Err(anyhow!("unsupported DIB bit depth: {other}")),
    }

    Ok((width, height, rgba))
}

/// Save an RGBA8 image as a timestamped lossless PNG inside `dir`.
pub fn save_rgba_png_to_dir(rgba: &[u8], width: u32, height: u32, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create screenshot dir {}", dir.display()))?;
    let png = encode_rgba_to_png(rgba, width, height)?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("SuperLauncher_{millis}.png"));
    std::fs::write(&path, &png)
        .with_context(|| format!("failed to write screenshot {}", path.display()))?;
    Ok(path)
}

/// Save an RGBA8 image inside `dir` using the given [`ExportFormat`] and filename `template`.
pub fn save_rgba_with_options(
    rgba: &[u8],
    width: u32,
    height: u32,
    dir: &Path,
    format: ExportFormat,
    template: &str,
) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create screenshot dir {}", dir.display()))?;
    let encoded = encode_rgba_to_format(rgba, width, height, format)?;
    let stem = format_filename_template(template, width, height);
    let ext = format.extension();

    let mut path = dir.join(format!("{stem}.{ext}"));
    if path.exists() {
        for idx in 1..1000u32 {
            let candidate = dir.join(format!("{stem}_{idx}.{ext}"));
            if !candidate.exists() {
                path = candidate;
                break;
            }
        }
    }

    std::fs::write(&path, &encoded)
        .with_context(|| format!("failed to write screenshot {}", path.display()))?;
    Ok(path)
}

/// Capture the bounding rectangle of the currently focused foreground window in
/// virtual-screen local coordinates (relative to `SM_XVIRTUALSCREEN`/`SM_YVIRTUALSCREEN`).
pub fn capture_focused_window_rect() -> Result<ScreenRect> {
    #[cfg(target_os = "windows")]
    {
        win_capture::focused_window_rect()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(anyhow!("focused window capture is only supported on Windows"))
    }
}

/// Capture the bounding rectangle of the monitor currently containing the mouse cursor
/// in virtual-screen local coordinates (relative to `SM_XVIRTUALSCREEN`/`SM_YVIRTUALSCREEN`).
pub fn capture_active_monitor_rect() -> Result<ScreenRect> {
    #[cfg(target_os = "windows")]
    {
        win_capture::active_monitor_rect()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(anyhow!("active monitor capture is only supported on Windows"))
    }
}

/// Write an RGBA8 image to the Windows clipboard as both `"PNG"` and `CF_DIBV5`.
pub fn write_image_to_clipboard(rgba: &[u8], width: u32, height: u32) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        win_capture::write_image_clipboard(rgba, width, height)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (rgba, width, height);
        Ok(())
    }
}

/// Write UTF-16 text to the Windows clipboard (`CF_UNICODETEXT`).
pub fn write_text_to_clipboard(text: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        win_capture::write_text_clipboard(text)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = text;
        Ok(())
    }
}

/// Read the current image from the Windows clipboard (`"PNG"`, `CF_DIBV5`, or `CF_DIB`).
pub fn read_image_from_clipboard() -> Result<(u32, u32, Vec<u8>)> {
    #[cfg(target_os = "windows")]
    {
        win_capture::read_image_clipboard()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(anyhow!("clipboard image read is only supported on Windows"))
    }
}

fn extract_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let raw = (pixel & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else if max_val > 0 {
        ((raw * 255 + max_val / 2) / max_val) as u8
    } else {
        0
    }
}

#[inline]
fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_i32(buf: &mut [u8], off: usize, v: i32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn get_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn get_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn get_i32(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[cfg(target_os = "windows")]
mod win_capture {
    use std::ffi::c_void;
    use std::ptr;

    use anyhow::{Result, anyhow};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
        CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowRect, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    use windows::core::w;

    use super::{
        CapturedFrame, ScreenRect, decode_png_to_rgba, dib_to_rgba, encode_rgba_to_png,
        rgba_to_dibv5,
    };

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_DIBV5: u32 = 17;

    pub fn focused_window_rect() -> Result<ScreenRect> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 {
                return Err(anyhow!("invalid virtual screen dimensions: {vw}x{vh}"));
            }

            let hwnd = GetForegroundWindow();
            if hwnd.is_invalid() {
                return Err(anyhow!("no foreground window found"));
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
                GetWindowRect(hwnd, &mut rect)
                    .map_err(|e| anyhow!("GetWindowRect failed for foreground window: {e}"))?;
            }

            let local = ScreenRect::new(
                rect.left - vx,
                rect.top - vy,
                rect.right - rect.left,
                rect.bottom - rect.top,
            )
            .clamp_to_bounds(vw, vh);

            if local.is_empty() {
                return Err(anyhow!("foreground window rect is empty"));
            }
            Ok(local)
        }
    }

    pub fn active_monitor_rect() -> Result<ScreenRect> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 {
                return Err(anyhow!("invalid virtual screen dimensions: {vw}x{vh}"));
            }

            let mut pt = POINT::default();
            GetCursorPos(&mut pt).map_err(|e| anyhow!("GetCursorPos failed: {e}"))?;
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if hmon.is_invalid() {
                return Err(anyhow!("MonitorFromPoint returned invalid handle"));
            }

            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(hmon, &mut info).as_bool() {
                return Err(anyhow!("GetMonitorInfoW failed"));
            }

            let rc = info.rcMonitor;
            let local = ScreenRect::new(
                rc.left - vx,
                rc.top - vy,
                rc.right - rc.left,
                rc.bottom - rc.top,
            )
            .clamp_to_bounds(vw, vh);

            if local.is_empty() {
                return Err(anyhow!("active monitor rect is empty"));
            }
            Ok(local)
        }
    }

    pub fn capture_virtual_screen_gdi() -> Result<CapturedFrame> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw <= 0 || vh <= 0 {
                return Err(anyhow!("invalid virtual screen dimensions: {vw}x{vh}"));
            }

            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(anyhow!("GetDC(None) failed"));
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return Err(anyhow!("CreateCompatibleDC failed"));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: vw,
                    biHeight: -vh, // top-down DIB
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
                Err(err) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return Err(anyhow!("CreateDIBSection failed: {err}"));
                }
            };

            let old = SelectObject(mem_dc, hbm.into());
            let blit_res = BitBlt(mem_dc, 0, 0, vw, vh, Some(screen_dc), vx, vy, SRCCOPY | CAPTUREBLT);

            let byte_len = (vw as usize) * (vh as usize) * 4;
            let mut bgra = vec![0u8; byte_len];
            if blit_res.is_ok() && !bits.is_null() {
                ptr::copy_nonoverlapping(bits as *const u8, bgra.as_mut_ptr(), byte_len);
                // Ensure opaque alpha across all pixels
                for px in bgra.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }

            SelectObject(mem_dc, old);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);

            blit_res.map_err(|e| anyhow!("BitBlt virtual screen failed: {e}"))?;

            Ok(CapturedFrame {
                origin_x: vx,
                origin_y: vy,
                width: vw as u32,
                height: vh as u32,
                bgra,
            })
        }
    }

    fn open_clipboard_retry() -> Result<()> {
        for _ in 0..8 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        Err(anyhow!("无法打开系统剪贴板（可能正被其他应用占用）"))
    }

    unsafe fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> Result<()> {
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
            .map_err(|e| anyhow!("GlobalAlloc failed: {e}"))?;
        let ptr_dst = unsafe { GlobalLock(hmem) };
        if ptr_dst.is_null() {
            let _ = unsafe { GlobalFree(Some(hmem)) };
            return Err(anyhow!("GlobalLock failed"));
        }
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), ptr_dst as *mut u8, bytes.len());
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(format, Some(HANDLE(hmem.0))).is_err() {
                let _ = GlobalFree(Some(hmem));
                return Err(anyhow!("SetClipboardData({format}) failed"));
            }
        }
        Ok(())
    }

    unsafe fn read_clipboard_bytes(format: u32) -> Option<Vec<u8>> {
        let handle = unsafe { GetClipboardData(format) }.ok()?;
        if handle.0.is_null() {
            return None;
        }
        let hmem = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hmem) };
        if size == 0 {
            return None;
        }
        let ptr_src = unsafe { GlobalLock(hmem) };
        if ptr_src.is_null() {
            return None;
        }
        let mut out = vec![0u8; size];
        unsafe {
            ptr::copy_nonoverlapping(ptr_src as *const u8, out.as_mut_ptr(), size);
            let _ = GlobalUnlock(hmem);
        }
        Some(out)
    }

    pub fn write_image_clipboard(rgba: &[u8], width: u32, height: u32) -> Result<()> {
        let png = encode_rgba_to_png(rgba, width, height)?;
        let dibv5 = rgba_to_dibv5(rgba, width, height)?;

        open_clipboard_retry()?;
        let res = unsafe {
            let _ = EmptyClipboard();
            let png_fmt = RegisterClipboardFormatW(w!("PNG"));
            if png_fmt != 0 {
                let _ = set_clipboard_bytes(png_fmt, &png);
            }
            set_clipboard_bytes(CF_DIBV5, &dibv5)
        };
        unsafe {
            let _ = CloseClipboard();
        }
        res
    }

    pub fn write_text_clipboard(text: &str) -> Result<()> {
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let bytes: Vec<u8> = utf16.iter().flat_map(|u| u.to_le_bytes()).collect();

        open_clipboard_retry()?;
        let res = unsafe {
            let _ = EmptyClipboard();
            set_clipboard_bytes(CF_UNICODETEXT, &bytes)
        };
        unsafe {
            let _ = CloseClipboard();
        }
        res
    }

    pub fn read_image_clipboard() -> Result<(u32, u32, Vec<u8>)> {
        open_clipboard_retry()?;
        let png_fmt = unsafe { RegisterClipboardFormatW(w!("PNG")) };
        let res = unsafe {
            if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt).is_ok() {
                if let Some(png_bytes) = read_clipboard_bytes(png_fmt) {
                    decode_png_to_rgba(&png_bytes)
                } else {
                    Err(anyhow!("剪贴板 PNG 数据为空"))
                }
            } else if IsClipboardFormatAvailable(CF_DIBV5).is_ok() {
                if let Some(dib_bytes) = read_clipboard_bytes(CF_DIBV5) {
                    dib_to_rgba(&dib_bytes)
                } else {
                    Err(anyhow!("剪贴板 DIBV5 数据为空"))
                }
            } else if IsClipboardFormatAvailable(CF_DIB).is_ok() {
                if let Some(dib_bytes) = read_clipboard_bytes(CF_DIB) {
                    dib_to_rgba(&dib_bytes)
                } else {
                    Err(anyhow!("剪贴板 DIB 数据为空"))
                }
            } else {
                Err(anyhow!("当前剪贴板中没有可贴图的图片"))
            }
        };
        unsafe {
            let _ = CloseClipboard();
        }
        res
    }
}
