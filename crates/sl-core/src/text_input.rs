//! UTF-8 safe single-line text input state with character-indexed cursor movement
//! and full Windows IME composition (`marked_range` + UTF-16 offset conversion).
//!
//! Used by `LauncherView` across `Normal`, `Shell`, and `FileSearch` modes via
//! GPUI's `EntityInputHandler`.

use std::ops::Range;

/// Visual segments for rendering an input box with caret and optional IME composition underline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplaySegments {
    /// Text before the cursor (or before the active IME composition range), spaces as NBSP.
    pub before: String,
    /// Active IME pre-edit/composition text (rendered with underline), spaces as NBSP.
    pub marked: Option<String>,
    /// Text after the cursor (or after the active IME composition range), spaces as NBSP.
    pub after: String,
}

/// Single-line editable text buffer with a character-based cursor index and IME marked range.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInputState {
    text: String,
    /// Cursor position measured in Unicode scalar values (`0..=char_count`).
    cursor: usize,
    /// Active IME pre-edit composition range in UTF-8 byte offsets within `self.text`.
    marked_range: Option<Range<usize>>,
}

impl TextInputState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_string(text: String) -> Self {
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            marked_range: None,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    #[inline]
    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    #[inline]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    #[inline]
    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.marked_range = None;
    }

    pub fn set_text(&mut self, text: String) {
        self.cursor = text.chars().count();
        self.text = text;
        self.marked_range = None;
    }

    fn byte_index_at_char(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    fn char_index_at_byte(&self, byte_idx: usize) -> usize {
        let clamped = byte_idx.min(self.text.len());
        self.text[..clamped].chars().count()
    }

    /// Convert a UTF-16 code-unit offset into a valid UTF-8 byte offset in `self.text`.
    pub fn offset_from_utf16(&self, utf16_offset: usize) -> usize {
        let mut utf16_count = 0usize;
        for (byte_idx, ch) in self.text.char_indices() {
            if utf16_count >= utf16_offset {
                return byte_idx;
            }
            utf16_count += ch.len_utf16();
        }
        self.text.len()
    }

    /// Convert a UTF-8 byte offset in `self.text` into a UTF-16 code-unit offset.
    pub fn offset_to_utf16(&self, utf8_offset: usize) -> usize {
        let clamped = utf8_offset.min(self.text.len());
        self.text[..clamped].encode_utf16().count()
    }

    /// Convert a UTF-16 range into a UTF-8 byte range in `self.text`.
    pub fn range_from_utf16(&self, range_utf16: Range<usize>) -> Range<usize> {
        let start = self.offset_from_utf16(range_utf16.start);
        let end = self.offset_from_utf16(range_utf16.end);
        start.min(end)..start.max(end)
    }

    /// Convert a UTF-8 byte range in `self.text` into a UTF-16 code-unit range.
    pub fn range_to_utf16(&self, range_utf8: Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range_utf8.start)..self.offset_to_utf16(range_utf8.end)
    }

    /// Current caret selection as a UTF-16 range (for `EntityInputHandler::selected_text_range`).
    pub fn selected_range_utf16(&self) -> Range<usize> {
        let byte_pos = self.byte_index_at_char(self.cursor);
        let utf16_pos = self.offset_to_utf16(byte_pos);
        utf16_pos..utf16_pos
    }

    /// Current IME marked/pre-edit range in UTF-16 offsets (for `EntityInputHandler::marked_text_range`).
    pub fn marked_range_utf16(&self) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|r| self.range_to_utf16(r.clone()))
    }

    /// Clear IME marked state while keeping committed text intact.
    pub fn unmark_text(&mut self) {
        self.marked_range = None;
    }

    /// Extract text for a UTF-16 range along with its clamped UTF-16 range.
    pub fn text_for_range_utf16(&self, range_utf16: Range<usize>) -> (Range<usize>, String) {
        let utf8_range = self.range_from_utf16(range_utf16);
        let adjusted = self.range_to_utf16(utf8_range.clone());
        let text = self.text[utf8_range].to_string();
        (adjusted, text)
    }

    /// Commit or replace text (used by `EntityInputHandler::replace_text_in_range`).
    pub fn replace_text_in_range_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
    ) {
        let clean = new_text.replace(['\r', '\n'], "");
        let target_utf8 = match range_utf16 {
            Some(r) => self.range_from_utf16(r),
            None => self.marked_range.clone().unwrap_or_else(|| {
                let pos = self.byte_index_at_char(self.cursor);
                pos..pos
            }),
        };

        let start = target_utf8.start.min(self.text.len());
        let end = target_utf8.end.min(self.text.len()).max(start);
        self.text.replace_range(start..end, &clean);
        self.marked_range = None;
        self.cursor = self.char_index_at_byte(start + clean.len());
    }

    /// Update IME pre-edit/marked composition text (used by `EntityInputHandler::replace_and_mark_text_in_range`).
    pub fn replace_and_mark_text_in_range_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
    ) {
        let clean = new_text.replace(['\r', '\n'], "");
        let target_utf8 = match range_utf16 {
            Some(r) => self.range_from_utf16(r),
            None => self.marked_range.clone().unwrap_or_else(|| {
                let pos = self.byte_index_at_char(self.cursor);
                pos..pos
            }),
        };

        let start = target_utf8.start.min(self.text.len());
        let end = target_utf8.end.min(self.text.len()).max(start);
        self.text.replace_range(start..end, &clean);

        if clean.is_empty() {
            self.marked_range = None;
            self.cursor = self.char_index_at_byte(start);
        } else {
            let marked_end = start + clean.len();
            self.marked_range = Some(start..marked_end);

            if let Some(sel) = new_selected_range_utf16 {
                // `new_selected_range_utf16` is relative to the start of `new_text`
                let rel_utf8 = {
                    let mut u16_acc = 0usize;
                    let mut out = clean.len();
                    for (b, ch) in clean.char_indices() {
                        if u16_acc >= sel.end {
                            out = b;
                            break;
                        }
                        u16_acc += ch.len_utf16();
                    }
                    out
                };
                self.cursor = self.char_index_at_byte(start + rel_utf8);
            } else {
                self.cursor = self.char_index_at_byte(marked_end);
            }
        }
    }

    /// Insert `s` at the current cursor position and advance the cursor.
    pub fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.marked_range = None;
        let byte_idx = self.byte_index_at_char(self.cursor);
        self.text.insert_str(byte_idx, s);
        self.cursor += s.chars().count();
    }

    /// Delete the character immediately before the cursor (`Backspace`).
    pub fn backspace(&mut self) -> bool {
        self.marked_range = None;
        if self.cursor == 0 {
            return false;
        }
        let end_byte = self.byte_index_at_char(self.cursor);
        let start_byte = self.byte_index_at_char(self.cursor - 1);
        self.text.replace_range(start_byte..end_byte, "");
        self.cursor -= 1;
        true
    }

    /// Delete the character immediately after the cursor (`Delete`).
    pub fn delete_forward(&mut self) -> bool {
        self.marked_range = None;
        let len = self.char_len();
        if self.cursor >= len {
            return false;
        }
        let start_byte = self.byte_index_at_char(self.cursor);
        let end_byte = self.byte_index_at_char(self.cursor + 1);
        self.text.replace_range(start_byte..end_byte, "");
        true
    }

    /// Move cursor one character left.
    pub fn move_left(&mut self) -> bool {
        self.marked_range = None;
        if self.cursor > 0 {
            self.cursor -= 1;
            true
        } else {
            false
        }
    }

    /// Move cursor one character right.
    pub fn move_right(&mut self) -> bool {
        self.marked_range = None;
        if self.cursor < self.char_len() {
            self.cursor += 1;
            true
        } else {
            false
        }
    }

    /// Move cursor to the start of the input (`Home`).
    pub fn move_home(&mut self) -> bool {
        self.marked_range = None;
        if self.cursor != 0 {
            self.cursor = 0;
            true
        } else {
            false
        }
    }

    /// Move cursor to the end of the input (`End`).
    pub fn move_end(&mut self) -> bool {
        self.marked_range = None;
        let len = self.char_len();
        if self.cursor != len {
            self.cursor = len;
            true
        } else {
            false
        }
    }

    /// Split into `(before_cursor, after_cursor)` with ASCII spaces converted to NBSP.
    pub fn split_for_display(&self) -> (String, String) {
        let byte_idx = self.byte_index_at_char(self.cursor);
        let (before, after) = self.text.split_at(byte_idx);
        (
            before.replace(' ', "\u{00A0}"),
            after.replace(' ', "\u{00A0}"),
        )
    }

    /// Split into display segments including optional underlined IME pre-edit text.
    pub fn split_for_display_with_ime(&self) -> DisplaySegments {
        if let Some(ref mr) = self.marked_range {
            let s = mr.start.min(self.text.len());
            let e = mr.end.min(self.text.len()).max(s);
            return DisplaySegments {
                before: self.text[..s].replace(' ', "\u{00A0}"),
                marked: Some(self.text[s..e].replace(' ', "\u{00A0}")),
                after: self.text[e..].replace(' ', "\u{00A0}"),
            };
        }
        let (before, after) = self.split_for_display();
        DisplaySegments {
            before,
            marked: None,
            after,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_moves_and_edits_utf8_mid_string() {
        let mut input = TextInputState::from_string("预算2026".into());
        assert_eq!(input.cursor(), 6);

        for _ in 0..4 {
            assert!(input.move_left());
        }
        assert_eq!(input.cursor(), 2);

        input.insert_str("-");
        assert_eq!(input.as_str(), "预算-2026");
        assert_eq!(input.cursor(), 3);

        assert!(input.delete_forward());
        assert_eq!(input.as_str(), "预算-026");

        assert!(input.backspace());
        assert_eq!(input.as_str(), "预算026");
        assert_eq!(input.cursor(), 2);

        assert!(input.move_home());
        assert_eq!(input.cursor(), 0);
        assert!(!input.move_left());
        assert!(!input.backspace());

        assert!(input.move_end());
        assert_eq!(input.cursor(), 5);
        assert!(!input.move_right());
        assert!(!input.delete_forward());
    }

    #[test]
    fn split_for_display_preserves_spaces_around_cursor() {
        let mut input = TextInputState::from_string("ext:csv 预算 ".into());
        input.move_left();
        input.move_left();
        let (before, after) = input.split_for_display();
        assert_eq!(before, "ext:csv\u{00A0}预");
        assert_eq!(after, "算\u{00A0}");
    }

    #[test]
    fn ime_mark_commit_and_utf16_offsets_work_mid_string() {
        let mut input = TextInputState::from_string("ab.xlsx".into());
        // Move cursor between "ab" and ".xlsx"
        for _ in 0..5 {
            input.move_left();
        }
        assert_eq!(input.cursor(), 2);
        assert_eq!(input.selected_range_utf16(), 2..2);

        // User starts typing Chinese via IME: pre-edit "wupin"
        input.replace_and_mark_text_in_range_utf16(None, "wupin", None);
        assert!(input.is_composing());
        assert_eq!(input.as_str(), "abwupin.xlsx");
        assert_eq!(input.marked_range_utf16(), Some(2..7));
        let segs = input.split_for_display_with_ime();
        assert_eq!(segs.before, "ab");
        assert_eq!(segs.marked.as_deref(), Some("wupin"));
        assert_eq!(segs.after, ".xlsx");

        // IME commits "物品" replacing the marked range
        input.replace_text_in_range_utf16(None, "物品");
        assert!(!input.is_composing());
        assert_eq!(input.as_str(), "ab物品.xlsx");
        assert_eq!(input.cursor(), 4);
        assert_eq!(input.selected_range_utf16(), 4..4);

        // UTF-16 range extraction across mixed ASCII + CJK
        let (adj, extracted) = input.text_for_range_utf16(2..4);
        assert_eq!(adj, 2..4);
        assert_eq!(extracted, "物品");
    }
}
