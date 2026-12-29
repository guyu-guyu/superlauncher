//! On-demand offline multi-format file previewer (Lumen style).
//!
//! Only reads a single selected file when preview is enabled, enforces strict
//! byte/row caps (32 KiB text, 100 rows × 20 cols Excel), and refuses to open
//! OneDrive / cloud-placeholder files so it never triggers network downloads.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use calamine::{Data, Reader, open_workbook_auto};

use crate::filter_policy::is_cloud_placeholder_path;

/// Maximum bytes read for text/code/markdown previews (32 KiB).
pub const MAX_TEXT_PREVIEW_BYTES: usize = 32 * 1024;
/// Maximum lines returned for text/code previews.
pub const MAX_TEXT_PREVIEW_LINES: usize = 300;
/// Maximum rows extracted per Excel/CSV sheet.
pub const MAX_SHEET_ROWS: usize = 100;
/// Maximum columns extracted per Excel/CSV sheet.
pub const MAX_SHEET_COLS: usize = 20;
/// Maximum directory children listed in folder preview.
pub const MAX_FOLDER_CHILDREN: usize = 20;

/// Metadata summary for a child item inside a folder preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderChildPreview {
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: u64,
}

/// Visual tone hint for a spreadsheet cell (e.g. green `+38.4%`, red `-4.2%`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellTone {
    Normal,
    Positive,
    Negative,
    Accent,
}

/// A single rendered cell in an Excel/CSV preview table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableCell {
    pub text: String,
    pub tone: CellTone,
    pub align_right: bool,
}

/// Structured offline preview payload rendered by the right-hand preview pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePreview {
    Excel {
        file_name: String,
        sheets: Vec<String>,
        active_sheet: usize,
        col_headers: Vec<String>,
        rows: Vec<Vec<TableCell>>,
        total_rows: usize,
        truncated: bool,
    },
    Text {
        file_name: String,
        language: String,
        lines: Vec<String>,
        truncated: bool,
        size_bytes: u64,
    },
    Image {
        file_name: String,
        path: PathBuf,
        width: Option<u32>,
        height: Option<u32>,
        size_bytes: u64,
    },
    Folder {
        file_name: String,
        full_path: String,
        modified_label: String,
        children: Vec<FolderChildPreview>,
        total_children: usize,
    },
    Metadata {
        file_name: String,
        full_path: String,
        type_label: String,
        size_label: String,
        modified_label: String,
        note: Option<String>,
    },
    Error {
        file_name: String,
        message: String,
    },
}

/// Load an on-demand offline preview for `path`.
///
/// `sheet_index` selects which worksheet to read for Excel workbooks (0-based).
pub fn load_preview(path: &Path, sheet_index: usize) -> FilePreview {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(String::from)
        .unwrap_or_else(|| path.display().to_string());

    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) => {
            return FilePreview::Error {
                file_name,
                message: format!("无法读取文件信息: {err}"),
            };
        }
    };

    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let modified_label = format_unix_timestamp(modified_secs);

    // Guard against OneDrive / cloud-placeholder hydration
    if !meta.is_dir() && is_cloud_placeholder_path(path) {
        return FilePreview::Metadata {
            file_name,
            full_path: path.display().to_string(),
            type_label: "云端占位文件".into(),
            size_label: format_file_size(meta.len()),
            modified_label,
            note: Some("该文件位于 OneDrive/云盘且尚未下载到本地，已跳过内容读取以防止误触发下载。".into()),
        };
    }

    if meta.is_dir() {
        return load_folder_preview(path, file_name, modified_label);
    }

    let size_bytes = meta.len();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "xlsx" | "xls" | "ods" | "xlsm" | "xlsb" => {
            load_excel_preview(path, file_name, sheet_index)
        }
        "csv" => load_csv_preview(path, file_name),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" => {
            load_image_preview(path, file_name, size_bytes)
        }
        _ if is_text_extension(&ext) => {
            load_text_preview(path, file_name, &ext, size_bytes)
        }
        _ => FilePreview::Metadata {
            file_name,
            full_path: path.display().to_string(),
            type_label: if ext.is_empty() {
                "普通文件".into()
            } else {
                format!("{} 文件", ext.to_ascii_uppercase())
            },
            size_label: format_file_size(size_bytes),
            modified_label,
            note: None,
        },
    }
}

