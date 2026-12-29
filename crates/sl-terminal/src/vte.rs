//! TrueColor VTE / ANSI terminal grid powered by `alacritty_terminal`.

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as TermConfig, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb, StdSyncHandler};

/// Default foreground color (`#E6EDF3`).
pub const DEFAULT_FG: u32 = 0xE6EDF3;
/// Default terminal background color (`#13161C`).
pub const DEFAULT_BG: u32 = 0x13161C;

/// A run-length merged styled text span within a single terminal row.
///
/// The active cursor cell (when `display_offset == 0`) is always split into its
/// own single-character span with `is_cursor = true` so the UI binds the cursor
/// directly to the exact VTE cell with zero pixel-estimation drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub fg: u32,
    pub bg: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub dim: bool,
    pub is_cursor: bool,
}

/// A single rendered row of the terminal screen.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TerminalLine {
    pub spans: Vec<TerminalSpan>,
}

/// Immutable, GPUI-ready snapshot of the visible terminal grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub cursor_col: usize,
    pub cursor_row: usize,
    pub cursor_visible: bool,
    pub display_offset: usize,
    pub history_size: usize,
    pub lines: Vec<TerminalLine>,
}

#[derive(Debug, Clone, Copy)]
struct GridDimensions {
    cols: usize,
    screen_lines: usize,
}

impl Dimensions for GridDimensions {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone)]
struct TermEventProxy {
    pty_reply_tx: flume::Sender<Vec<u8>>,
}

impl EventListener for TermEventProxy {
    fn send_event(&self, event: TermEvent) {
        if let TermEvent::PtyWrite(reply) = event {
            let _ = self.pty_reply_tx.send(reply.into_bytes());
        }
    }
}

/// Owns the `alacritty_terminal::Term` state machine and ANSI parser.
pub struct VteScreen {
    term: Term<TermEventProxy>,
    parser: Processor<StdSyncHandler>,
    cols: usize,
    rows: usize,
}

impl VteScreen {
    pub fn new(cols: u16, rows: u16, pty_reply_tx: flume::Sender<Vec<u8>>) -> Self {
        let cols = usize::from(cols.max(20));
        let rows = usize::from(rows.max(5));
        let mut config = TermConfig::default();
        config.scrolling_history = 2000;

        let dims = GridDimensions {
            cols,
            screen_lines: rows,
        };
        let term = Term::new(config, &dims, TermEventProxy { pty_reply_tx });

        Self {
            term,
            parser: Processor::new(),
            cols,
            rows,
        }
    }

    /// Feed raw bytes received from ConPTY into the VTE parser.
    pub fn advance(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    /// Resize the virtual terminal grid.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = usize::from(cols.max(20));
        let rows = usize::from(rows.max(5));
        if self.cols == cols && self.rows == rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.term.resize(GridDimensions {
            cols,
            screen_lines: rows,
        });
    }

    /// Scroll the viewport (`delta > 0` scrolls up into history, `delta < 0` scrolls down).
    pub fn scroll_display(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }

