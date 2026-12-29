//! Lossless `CF_DIBV5` / `CF_DIB` ↔ RGBA / PNG conversion (CopyBox highlight).
//!
//! Preserves the full 32-bit Alpha channel when reading screenshots from the
//! Windows clipboard and when writing images back so transparent rounded
//! screenshots paste cleanly into Office, WPS, Figma, and browsers without a
//! white background.

use std::io::Cursor;

use anyhow::{Context, Result, anyhow};
use image::{ColorType, ImageEncoder, ImageFormat, codecs::png::PngEncoder};

const BITMAPINFOHEADER_SIZE: usize = 40;
const BITMAPV4HEADER_SIZE: usize = 108;
const BITMAPV5HEADER_SIZE: usize = 124;

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
/// `'sRGB'` in little-endian (`LCS_sRGB`).
const LCS_SRGB: u32 = 0x7352_4742;
/// `LCS_GM_IMAGES`
const LCS_GM_IMAGES: u32 = 4;

/// Encode tightly packed RGBA8 pixels into a Windows `CF_DIBV5` (`BITMAPV5HEADER` + bottom-up BGRA)
/// byte buffer preserving the full 8-bit Alpha channel.
pub fn rgba_to_dibv5(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("image dimensions overflow"))?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(anyhow!(
            "invalid RGBA buffer: expected {} bytes for {}x{}, got {}",
            expected,
            width,
            height,
            rgba.len()
        ));
    }

    let pixel_bytes = expected;
    let mut out = vec![0u8; BITMAPV5HEADER_SIZE + pixel_bytes];

    // BITMAPV5HEADER (124 bytes)
    put_u32(&mut out, 0, BITMAPV5HEADER_SIZE as u32); // bV5Size
    put_i32(&mut out, 4, width as i32); // bV5Width
    put_i32(&mut out, 8, height as i32); // bV5Height (positive = bottom-up, max compatibility)
    put_u16(&mut out, 12, 1); // bV5Planes
    put_u16(&mut out, 14, 32); // bV5BitCount
    put_u32(&mut out, 16, BI_BITFIELDS); // bV5Compression
    put_u32(&mut out, 20, pixel_bytes as u32); // bV5SizeImage
    put_i32(&mut out, 24, 3780); // bV5XPelsPerMeter (~96 DPI)
    put_i32(&mut out, 28, 3780); // bV5YPelsPerMeter (~96 DPI)
    put_u32(&mut out, 32, 0); // bV5ClrUsed
    put_u32(&mut out, 36, 0); // bV5ClrImportant
    // Bitfield masks for BGRA in little-endian u32 (0xAARRGGBB)
    put_u32(&mut out, 40, 0x00FF_0000); // bV5RedMask
    put_u32(&mut out, 44, 0x0000_FF00); // bV5GreenMask
    put_u32(&mut out, 48, 0x0000_00FF); // bV5BlueMask
    put_u32(&mut out, 52, 0xFF00_0000); // bV5AlphaMask
    put_u32(&mut out, 56, LCS_SRGB); // bV5CSType
    // Endpoints (36 bytes) + Gamma (12 bytes) left 0 for LCS_sRGB
    put_u32(&mut out, 108, LCS_GM_IMAGES); // bV5Intent

    // Write bottom-up BGRA pixels preserving exact Alpha channel.
    let w = width as usize;
    let h = height as usize;
    for y in 0..h {
        let src_row = (h - 1 - y) * w * 4;
        let dst_row = BITMAPV5HEADER_SIZE + y * w * 4;
        for x in 0..w {
            let s = src_row + x * 4;
            let d = dst_row + x * 4;
            out[d] = rgba[s + 2]; // B
            out[d + 1] = rgba[s + 1]; // G
            out[d + 2] = rgba[s]; // R
            out[d + 3] = rgba[s + 3]; // A
        }
    }

    Ok(out)
}

/// Decode a Windows `CF_DIBV5` or `CF_DIB` buffer into `(width, height, rgba_pixels)`.
///
/// Supports 32-bit `BI_BITFIELDS` / `BI_RGB` (preserving full Alpha channel) and
/// 24-bit `BI_RGB` (with 4-byte row stride padding), both bottom-up and top-down.
pub fn dib_to_rgba(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if data.len() < BITMAPINFOHEADER_SIZE {
        return Err(anyhow!("DIB buffer too short: {} bytes", data.len()));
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
        return Err(anyhow!("DIB dimensions exceed safety limit: {width}x{height}"));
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
            // Classic BITMAPINFOHEADER + 3 DWORD masks immediately following
            let rm = get_u32(data, 40);
            let gm = get_u32(data, 44);
            let bm = get_u32(data, 48);
            (rm, gm, bm, 0u32, BITMAPINFOHEADER_SIZE + 12)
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
        return Err(anyhow!("DIB pixel offset {pixel_offset} out of bounds"));
    }
    let pixels = &data[pixel_offset..];
    let w = width as usize;
    let h = height as usize;
    let mut rgba = vec![0u8; w * h * 4];

    match bpp {
        32 => {
            let row_stride = w * 4;
            if pixels.len() < row_stride * h {
                return Err(anyhow!("truncated 32bpp DIB pixel data"));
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

            // Legacy 32-bit BI_RGB DIBs (e.g. GDI screenshots) often leave the 4th byte as 0.
            // Only force opaque when EVERY pixel has alpha == 0 under BI_RGB (not BI_BITFIELDS with explicit alpha mask).
            if !any_non_zero_alpha && compression == BI_RGB {
                for chunk in rgba.chunks_exact_mut(4) {
                    chunk[3] = 255;
                }
            }
        }
        24 => {
            let row_stride = (w * 3).div_ceil(4) * 4;
            if pixels.len() < row_stride * h {
                return Err(anyhow!("truncated 24bpp DIB pixel data"));
            }
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = src_y * row_stride;
                let dst_row = y * w * 4;
                for x in 0..w {
                    let s = src_row + x * 3;
                    let d = dst_row + x * 4;
                    rgba[d] = pixels[s + 2]; // R
                    rgba[d + 1] = pixels[s + 1]; // G
                    rgba[d + 2] = pixels[s]; // B
                    rgba[d + 3] = 255; // A
                }
            }
        }
        other => {
            return Err(anyhow!("unsupported DIB bit depth: {other}"));
        }
    }

    Ok((width, height, rgba))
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

/// Decode PNG bytes into `(width, height, rgba8_pixels)`.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let img = image::load(Cursor::new(png_bytes), ImageFormat::Png)
        .context("failed to decode PNG")?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Ok((w, h, img.into_raw()))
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