fn load_folder_preview(
    path: &Path,
    file_name: String,
    modified_label: String,
) -> FilePreview {
    let mut children = Vec::new();
    let mut total_children = 0usize;

    if let Ok(entries) = std::fs::read_dir(path) {
        let mut collected: Vec<FolderChildPreview> = Vec::new();
        for entry in entries.flatten() {
            total_children += 1;
            if collected.len() < MAX_FOLDER_CHILDREN * 3 {
                let name = entry.file_name().to_string_lossy().into_owned();
                let (is_dir, size_bytes) = entry
                    .metadata()
                    .map(|m| (m.is_dir(), if m.is_dir() { 0 } else { m.len() }))
                    .unwrap_or((false, 0));
                collected.push(FolderChildPreview {
                    name,
                    is_dir,
                    size_bytes,
                });
            }
        }
        collected.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        collected.truncate(MAX_FOLDER_CHILDREN);
        children = collected;
    }

    FilePreview::Folder {
        file_name,
        full_path: path.display().to_string(),
        modified_label,
        children,
        total_children,
    }
}

fn load_excel_preview(path: &Path, file_name: String, sheet_index: usize) -> FilePreview {
    let mut workbook = match open_workbook_auto(path) {
        Ok(wb) => wb,
        Err(err) => {
            return FilePreview::Error {
                file_name,
                message: format!("无法解析 Excel 工作簿: {err}"),
            };
        }
    };

    let sheets = workbook.sheet_names().to_vec();
    if sheets.is_empty() {
        return FilePreview::Excel {
            file_name,
            sheets,
            active_sheet: 0,
            col_headers: Vec::new(),
            rows: Vec::new(),
            total_rows: 0,
            truncated: false,
        };
    }

    let active_sheet = sheet_index.min(sheets.len() - 1);
    let sheet_name = sheets[active_sheet].clone();

    let range = match workbook.worksheet_range(&sheet_name) {
        Ok(r) => r,
        Err(err) => {
            return FilePreview::Error {
                file_name,
                message: format!("无法读取工作表 `{sheet_name}`: {err}"),
            };
        }
    };

    let (total_rows, total_cols) = range.get_size();
    let visible_cols = total_cols.min(MAX_SHEET_COLS).max(1);
    let col_headers: Vec<String> = (0..visible_cols).map(excel_col_letter).collect();

    let mut rows = Vec::with_capacity(total_rows.min(MAX_SHEET_ROWS));
    for row in range.rows().take(MAX_SHEET_ROWS) {
        let mut cells = Vec::with_capacity(visible_cols);
        for c in 0..visible_cols {
            let cell = row.get(c).map(format_excel_cell).unwrap_or(TableCell {
                text: String::new(),
                tone: CellTone::Normal,
                align_right: false,
            });
            cells.push(cell);
        }
        rows.push(cells);
    }

    FilePreview::Excel {
        file_name,
        sheets,
        active_sheet,
        col_headers,
        rows,
        total_rows,
        truncated: total_rows > MAX_SHEET_ROWS || total_cols > MAX_SHEET_COLS,
    }
}

fn format_excel_cell(data: &Data) -> TableCell {
    match data {
        Data::Empty => TableCell {
            text: String::new(),
            tone: CellTone::Normal,
            align_right: false,
        },
        Data::String(s) => {
            let trimmed = s.trim();
            let tone = classify_cell_tone(trimmed);
            let align_right = looks_numeric(trimmed);
            TableCell {
                text: trimmed.to_string(),
                tone,
                align_right,
            }
        }
        Data::Float(f) => {
            let text = if (f.fract()).abs() < 1e-9 {
                format!("{}", *f as i64)
            } else {
                format!("{f:.2}")
            };
            TableCell {
                text,
                tone: CellTone::Normal,
                align_right: true,
            }
        }
        Data::Int(i) => TableCell {
            text: i.to_string(),
            tone: CellTone::Normal,
            align_right: true,
        },
        Data::Bool(b) => TableCell {
            text: if *b { "TRUE".into() } else { "FALSE".into() },
            tone: CellTone::Accent,
            align_right: false,
        },
        Data::DateTime(dt) => TableCell {
            text: format!("{dt}"),
            tone: CellTone::Normal,
            align_right: false,
        },
        Data::DateTimeIso(s) | Data::DurationIso(s) => TableCell {
            text: s.clone(),
            tone: CellTone::Normal,
            align_right: false,
        },
        Data::Error(e) => TableCell {
            text: format!("#{e:?}"),
            tone: CellTone::Negative,
            align_right: false,
        },
    }
}