    /// Produce a compact, run-length merged snapshot of the visible viewport.
    pub fn snapshot(&self) -> TerminalSnapshot {
        let content = self.term.renderable_content();
        let display_offset = content.display_offset;
        let history_size = self.term.grid().history_size();
        let mode = content.mode;

        let cursor_point = content.cursor.point;
        let cursor_row_i32 = cursor_point.line.0 + display_offset as i32;
        let cursor_visible = display_offset == 0
            && mode.contains(TermMode::SHOW_CURSOR)
            && content.cursor.shape != CursorShape::Hidden
            && cursor_row_i32 >= 0
            && (cursor_row_i32 as usize) < self.rows;
        let cursor_row = cursor_row_i32.clamp(0, self.rows.saturating_sub(1) as i32) as usize;
        let cursor_col = cursor_point.column.0.min(self.cols.saturating_sub(1));

        // Store per-row cells along with their exact grid column index.
        #[derive(Clone)]
        struct RawCell {
            col: usize,
            ch: char,
            fg: u32,
            bg: Option<u32>,
            bold: bool,
            italic: bool,
            underline: bool,
            dim: bool,
            is_cursor: bool,
        }

        let mut raw_rows: Vec<Vec<RawCell>> = vec![Vec::new(); self.rows];

        for indexed in content.display_iter {
            let row_idx = indexed.point.line.0 + display_offset as i32;
            if row_idx < 0 || (row_idx as usize) >= self.rows {
                continue;
            }
            let row_u = row_idx as usize;
            let col_u = indexed.point.column.0;
            let cell = indexed.cell;
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }

            let bold = cell.flags.contains(Flags::BOLD);
            let italic = cell.flags.contains(Flags::ITALIC);
            let underline = cell.flags.contains(Flags::UNDERLINE);
            let dim = cell.flags.contains(Flags::DIM);

            let mut fg = color_to_rgb(cell.fg);
            let mut bg = match cell.bg {
                Color::Named(NamedColor::Background) => None,
                other => Some(color_to_rgb(other)),
            };

            if cell.flags.contains(Flags::INVERSE) {
                let old_fg = fg;
                let old_bg = bg.unwrap_or(DEFAULT_BG);
                fg = old_bg;
                bg = Some(old_fg);
            }

            // Apply SGR DIM (used heavily by PSReadLine inline predictions) by blending
            // foreground toward the effective background so dimmed text is visually softer.
            if dim {
                fg = blend_rgb(fg, bg.unwrap_or(DEFAULT_BG), 0.48);
            }

            let is_cursor = cursor_visible && row_u == cursor_row && col_u == cursor_col;
            let ch = if cell.c == '\0' { ' ' } else { cell.c };

            raw_rows[row_u].push(RawCell {
                col: col_u,
                ch,
                fg,
                bg,
                bold,
                italic,
                underline,
                dim,
                is_cursor,
            });
        }

        let mut lines = Vec::with_capacity(self.rows);
        for (row_idx, mut row_cells) in raw_rows.into_iter().enumerate() {
            // Trim trailing default-background spaces, but NEVER trim the cursor cell
            // or spaces leading up to the cursor cell on the cursor row.
            while let Some(last) = row_cells.last() {
                let keep_for_cursor =
                    cursor_visible && row_idx == cursor_row && last.col <= cursor_col;
                if !keep_for_cursor
                    && !last.is_cursor
                    && last.ch == ' '
                    && last.bg.is_none()
                    && !last.underline
                {
                    row_cells.pop();
                } else {
                    break;
                }
            }

            let mut spans: Vec<TerminalSpan> = Vec::new();
            for cell in row_cells {
                // Keep the cursor cell isolated in its own single-char span
                if !cell.is_cursor {
                    if let Some(last) = spans.last_mut() {
                        if !last.is_cursor
                            && last.fg == cell.fg
                            && last.bg == cell.bg
                            && last.bold == cell.bold
                            && last.italic == cell.italic
                            && last.underline == cell.underline
                            && last.dim == cell.dim
                        {
                            last.text.push(cell.ch);
                            continue;
                        }
                    }
                }
                let mut text = String::new();
                text.push(cell.ch);
                spans.push(TerminalSpan {
                    text,
                    fg: cell.fg,
                    bg: cell.bg,
                    bold: cell.bold,
                    italic: cell.italic,
                    underline: cell.underline,
                    dim: cell.dim,
                    is_cursor: cell.is_cursor,
                });
            }

            lines.push(TerminalLine { spans });
        }

