//! AI Vision conversion (translation, Markdown, table extraction, LaTeX),
//! optional PaddleOCR HTTP engine, pure-Rust Base64 encoding, and a
//! zero-dependency Windows native WinHTTP JSON POST client.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use crate::capture::encode_rgba_to_png;
use crate::config::ScreenshotConfig;
use crate::ocr_win::{OcrLineBox, OcrScanResult, decode_qr_codes_rgba};

/// Supported AI Vision / text post-processing conversion modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiConvertMode {
    Translate,
    Markdown,
    Table,
    Latex,
}

impl AiConvertMode {
    /// Human-readable Chinese label for toolbar/UI buttons.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Translate => "翻译",
            Self::Markdown => "转 Markdown",
            Self::Table => "表格识别",
            Self::Latex => "转 LaTeX",
        }
    }
}

/// Pure-Rust RFC 4648 standard Base64 encoder (with `=` padding).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    if input.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);

    for chunk in chunks.by_ref() {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }

    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }

    out
}

/// Parsed components of an `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(raw: &str) -> Result<ParsedUrl> {
    let trimmed = raw.trim();
    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(anyhow!("URL 必须以 http:// 或 https:// 开头: {trimmed}"));
    };

    if rest.is_empty() {
        return Err(anyhow!("URL 缺少主机名: {trimmed}"));
    }

    // Split authority and path/query (strip fragment if present).
    let rest_no_frag = rest.split('#').next().unwrap_or(rest);
    let (authority, path_and_query) = match rest_no_frag.find(['/', '?']) {
        Some(idx) => {
            let (auth, tail) = rest_no_frag.split_at(idx);
            let pq = if tail.starts_with('?') {
                format!("/{tail}")
            } else {
                tail.to_string()
            };
            (auth, pq)
        }
        None => (rest_no_frag, "/".to_string()),
    };

    // Strip optional userinfo (`user:pass@`).
    let host_port = authority.rsplit('@').next().unwrap_or(authority).trim();
    if host_port.is_empty() {
        return Err(anyhow!("URL 缺少有效主机名: {trimmed}"));
    }

    let default_port = if https { 443 } else { 80 };
    let (host, port) = if host_port.starts_with('[') {
        // IPv6 literal: `[::1]` or `[::1]:8080`
        let close = host_port
            .find(']')
            .ok_or_else(|| anyhow!("无效的 IPv6 地址: {host_port}"))?;
        let h = &host_port[1..close];
        let after = &host_port[close + 1..];
        let p = if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .map_err(|_| anyhow!("无效的端口号: {port_str}"))?
        } else if after.is_empty() {
            default_port
        } else {
            return Err(anyhow!("无效的主机端口格式: {host_port}"));
        };
        (h.to_string(), p)
    } else if let Some(colon) = host_port.rfind(':') {
        let h = &host_port[..colon];
        let port_str = &host_port[colon + 1..];
        let p = port_str
            .parse::<u16>()
            .map_err(|_| anyhow!("无效的端口号: {port_str}"))?;
        (h.to_string(), p)
    } else {
        (host_port.to_string(), default_port)
    };

    if host.is_empty() {
        return Err(anyhow!("URL 主机名为空: {trimmed}"));
    }

    Ok(ParsedUrl {
        https,
        host,
        port,
        path_and_query,
    })
}

/// Send an HTTP(S) `POST` request with a UTF-8 JSON body using Windows native WinHTTP.
///
/// Automatically respects system/PAC proxy settings (`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`)
/// and optionally attaches `Authorization: Bearer <token>`.
pub fn winhttp_post_json(url: &str, bearer_token: Option<&str>, body: &str) -> Result<String> {
    let parsed = parse_http_url(url)?;

    #[cfg(target_os = "windows")]
    {
        win_http::post_json(&parsed, bearer_token, body)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (parsed, bearer_token, body);
        Err(anyhow!("WinHTTP 客户端仅支持 Windows 平台"))
    }
}

#[cfg(target_os = "windows")]
mod win_http {
    use std::ffi::c_void;
    use std::ptr;

    use anyhow::{Result, anyhow};
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
        WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
        WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
        WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
        WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows_core::PCWSTR;

    use super::ParsedUrl;

    struct WinHttpHandle(*mut c_void);

    impl WinHttpHandle {
        fn new(raw: *mut c_void, context: &str) -> Result<Self> {
            if raw.is_null() {
                let err = windows_core::Error::from_thread();
                Err(anyhow!("{context}: {err}"))
            } else {
                Ok(Self(raw))
            }
        }

