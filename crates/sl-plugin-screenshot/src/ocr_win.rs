//! Windows 10/11 native zero-footprint offline OCR powered by WinRT
//! `Windows.Media.Ocr.OcrEngine` + `Windows.Graphics.Imaging.SoftwareBitmap`,
//! plus offline QR code decoding powered by `rqrr`.
//!
//! Zero external model files, zero idle memory, gracefully returns descriptive
//! errors when OCR language packs are unavailable.

use std::time::Instant;

use anyhow::{Result, anyhow};

use crate::capture::ScreenRect;

/// A single recognized text line together with its image-space bounding box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrLineBox {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A decoded QR code and its axis-aligned bounding box in image coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrCodeHit {
    pub content: String,
    pub bounds: ScreenRect,
}

/// Combined structured output of offline OCR and QR code scanning.
#[derive(Debug, Clone, Default)]
pub struct OcrScanResult {
    pub full_text: String,
    pub lines: Vec<OcrLineBox>,
    pub qr_codes: Vec<QrCodeHit>,
    pub elapsed_ms: u64,
}

fn validate_rgba_buffer(rgba: &[u8], width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(anyhow!("OCR 图像尺寸无效 ({width}x{height})"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("OCR 图像尺寸溢出"))?;
    if rgba.len() != expected {
        return Err(anyhow!("OCR 像素缓冲区长度不匹配"));
    }
    Ok(())
}

/// Detect and decode all QR codes present in an RGBA8 image buffer.
pub fn decode_qr_codes_rgba(rgba: &[u8], width: u32, height: u32) -> Vec<QrCodeHit> {
    if validate_rgba_buffer(rgba, width, height).is_err() {
        return Vec::new();
    }

    let w = width as usize;
    let h = height as usize;
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let idx = (y * w + x) * 4;
        let r = rgba[idx] as u32;
        let g = rgba[idx + 1] as u32;
        let b = rgba[idx + 2] as u32;
        ((77 * r + 150 * g + 29 * b) >> 8) as u8
    });

    let mut hits = Vec::new();
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            if content.is_empty() {
                continue;
            }
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for pt in &grid.bounds {
                min_x = min_x.min(pt.x);
                min_y = min_y.min(pt.y);
                max_x = max_x.max(pt.x);
                max_y = max_y.max(pt.y);
            }
            let bounds = if min_x <= max_x && min_y <= max_y {
                ScreenRect::from_points(min_x, min_y, max_x, max_y)
                    .clamp_to_bounds(width as i32, height as i32)
            } else {
                ScreenRect::default()
            };
            hits.push(QrCodeHit { content, bounds });
        }
    }
    hits
}

/// Run Windows native offline OCR on an RGBA8 image buffer and return recognized text.
pub fn recognize_rgba_offline(rgba: &[u8], width: u32, height: u32) -> Result<String> {
    validate_rgba_buffer(rgba, width, height)?;

    #[cfg(target_os = "windows")]
    {
        win_ocr::recognize_rgba_lines(rgba, width, height).map(|(text, _)| text)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (rgba, width, height);
        Err(anyhow!("本地 OCR 仅支持 Windows 10/11"))
    }
}

