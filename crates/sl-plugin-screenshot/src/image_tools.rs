//! Pure-Rust multi-image collage & image split engines plus native Win32 HiDPI
//! rounded dark-slate tool windows (`spawn_collage_window`, `spawn_split_window`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};

use crate::capture::encode_rgba_to_format;
use crate::config::ExportFormat;
use crate::history::ScreenshotHistoryStore;

/// Layout strategy for [`stitch_collage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollageLayout {
    #[default]
    Vertical,
    Horizontal,
    Grid {
        columns: u32,
    },
}

/// Configuration options for [`stitch_collage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollageOptions {
    pub layout: CollageLayout,
    pub spacing: u32,
    pub padding: u32,
    pub bg_rgb: u32,
}

impl Default for CollageOptions {
    fn default() -> Self {
        Self {
            layout: CollageLayout::Vertical,
            spacing: 12,
            padding: 16,
            bg_rgb: 0x14171E,
        }
    }
}

/// Splitting strategy for [`split_image_rgba`] and [`split_and_save_to_dir`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitMode {
    Grid { rows: u32, cols: u32 },
    FixedHeight { chunk_height: u32 },
}

fn validate_rgba_buffer(rgba: &[u8], width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(anyhow!("image dimensions must be non-zero: {width}x{height}"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("image dimensions overflow: {width}x{height}"))?;
    if rgba.len() != expected {
        return Err(anyhow!(
            "invalid RGBA buffer length {} for {width}x{height} (expected {expected})",
            rgba.len()
        ));
    }
    Ok(())
}

fn blit_rgba(
    dst: &mut [u8],
    dst_w: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_x: u32,
    dst_y: u32,
) {
    let dw = dst_w as usize;
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dx = dst_x as usize;
    let dy = dst_y as usize;
    let row_bytes = sw * 4;
    for row in 0..sh {
        let src_off = row * row_bytes;
        let dst_off = ((dy + row) * dw + dx) * 4;
        dst[dst_off..dst_off + row_bytes].copy_from_slice(&src[src_off..src_off + row_bytes]);
    }
}

/// Stitch multiple `(width, height, rgba8)` images into a single RGBA8 collage canvas.
pub fn stitch_collage(
    images: &[(u32, u32, Vec<u8>)],
    opts: CollageOptions,
) -> Result<(u32, u32, Vec<u8>)> {
    if images.is_empty() {
        return Err(anyhow!("at least one image is required to build a collage"));
    }
    for (idx, (w, h, rgba)) in images.iter().enumerate() {
        validate_rgba_buffer(rgba, *w, *h)
            .with_context(|| format!("invalid collage input image at index {idx}"))?;
    }

    let pad = opts.padding;
    let spacing = opts.spacing;
    let n = images.len();

    let (canvas_w, canvas_h, placements): (u32, u32, Vec<(u32, u32)>) = match opts.layout {
        CollageLayout::Vertical => {
            let max_w = images.iter().map(|(w, _, _)| *w).max().unwrap_or(0);
            let mut sum_h = 0u32;
            for (_, h, _) in images {
                sum_h = sum_h
                    .checked_add(*h)
                    .ok_or_else(|| anyhow!("collage height overflow"))?;
            }
            let total_spacing = spacing
                .checked_mul((n - 1) as u32)
                .ok_or_else(|| anyhow!("collage spacing overflow"))?;
            let cw = max_w
                .checked_add(pad.saturating_mul(2))
                .ok_or_else(|| anyhow!("collage width overflow"))?;
            let ch = sum_h
                .checked_add(total_spacing)
                .and_then(|v| v.checked_add(pad.saturating_mul(2)))
                .ok_or_else(|| anyhow!("collage height overflow"))?;

            let mut positions = Vec::with_capacity(n);
            let mut cursor_y = pad;
            for &(w, h, _) in images {
                let x = pad + (max_w - w) / 2;
                positions.push((x, cursor_y));
                cursor_y = cursor_y.saturating_add(h).saturating_add(spacing);
            }
            (cw, ch, positions)
        }
        CollageLayout::Horizontal => {
            let max_h = images.iter().map(|(_, h, _)| *h).max().unwrap_or(0);
            let mut sum_w = 0u32;
            for (w, _, _) in images {
                sum_w = sum_w
                    .checked_add(*w)
                    .ok_or_else(|| anyhow!("collage width overflow"))?;
            }
            let total_spacing = spacing
                .checked_mul((n - 1) as u32)
                .ok_or_else(|| anyhow!("collage spacing overflow"))?;
            let cw = sum_w
                .checked_add(total_spacing)
                .and_then(|v| v.checked_add(pad.saturating_mul(2)))
                .ok_or_else(|| anyhow!("collage width overflow"))?;
            let ch = max_h
                .checked_add(pad.saturating_mul(2))
                .ok_or_else(|| anyhow!("collage height overflow"))?;

            let mut positions = Vec::with_capacity(n);
            let mut cursor_x = pad;
            for &(w, h, _) in images {
                let y = pad + (max_h - h) / 2;
                positions.push((cursor_x, y));
                cursor_x = cursor_x.saturating_add(w).saturating_add(spacing);
            }
            (cw, ch, positions)
        }
        CollageLayout::Grid { columns } => {
            let target_cols = if columns == 0 { 2 } else { columns as usize };
            let cols = target_cols.min(n).max(1);
            let rows = n.div_ceil(cols);

            let mut col_widths = vec![0u32; cols];
            let mut row_heights = vec![0u32; rows];
            for (idx, &(w, h, _)) in images.iter().enumerate() {
                let r = idx / cols;
                let c = idx % cols;
                col_widths[c] = col_widths[c].max(w);
                row_heights[r] = row_heights[r].max(h);
            }

            let mut sum_w = 0u32;
            for &cw_col in &col_widths {
                sum_w = sum_w
                    .checked_add(cw_col)
                    .ok_or_else(|| anyhow!("collage grid width overflow"))?;
            }
            let mut sum_h = 0u32;
            for &rh_row in &row_heights {
                sum_h = sum_h
                    .checked_add(rh_row)
                    .ok_or_else(|| anyhow!("collage grid height overflow"))?;
            }

            let spacing_x = spacing
                .checked_mul((cols - 1) as u32)
                .ok_or_else(|| anyhow!("collage grid spacing overflow"))?;
            let spacing_y = spacing
                .checked_mul((rows - 1) as u32)
                .ok_or_else(|| anyhow!("collage grid spacing overflow"))?;

            let cw = sum_w
                .checked_add(spacing_x)
                .and_then(|v| v.checked_add(pad.saturating_mul(2)))
                .ok_or_else(|| anyhow!("collage grid width overflow"))?;
            let ch = sum_h
                .checked_add(spacing_y)
                .and_then(|v| v.checked_add(pad.saturating_mul(2)))
                .ok_or_else(|| anyhow!("collage grid height overflow"))?;

            let mut col_x = vec![0u32; cols];
            let mut acc_x = pad;
            for c in 0..cols {
                col_x[c] = acc_x;
                acc_x = acc_x.saturating_add(col_widths[c]).saturating_add(spacing);
            }

            let mut row_y = vec![0u32; rows];
            let mut acc_y = pad;
            for r in 0..rows {
                row_y[r] = acc_y;
                acc_y = acc_y.saturating_add(row_heights[r]).saturating_add(spacing);
            }

            let mut positions = Vec::with_capacity(n);
            for (idx, &(w, h, _)) in images.iter().enumerate() {
                let r = idx / cols;
                let c = idx % cols;
                let x = col_x[c] + (col_widths[c] - w) / 2;
                let y = row_y[r] + (row_heights[r] - h) / 2;
                positions.push((x, y));
            }
            (cw, ch, positions)
        }
    };

    let total_bytes = (canvas_w as usize)
        .checked_mul(canvas_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow!("collage buffer size overflow"))?;

    let bg_r = ((opts.bg_rgb >> 16) & 0xFF) as u8;
    let bg_g = ((opts.bg_rgb >> 8) & 0xFF) as u8;
    let bg_b = (opts.bg_rgb & 0xFF) as u8;

    let mut canvas = vec![0u8; total_bytes];
    for px in canvas.chunks_exact_mut(4) {
        px[0] = bg_r;
        px[1] = bg_g;
        px[2] = bg_b;
        px[3] = 255;
    }

    for ((w, h, rgba), (px, py)) in images.iter().zip(placements.into_iter()) {
        blit_rgba(&mut canvas, canvas_w, rgba, *w, *h, px, py);
    }

    Ok((canvas_w, canvas_h, canvas))
}

/// Compute `(x_ranges, y_ranges)` tile intervals covering `[0..width)` × `[0..height)`
/// with zero lost pixels.
fn compute_split_ranges(
    width: u32,
    height: u32,
    mode: SplitMode,
) -> Result<(Vec<(u32, u32)>, Vec<(u32, u32)>)> {
    if width == 0 || height == 0 {
        return Err(anyhow!("image dimensions must be non-zero: {width}x{height}"));
    }
    match mode {
        SplitMode::Grid { rows, cols } => {
            if rows == 0 || cols == 0 {
                return Err(anyhow!("grid split rows and cols must be greater than 0"));
            }
            let eff_rows = rows.min(height);
            let eff_cols = cols.min(width);
            let base_w = width / eff_cols;
            let base_h = height / eff_rows;

            let mut x_ranges = Vec::with_capacity(eff_cols as usize);
            for c in 0..eff_cols {
                let x0 = c * base_w;
                let x1 = if c + 1 == eff_cols {
                    width
                } else {
                    (c + 1) * base_w
                };
                x_ranges.push((x0, x1));
            }

            let mut y_ranges = Vec::with_capacity(eff_rows as usize);
            for r in 0..eff_rows {
                let y0 = r * base_h;
                let y1 = if r + 1 == eff_rows {
                    height
                } else {
                    (r + 1) * base_h
                };
                y_ranges.push((y0, y1));
            }
            Ok((x_ranges, y_ranges))
        }
        SplitMode::FixedHeight { chunk_height } => {
            if chunk_height == 0 {
                return Err(anyhow!("chunk_height must be greater than 0"));
            }
            let x_ranges = vec![(0, width)];
            let mut y_ranges = Vec::new();
            let mut y = 0u32;
            while y < height {
                let y1 = y.saturating_add(chunk_height).min(height);
                y_ranges.push((y, y1));
                y = y1;
            }
            Ok((x_ranges, y_ranges))
        }
    }
}

/// Split an RGBA8 image into multiple tiles according to [`SplitMode`].
///
/// - [`SplitMode::Grid`]: divides evenly into `rows * cols` tiles (last row/col absorbs remainder).
/// - [`SplitMode::FixedHeight`]: slices vertically into strips of `chunk_height` (last strip absorbs remainder).
pub fn split_image_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    mode: SplitMode,
) -> Result<Vec<(u32, u32, Vec<u8>)>> {
    validate_rgba_buffer(rgba, width, height)?;
    let (x_ranges, y_ranges) = compute_split_ranges(width, height, mode)?;

    let src_w = width as usize;
    let mut tiles = Vec::with_capacity(x_ranges.len() * y_ranges.len());

    for &(y0, y1) in &y_ranges {
        let th = y1 - y0;
        for &(x0, x1) in &x_ranges {
            let tw = x1 - x0;
            let row_bytes = (tw as usize) * 4;
            let mut tile = vec![0u8; row_bytes * (th as usize)];
            for row in 0..(th as usize) {
                let src_off = (((y0 as usize) + row) * src_w + (x0 as usize)) * 4;
                let dst_off = row * row_bytes;
                tile[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&rgba[src_off..src_off + row_bytes]);
            }
            tiles.push((tw, th, tile));
        }
    }

    Ok(tiles)
}