        #[inline]
        fn raw(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
                self.0 = ptr::null_mut();
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn post_json(
        parsed: &ParsedUrl,
        bearer_token: Option<&str>,
        body: &str,
    ) -> Result<String> {
        let user_agent = to_wide_null("SuperLauncher/1.0");
        let host_w = to_wide_null(&parsed.host);
        let verb_w = to_wide_null("POST");
        let path_w = to_wide_null(&parsed.path_and_query);

        unsafe {
            let session = WinHttpHandle::new(
                WinHttpOpen(
                    PCWSTR(user_agent.as_ptr()),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                ),
                "WinHttpOpen 失败",
            )?;

            // Reasonable timeouts: resolve 15s, connect 15s, send 30s, receive 60s.
            let _ = WinHttpSetTimeouts(session.raw(), 15_000, 15_000, 30_000, 60_000);

            let connect = WinHttpHandle::new(
                WinHttpConnect(session.raw(), PCWSTR(host_w.as_ptr()), parsed.port, 0),
                "WinHttpConnect 失败",
            )?;

            let flags = if parsed.https {
                WINHTTP_FLAG_SECURE
            } else {
                WINHTTP_OPEN_REQUEST_FLAGS(0)
            };

            let request = WinHttpHandle::new(
                WinHttpOpenRequest(
                    connect.raw(),
                    PCWSTR(verb_w.as_ptr()),
                    PCWSTR(path_w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    ptr::null(),
                    flags,
                ),
                "WinHttpOpenRequest 失败",
            )?;

            let mut headers = String::from("Content-Type: application/json\r\n");
            if let Some(token) = bearer_token {
                let t = token.trim();
                if !t.is_empty() {
                    headers.push_str(&format!("Authorization: Bearer {t}\r\n"));
                }
            }
            let headers_w: Vec<u16> = headers.encode_utf16().collect();
            WinHttpAddRequestHeaders(
                request.raw(),
                &headers_w,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| anyhow!("WinHttpAddRequestHeaders 失败: {e}"))?;

            let body_bytes = body.as_bytes();
            let body_len = u32::try_from(body_bytes.len())
                .map_err(|_| anyhow!("请求体过大，超出 WinHTTP 长度限制"))?;
            let opt_ptr = if body_bytes.is_empty() {
                None
            } else {
                Some(body_bytes.as_ptr() as *const c_void)
            };

            WinHttpSendRequest(request.raw(), None, opt_ptr, body_len, body_len, 0)
                .map_err(|e| anyhow!("WinHttpSendRequest 失败: {e}"))?;

            WinHttpReceiveResponse(request.raw(), ptr::null_mut())
                .map_err(|e| anyhow!("WinHttpReceiveResponse 失败: {e}"))?;

            let mut status_code: u32 = 0;
            let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
            let mut header_idx: u32 = 0;
            let _ = WinHttpQueryHeaders(
                request.raw(),
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status_code as *mut u32).cast::<c_void>()),
                &mut status_size,
                &mut header_idx,
            );

            let mut response_bytes = Vec::new();
            loop {
                let mut available: u32 = 0;
                WinHttpQueryDataAvailable(request.raw(), &mut available)
                    .map_err(|e| anyhow!("WinHttpQueryDataAvailable 失败: {e}"))?;
                if available == 0 {
                    break;
                }

                let mut chunk = vec![0u8; available as usize];
                let mut read: u32 = 0;
                WinHttpReadData(
                    request.raw(),
                    chunk.as_mut_ptr().cast::<c_void>(),
                    available,
                    &mut read,
                )
                .map_err(|e| anyhow!("WinHttpReadData 失败: {e}"))?;
                if read == 0 {
                    break;
                }
                response_bytes.extend_from_slice(&chunk[..read as usize]);
            }

            let response_text = String::from_utf8_lossy(&response_bytes).into_owned();
            if status_code >= 400 {
                let preview: String = response_text.chars().take(400).collect();
                return Err(anyhow!("HTTP 请求失败 (状态码 {status_code}): {preview}"));
            }

            Ok(response_text)
        }
    }
}

/// Build an OpenAI-compatible `/chat/completions` JSON payload for multimodal Vision conversion.
pub fn build_ai_chat_payload(
    png_base64: &str,
    ocr_text: &str,
    mode: AiConvertMode,
    model: &str,
    target_lang: &str,
) -> Value {
    let effective_model = if model.trim().is_empty() {
        "gpt-4o-mini"
    } else {
        model.trim()
    };
    let effective_lang = if target_lang.trim().is_empty() {
        "简体中文"
    } else {
        target_lang.trim()
    };

    let mode_instruction = match mode {
        AiConvertMode::Translate => format!(
            "请将截图中的全部文字内容准确翻译为{effective_lang}。保留原有段落与列表结构，仅输出翻译结果，不要添加多余解释。"
        ),
        AiConvertMode::Markdown => {
            "请将截图中的内容完整转换为结构清晰的 Markdown 文档（准确还原标题、列表、代码块、引用与表格）。仅输出 Markdown 正文，不要添加额外说明。"
                .to_string()
        }
        AiConvertMode::Table => {
            "请精准识别截图中的表格结构与单元格内容，输出标准 GitHub Flavored Markdown 表格。仅输出表格内容，不要添加额外说明。"
                .to_string()
        }
        AiConvertMode::Latex => {
            "请精准识别截图中的数学公式与符号，转换为标准 LaTeX 语法（行内公式用 $...$，独立公式用 $$...$$）。仅输出 LaTeX 结果，不要添加额外解释。"
                .to_string()
        }
    };

    let trimmed_ocr = ocr_text.trim();
    let user_prompt = if trimmed_ocr.is_empty() {
        mode_instruction
    } else {
        format!(
            "{mode_instruction}\n\n以下是本地 OCR 初步识别的参考文本（如与图像有出入请以图像为准）：\n{trimmed_ocr}"
        )
    };

    let data_url = format!("data:image/png;base64,{png_base64}");

    json!({
        "model": effective_model,
        "temperature": 0.2,
        "messages": [
            {
                "role": "system",
                "content": "你是一个高精度的视觉识别与文档转换助手，擅长截图翻译、Markdown 还原、表格识别与 LaTeX 公式转换。"
            },
            {
                "role": "user",
                "content": [
                    {
                        "type": "text",
                        "text": user_prompt
                    },
                    {
                        "type": "image_url",
                        "image_url": {
                            "url": data_url
                        }
                    }
                ]
            }
        ]
    })
}

/// Run OpenAI-compatible Vision AI conversion on an RGBA8 screenshot buffer.
pub fn run_ai_convert(
    rgba: &[u8],
    width: u32,
    height: u32,
    ocr_text: &str,
    mode: AiConvertMode,
    cfg: &ScreenshotConfig,
) -> Result<String> {
    let base_url = cfg.ai_api_base_url.trim();
    let api_key = cfg.ai_api_key.trim();
    if base_url.is_empty() || api_key.is_empty() {
        return Err(anyhow!(
            "请先在「设置 → 区域截图」中配置 AI API 地址与 Key"
        ));
    }

    let png_bytes = encode_rgba_to_png(rgba, width, height)?;
    let png_base64 = base64_encode(&png_bytes);
    let payload = build_ai_chat_payload(
        &png_base64,
        ocr_text,
        mode,
        &cfg.ai_model,
        &cfg.translate_target_lang,
    );
    let body = serde_json::to_string(&payload).context("序列化 AI 请求体失败")?;

    let trimmed_base = base_url.trim_end_matches('/');
    let endpoint = if trimmed_base.ends_with("/chat/completions") {
        trimmed_base.to_string()
    } else {
        format!("{trimmed_base}/chat/completions")
    };

    let response_text = winhttp_post_json(&endpoint, Some(api_key), &body)?;
    extract_chat_completion_content(&response_text)
}

fn extract_chat_completion_content(json_str: &str) -> Result<String> {
    let parsed: Value =
        serde_json::from_str(json_str).context("解析 AI 接口返回的 JSON 失败")?;

    let content_val = parsed
        .pointer("/choices/0/message/content")
        .ok_or_else(|| anyhow!("AI 响应中缺少 choices[0].message.content 字段"))?;

    if let Some(s) = content_val.as_str() {
        return Ok(s.trim().to_string());
    }

    if let Some(arr) = content_val.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
        if !parts.is_empty() {
            return Ok(parts.join("\n").trim().to_string());
        }
    }