/// Run structured offline OCR (with per-line bounding boxes) and QR code detection
/// on an RGBA8 image buffer.
///
/// If OCR fails (e.g., missing language pack) but one or more QR codes were decoded,
/// this returns `Ok(OcrScanResult)` containing the decoded QR codes instead of failing.
pub fn recognize_rgba_structured(rgba: &[u8], width: u32, height: u32) -> Result<OcrScanResult> {
    validate_rgba_buffer(rgba, width, height)?;

    let started = Instant::now();
    let qr_codes = decode_qr_codes_rgba(rgba, width, height);

    #[cfg(target_os = "windows")]
    {
        match win_ocr::recognize_rgba_lines(rgba, width, height) {
            Ok((full_text, lines)) => Ok(OcrScanResult {
                full_text,
                lines,
                qr_codes,
                elapsed_ms: started.elapsed().as_millis() as u64,
            }),
            Err(err) => {
                if !qr_codes.is_empty() {
                    log::warn!("OCR failed but {} QR code(s) decoded: {err}", qr_codes.len());
                    Ok(OcrScanResult {
                        full_text: String::new(),
                        lines: Vec::new(),
                        qr_codes,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    })
                } else {
                    Err(err)
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if !qr_codes.is_empty() {
            Ok(OcrScanResult {
                full_text: String::new(),
                lines: Vec::new(),
                qr_codes,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        } else {
            Err(anyhow!("本地 OCR 仅支持 Windows 10/11"))
        }
    }
}

/// Windows OCR inserts spaces between adjacent CJK characters; collapse those
/// while preserving spaces between ASCII/Latin words.
pub(crate) fn collapse_cjk_spaces(raw: &str) -> String {
    let chars: Vec<char> = raw.trim().chars().collect();
    let mut out = String::with_capacity(raw.len());
    for (i, &ch) in chars.iter().enumerate() {
        if ch == ' ' && i > 0 && i + 1 < chars.len() {
            if is_cjk(chars[i - 1]) && is_cjk(chars[i + 1]) {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

#[inline]
fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F
            | 0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xFF00..=0xFFEF
    )
}

#[cfg(target_os = "windows")]
mod win_ocr {
    use anyhow::{Result, anyhow};
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    use super::{OcrLineBox, collapse_cjk_spaces};

    fn estimate_border_bg_rgb(rgba: &[u8], width: u32, height: u32) -> (u8, u8, u8) {
        let w = width as usize;
        let h = height as usize;
        if w == 0 || h == 0 {
            return (255, 255, 255);
        }
        let mut r_sum: u64 = 0;
        let mut g_sum: u64 = 0;
        let mut b_sum: u64 = 0;
        let mut count: u64 = 0;

        let mut sample = |x: usize, y: usize| {
            let idx = (y * w + x) * 4;
            r_sum += rgba[idx] as u64;
            g_sum += rgba[idx + 1] as u64;
            b_sum += rgba[idx + 2] as u64;
            count += 1;
        };

        let step_x = (w / 32).max(1);
        let mut x = 0;
        while x < w {
            sample(x, 0);
            if h > 1 {
                sample(x, h - 1);
            }
            x += step_x;
        }
        let step_y = (h / 32).max(1);
        let mut y = 0;
        while y < h {
            sample(0, y);
            if w > 1 {
                sample(w - 1, y);
            }
            y += step_y;
        }

        if count == 0 {
            (255, 255, 255)
        } else {
            (
                (r_sum / count) as u8,
                (g_sum / count) as u8,
                (b_sum / count) as u8,
            )
        }
    }

    /// Upscale small/single-line crops and add a quiet border matching the edge color
    /// so Windows WinRT `OcrEngine` reliably segments thin strips (like a single log line).
    fn prepare_bgra_for_ocr(
        rgba: &[u8],
        width: u32,
        height: u32,
        invert: bool,
    ) -> (Vec<u8>, u32, u32, u32, u32, f32) {
        let (raw_bg_r, raw_bg_g, raw_bg_b) = estimate_border_bg_rgb(rgba, width, height);
        let bg_luma =
            0.299 * (raw_bg_r as f32) + 0.587 * (raw_bg_g as f32) + 0.114 * (raw_bg_b as f32);

        let scale: u32 = if (height < 64 || width < 140)
            && width.saturating_mul(3) <= 4096
            && height.saturating_mul(3) <= 4096
        {
            3
        } else if (height < 160 || width < 320)
            && width.saturating_mul(2) <= 4096
            && height.saturating_mul(2) <= 4096
        {
            2
        } else {
            1
        };

        let pad: u32 = if scale > 1 || height < 200 { 32 } else { 16 };
        let scaled_w = width * scale;
        let scaled_h = height * scale;
        let out_w = scaled_w + pad * 2;
        let out_h = scaled_h + pad * 2;

        let (bg_r, bg_g, bg_b) = if invert {
            (255 - raw_bg_r, 255 - raw_bg_g, 255 - raw_bg_b)
        } else {
            (raw_bg_r, raw_bg_g, raw_bg_b)
        };

        let mut bgra = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = bg_b;
            px[1] = bg_g;
            px[2] = bg_r;
            px[3] = 255;
        }

        let src_w = width as usize;
        let src_h = height as usize;
        let dst_w = out_w as usize;
        let pad_u = pad as usize;

        if scale == 1 {
            for y in 0..src_h {
                let src_row = y * src_w * 4;
                let dst_row = ((y + pad_u) * dst_w + pad_u) * 4;
                for x in 0..src_w {
                    let s = src_row + x * 4;
                    let d = dst_row + x * 4;
                    let (r, g, b) = if invert {
                        (255 - rgba[s], 255 - rgba[s + 1], 255 - rgba[s + 2])
                    } else {
                        (rgba[s], rgba[s + 1], rgba[s + 2])
                    };
                    bgra[d] = b;
                    bgra[d + 1] = g;
                    bgra[d + 2] = r;
                    bgra[d + 3] = 255;
                }
            }
        } else {
            let sw_f = scale as f32;
            for dy in 0..(scaled_h as usize) {
                let sy_f = ((dy as f32 + 0.5) / sw_f - 0.5).clamp(0.0, (src_h - 1) as f32);
                let y0 = sy_f.floor() as usize;
                let y1 = (y0 + 1).min(src_h - 1);
                let fy = sy_f - y0 as f32;

                let dst_row = ((dy + pad_u) * dst_w + pad_u) * 4;
                for dx in 0..(scaled_w as usize) {
                    let sx_f = ((dx as f32 + 0.5) / sw_f - 0.5).clamp(0.0, (src_w - 1) as f32);
                    let x0 = sx_f.floor() as usize;
                    let x1 = (x0 + 1).min(src_w - 1);
                    let fx = sx_f - x0 as f32;

                    let i00 = (y0 * src_w + x0) * 4;
                    let i10 = (y0 * src_w + x1) * 4;
                    let i01 = (y1 * src_w + x0) * 4;
                    let i11 = (y1 * src_w + x1) * 4;

                    let w00 = (1.0 - fx) * (1.0 - fy);
                    let w10 = fx * (1.0 - fy);
                    let w01 = (1.0 - fx) * fy;
                    let w11 = fx * fy;

                    let mut r = (rgba[i00] as f32 * w00
                        + rgba[i10] as f32 * w10
                        + rgba[i01] as f32 * w01
                        + rgba[i11] as f32 * w11)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    let mut g = (rgba[i00 + 1] as f32 * w00
                        + rgba[i10 + 1] as f32 * w10
                        + rgba[i01 + 1] as f32 * w01
                        + rgba[i11 + 1] as f32 * w11)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    let mut b = (rgba[i00 + 2] as f32 * w00
                        + rgba[i10 + 2] as f32 * w10
                        + rgba[i01 + 2] as f32 * w01
                        + rgba[i11 + 2] as f32 * w11)
                        .round()
                        .clamp(0.0, 255.0) as u8;

                    if invert {
                        r = 255 - r;
                        g = 255 - g;
                        b = 255 - b;
                    }

                    let d = dst_row + dx * 4;
                    bgra[d] = b;
                    bgra[d + 1] = g;
                    bgra[d + 2] = r;
                    bgra[d + 3] = 255;
                }
            }
        }

        (bgra, out_w, out_h, scale, pad, bg_luma)
    }

    fn run_engine_pass(
        engine: &OcrEngine,
        bgra: &[u8],
        buf_w: u32,
        buf_h: u32,
        orig_w: u32,
        orig_h: u32,
        scale: u32,
        pad: u32,
    ) -> Result<(String, Vec<OcrLineBox>)> {
        let writer = DataWriter::new().map_err(|e| anyhow!("WinRT DataWriter 初始化失败: {e}"))?;
        writer
            .WriteBytes(bgra)
            .map_err(|e| anyhow!("写入 OCR 图像缓冲失败: {e}"))?;
        let ibuffer = writer
            .DetachBuffer()
            .map_err(|e| anyhow!("获取 OCR IBuffer 失败: {e}"))?;

        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &ibuffer,
            BitmapPixelFormat::Bgra8,
            buf_w as i32,
            buf_h as i32,
            BitmapAlphaMode::Premultiplied,
        )
        .map_err(|e| anyhow!("创建 SoftwareBitmap 失败: {e}"))?;

        let async_op = engine
            .RecognizeAsync(&bitmap)
            .map_err(|e| anyhow!("调用 OcrEngine::RecognizeAsync 失败: {e}"))?;
        let result = async_op
            .join()
            .map_err(|e| anyhow!("等待 OCR 识别结果失败: {e}"))?;

        let lines = result
            .Lines()
            .map_err(|e| anyhow!("读取 OCR 文本行失败: {e}"))?;
        let count = lines.Size().unwrap_or(0);
        if count == 0 {
            let fallback = result
                .Text()
                .map(|h| h.to_string_lossy())
                .unwrap_or_default();
            let trimmed = collapse_cjk_spaces(&fallback);
            return Ok((trimmed, Vec::new()));
        }

        let mut out_boxes = Vec::with_capacity(count as usize);
        let mut out_texts = Vec::with_capacity(count as usize);
        let scale_f = scale.max(1) as f32;
        let pad_f = pad as f32;

        for i in 0..count {
            if let Ok(line) = lines.GetAt(i) {
                if let Ok(text) = line.Text() {
                    let s = text.to_string_lossy();
                    let cleaned = collapse_cjk_spaces(&s);
                    if cleaned.is_empty() {
                        continue;
                    }

                    let (x, y, w, h) = if let Ok(words) = line.Words() {
                        let word_count = words.Size().unwrap_or(0);
                        let mut min_x = f32::INFINITY;
                        let mut min_y = f32::INFINITY;
                        let mut max_x = f32::NEG_INFINITY;
                        let mut max_y = f32::NEG_INFINITY;

                        for wi in 0..word_count {
                            if let Ok(word) = words.GetAt(wi) {
                                if let Ok(rect) = word.BoundingRect() {
                                    min_x = min_x.min(rect.X);
                                    min_y = min_y.min(rect.Y);
                                    max_x = max_x.max(rect.X + rect.Width);
                                    max_y = max_y.max(rect.Y + rect.Height);
                                }
                            }
                        }

                        if min_x.is_finite()
                            && min_y.is_finite()
                            && max_x >= min_x
                            && max_y >= min_y
                        {
                            let ox0 = ((min_x - pad_f) / scale_f)
                                .floor()
                                .clamp(0.0, orig_w as f32) as i32;
                            let oy0 = ((min_y - pad_f) / scale_f)
                                .floor()
                                .clamp(0.0, orig_h as f32) as i32;
                            let ox1 = ((max_x - pad_f) / scale_f)
                                .ceil()
                                .clamp(ox0 as f32, orig_w as f32) as i32;
                            let oy1 = ((max_y - pad_f) / scale_f)
                                .ceil()
                                .clamp(oy0 as f32, orig_h as f32) as i32;
                            (ox0, oy0, (ox1 - ox0).max(1), (oy1 - oy0).max(1))
                        } else {
                            (0, 0, 0, 0)
                        }
                    } else {
                        (0, 0, 0, 0)
                    };

                    out_texts.push(cleaned.clone());
                    out_boxes.push(OcrLineBox {
                        text: cleaned,
                        x,
                        y,
                        width: w,
                        height: h,
                    });
                }
            }
        }

        Ok((out_texts.join("\n"), out_boxes))
    }

    pub fn recognize_rgba_lines(
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(String, Vec<OcrLineBox>)> {
        // Initialize MTA COM/WinRT on this thread (ignore RPC_E_CHANGED_MODE if already STA).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
            anyhow!("无法初始化 Windows 原生 OCR 引擎（请确认系统已安装中文/英文语言包）: {e}")
        })?;

        let (bgra, buf_w, buf_h, scale, pad, bg_luma) =
            prepare_bgra_for_ocr(rgba, width, height, false);
        let first = run_engine_pass(&engine, &bgra, buf_w, buf_h, width, height, scale, pad)?;
        if !first.0.trim().is_empty() {
            return Ok(first);
        }

        // Dark-background fallback: WinRT OCR is much more reliable on dark-on-light text,
        // especially for thin single-line terminal/IDE screenshots.
        if bg_luma < 140.0 {
            let (inv_bgra, inv_w, inv_h, inv_scale, inv_pad, _) =
                prepare_bgra_for_ocr(rgba, width, height, true);
            if let Ok(second) = run_engine_pass(
                &engine, &inv_bgra, inv_w, inv_h, width, height, inv_scale, inv_pad,
            ) {
                if !second.0.trim().is_empty() {
                    return Ok(second);
                }
            }
        }

        Ok(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_cjk_spaces_keeps_latin_spaces_and_joins_cjk() {
        assert_eq!(collapse_cjk_spaces("你 好 世 界"), "你好世界");
        assert_eq!(collapse_cjk_spaces("Hello World"), "Hello World");
        assert_eq!(
            collapse_cjk_spaces("  超 级 启 动 器 SuperLauncher 1.0 测 试  "),
            "超级启动器 SuperLauncher 1.0 测试"
        );
        assert_eq!(collapse_cjk_spaces("   "), "");
    }

    #[test]
    fn reject_empty_and_mismatched_buffers() {
        assert!(recognize_rgba_offline(&[], 0, 10).is_err());
        assert!(recognize_rgba_offline(&[], 10, 0).is_err());
        assert!(recognize_rgba_offline(&[0u8; 12], 2, 2).is_err());

        assert!(recognize_rgba_structured(&[], 0, 0).is_err());
        assert!(recognize_rgba_structured(&[255u8; 4], 2, 2).is_err());
    }

    #[test]
    fn decode_qr_codes_on_blank_and_invalid_images_returns_empty() {
        let blank = vec![255u8; 64 * 64 * 4];
        assert!(decode_qr_codes_rgba(&blank, 64, 64).is_empty());

        // Invalid dimensions / mismatched lengths return empty without panicking.
        assert!(decode_qr_codes_rgba(&[], 0, 0).is_empty());
        assert!(decode_qr_codes_rgba(&[0u8; 8], 4, 4).is_empty());
    }
}