fn load_csv_preview(path: &Path, file_name: String) -> FilePreview {
    let (content, bytes_truncated) = match read_utf8_prefix(path, MAX_TEXT_PREVIEW_BYTES) {
        Ok(res) => res,
        Err(err) => {
            return FilePreview::Error {
                file_name,
                message: format!("无法读取 CSV 文件: {err}"),
            };
        }
    };

    let all_lines: Vec<&str> = content.lines().collect();
    let total_rows = all_lines.len();
    let mut parsed_rows: Vec<Vec<String>> = Vec::new();
    let mut max_cols = 1usize;

    for line in all_lines.into_iter().take(MAX_SHEET_ROWS) {
        let cols: Vec<String> = split_csv_line(line)
            .into_iter()
            .take(MAX_SHEET_COLS)
            .collect();
        max_cols = max_cols.max(cols.len());
        parsed_rows.push(cols);
    }

    let col_headers: Vec<String> = (0..max_cols).map(excel_col_letter).collect();
    let rows = parsed_rows
        .into_iter()
        .map(|mut cols| {
            cols.resize(max_cols, String::new());
            cols.into_iter()
                .map(|raw| {
                    let trimmed = raw.trim().to_string();
                    let tone = classify_cell_tone(&trimmed);
                    let align_right = looks_numeric(&trimmed);
                    TableCell {
                        text: trimmed,
                        tone,
                        align_right,
                    }
                })
                .collect()
        })
        .collect();

    FilePreview::Excel {
        file_name,
        sheets: vec!["CSV".into()],
        active_sheet: 0,
        col_headers,
        rows,
        total_rows,
        truncated: bytes_truncated || total_rows > MAX_SHEET_ROWS,
    }
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    out.push(cur);
    out
}

fn load_image_preview(path: &Path, file_name: String, size_bytes: u64) -> FilePreview {
    let (width, height) = match image::image_dimensions(path) {
        Ok((w, h)) => (Some(w), Some(h)),
        Err(_) => (None, None),
    };
    FilePreview::Image {
        file_name,
        path: path.to_path_buf(),
        width,
        height,
        size_bytes,
    }
}

fn load_text_preview(
    path: &Path,
    file_name: String,
    ext: &str,
    size_bytes: u64,
) -> FilePreview {
    let (content, bytes_truncated) = match read_utf8_prefix(path, MAX_TEXT_PREVIEW_BYTES) {
        Ok(res) => res,
        Err(err) => {
            return FilePreview::Error {
                file_name,
                message: format!("无法读取文本文件: {err}"),
            };
        }
    };

    let mut lines: Vec<String> = Vec::new();
    let mut lines_truncated = false;
    for line in content.lines() {
        if lines.len() >= MAX_TEXT_PREVIEW_LINES {
            lines_truncated = true;
            break;
        }
        lines.push(line.replace('\t', "    "));
    }

    FilePreview::Text {
        file_name,
        language: language_label_for_ext(ext).into(),
        lines,
        truncated: bytes_truncated || lines_truncated,
        size_bytes,
    }
}