/// Split an RGBA8 image and write all tiles into a timestamped `Split_{ms}` subfolder
/// inside `dir` as `part_01.{ext}`, `part_02.{ext}`, ... using [`encode_rgba_to_format`].
pub fn split_and_save_to_dir(
    rgba: &[u8],
    width: u32,
    height: u32,
    mode: SplitMode,
    dir: &Path,
    format: ExportFormat,
) -> Result<Vec<PathBuf>> {
    let tiles = split_image_rgba(rgba, width, height, mode)?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let out_dir = dir.join(format!("Split_{ms}"));
    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("failed to create split output dir {}", out_dir.display()))?;

    let ext = format.extension();
    let mut paths = Vec::with_capacity(tiles.len());
    for (idx, (tw, th, tile_rgba)) in tiles.iter().enumerate() {
        let encoded = encode_rgba_to_format(tile_rgba, *tw, *th, format)?;
        let path = out_dir.join(format!("part_{:02}.{ext}", idx + 1));
        std::fs::write(&path, &encoded)
            .with_context(|| format!("failed to write split tile {}", path.display()))?;
        paths.push(path);
    }

    Ok(paths)
}

/// Spawn a non-blocking native Win32 HiDPI rounded multi-image collage window on a dedicated thread.
pub fn spawn_collage_window(
    history: Arc<ScreenshotHistoryStore>,
    save_dir: PathBuf,
    format: ExportFormat,
) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::thread::Builder::new()
            .name("sl-image-collage".into())
            .spawn(move || {
                win_tools::run_collage_window(history, save_dir, format);
            });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (history, save_dir, format);
    }
}

/// Spawn a non-blocking native Win32 HiDPI rounded image split & grid-export window on a dedicated thread.
pub fn spawn_split_window(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    save_dir: PathBuf,
    format: ExportFormat,
) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::thread::Builder::new()
            .name("sl-image-split".into())
            .spawn(move || {
                win_tools::run_split_window(width, height, rgba, save_dir, format);
            });
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (width, height, rgba, save_dir, format);
    }
}