    Err(anyhow!("无法解析 AI 响应内容格式"))
}

/// Extract an axis-aligned bounding box `(x, y, width, height)` from common PaddleOCR JSON
/// box shapes:
/// - 4-point polygon: `[[x1, y1], [x2, y2], [x3, y3], [x4, y4]]`
/// - Flat 4-number rect: `[x0, y0, x1, y1]`
/// - Object with `x`, `y`, `width`, `height`
fn extract_box_rect(obj: &Value) -> (i32, i32, i32, i32) {
    if let (Some(x), Some(y), Some(w), Some(h)) = (
        obj.get("x").and_then(Value::as_f64),
        obj.get("y").and_then(Value::as_f64),
        obj.get("width").and_then(Value::as_f64),
        obj.get("height").and_then(Value::as_f64),
    ) {
        return (
            x.round() as i32,
            y.round() as i32,
            w.round().max(0.0) as i32,
            h.round().max(0.0) as i32,
        );
    }

    let candidate = obj
        .get("text_region")
        .or_else(|| obj.get("box"))
        .or_else(|| obj.get("bbox"))
        .or_else(|| obj.get("dt_polys"))
        .or_else(|| obj.get("points"));

    let Some(arr) = candidate.and_then(Value::as_array) else {
        return (0, 0, 0, 0);
    };

    // Shape A: array of `[x, y]` points (e.g. `[[10, 20], [110, 20], [110, 45], [10, 45]]`).
    if arr.first().and_then(Value::as_array).is_some() {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for pt in arr {
            if let Some(coords) = pt.as_array() {
                if coords.len() >= 2 {
                    if let (Some(px), Some(py)) = (coords[0].as_f64(), coords[1].as_f64()) {
                        min_x = min_x.min(px);
                        min_y = min_y.min(py);
                        max_x = max_x.max(px);
                        max_y = max_y.max(py);
                    }
                }
            }
        }

        if min_x.is_finite() && min_y.is_finite() && max_x >= min_x && max_y >= min_y {
            let x = min_x.floor() as i32;
            let y = min_y.floor() as i32;
            let w = (max_x.ceil() as i32 - x).max(1);
            let h = (max_y.ceil() as i32 - y).max(1);
            return (x, y, w, h);
        }
    }

    // Shape B: flat `[x0, y0, x1, y1]`.
    if arr.len() == 4 {
        if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
            arr[0].as_f64(),
            arr[1].as_f64(),
            arr[2].as_f64(),
            arr[3].as_f64(),
        ) {
            let left = x0.min(x1).floor() as i32;
            let top = y0.min(y1).floor() as i32;
            let right = x0.max(x1).ceil() as i32;
            let bottom = y0.max(y1).ceil() as i32;
            return (left, top, (right - left).max(1), (bottom - top).max(1));
        }
    }

    (0, 0, 0, 0)
}