fn read_utf8_prefix(path: &Path, max_bytes: usize) -> std::io::Result<(String, bool)> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; max_bytes + 1];
    let n = file.read(&mut buf)?;
    let truncated = n > max_bytes;
    let slice = &buf[..n.min(max_bytes)];

    // Trim any incomplete trailing UTF-8 sequence when truncated
    let valid_end = match std::str::from_utf8(slice) {
        Ok(_) => slice.len(),
        Err(e) => {
            if truncated && e.error_len().is_none() {
                e.valid_up_to()
            } else {
                slice.len()
            }
        }
    };
    let text = String::from_utf8_lossy(&slice[..valid_end]).into_owned();
    Ok((text, truncated))
}

fn classify_cell_tone(s: &str) -> CellTone {
    if s.ends_with('%') {
        if s.starts_with('+') {
            return CellTone::Positive;
        }
        if s.starts_with('-') {
            return CellTone::Negative;
        }
    }
    CellTone::Normal
}

fn looks_numeric(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let cleaned = s.trim_start_matches(['+', '-', '¥', '$', '€', '£']).trim_end_matches(['%', 'M', 'K', 'B', '万', '亿']);
    !cleaned.is_empty() && cleaned.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')
}

fn excel_col_letter(mut idx: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    chars.reverse();
    chars.into_iter().collect()
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "md"
            | "markdown"
            | "mdx"
            | "rs"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "py"
            | "go"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "java"
            | "cs"
            | "sql"
            | "sh"
            | "bash"
            | "ps1"
            | "bat"
            | "cmd"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "log"
            | "gitignore"
            | "dockerfile"
            | "makefile"
    )
}

fn language_label_for_ext(ext: &str) -> &'static str {
    match ext {
        "rs" => "Rust",
        "md" | "markdown" | "mdx" => "Markdown",
        "ts" | "tsx" => "TypeScript",
        "js" | "jsx" => "JavaScript",
        "py" => "Python",
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "html" | "htm" => "HTML",
        "css" | "scss" => "CSS",
        "sql" => "SQL",
        "ps1" => "PowerShell",
        "sh" | "bash" => "Shell",
        "c" | "h" => "C",
        "cpp" | "hpp" => "C++",
        "go" => "Go",
        "java" => "Java",
        "cs" => "C#",
        "xml" => "XML",
        "log" => "Log",
        _ => "Plain Text",
    }
}

/// Format byte size into a compact human-readable string (e.g. `14.2 MB`).
pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Pure-Rust civil date formatting from UNIX seconds (`YYYY-MM-DD HH:MM`, UTC).
pub fn format_unix_timestamp(secs: u64) -> String {
    if secs == 0 {
        return "-".into();
    }
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;

    // Howard Hinnant's civil_from_days algorithm (zero dependencies)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_text_csv_and_directory() {
        let tmp = std::env::temp_dir().join(format!(
            "sl_search_preview_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("SubFolder")).expect("mkdir");

        let md_path = tmp.join("notes.md");
        std::fs::write(&md_path, "# 预算复盘\n第一行\n第二行\n").expect("write md");

        let csv_path = tmp.join("budget.csv");
        std::fs::write(
            &csv_path,
            "业务单元,Q4实收,同比\n华东企业大区,19.8M,+38.4%\n研发预算,3.45M,-4.2%\n",
        )
        .expect("write csv");

        match load_preview(&md_path, 0) {
            FilePreview::Text {
                language,
                lines,
                truncated,
                ..
            } => {
                assert_eq!(language, "Markdown");
                assert_eq!(lines.len(), 3);
                assert!(!truncated);
            }
            other => panic!("expected Text preview, got {other:?}"),
        }

        match load_preview(&csv_path, 0) {
            FilePreview::Excel {
                col_headers,
                rows,
                ..
            } => {
                assert_eq!(col_headers, vec!["A", "B", "C"]);
                assert_eq!(rows.len(), 3);
                assert_eq!(rows[1][2].tone, CellTone::Positive);
                assert_eq!(rows[2][2].tone, CellTone::Negative);
            }
            other => panic!("expected Excel/CSV table preview, got {other:?}"),
        }

        match load_preview(&tmp, 0) {
            FilePreview::Folder {
                children,
                total_children,
                ..
            } => {
                assert_eq!(total_children, 3);
                assert!(children[0].is_dir);
                assert_eq!(children[0].name, "SubFolder");
            }
            other => panic!("expected Folder preview, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
