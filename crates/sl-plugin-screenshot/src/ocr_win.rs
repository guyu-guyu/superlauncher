//! Windows 10/11 native zero-footprint offline OCR powered by WinRT
//! `Windows.Media.Ocr.OcrEngine` + `Windows.Graphics.Imaging.SoftwareBitmap`.
//!
//! Zero external model files, zero idle memory, gracefully returns descriptive
//! errors when OCR language packs are unavailable.

use anyhow::{Result, anyhow};

/// Run Windows native offline OCR on an RGBA8 image buffer and return recognized text.
pub fn recognize_rgba_offline(rgba: &[u8], width: u32, height: u32) -> Result<String> {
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

    #[cfg(target_os = "windows")]
    {
        win_ocr::recognize_rgba(rgba, width, height)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (rgba, width, height);
        Err(anyhow!("本地 OCR 仅支持 Windows 10/11"))
    }
}

#[cfg(target_os = "windows")]
mod win_ocr {
    use anyhow::{Result, anyhow};
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    pub fn recognize_rgba(rgba: &[u8], width: u32, height: u32) -> Result<String> {
        // Initialize MTA COM/WinRT on this thread (ignore RPC_E_CHANGED_MODE if already STA).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }

        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
            anyhow!("无法初始化 Windows 原生 OCR 引擎（请确认系统已安装中文/英文语言包）: {e}")
        })?;

        // Convert RGBA8 -> BGRA8 for WinRT SoftwareBitmap
        let mut bgra = Vec::with_capacity(rgba.len());
        for px in rgba.chunks_exact(4) {
            bgra.push(px[2]);
            bgra.push(px[1]);
            bgra.push(px[0]);
            bgra.push(px[3]);
        }

        let writer = DataWriter::new().map_err(|e| anyhow!("WinRT DataWriter 初始化失败: {e}"))?;
        writer
            .WriteBytes(&bgra)
            .map_err(|e| anyhow!("写入 OCR 图像缓冲失败: {e}"))?;
        let ibuffer = writer
            .DetachBuffer()
            .map_err(|e| anyhow!("获取 OCR IBuffer 失败: {e}"))?;

        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &ibuffer,
            BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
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
            return Ok(fallback.trim().to_string());
        }

        let mut out_lines = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(line) = lines.GetAt(i) {
                if let Ok(text) = line.Text() {
                    let s = text.to_string_lossy();
                    let cleaned = collapse_cjk_spaces(&s);
                    if !cleaned.is_empty() {
                        out_lines.push(cleaned);
                    }
                }
            }
        }
        Ok(out_lines.join("\n"))
    }

    /// Windows OCR inserts spaces between adjacent CJK characters; collapse those
    /// while preserving spaces between ASCII/Latin words.
    fn collapse_cjk_spaces(raw: &str) -> String {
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
}