fn push_line_item(item: &Value, lines: &mut Vec<OcrLineBox>) {
    if let Some(s) = item.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            lines.push(OcrLineBox {
                text: trimmed.to_string(),
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            });
        }
        return;
    }

    if let Some(text) = item
        .get("text")
        .or_else(|| item.get("rec_text"))
        .or_else(|| item.get("content"))
        .and_then(Value::as_str)
    {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let (x, y, width, height) = extract_box_rect(item);
        lines.push(OcrLineBox {
            text: trimmed.to_string(),
            x,
            y,
            width,
            height,
        });
    }
}

/// Parse common PaddleOCR HTTP JSON responses into [`OcrScanResult`].
///
/// Supported shapes:
/// - `{"results": [[{ "text": "...", "text_region": [[x,y], ...] }, ...]]}`
/// - `{"data": [{ "text": "...", "box": [[x,y], ...] }, ...]}`
/// - `{"lines": [{ "text": "...", "x": ..., "y": ..., "width": ..., "height": ... }, ...]}`
pub fn parse_paddle_ocr_response(json_str: &str, elapsed_ms: u64) -> Result<OcrScanResult> {
    let root: Value =
        serde_json::from_str(json_str).context("解析 PaddleOCR 返回的 JSON 失败")?;

    let mut lines = Vec::new();

    if let Some(results) = root.get("results").and_then(Value::as_array) {
        for entry in results {
            if let Some(inner) = entry.as_array() {
                for item in inner {
                    push_line_item(item, &mut lines);
                }
            } else {
                push_line_item(entry, &mut lines);
            }
        }
    } else if let Some(data) = root.get("data").and_then(Value::as_array) {
        for item in data {
            push_line_item(item, &mut lines);
        }
    } else if let Some(raw_lines) = root.get("lines").and_then(Value::as_array) {
        for item in raw_lines {
            push_line_item(item, &mut lines);
        }
    } else if let Some(arr) = root.as_array() {
        for item in arr {
            push_line_item(item, &mut lines);
        }
    } else {
        return Err(anyhow!(
            "PaddleOCR 响应缺少 results / data / lines 数组字段"
        ));
    }

    let full_text = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    Ok(OcrScanResult {
        full_text,
        lines,
        qr_codes: Vec::new(),
        elapsed_ms,
    })
}