#[cfg(target_os = "windows")]
mod win_tools {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::Arc;

    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
        EndPaint, FF_SWISS, FW_BOLD, FW_MEDIUM, FW_NORMAL, FillRect, FrameRect, GetDC,
        GetDeviceCaps, HALFTONE, HDC, HFONT, HGDIOBJ, InvalidateRect, LOGPIXELSY, LineTo,
        MoveToEx, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SRCCOPY,
        SelectObject, SetBkMode, SetBrushOrgEx, SetStretchBltMode, SetTextColor, StretchDIBits,
        TRANSPARENT, UpdateWindow,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, VK_ESCAPE};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, GetMessageW, GetSystemMetrics, IDC_ARROW, IDC_HAND, LoadCursorW, MSG,
        PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SW_SHOWNORMAL,
        SendMessageW, SetCursor, ShowWindow, TranslateMessage, WM_DESTROY, WM_ERASEBKGND,
        WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_SIZE, WNDCLASSW,
        WS_EX_APPWINDOW, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    use super::{
        CollageLayout, CollageOptions, SplitMode, compute_split_ranges, split_and_save_to_dir,
        stitch_collage,
    };
    use crate::capture::{save_rgba_with_options, write_image_to_clipboard};
    use crate::config::ExportFormat;
    use crate::history::ScreenshotHistoryStore;

    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    const HTCAPTION: usize = 2;

    #[inline]
    const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }

    // Dark Slate theme matching `ocr_window_win.rs`
    const COL_BG: COLORREF = rgb(0x14, 0x17, 0x1E);
    const COL_HEADER: COLORREF = rgb(0x1A, 0x1F, 0x2B);
    const COL_PANEL: COLORREF = rgb(0x0F, 0x13, 0x1A);
    const COL_BORDER: COLORREF = rgb(0x26, 0x2D, 0x3D);
    const COL_PRIMARY: COLORREF = rgb(0x4F, 0x8C, 0xFF);
    const COL_PRIMARY_HOVER: COLORREF = rgb(0x63, 0x9B, 0xFF);
    const COL_CYAN: COLORREF = rgb(0x38, 0xBD, 0xF8);
    const COL_BTN_BG: COLORREF = rgb(0x23, 0x2A, 0x3A);
    const COL_BTN_HOVER: COLORREF = rgb(0x2E, 0x37, 0x4C);
    const COL_PILL_ACTIVE: COLORREF = rgb(0x2B, 0x3E, 0x63);
    const COL_ITEM_SELECTED: COLORREF = rgb(0x1D, 0x2A, 0x42);
    const COL_ITEM_HOVER: COLORREF = rgb(0x1E, 0x25, 0x34);
    const COL_CLOSE_HOVER: COLORREF = rgb(0x3B, 0x1D, 0x22);
    const COL_CLOSE_HOVER_BORDER: COLORREF = rgb(0x7F, 0x2D, 0x37);
    const COL_TEXT: COLORREF = rgb(0xF1, 0xF5, 0xF9);
    const COL_TEXT_MUTED: COLORREF = rgb(0x94, 0xA3, 0xB8);
    const COL_WHITE: COLORREF = rgb(0xFF, 0xFF, 0xFF);

    #[inline]
    fn sc(px: i32, scale: f32) -> i32 {
        (px as f32 * scale).round() as i32
    }

    fn detect_dpi_scale() -> f32 {
        unsafe {
            let hdc = GetDC(None);
            let dpi = if hdc.is_invalid() {
                96
            } else {
                let d = GetDeviceCaps(Some(hdc), LOGPIXELSY);
                let _ = ReleaseDC(None, hdc);
                d
            };
            (dpi as f32 / 96.0).clamp(1.0, 2.5)
        }
    }

    fn rgba_to_bgra_topdown(rgba: &[u8]) -> Vec<u8> {
        let mut bgra = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            bgra.push(px[2]);
            bgra.push(px[1]);
            bgra.push(px[0]);
            bgra.push(255);
        }
        bgra
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn point_in_rect(rc: RECT, x: i32, y: i32) -> bool {
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    }

    fn fit_image_rect(bounds: RECT, img_w: u32, img_h: u32, pad: i32) -> RECT {
        let avail_w = (bounds.right - bounds.left - pad * 2).max(16);
        let avail_h = (bounds.bottom - bounds.top - pad * 2).max(16);
        if img_w == 0 || img_h == 0 {
            return RECT {
                left: bounds.left + pad,
                top: bounds.top + pad,
                right: bounds.left + pad + avail_w,
                bottom: bounds.top + pad + avail_h,
            };
        }
        let scale_x = avail_w as f64 / img_w as f64;
        let scale_y = avail_h as f64 / img_h as f64;
        let scale = scale_x.min(scale_y);
        let dw = ((img_w as f64 * scale).round() as i32).clamp(1, avail_w);
        let dh = ((img_h as f64 * scale).round() as i32).clamp(1, avail_h);
        let ix = bounds.left + pad + (avail_w - dw) / 2;
        let iy = bounds.top + pad + (avail_h - dh) / 2;
        RECT {
            left: ix,
            top: iy,
            right: ix + dw,
            bottom: iy + dh,
        }
    }

    fn friendly_kind_label(kind: &str) -> &'static str {
        match kind.trim().to_ascii_lowercase().as_str() {
            "region" => "区域截图",
            "window" | "focused_window" => "窗口截图",
            "monitor" | "active_monitor" => "全屏截图",
            "scroll" | "long" => "滚动长图",
            "ocr" => "OCR 截图",
            "pin" => "贴图",
            "clipboard" | "edit_clipboard" => "剪贴板图片",
            "repeat" => "重复选区",
            _ => "历史截图",
        }
    }

    unsafe fn apply_win11_dark_rounded(hwnd: HWND) {
        unsafe {
            let dark_mode: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark_mode as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const _ as *const c_void,
                std::mem::size_of_val(&corner_pref) as u32,
            );
        }
    }

    unsafe fn create_ui_font(height: i32, weight: i32) -> HFONT {
        unsafe {
            CreateFontW(
                height,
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
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Microsoft YaHei UI"),
            )
        }
    }

    unsafe fn draw_round_box(hdc: HDC, rc: RECT, bg: COLORREF, border: COLORREF, radius: i32) {
        unsafe {
            let brush = CreateSolidBrush(bg);
            let pen = CreatePen(PS_SOLID, 1, border);
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_round_button(
        hdc: HDC,
        rc: RECT,
        bg: COLORREF,
        border: COLORREF,
        text: &str,
        text_color: COLORREF,
        font: HFONT,
        radius: i32,
    ) {
        unsafe {
            draw_round_box(hdc, rc, bg, border, radius);
            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, text_color);
            let mut text_rc = rc;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(
                hdc,
                &mut wide,
                &mut text_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            SelectObject(hdc, old_font);
        }
    }

    unsafe fn draw_colored_frame(hdc: HDC, rc: RECT, color: COLORREF, thickness: i32) {
        unsafe {
            let brush = CreateSolidBrush(color);
            for t in 0..thickness {
                let r = RECT {
                    left: rc.left + t,
                    top: rc.top + t,
                    right: (rc.right - t).max(rc.left + t + 1),
                    bottom: (rc.bottom - t).max(rc.top + t + 1),
                };
                FrameRect(hdc, &r, brush);
            }
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }

    unsafe fn draw_label(
        hdc: HDC,
        rc: RECT,
        text: &str,
        color: COLORREF,
        font: HFONT,
        align_center: bool,
    ) {
        unsafe {
            let old_font = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, color);
            let mut r = rc;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let flags = if align_center {
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
            } else {
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS
            };
            DrawTextW(hdc, &mut wide, &mut r, flags);
            SelectObject(hdc, old_font);
        }
    }

    unsafe fn blit_bgra_halftone(
        hdc: HDC,
        dst: RECT,
        img_w: u32,
        img_h: u32,
        bgra_topdown: &[u8],
    ) {
        if bgra_topdown.is_empty() || img_w == 0 || img_h == 0 {
            return;
        }
        let dst_w = (dst.right - dst.left).max(1);
        let dst_h = (dst.bottom - dst.top).max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img_w as i32,
                biHeight: -(img_h as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            SetStretchBltMode(hdc, HALFTONE);
            let _ = SetBrushOrgEx(hdc, 0, 0, None);
            StretchDIBits(
                hdc,
                dst.left,
                dst.top,
                dst_w,
                dst_h,
                0,
                0,
                img_w as i32,
                img_h as i32,
                Some(bgra_topdown.as_ptr() as *const c_void),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }

    unsafe fn draw_dashed_line(
        hdc: HDC,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: COLORREF,
        thickness: i32,
        dash_len: i32,
        gap_len: i32,
    ) {
        unsafe {
            let pen = CreatePen(PS_SOLID, thickness.max(1), color);
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let step = (dash_len + gap_len).max(2);
            if y0 == y1 {
                let mut x = x0.min(x1);
                let end = x0.max(x1);
                while x < end {
                    let seg_end = (x + dash_len).min(end);
                    let _ = MoveToEx(hdc, x, y0, None);
                    let _ = LineTo(hdc, seg_end, y0);
                    x += step;
                }
            } else if x0 == x1 {
                let mut y = y0.min(y1);
                let end = y0.max(y1);
                while y < end {
                    let seg_end = (y + dash_len).min(end);
                    let _ = MoveToEx(hdc, x0, y, None);
                    let _ = LineTo(hdc, x0, seg_end);
                    y += step;
                }
            }
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    // =========================================================================
    // 1. Multi-Image Collage Tool Window
    // =========================================================================

    const COLLAGE_WINDOW_CLASS: PCWSTR = w!("SuperLauncherCollageToolWindow");
    const COLLAGE_INIT_W: i32 = 980;
    const COLLAGE_INIT_H: i32 = 640;
    const COLLAGE_HEADER_H: i32 = 48;
    const COLLAGE_LEFT_W: i32 = 316;
    const COLLAGE_FOOTER_H: i32 = 54;

    struct CollageSourceItem {
        label: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        selected: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CollageHitZone {
        None,
        HeaderDrag,
        CloseButton,
        HistoryItem(usize),
        LayoutVertical,
        LayoutHorizontal,
        LayoutGrid2,
        Spacing0,
        Spacing12,
        Spacing24,
        CopyButton,
        SaveButton,
    }

    #[derive(Default)]
    struct CollageLayoutRects {
        client_w: i32,
        client_h: i32,
        left_w: i32,
        header: RECT,
        btn_close: RECT,
        left_panel: RECT,
        item_rects: Vec<RECT>,
        pill_vertical: RECT,
        pill_horizontal: RECT,
        pill_grid2: RECT,
        pill_sp0: RECT,
        pill_sp12: RECT,
        pill_sp24: RECT,
        preview_area: RECT,
        footer: RECT,
        btn_copy: RECT,
        btn_save: RECT,
    }

    struct CollageWindowState {
        dpi_scale: f32,
        items: Vec<CollageSourceItem>,
        options: CollageOptions,
        save_dir: PathBuf,
        format: ExportFormat,
        preview_w: u32,
        preview_h: u32,
        preview_rgba: Vec<u8>,
        preview_bgra: Vec<u8>,
        hovered: CollageHitZone,
        status_note: Option<String>,
        font_title: HFONT,
        font_ui: HFONT,
        font_small: HFONT,
        layout: CollageLayoutRects,
    }

    impl Drop for CollageWindowState {
        fn drop(&mut self) {
            unsafe {
                for f in [self.font_title, self.font_ui, self.font_small] {
                    if !f.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(f.0));
                    }
                }
            }
        }
    }

    thread_local! {
        static COLLAGE_STATE: RefCell<Option<CollageWindowState>> = const { RefCell::new(None) };
    }

    fn rebuild_collage_preview(st: &mut CollageWindowState) {
        let selected_imgs: Vec<(u32, u32, Vec<u8>)> = st
            .items
            .iter()
            .filter(|it| it.selected)
            .map(|it| (it.width, it.height, it.rgba.clone()))
            .collect();

        if selected_imgs.is_empty() {
            st.preview_w = 0;
            st.preview_h = 0;
            st.preview_rgba.clear();
            st.preview_bgra.clear();
            return;
        }

        match stitch_collage(&selected_imgs, st.options) {
            Ok((w, h, rgba)) => {
                st.preview_bgra = rgba_to_bgra_topdown(&rgba);
                st.preview_rgba = rgba;
                st.preview_w = w;
                st.preview_h = h;
            }
            Err(err) => {
                log::warn!("Collage stitch failed: {err}");
                st.preview_w = 0;
                st.preview_h = 0;
                st.preview_rgba.clear();
                st.preview_bgra.clear();
                st.status_note = Some("拼图生成失败".into());
            }
        }
    }

    fn compute_collage_layout(
        client_w: i32,
        client_h: i32,
        item_count: usize,
        dpi_scale: f32,
    ) -> CollageLayoutRects {
        let s = dpi_scale;
        let cw = client_w.max(sc(640, s));
        let ch = client_h.max(sc(420, s));
        let hdr_h = sc(COLLAGE_HEADER_H, s);
        let footer_h = sc(COLLAGE_FOOTER_H, s);
        let left_w = sc(COLLAGE_LEFT_W, s).min((cw - sc(320, s)).max(sc(240, s)));

        let header = RECT {
            left: 0,
            top: 0,
            right: cw,
            bottom: hdr_h,
        };
        let close_sz = sc(28, s);
        let close_y = (hdr_h - close_sz) / 2;
        let btn_close = RECT {
            left: cw - sc(10, s) - close_sz,
            top: close_y,
            right: cw - sc(10, s),
            bottom: close_y + close_sz,
        };

        let left_panel = RECT {
            left: 0,
            top: hdr_h,
            right: left_w,
            bottom: ch,
        };

        let pad_x = sc(14, s);
        let row_h = sc(34, s);
        let row_gap = sc(6, s);
        let list_top = hdr_h + sc(38, s);
        let mut item_rects = Vec::with_capacity(item_count);
        for i in 0..item_count {
            let top = list_top + (i as i32) * (row_h + row_gap);
            item_rects.push(RECT {
                left: pad_x,
                top,
                right: left_w - pad_x,
                bottom: top + row_h,
            });
        }

        // Bottom controls inside left panel: Layout pills + Spacing pills
        let pill_h = sc(30, s);
        let pill_gap = sc(8, s);
        let inner_w = left_w - pad_x * 2;
        let pill_w = (inner_w - pill_gap * 2) / 3;

        let sp_y = ch - sc(16, s) - pill_h;
        let pill_sp0 = RECT {
            left: pad_x,
            top: sp_y,
            right: pad_x + pill_w,
            bottom: sp_y + pill_h,
        };
        let pill_sp12 = RECT {
            left: pill_sp0.right + pill_gap,
            top: sp_y,
            right: pill_sp0.right + pill_gap + pill_w,
            bottom: sp_y + pill_h,
        };
        let pill_sp24 = RECT {
            left: pill_sp12.right + pill_gap,
            top: sp_y,
            right: left_w - pad_x,
            bottom: sp_y + pill_h,
        };

        let lay_y = sp_y - sc(30, s) - pill_h;
        let pill_vertical = RECT {
            left: pad_x,
            top: lay_y,
            right: pad_x + pill_w,
            bottom: lay_y + pill_h,
        };
        let pill_horizontal = RECT {
            left: pill_vertical.right + pill_gap,
            top: lay_y,
            right: pill_vertical.right + pill_gap + pill_w,
            bottom: lay_y + pill_h,
        };
        let pill_grid2 = RECT {
            left: pill_horizontal.right + pill_gap,
            top: lay_y,
            right: left_w - pad_x,
            bottom: lay_y + pill_h,
        };

        let rx = left_w + 1;
        let footer = RECT {
            left: rx,
            top: ch - footer_h,
            right: cw,
            bottom: ch,
        };
        let preview_area = RECT {
            left: rx,
            top: hdr_h,
            right: cw,
            bottom: footer.top,
        };

        let fbtn_h = sc(34, s);
        let fbtn_y = footer.top + (footer_h - fbtn_h) / 2;
        let save_w = sc(96, s);
        let copy_w = sc(96, s);
        let btn_save = RECT {
            left: cw - sc(16, s) - save_w,
            top: fbtn_y,
            right: cw - sc(16, s),
            bottom: fbtn_y + fbtn_h,
        };
        let btn_copy = RECT {
            left: btn_save.left - sc(10, s) - copy_w,
            top: fbtn_y,
            right: btn_save.left - sc(10, s),
            bottom: fbtn_y + fbtn_h,
        };

        CollageLayoutRects {
            client_w: cw,
            client_h: ch,
            left_w,
            header,
            btn_close,
            left_panel,
            item_rects,
            pill_vertical,
            pill_horizontal,
            pill_grid2,
            pill_sp0,
            pill_sp12,
            pill_sp24,
            preview_area,
            footer,
            btn_copy,
            btn_save,
        }
    }

    fn collage_hit_test(layout: &CollageLayoutRects, x: i32, y: i32) -> CollageHitZone {
        if point_in_rect(layout.btn_close, x, y) {
            return CollageHitZone::CloseButton;
        }
        if point_in_rect(layout.header, x, y) {
            return CollageHitZone::HeaderDrag;
        }
        if point_in_rect(layout.btn_save, x, y) {
            return CollageHitZone::SaveButton;
        }
        if point_in_rect(layout.btn_copy, x, y) {
            return CollageHitZone::CopyButton;
        }
        if point_in_rect(layout.pill_vertical, x, y) {
            return CollageHitZone::LayoutVertical;
        }
        if point_in_rect(layout.pill_horizontal, x, y) {
            return CollageHitZone::LayoutHorizontal;
        }
        if point_in_rect(layout.pill_grid2, x, y) {
            return CollageHitZone::LayoutGrid2;
        }
        if point_in_rect(layout.pill_sp0, x, y) {
            return CollageHitZone::Spacing0;
        }
        if point_in_rect(layout.pill_sp12, x, y) {
            return CollageHitZone::Spacing12;
        }
        if point_in_rect(layout.pill_sp24, x, y) {
            return CollageHitZone::Spacing24;
        }
        for (idx, &rc) in layout.item_rects.iter().enumerate() {
            if point_in_rect(rc, x, y) {
                return CollageHitZone::HistoryItem(idx);
            }
        }
        CollageHitZone::None
    }

    pub fn run_collage_window(
        history: Arc<ScreenshotHistoryStore>,
        save_dir: PathBuf,
        format: ExportFormat,
    ) {
        let entries = history.list_recent(8);
        let mut items = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Ok((w, h, rgba)) = history.load_rgba(&entry.id) {
                let selected = items.len() < 2;
                let label = format!("{} {}×{}", friendly_kind_label(&entry.kind), w, h);
                items.push(CollageSourceItem {
                    label,
                    width: w,
                    height: h,
                    rgba,
                    selected,
                });
            }
        }

        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(collage_wnd_proc),
                hInstance: hinst.into(),
                hCursor: cursor,
                lpszClassName: COLLAGE_WINDOW_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let dpi_scale = detect_dpi_scale();
            let sw = GetSystemMetrics(SM_CXSCREEN).max(640);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(480);
            let init_w = sc(COLLAGE_INIT_W, dpi_scale).min((sw as f32 * 0.9) as i32);
            let init_h = sc(COLLAGE_INIT_H, dpi_scale).min((sh as f32 * 0.9) as i32);
            let x = (sw - init_w) / 2;
            let y = (sh - init_h) / 2;

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_APPWINDOW,
                COLLAGE_WINDOW_CLASS,
                w!("SuperLauncher · 多图拼接工具"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                init_w,
                init_h,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                return;
            };

            apply_win11_dark_rounded(hwnd);

            let mut client_rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut client_rc);
            let layout = compute_collage_layout(
                client_rc.right - client_rc.left,
                client_rc.bottom - client_rc.top,
                items.len(),
                dpi_scale,
            );

            let font_title = create_ui_font(-sc(16, dpi_scale), FW_BOLD.0 as i32);
            let font_ui = create_ui_font(-sc(13, dpi_scale), FW_MEDIUM.0 as i32);
            let font_small = create_ui_font(-sc(12, dpi_scale), FW_NORMAL.0 as i32);

            let mut state = CollageWindowState {
                dpi_scale,
                items,
                options: CollageOptions::default(),
                save_dir,
                format,
                preview_w: 0,
                preview_h: 0,
                preview_rgba: Vec::new(),
                preview_bgra: Vec::new(),
                hovered: CollageHitZone::None,
                status_note: None,
                font_title,
                font_ui,
                font_small,
                layout,
            };
            rebuild_collage_preview(&mut state);

            COLLAGE_STATE.with(|cell| {
                *cell.borrow_mut() = Some(state);
            });

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                    let _ = DestroyWindow(hwnd);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            COLLAGE_STATE.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    fn paint_collage_window(hdc_screen: HDC) {
        COLLAGE_STATE.with(|cell| {
            let borrow = cell.borrow();
            let Some(st) = borrow.as_ref() else {
                return;
            };
            let cw = st.layout.client_w.max(1);
            let ch = st.layout.client_h.max(1);
            let s = st.dpi_scale;
            let hdr_h = st.layout.header.bottom;
            let radius = sc(8, s);
            let close_radius = sc(6, s);

            unsafe {
                let mem_dc = CreateCompatibleDC(Some(hdc_screen));
                let mem_bmp = CreateCompatibleBitmap(hdc_screen, cw, ch);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

                let full_rc = RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                };
                let bg_brush = CreateSolidBrush(COL_BG);
                FillRect(mem_dc, &full_rc, bg_brush);
                let _ = DeleteObject(HGDIOBJ(bg_brush.0));

                // Header
                let hdr_brush = CreateSolidBrush(COL_HEADER);
                FillRect(mem_dc, &st.layout.header, hdr_brush);
                let _ = DeleteObject(HGDIOBJ(hdr_brush.0));

                let title_rc = RECT {
                    left: sc(16, s),
                    top: 0,
                    right: sc(260, s),
                    bottom: hdr_h,
                };
                draw_label(
                    mem_dc,
                    title_rc,
                    "多图拼接工具",
                    COL_TEXT,
                    st.font_title,
                    false,
                );

                let sel_count = st.items.iter().filter(|it| it.selected).count();
                let badge_rc = RECT {
                    left: sc(142, s),
                    top: sc(11, s),
                    right: sc(276, s),
                    bottom: hdr_h - sc(11, s),
                };
                draw_round_button(
                    mem_dc,
                    badge_rc,
                    COL_BTN_BG,
                    COL_BORDER,
                    &format!("已选 {sel_count} / {} 张", st.items.len()),
                    COL_TEXT_MUTED,
                    st.font_small,
                    radius,
                );

                let (close_bg, close_border, close_fg) =
                    if st.hovered == CollageHitZone::CloseButton {
                        (COL_CLOSE_HOVER, COL_CLOSE_HOVER_BORDER, COL_WHITE)
                    } else {
                        (COL_HEADER, COL_HEADER, COL_TEXT_MUTED)
                    };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_close,
                    close_bg,
                    close_border,
                    "×",
                    close_fg,
                    st.font_title,
                    close_radius,
                );

                // Left panel
                let panel_brush = CreateSolidBrush(COL_PANEL);
                FillRect(mem_dc, &st.layout.left_panel, panel_brush);
                let _ = DeleteObject(HGDIOBJ(panel_brush.0));

                let list_hdr_rc = RECT {
                    left: sc(14, s),
                    top: hdr_h + sc(10, s),
                    right: st.layout.left_w - sc(14, s),
                    bottom: hdr_h + sc(32, s),
                };
                draw_label(
                    mem_dc,
                    list_hdr_rc,
                    "最近历史截图（点击勾选）",
                    COL_TEXT_MUTED,
                    st.font_small,
                    false,
                );

                if st.items.is_empty() {
                    let empty_rc = RECT {
                        left: sc(14, s),
                        top: hdr_h + sc(56, s),
                        right: st.layout.left_w - sc(14, s),
                        bottom: hdr_h + sc(90, s),
                    };
                    draw_label(
                        mem_dc,
                        empty_rc,
                        "暂无历史截图记录",
                        COL_TEXT_MUTED,
                        st.font_ui,
                        true,
                    );
                } else {
                    for (idx, (item, &rc)) in
                        st.items.iter().zip(st.layout.item_rects.iter()).enumerate()
                    {
                        let is_hovered = st.hovered == CollageHitZone::HistoryItem(idx);
                        let (bg, border, fg) = if item.selected {
                            (COL_ITEM_SELECTED, COL_PRIMARY, COL_TEXT)
                        } else if is_hovered {
                            (COL_ITEM_HOVER, COL_BORDER, COL_TEXT)
                        } else {
                            (COL_BG, COL_BORDER, COL_TEXT_MUTED)
                        };
                        draw_round_box(mem_dc, rc, bg, border, sc(7, s));
                        let prefix = if item.selected { "[✓] " } else { "[ ] " };
                        let text = format!("{prefix}{}", item.label);
                        let text_rc = RECT {
                            left: rc.left + sc(10, s),
                            top: rc.top,
                            right: rc.right - sc(10, s),
                            bottom: rc.bottom,
                        };
                        draw_label(mem_dc, text_rc, &text, fg, st.font_small, false);
                    }
                }

                // Layout pills section
                let lay_lbl_rc = RECT {
                    left: sc(14, s),
                    top: st.layout.pill_vertical.top - sc(22, s),
                    right: st.layout.left_w - sc(14, s),
                    bottom: st.layout.pill_vertical.top - sc(4, s),
                };
                draw_label(
                    mem_dc,
                    lay_lbl_rc,
                    "拼接布局",
                    COL_TEXT_MUTED,
                    st.font_small,
                    false,
                );

                let layout_pills = [
                    (
                        st.layout.pill_vertical,
                        "竖向拼接",
                        st.options.layout == CollageLayout::Vertical,
                        CollageHitZone::LayoutVertical,
                    ),
                    (
                        st.layout.pill_horizontal,
                        "横向拼接",
                        st.options.layout == CollageLayout::Horizontal,
                        CollageHitZone::LayoutHorizontal,
                    ),
                    (
                        st.layout.pill_grid2,
                        "2列网格",
                        matches!(st.options.layout, CollageLayout::Grid { columns: 2 }),
                        CollageHitZone::LayoutGrid2,
                    ),
                ];
                for (rc, text, active, zone) in layout_pills {
                    let (bg, border, fg) = if active {
                        (COL_PILL_ACTIVE, COL_PRIMARY, COL_WHITE)
                    } else if st.hovered == zone {
                        (COL_BTN_HOVER, COL_BORDER, COL_TEXT)
                    } else {
                        (COL_BTN_BG, COL_BORDER, COL_TEXT_MUTED)
                    };
                    draw_round_button(mem_dc, rc, bg, border, text, fg, st.font_small, radius);
                }

                // Spacing pills section
                let sp_lbl_rc = RECT {
                    left: sc(14, s),
                    top: st.layout.pill_sp0.top - sc(22, s),
                    right: st.layout.left_w - sc(14, s),
                    bottom: st.layout.pill_sp0.top - sc(4, s),
                };
                draw_label(
                    mem_dc,
                    sp_lbl_rc,
                    "图片间距",
                    COL_TEXT_MUTED,
                    st.font_small,
                    false,
                );

                let spacing_pills = [
                    (
                        st.layout.pill_sp0,
                        "0px",
                        st.options.spacing == 0,
                        CollageHitZone::Spacing0,
                    ),
                    (
                        st.layout.pill_sp12,
                        "12px",
                        st.options.spacing == 12,
                        CollageHitZone::Spacing12,
                    ),
                    (
                        st.layout.pill_sp24,
                        "24px",
                        st.options.spacing == 24,
                        CollageHitZone::Spacing24,
                    ),
                ];
                for (rc, text, active, zone) in spacing_pills {
                    let (bg, border, fg) = if active {
                        (COL_PILL_ACTIVE, COL_PRIMARY, COL_WHITE)
                    } else if st.hovered == zone {
                        (COL_BTN_HOVER, COL_BORDER, COL_TEXT)
                    } else {
                        (COL_BTN_BG, COL_BORDER, COL_TEXT_MUTED)
                    };
                    draw_round_button(mem_dc, rc, bg, border, text, fg, st.font_small, radius);
                }

                // Right panel live collage preview
                if !st.preview_bgra.is_empty() && st.preview_w > 0 && st.preview_h > 0 {
                    let img_rc = fit_image_rect(
                        st.layout.preview_area,
                        st.preview_w,
                        st.preview_h,
                        sc(18, s),
                    );
                    blit_bgra_halftone(
                        mem_dc,
                        img_rc,
                        st.preview_w,
                        st.preview_h,
                        &st.preview_bgra,
                    );
                    draw_colored_frame(mem_dc, img_rc, COL_BORDER, 1);
                } else {
                    draw_label(
                        mem_dc,
                        st.layout.preview_area,
                        "请在左侧勾选至少 1 张截图以预览拼图",
                        COL_TEXT_MUTED,
                        st.font_ui,
                        true,
                    );
                }

                // Footer bar
                let dim_text = if st.preview_w > 0 && st.preview_h > 0 {
                    match &st.status_note {
                        Some(note) => format!("{} × {} px  |  {note}", st.preview_w, st.preview_h),
                        None => format!("总尺寸 {} × {} px", st.preview_w, st.preview_h),
                    }
                } else {
                    st.status_note
                        .clone()
                        .unwrap_or_else(|| "未选择图片".into())
                };
                let info_rc = RECT {
                    left: st.layout.footer.left + sc(16, s),
                    top: st.layout.footer.top,
                    right: (st.layout.btn_copy.left - sc(10, s))
                        .max(st.layout.footer.left + sc(40, s)),
                    bottom: st.layout.footer.bottom,
                };
                draw_label(mem_dc, info_rc, &dim_text, COL_TEXT_MUTED, st.font_small, false);

                let copy_bg = if st.hovered == CollageHitZone::CopyButton {
                    COL_BTN_HOVER
                } else {
                    COL_BTN_BG
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_copy,
                    copy_bg,
                    COL_BORDER,
                    "复制拼图",
                    COL_TEXT,
                    st.font_ui,
                    radius,
                );

                let save_bg = if st.hovered == CollageHitZone::SaveButton {
                    COL_PRIMARY_HOVER
                } else {
                    COL_PRIMARY
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_save,
                    save_bg,
                    COL_PRIMARY,
                    "保存拼图",
                    COL_WHITE,
                    st.font_ui,
                    radius,
                );

                // Dividers & outer 1px border
                let div_pen = CreatePen(PS_SOLID, 1, COL_BORDER);
                let old_pen = SelectObject(mem_dc, HGDIOBJ(div_pen.0));
                let _ = MoveToEx(mem_dc, 0, hdr_h, None);
                let _ = LineTo(mem_dc, cw, hdr_h);
                let _ = MoveToEx(mem_dc, st.layout.left_w, hdr_h, None);
                let _ = LineTo(mem_dc, st.layout.left_w, ch);
                let _ = MoveToEx(mem_dc, st.layout.left_w, st.layout.footer.top, None);
                let _ = LineTo(mem_dc, cw, st.layout.footer.top);
                SelectObject(mem_dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(div_pen.0));

                draw_colored_frame(mem_dc, full_rc, COL_BORDER, 1);

                let _ = BitBlt(hdc_screen, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                let _ = DeleteDC(mem_dc);
            }
        });
    }

    unsafe extern "system" fn collage_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),

            WM_SIZE => {
                let cw = (lparam.0 & 0xFFFF) as i16 as i32;
                let ch = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                COLLAGE_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.layout = compute_collage_layout(cw, ch, st.items.len(), st.dpi_scale);
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }

            WM_SETCURSOR => {
                let hit_client = (lparam.0 & 0xFFFF) as u32 == 1;
                if hit_client {
                    let hovered = COLLAGE_STATE.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .map(|st| st.hovered)
                            .unwrap_or(CollageHitZone::None)
                    });
                    let cursor_id = match hovered {
                        CollageHitZone::HeaderDrag | CollageHitZone::None => IDC_ARROW,
                        _ => IDC_HAND,
                    };
                    unsafe {
                        if let Ok(cur) = LoadCursorW(None, cursor_id) {
                            SetCursor(Some(cur));
                            return LRESULT(1);
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_MOUSEMOVE => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let changed = COLLAGE_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return false;
                    };
                    let new_hover = collage_hit_test(&st.layout, mx, my);
                    if new_hover != st.hovered {
                        st.hovered = new_hover;
                        return true;
                    }
                    false
                });
                if changed {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONDOWN => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut should_close = false;
                let mut start_drag = false;
                let mut repaint = false;

                COLLAGE_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    match collage_hit_test(&st.layout, mx, my) {
                        CollageHitZone::CloseButton => should_close = true,
                        CollageHitZone::HeaderDrag => start_drag = true,
                        CollageHitZone::HistoryItem(idx) => {
                            if let Some(item) = st.items.get_mut(idx) {
                                item.selected = !item.selected;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::LayoutVertical => {
                            if st.options.layout != CollageLayout::Vertical {
                                st.options.layout = CollageLayout::Vertical;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::LayoutHorizontal => {
                            if st.options.layout != CollageLayout::Horizontal {
                                st.options.layout = CollageLayout::Horizontal;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::LayoutGrid2 => {
                            let target = CollageLayout::Grid { columns: 2 };
                            if st.options.layout != target {
                                st.options.layout = target;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::Spacing0 => {
                            if st.options.spacing != 0 {
                                st.options.spacing = 0;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::Spacing12 => {
                            if st.options.spacing != 12 {
                                st.options.spacing = 12;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::Spacing24 => {
                            if st.options.spacing != 24 {
                                st.options.spacing = 24;
                                st.status_note = None;
                                rebuild_collage_preview(st);
                                repaint = true;
                            }
                        }
                        CollageHitZone::CopyButton => {
                            if !st.preview_rgba.is_empty() && st.preview_w > 0 && st.preview_h > 0 {
                                match write_image_to_clipboard(
                                    &st.preview_rgba,
                                    st.preview_w,
                                    st.preview_h,
                                ) {
                                    Ok(()) => st.status_note = Some("已复制拼图到剪贴板".into()),
                                    Err(err) => {
                                        log::warn!("Failed to copy collage: {err}");
                                        st.status_note = Some("复制失败".into());
                                    }
                                }
                                repaint = true;
                            }
                        }
                        CollageHitZone::SaveButton => {
                            if !st.preview_rgba.is_empty() && st.preview_w > 0 && st.preview_h > 0 {
                                match save_rgba_with_options(
                                    &st.preview_rgba,
                                    st.preview_w,
                                    st.preview_h,
                                    &st.save_dir,
                                    st.format,
                                    "Collage_{YYYYMMDD}_{HHmmss}",
                                ) {
                                    Ok(path) => {
                                        let fname = path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("拼图");
                                        st.status_note = Some(format!("已保存: {fname}"));
                                    }
                                    Err(err) => {
                                        log::warn!("Failed to save collage: {err}");
                                        st.status_note = Some("保存失败".into());
                                    }
                                }
                                repaint = true;
                            }
                        }
                        CollageHitZone::None => {}
                    }
                });

                if should_close {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                } else if start_drag {
                    unsafe {
                        let _ = ReleaseCapture();
                        let _ = SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            Some(WPARAM(HTCAPTION)),
                            Some(LPARAM(0)),
                        );
                    }
                } else if repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                paint_collage_window(hdc);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }

            WM_DESTROY => {
                COLLAGE_STATE.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }

            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // =========================================================================
    // 2. Image Split & Grid Export Tool Window
    // =========================================================================

    const SPLIT_WINDOW_CLASS: PCWSTR = w!("SuperLauncherSplitToolWindow");
    const SPLIT_INIT_W: i32 = 900;
    const SPLIT_INIT_H: i32 = 640;
    const SPLIT_HEADER_H: i32 = 48;
    const SPLIT_PRESET_BAR_H: i32 = 50;
    const SPLIT_FOOTER_H: i32 = 54;

    const SPLIT_PRESETS: [(&str, SplitMode); 4] = [
        ("3×3 九宫格", SplitMode::Grid { rows: 3, cols: 3 }),
        ("2×2 四宫格", SplitMode::Grid { rows: 2, cols: 2 }),
        ("竖向 3 等分", SplitMode::Grid { rows: 3, cols: 1 }),
        ("按 1000px 切分", SplitMode::FixedHeight { chunk_height: 1000 }),
    ];

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SplitHitZone {
        None,
        HeaderDrag,
        CloseButton,
        Preset(usize),
        ExportButton,
    }

    #[derive(Default)]
    struct SplitLayoutRects {
        client_w: i32,
        client_h: i32,
        header: RECT,
        btn_close: RECT,
        preset_bar: RECT,
        preset_pills: [RECT; 4],
        preview_area: RECT,
        footer: RECT,
        btn_export: RECT,
    }

    struct SplitWindowState {
        dpi_scale: f32,
        img_width: u32,
        img_height: u32,
        rgba: Vec<u8>,
        bgra_topdown: Vec<u8>,
        save_dir: PathBuf,
        format: ExportFormat,
        preset_idx: usize,
        hovered: SplitHitZone,
        status_note: Option<String>,
        font_title: HFONT,
        font_ui: HFONT,
        font_small: HFONT,
        layout: SplitLayoutRects,
    }

    impl Drop for SplitWindowState {
        fn drop(&mut self) {
            unsafe {
                for f in [self.font_title, self.font_ui, self.font_small] {
                    if !f.is_invalid() {
                        let _ = DeleteObject(HGDIOBJ(f.0));
                    }
                }
            }
        }
    }

    thread_local! {
        static SPLIT_STATE: RefCell<Option<SplitWindowState>> = const { RefCell::new(None) };
    }

    fn compute_split_layout(client_w: i32, client_h: i32, dpi_scale: f32) -> SplitLayoutRects {
        let s = dpi_scale;
        let cw = client_w.max(sc(560, s));
        let ch = client_h.max(sc(400, s));
        let hdr_h = sc(SPLIT_HEADER_H, s);
        let preset_h = sc(SPLIT_PRESET_BAR_H, s);
        let footer_h = sc(SPLIT_FOOTER_H, s);

        let header = RECT {
            left: 0,
            top: 0,
            right: cw,
            bottom: hdr_h,
        };
        let close_sz = sc(28, s);
        let close_y = (hdr_h - close_sz) / 2;
        let btn_close = RECT {
            left: cw - sc(10, s) - close_sz,
            top: close_y,
            right: cw - sc(10, s),
            bottom: close_y + close_sz,
        };

        let preset_bar = RECT {
            left: 0,
            top: hdr_h,
            right: cw,
            bottom: hdr_h + preset_h,
        };

        let pill_h = sc(30, s);
        let pill_y = preset_bar.top + (preset_h - pill_h) / 2;
        let pill_widths = [sc(108, s), sc(108, s), sc(108, s), sc(126, s)];
        let pill_gap = sc(10, s);
        let mut cursor_x = sc(16, s);
        let mut preset_pills = [RECT::default(); 4];
        for (i, &pw) in pill_widths.iter().enumerate() {
            preset_pills[i] = RECT {
                left: cursor_x,
                top: pill_y,
                right: cursor_x + pw,
                bottom: pill_y + pill_h,
            };
            cursor_x += pw + pill_gap;
        }

        let footer = RECT {
            left: 0,
            top: ch - footer_h,
            right: cw,
            bottom: ch,
        };
        let preview_area = RECT {
            left: 0,
            top: preset_bar.bottom,
            right: cw,
            bottom: footer.top,
        };

        let export_w = sc(126, s);
        let export_h = sc(34, s);
        let export_y = footer.top + (footer_h - export_h) / 2;
        let btn_export = RECT {
            left: cw - sc(16, s) - export_w,
            top: export_y,
            right: cw - sc(16, s),
            bottom: export_y + export_h,
        };

        SplitLayoutRects {
            client_w: cw,
            client_h: ch,
            header,
            btn_close,
            preset_bar,
            preset_pills,
            preview_area,
            footer,
            btn_export,
        }
    }

    fn split_hit_test(layout: &SplitLayoutRects, x: i32, y: i32) -> SplitHitZone {
        if point_in_rect(layout.btn_close, x, y) {
            return SplitHitZone::CloseButton;
        }
        if point_in_rect(layout.header, x, y) {
            return SplitHitZone::HeaderDrag;
        }
        if point_in_rect(layout.btn_export, x, y) {
            return SplitHitZone::ExportButton;
        }
        for (idx, &rc) in layout.preset_pills.iter().enumerate() {
            if point_in_rect(rc, x, y) {
                return SplitHitZone::Preset(idx);
            }
        }
        SplitHitZone::None
    }

    pub fn run_split_window(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        save_dir: PathBuf,
        format: ExportFormat,
    ) {
        let bgra_topdown = if width > 0
            && height > 0
            && rgba.len() == (width as usize).saturating_mul(height as usize).saturating_mul(4)
        {
            rgba_to_bgra_topdown(&rgba)
        } else {
            Vec::new()
        };

        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(split_wnd_proc),
                hInstance: hinst.into(),
                hCursor: cursor,
                lpszClassName: SPLIT_WINDOW_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let dpi_scale = detect_dpi_scale();
            let sw = GetSystemMetrics(SM_CXSCREEN).max(640);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(480);
            let init_w = sc(SPLIT_INIT_W, dpi_scale).min((sw as f32 * 0.9) as i32);
            let init_h = sc(SPLIT_INIT_H, dpi_scale).min((sh as f32 * 0.9) as i32);
            let x = (sw - init_w) / 2;
            let y = (sh - init_h) / 2;

            let Ok(hwnd) = CreateWindowExW(
                WS_EX_APPWINDOW,
                SPLIT_WINDOW_CLASS,
                w!("SuperLauncher · 长图切分与九宫格导出"),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                init_w,
                init_h,
                None,
                None,
                Some(hinst.into()),
                None,
            ) else {
                return;
            };

            apply_win11_dark_rounded(hwnd);

            let mut client_rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut client_rc);
            let layout = compute_split_layout(
                client_rc.right - client_rc.left,
                client_rc.bottom - client_rc.top,
                dpi_scale,
            );

            let font_title = create_ui_font(-sc(16, dpi_scale), FW_BOLD.0 as i32);
            let font_ui = create_ui_font(-sc(13, dpi_scale), FW_MEDIUM.0 as i32);
            let font_small = create_ui_font(-sc(12, dpi_scale), FW_NORMAL.0 as i32);

            SPLIT_STATE.with(|cell| {
                *cell.borrow_mut() = Some(SplitWindowState {
                    dpi_scale,
                    img_width: width,
                    img_height: height,
                    rgba,
                    bgra_topdown,
                    save_dir,
                    format,
                    preset_idx: 0,
                    hovered: SplitHitZone::None,
                    status_note: None,
                    font_title,
                    font_ui,
                    font_small,
                    layout,
                });
            });

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize {
                    let _ = DestroyWindow(hwnd);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            SPLIT_STATE.with(|cell| {
                *cell.borrow_mut() = None;
            });
        }
    }

    fn paint_split_window(hdc_screen: HDC) {
        SPLIT_STATE.with(|cell| {
            let borrow = cell.borrow();
            let Some(st) = borrow.as_ref() else {
                return;
            };
            let cw = st.layout.client_w.max(1);
            let ch = st.layout.client_h.max(1);
            let s = st.dpi_scale;
            let hdr_h = st.layout.header.bottom;
            let radius = sc(8, s);
            let close_radius = sc(6, s);
            let active_mode = SPLIT_PRESETS[st.preset_idx].1;
            let ranges = compute_split_ranges(st.img_width, st.img_height, active_mode).ok();
            let tile_count = ranges
                .as_ref()
                .map(|(xr, yr)| xr.len() * yr.len())
                .unwrap_or(0);

            unsafe {
                let mem_dc = CreateCompatibleDC(Some(hdc_screen));
                let mem_bmp = CreateCompatibleBitmap(hdc_screen, cw, ch);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

                let full_rc = RECT {
                    left: 0,
                    top: 0,
                    right: cw,
                    bottom: ch,
                };
                let bg_brush = CreateSolidBrush(COL_BG);
                FillRect(mem_dc, &full_rc, bg_brush);
                let _ = DeleteObject(HGDIOBJ(bg_brush.0));

                // Header
                let hdr_brush = CreateSolidBrush(COL_HEADER);
                FillRect(mem_dc, &st.layout.header, hdr_brush);
                let _ = DeleteObject(HGDIOBJ(hdr_brush.0));

                let title_rc = RECT {
                    left: sc(16, s),
                    top: 0,
                    right: sc(240, s),
                    bottom: hdr_h,
                };
                draw_label(
                    mem_dc,
                    title_rc,
                    "图像切分与九宫格导出",
                    COL_TEXT,
                    st.font_title,
                    false,
                );

                let dim_badge_rc = RECT {
                    left: sc(208, s),
                    top: sc(11, s),
                    right: sc(332, s),
                    bottom: hdr_h - sc(11, s),
                };
                draw_round_button(
                    mem_dc,
                    dim_badge_rc,
                    COL_BTN_BG,
                    COL_BORDER,
                    &format!("{} × {} px", st.img_width, st.img_height),
                    COL_TEXT_MUTED,
                    st.font_small,
                    radius,
                );

                let (close_bg, close_border, close_fg) = if st.hovered == SplitHitZone::CloseButton
                {
                    (COL_CLOSE_HOVER, COL_CLOSE_HOVER_BORDER, COL_WHITE)
                } else {
                    (COL_HEADER, COL_HEADER, COL_TEXT_MUTED)
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_close,
                    close_bg,
                    close_border,
                    "×",
                    close_fg,
                    st.font_title,
                    close_radius,
                );

                // Preset pill bar
                for (idx, (label, _)) in SPLIT_PRESETS.iter().enumerate() {
                    let rc = st.layout.preset_pills[idx];
                    let active = st.preset_idx == idx;
                    let (bg, border, fg) = if active {
                        (COL_PILL_ACTIVE, COL_PRIMARY, COL_WHITE)
                    } else if st.hovered == SplitHitZone::Preset(idx) {
                        (COL_BTN_HOVER, COL_BORDER, COL_TEXT)
                    } else {
                        (COL_BTN_BG, COL_BORDER, COL_TEXT_MUTED)
                    };
                    draw_round_button(mem_dc, rc, bg, border, label, fg, st.font_small, radius);
                }

                // Preview panel background
                let preview_brush = CreateSolidBrush(COL_PANEL);
                FillRect(mem_dc, &st.layout.preview_area, preview_brush);
                let _ = DeleteObject(HGDIOBJ(preview_brush.0));

                // Draw scaled image + dashed cyan cut lines
                if !st.bgra_topdown.is_empty() && st.img_width > 0 && st.img_height > 0 {
                    let img_rc = fit_image_rect(
                        st.layout.preview_area,
                        st.img_width,
                        st.img_height,
                        sc(20, s),
                    );
                    blit_bgra_halftone(
                        mem_dc,
                        img_rc,
                        st.img_width,
                        st.img_height,
                        &st.bgra_topdown,
                    );
                    draw_colored_frame(mem_dc, img_rc, COL_BORDER, 1);

                    if let Some((ref x_ranges, ref y_ranges)) = ranges {
                        let dw = (img_rc.right - img_rc.left) as f64;
                        let dh = (img_rc.bottom - img_rc.top) as f64;
                        let dash = sc(7, s).max(4);
                        let gap = sc(5, s).max(3);
                        let thick = sc(2, s).max(1);

                        // Vertical cut lines (between columns)
                        for &(x0, _) in x_ranges.iter().skip(1) {
                            let sx = img_rc.left
                                + ((x0 as f64 / st.img_width as f64) * dw).round() as i32;
                            draw_dashed_line(
                                mem_dc,
                                sx,
                                img_rc.top,
                                sx,
                                img_rc.bottom,
                                COL_CYAN,
                                thick,
                                dash,
                                gap,
                            );
                        }

                        // Horizontal cut lines (between rows)
                        for &(y0, _) in y_ranges.iter().skip(1) {
                            let sy = img_rc.top
                                + ((y0 as f64 / st.img_height as f64) * dh).round() as i32;
                            draw_dashed_line(
                                mem_dc,
                                img_rc.left,
                                sy,
                                img_rc.right,
                                sy,
                                COL_CYAN,
                                thick,
                                dash,
                                gap,
                            );
                        }
                    }
                } else {
                    draw_label(
                        mem_dc,
                        st.layout.preview_area,
                        "无效图像数据，无法切分",
                        COL_TEXT_MUTED,
                        st.font_ui,
                        true,
                    );
                }

                // Footer bar
                let footer_text = match &st.status_note {
                    Some(note) => format!("将导出 {tile_count} 张图片  |  {note}"),
                    None => format!(
                        "将导出 {tile_count} 张图片（{} 格式 · Esc 关闭）",
                        st.format.label()
                    ),
                };
                let info_rc = RECT {
                    left: sc(16, s),
                    top: st.layout.footer.top,
                    right: (st.layout.btn_export.left - sc(12, s)).max(sc(60, s)),
                    bottom: st.layout.footer.bottom,
                };
                draw_label(
                    mem_dc,
                    info_rc,
                    &footer_text,
                    COL_TEXT_MUTED,
                    st.font_small,
                    false,
                );

                let exp_bg = if st.hovered == SplitHitZone::ExportButton {
                    COL_PRIMARY_HOVER
                } else {
                    COL_PRIMARY
                };
                draw_round_button(
                    mem_dc,
                    st.layout.btn_export,
                    exp_bg,
                    COL_PRIMARY,
                    "批量导出切图",
                    COL_WHITE,
                    st.font_ui,
                    radius,
                );

                // Dividers & outer border
                let div_pen = CreatePen(PS_SOLID, 1, COL_BORDER);
                let old_pen = SelectObject(mem_dc, HGDIOBJ(div_pen.0));
                let _ = MoveToEx(mem_dc, 0, hdr_h, None);
                let _ = LineTo(mem_dc, cw, hdr_h);
                let _ = MoveToEx(mem_dc, 0, st.layout.preset_bar.bottom, None);
                let _ = LineTo(mem_dc, cw, st.layout.preset_bar.bottom);
                let _ = MoveToEx(mem_dc, 0, st.layout.footer.top, None);
                let _ = LineTo(mem_dc, cw, st.layout.footer.top);
                SelectObject(mem_dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(div_pen.0));

                draw_colored_frame(mem_dc, full_rc, COL_BORDER, 1);

                let _ = BitBlt(hdc_screen, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                let _ = DeleteDC(mem_dc);
            }
        });
    }

    unsafe extern "system" fn split_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),

            WM_SIZE => {
                let cw = (lparam.0 & 0xFFFF) as i16 as i32;
                let ch = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                SPLIT_STATE.with(|cell| {
                    if let Some(st) = cell.borrow_mut().as_mut() {
                        st.layout = compute_split_layout(cw, ch, st.dpi_scale);
                    }
                });
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }

            WM_SETCURSOR => {
                let hit_client = (lparam.0 & 0xFFFF) as u32 == 1;
                if hit_client {
                    let hovered = SPLIT_STATE.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .map(|st| st.hovered)
                            .unwrap_or(SplitHitZone::None)
                    });
                    let cursor_id = match hovered {
                        SplitHitZone::HeaderDrag | SplitHitZone::None => IDC_ARROW,
                        _ => IDC_HAND,
                    };
                    unsafe {
                        if let Ok(cur) = LoadCursorW(None, cursor_id) {
                            SetCursor(Some(cur));
                            return LRESULT(1);
                        }
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_MOUSEMOVE => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let changed = SPLIT_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return false;
                    };
                    let new_hover = split_hit_test(&st.layout, mx, my);
                    if new_hover != st.hovered {
                        st.hovered = new_hover;
                        return true;
                    }
                    false
                });
                if changed {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONDOWN => {
                let mx = (lparam.0 & 0xFFFF) as i16 as i32;
                let my = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut should_close = false;
                let mut start_drag = false;
                let mut repaint = false;
                let mut open_folder: Option<PathBuf> = None;

                SPLIT_STATE.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    let Some(st) = borrow.as_mut() else {
                        return;
                    };
                    match split_hit_test(&st.layout, mx, my) {
                        SplitHitZone::CloseButton => should_close = true,
                        SplitHitZone::HeaderDrag => start_drag = true,
                        SplitHitZone::Preset(idx) => {
                            if idx < SPLIT_PRESETS.len() && st.preset_idx != idx {
                                st.preset_idx = idx;
                                st.status_note = None;
                                repaint = true;
                            }
                        }
                        SplitHitZone::ExportButton => {
                            let mode = SPLIT_PRESETS[st.preset_idx].1;
                            match split_and_save_to_dir(
                                &st.rgba,
                                st.img_width,
                                st.img_height,
                                mode,
                                &st.save_dir,
                                st.format,
                            ) {
                                Ok(paths) => {
                                    let folder = paths
                                        .first()
                                        .and_then(|p| p.parent())
                                        .map(|p| p.to_path_buf());
                                    st.status_note = Some(format!("已导出 {} 张图片", paths.len()));
                                    open_folder = folder;
                                }
                                Err(err) => {
                                    log::warn!("Failed to export split tiles: {err}");
                                    st.status_note = Some("导出失败".into());
                                }
                            }
                            repaint = true;
                        }
                        SplitHitZone::None => {}
                    }
                });

                if let Some(folder) = open_folder {
                    let wide_dir = to_wide_null(&folder.to_string_lossy());
                    unsafe {
                        ShellExecuteW(
                            Some(hwnd),
                            w!("open"),
                            PCWSTR(wide_dir.as_ptr()),
                            PCWSTR::null(),
                            PCWSTR::null(),
                            SW_SHOWNORMAL,
                        );
                    }
                }

                if should_close {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                } else if start_drag {
                    unsafe {
                        let _ = ReleaseCapture();
                        let _ = SendMessageW(
                            hwnd,
                            WM_NCLBUTTONDOWN,
                            Some(WPARAM(HTCAPTION)),
                            Some(LPARAM(0)),
                        );
                    }
                } else if repaint {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                LRESULT(0)
            }

            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                paint_split_window(hdc);
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }

            WM_DESTROY => {
                SPLIT_STATE.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }

            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_rgba(w: u32, h: u32, r: u8, g: u8, b: u8) -> (u32, u32, Vec<u8>) {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for px in buf.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
        (w, h, buf)
    }

    fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let off = ((y * w + x) * 4) as usize;
        [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]]
    }

    #[test]
    fn collage_vertical_horizontal_and_grid_dimensions_and_pixels() {
        let img1 = solid_rgba(4, 2, 0xFF, 0x00, 0x00); // red 4x2
        let img2 = solid_rgba(2, 4, 0x00, 0xFF, 0x00); // green 2x4
        let img3 = solid_rgba(6, 2, 0x00, 0x00, 0xFF); // blue 6x2

        // 1. Vertical: max_w = 6, sum_h = 8, spacing = 2 (x2=4), padding = 1 (x2=2) => 8 x 14
        let v_opts = CollageOptions {
            layout: CollageLayout::Vertical,
            spacing: 2,
            padding: 1,
            bg_rgb: 0x102030,
        };
        let (vw, vh, vbuf) =
            stitch_collage(&[img1.clone(), img2.clone(), img3.clone()], v_opts).expect("vertical");
        assert_eq!((vw, vh), (8, 14));
        // Background corner
        assert_eq!(pixel_at(&vbuf, vw, 0, 0), [0x10, 0x20, 0x30, 255]);
        // img1 (4x2) centered in max_w=6 => x = 1 + (6-4)/2 = 2, y = 1
        assert_eq!(pixel_at(&vbuf, vw, 1, 1), [0x10, 0x20, 0x30, 255]);
        assert_eq!(pixel_at(&vbuf, vw, 2, 1), [0xFF, 0x00, 0x00, 255]);
        // img2 (2x4) centered in max_w=6 => x = 1 + (6-2)/2 = 3, y = 1 + 2 + 2 = 5
        assert_eq!(pixel_at(&vbuf, vw, 3, 5), [0x00, 0xFF, 0x00, 255]);
        // img3 (6x2) => x = 1, y = 5 + 4 + 2 = 11
        assert_eq!(pixel_at(&vbuf, vw, 1, 11), [0x00, 0x00, 0xFF, 255]);

        // 2. Horizontal: sum_w = 12, max_h = 4, spacing = 2 (x2=4), padding = 1 (x2=2) => 18 x 6
        let h_opts = CollageOptions {
            layout: CollageLayout::Horizontal,
            spacing: 2,
            padding: 1,
            bg_rgb: 0x102030,
        };
        let (hw, hh, hbuf) = stitch_collage(&[img1.clone(), img2.clone(), img3.clone()], h_opts)
            .expect("horizontal");
        assert_eq!((hw, hh), (18, 6));
        // img1 (4x2) centered vertically in max_h=4 => x = 1, y = 1 + (4-2)/2 = 2
        assert_eq!(pixel_at(&hbuf, hw, 1, 1), [0x10, 0x20, 0x30, 255]);
        assert_eq!(pixel_at(&hbuf, hw, 1, 2), [0xFF, 0x00, 0x00, 255]);
        // img2 (2x4) => x = 1 + 4 + 2 = 7, y = 1
        assert_eq!(pixel_at(&hbuf, hw, 7, 1), [0x00, 0xFF, 0x00, 255]);
        // img3 (6x2) => x = 7 + 2 + 2 = 11, y = 2
        assert_eq!(pixel_at(&hbuf, hw, 11, 2), [0x00, 0x00, 0xFF, 255]);

        // 3. Grid (columns: 2):
        //    col0 widths = max(4, 6) = 6; col1 widths = max(2) = 2 => sum_w = 8
        //    row0 heights = max(2, 4) = 4; row1 heights = max(2) = 2 => sum_h = 6
        //    spacing = 2, padding = 1 => cw = 8 + 2 + 2 = 12, ch = 6 + 2 + 2 = 10
        let g_opts = CollageOptions {
            layout: CollageLayout::Grid { columns: 2 },
            spacing: 2,
            padding: 1,
            bg_rgb: 0x14171E,
        };
        let (gw, gh, gbuf) = stitch_collage(&[img1, img2, img3], g_opts).expect("grid");
        assert_eq!((gw, gh), (12, 10));
        // img1 (4x2) in cell (0,0) sized 6x4 => x = 1 + (6-4)/2 = 2, y = 1 + (4-2)/2 = 2
        assert_eq!(pixel_at(&gbuf, gw, 2, 2), [0xFF, 0x00, 0x00, 255]);
        // img2 (2x4) in cell (0,1) sized 2x4 => x = 1 + 6 + 2 = 9, y = 1
        assert_eq!(pixel_at(&gbuf, gw, 9, 1), [0x00, 0xFF, 0x00, 255]);
        // img3 (6x2) in cell (1,0) sized 6x2 => x = 1, y = 1 + 4 + 2 = 7
        assert_eq!(pixel_at(&gbuf, gw, 1, 7), [0x00, 0x00, 0xFF, 255]);
        // Empty cell (1,1) remains background color
        assert_eq!(pixel_at(&gbuf, gw, 9, 7), [0x14, 0x17, 0x1E, 255]);
    }

    #[test]
    fn split_grid_and_fixed_height_cover_all_pixels() {
        // Build a 10x7 image where every pixel encodes its exact (x, y) coordinate.
        let w = 10u32;
        let h = 7u32;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                rgba[off] = x as u8;
                rgba[off + 1] = y as u8;
                rgba[off + 2] = (x + y) as u8;
                rgba[off + 3] = 255;
            }
        }

        // 1. Grid 3x3 on 10x7 => col widths [3, 3, 4], row heights [2, 2, 3]
        let grid_tiles =
            split_image_rgba(&rgba, w, h, SplitMode::Grid { rows: 3, cols: 3 }).expect("grid 3x3");
        assert_eq!(grid_tiles.len(), 9);
        assert_eq!(grid_tiles[0].0, 3);
        assert_eq!(grid_tiles[2].0, 4); // last col absorbs remainder
        assert_eq!(grid_tiles[0].1, 2);
        assert_eq!(grid_tiles[6].1, 3); // last row absorbs remainder

        // Reassemble all 9 tiles and assert exact pixel-for-pixel match with original
        let mut reassembled = vec![0u8; rgba.len()];
        let col_x = [0u32, 3, 6];
        let row_y = [0u32, 2, 4];
        for r in 0..3 {
            for c in 0..3 {
                let (tw, th, ref tbuf) = grid_tiles[r * 3 + c];
                blit_rgba(&mut reassembled, w, tbuf, tw, th, col_x[c], row_y[r]);
            }
        }
        assert_eq!(reassembled, rgba);

        // 2. FixedHeight chunk_height = 3 on 10x7 => strips of heights [3, 3, 1]
        let strips = split_image_rgba(&rgba, w, h, SplitMode::FixedHeight { chunk_height: 3 })
            .expect("fixed height");
        assert_eq!(strips.len(), 3);
        assert_eq!(strips[0].1, 3);
        assert_eq!(strips[1].1, 3);
        assert_eq!(strips[2].1, 1);

        let mut reassembled_strips = vec![0u8; rgba.len()];
        let mut cursor_y = 0u32;
        for (tw, th, tbuf) in &strips {
            assert_eq!(*tw, w);
            blit_rgba(&mut reassembled_strips, w, tbuf, *tw, *th, 0, cursor_y);
            cursor_y += *th;
        }
        assert_eq!(cursor_y, h);
        assert_eq!(reassembled_strips, rgba);

        // 3. split_and_save_to_dir writes Split_{ms}/part_01.png .. part_03.png
        let tmp_dir = std::env::temp_dir().join(format!(
            "sl_split_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let saved = split_and_save_to_dir(
            &rgba,
            w,
            h,
            SplitMode::FixedHeight { chunk_height: 3 },
            &tmp_dir,
            ExportFormat::Png,
        )
        .expect("split_and_save_to_dir");
        assert_eq!(saved.len(), 3);
        assert!(
            saved[0]
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "part_01.png")
        );
        assert!(
            saved[2]
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "part_03.png")
        );
        for p in &saved {
            assert!(p.exists());
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