        TerminalSnapshot {
            cols: self.cols,
            rows: self.rows,
            cursor_col,
            cursor_row,
            cursor_visible,
            display_offset,
            history_size,
            lines,
        }
    }

    /// Extract the latest non-empty readable line from the terminal grid.
    pub fn latest_non_empty_line(&self) -> String {
        let grid = self.term.grid();
        let rows = self.rows as i32;
        for row in (0..rows).rev() {
            let line = self.extract_row_text(Line(row));
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let hist = grid.history_size().min(10) as i32;
        for row in 1..=hist {
            let line = self.extract_row_text(Line(-row));
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        String::new()
    }

    /// Extract all visible lines joined by `\n` (useful for diagnostics & tests).
    pub fn visible_text(&self) -> String {
        let mut out = Vec::with_capacity(self.rows);
        for row in 0..(self.rows as i32) {
            out.push(self.extract_row_text(Line(row)).trim_end().to_string());
        }
        out.join("\n")
    }

    /// Capture full plain-text output from scrollback history + visible viewport,
    /// trimming leading/trailing empty lines and capping size at `max_bytes`.
    pub fn full_text_output(&self, max_bytes: usize) -> String {
        let grid = self.term.grid();
        let hist = grid.history_size() as i32;
        let rows = self.rows as i32;

        let mut lines: Vec<String> = Vec::with_capacity((hist + rows).max(0) as usize);
        for row in (-hist)..rows {
            lines.push(self.extract_row_text(Line(row)).trim_end().to_string());
        }

        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        let first_non_empty = lines.iter().position(|l| !l.is_empty()).unwrap_or(lines.len());
        let joined = lines[first_non_empty..].join("\n");

        truncate_utf8_bytes(&joined, max_bytes)
    }

    fn extract_row_text(&self, line: Line) -> String {
        let grid = self.term.grid();
        let mut s = String::with_capacity(self.cols);
        for col in 0..self.cols {
            let cell = &grid[line][Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let ch = if cell.c == '\0' { ' ' } else { cell.c };
            s.push(ch);
        }
        s
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let suffix = "\n… (输出过长，已截断)";
    let budget = max_bytes.saturating_sub(suffix.len());
    let mut end = budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str(suffix);
    out
}

/// Linearly blend `fg` toward `bg` by `alpha` (0.0 = bg, 1.0 = fg).
fn blend_rgb(fg: u32, bg: u32, alpha: f32) -> u32 {
    let a = alpha.clamp(0.0, 1.0);
    let fg_r = ((fg >> 16) & 0xFF) as f32;
    let fg_g = ((fg >> 8) & 0xFF) as f32;
    let fg_b = (fg & 0xFF) as f32;

    let bg_r = ((bg >> 16) & 0xFF) as f32;
    let bg_g = ((bg >> 8) & 0xFF) as f32;
    let bg_b = (bg & 0xFF) as f32;

    let r = (fg_r * a + bg_r * (1.0 - a)).round() as u32;
    let g = (fg_g * a + bg_g * (1.0 - a)).round() as u32;
    let b = (fg_b * a + bg_b * (1.0 - a)).round() as u32;
    (r << 16) | (g << 8) | b
}

fn color_to_rgb(color: Color) -> u32 {
    match color {
        Color::Spec(Rgb { r, g, b }) => ((r as u32) << 16) | ((g as u32) << 8) | (b as u32),
        Color::Named(named) => named_color_to_rgb(named),
        Color::Indexed(idx) => indexed_color_to_rgb(idx),
    }
}

fn named_color_to_rgb(named: NamedColor) -> u32 {
    match named {
        NamedColor::Black => 0x1E222A,
        NamedColor::Red => 0xF87171,
        NamedColor::Green => 0x4ADE80,
        NamedColor::Yellow => 0xFBBF24,
        NamedColor::Blue => 0x60A5FA,
        NamedColor::Magenta => 0xC084FC,
        NamedColor::Cyan => 0x38BDF8,
        NamedColor::White => 0xD1D5DB,
        NamedColor::BrightBlack => 0x6B7280,
        NamedColor::BrightRed => 0xFCA5A5,
        NamedColor::BrightGreen => 0x86EFAC,
        NamedColor::BrightYellow => 0xFDE047,
        NamedColor::BrightBlue => 0x93C5FD,
        NamedColor::BrightMagenta => 0xD8B4FE,
        NamedColor::BrightCyan => 0x7DD3FC,
        NamedColor::BrightWhite => 0xF8FAFC,
        NamedColor::Foreground | NamedColor::BrightForeground => DEFAULT_FG,
        NamedColor::DimForeground => 0x7B8391,
        NamedColor::Background => DEFAULT_BG,
        NamedColor::Cursor => 0x4F8CFF,
        NamedColor::DimBlack => 0x16181D,
        NamedColor::DimRed => 0xB91C1C,
        NamedColor::DimGreen => 0x15803D,
        NamedColor::DimYellow => 0xB45309,
        NamedColor::DimBlue => 0x1D4ED8,
        NamedColor::DimMagenta => 0x7E22CE,
        NamedColor::DimCyan => 0x0E7490,
        NamedColor::DimWhite => 0x7B8391,
    }
}

fn indexed_color_to_rgb(idx: u8) -> u32 {
    match idx {
        0 => 0x1E222A,
        1 => 0xF87171,
        2 => 0x4ADE80,
        3 => 0xFBBF24,
        4 => 0x60A5FA,
        5 => 0xC084FC,
        6 => 0x38BDF8,
        7 => 0xD1D5DB,
        8 => 0x6B7280,
        9 => 0xFCA5A5,
        10 => 0x86EFAC,
        11 => 0xFDE047,
        12 => 0x93C5FD,
        13 => 0xD8B4FE,
        14 => 0x7DD3FC,
        15 => 0xF8FAFC,
        16..=231 => {
            let v = idx - 16;
            let r = v / 36;
            let g = (v % 36) / 6;
            let b = v % 6;
            let to_c = |n: u8| if n == 0 { 0u32 } else { (55 + 40 * n) as u32 };
            (to_c(r) << 16) | (to_c(g) << 8) | to_c(b)
        }
        232..=255 => {
            let gray = (8 + (idx - 232) * 10) as u32;
            (gray << 16) | (gray << 8) | gray
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(rgb: u32) -> u32 {
        ((rgb >> 16) & 0xFF) + ((rgb >> 8) & 0xFF) + (rgb & 0xFF)
    }

    #[test]
    fn dim_flag_reduces_foreground_luminance_for_psreadline_predictions() {
        let (tx, _rx) = flume::unbounded();
        let mut screen = VteScreen::new(80, 10, tx);
        // Simulate PSReadLine: user typed "sc", prediction "oop status" is italic + dim
        screen.advance(b"sc\x1b[3;2moop status\x1b[0m");

        let snap = screen.snapshot();
        let row = &snap.lines[0];
        let sc_span = row.spans.iter().find(|s| s.text == "sc").expect("sc span");
        let pred_span = row
            .spans
            .iter()
            .find(|s| s.text.contains("oop status"))
            .expect("prediction span");

        assert!(pred_span.italic);
        assert!(pred_span.dim);
        assert!(
            luminance(pred_span.fg) < luminance(sc_span.fg) * 2 / 3,
            "expected DIM prediction ({:#08x}) to be noticeably darker than normal text ({:#08x})",
            pred_span.fg,
            sc_span.fg
        );
    }

    #[test]
    fn cursor_cell_is_isolated_at_exact_column_even_before_prediction_text() {
        let (tx, _rx) = flume::unbounded();
        let mut screen = VteScreen::new(80, 10, tx);
        // Prompt "> sc", PSReadLine prediction "oop status", then move cursor to col 4 (1-based col 5 = 'o')
        screen.advance(b"> sc\x1b[3;2moop status\x1b[0m\x1b[1;5H");

        let snap = screen.snapshot();
        assert!(snap.cursor_visible);
        assert_eq!(snap.cursor_row, 0);
        assert_eq!(snap.cursor_col, 4);

        let spans = &snap.lines[0].spans;
        let cursor_idx = spans
            .iter()
            .position(|s| s.is_cursor)
            .expect("cursor span must exist");
        assert_eq!(spans[cursor_idx].text, "o");
        assert!(spans[cursor_idx].dim);
        assert!(spans[cursor_idx].italic);
        assert_eq!(spans[cursor_idx - 1].text, "> sc");
        assert_eq!(spans[cursor_idx + 1].text, "op status");
    }
}