/// Run OCR against an optional PaddleOCR HTTP server, attaching local offline QR code hits.
pub fn run_paddle_ocr_http(
    rgba: &[u8],
    width: u32,
    height: u32,
    endpoint_url: &str,
) -> Result<OcrScanResult> {
    let url = endpoint_url.trim();
    if url.is_empty() {
        return Err(anyhow!(
            "请先在「设置 → 区域截图」中配置 PaddleOCR HTTP 接口地址"
        ));
    }

    let started = Instant::now();
    let qr_codes = decode_qr_codes_rgba(rgba, width, height);

    let png_bytes = encode_rgba_to_png(rgba, width, height)?;
    let b64 = base64_encode(&png_bytes);
    let body = serde_json::to_string(&json!({ "images": [b64] }))
        .context("序列化 PaddleOCR 请求体失败")?;

    let resp = winhttp_post_json(url, None, &body)?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let mut scan = parse_paddle_ocr_response(&resp, elapsed_ms)?;
    scan.qr_codes = qr_codes;
    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encode_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xFB, 0xFF, 0xBF]), "+/+/" );
    }

    #[test]
    fn build_ai_chat_payload_includes_image_and_mode_prompt() {
        let payload = build_ai_chat_payload(
            "iVBORw0KGgo=",
            "Hello world",
            AiConvertMode::Translate,
            "gpt-4o-mini",
            "简体中文",
        );

        assert_eq!(payload["model"], "gpt-4o-mini");
        let messages = payload["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["role"], "user");

        let content = messages[1]["content"].as_array().expect("content parts");
        assert_eq!(content.len(), 2);
        let prompt_text = content[0]["text"].as_str().expect("prompt text");
        assert!(prompt_text.contains("简体中文"));
        assert!(prompt_text.contains("Hello world"));

        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgo="
        );

        let latex_payload =
            build_ai_chat_payload("AAA=", "", AiConvertMode::Latex, "claude-3-5", "English");
        let latex_text = latex_payload["messages"][1]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(latex_text.contains("LaTeX"));
        assert_eq!(AiConvertMode::Translate.label(), "翻译");
        assert_eq!(AiConvertMode::Markdown.label(), "转 Markdown");
        assert_eq!(AiConvertMode::Table.label(), "表格识别");
        assert_eq!(AiConvertMode::Latex.label(), "转 LaTeX");
    }

    #[test]
    fn parse_paddle_ocr_response_extracts_lines_and_boxes() {
        // Shape 1: PaddleHub nested `results` with `text_region`
        let paddle_hub = r#"{
            "results": [[
                {
                    "text": "第一行文字",
                    "confidence": 0.99,
                    "text_region": [[10, 20], [110, 20], [110, 45], [10, 45]]
                },
                {
                    "text": "Second Line",
                    "text_region": [[12.5, 50.0], [150.2, 50.0], [150.2, 74.8], [12.5, 74.8]]
                }
            ]]
        }"#;
        let res1 = parse_paddle_ocr_response(paddle_hub, 42).expect("parse results shape");
        assert_eq!(res1.elapsed_ms, 42);
        assert_eq!(res1.full_text, "第一行文字\nSecond Line");
        assert_eq!(res1.lines.len(), 2);
        assert_eq!(
            res1.lines[0],
            OcrLineBox {
                text: "第一行文字".into(),
                x: 10,
                y: 20,
                width: 100,
                height: 25,
            }
        );
        assert_eq!(res1.lines[1].x, 12);
        assert_eq!(res1.lines[1].y, 50);
        assert_eq!(res1.lines[1].width, 139);
        assert_eq!(res1.lines[1].height, 25);

        // Shape 2: `data` with `box` polygon
        let data_shape = r#"{
            "data": [
                { "text": "Hello Paddle", "box": [[5, 8], [85, 8], [85, 28], [5, 28]] }
            ]
        }"#;
        let res2 = parse_paddle_ocr_response(data_shape, 18).expect("parse data shape");
        assert_eq!(res2.full_text, "Hello Paddle");
        assert_eq!(res2.lines.len(), 1);
        assert_eq!(res2.lines[0].x, 5);
        assert_eq!(res2.lines[0].y, 8);
        assert_eq!(res2.lines[0].width, 80);
        assert_eq!(res2.lines[0].height, 20);

        // Shape 3: `lines` with explicit rect fields
        let lines_shape = r#"{
            "lines": [
                { "text": "Line A", "x": 4, "y": 6, "width": 60, "height": 18 }
            ]
        }"#;
        let res3 = parse_paddle_ocr_response(lines_shape, 9).expect("parse lines shape");
        assert_eq!(res3.full_text, "Line A");
        assert_eq!(
            res3.lines[0],
            OcrLineBox {
                text: "Line A".into(),
                x: 4,
                y: 6,
                width: 60,
                height: 18,
            }
        );
    }
}
