//! Streaming scanner for hidden OSC command-completion sequences emitted by shells
//! without rendering any visible characters on screen:
//! - Custom SuperLauncher sentinel: `ESC ] 9999;SL_DONE;<exit_code> BEL` (or `ST`)
//! - Standard Shell Integration:    `ESC ] 133;D[;<exit_code>] BEL` (or `ST`)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Normal,
    Esc,
    OscBody,
    OscEsc,
}

/// Incremental byte-stream scanner that detects hidden command-completion OSC sequences
/// even when split across multiple ConPTY `read()` buffers.
#[derive(Debug)]
pub struct CommandDoneScanner {
    state: ScanState,
    buf: Vec<u8>,
}

impl Default for CommandDoneScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandDoneScanner {
    pub fn new() -> Self {
        Self {
            state: ScanState::Normal,
            buf: Vec::with_capacity(64),
        }
    }

    /// Feed a chunk of raw PTY bytes. Returns `Some(exit_code)` if a command-completion
    /// OSC sentinel (`SL_DONE` or `OSC 133;D`) completed within this chunk.
    pub fn feed(&mut self, bytes: &[u8]) -> Option<i32> {
        let mut detected: Option<i32> = None;

        for &b in bytes {
            match self.state {
                ScanState::Normal => {
                    if b == 0x1b {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => {
                    if b == b']' {
                        self.buf.clear();
                        self.state = ScanState::OscBody;
                    } else if b == 0x1b {
                        self.state = ScanState::Esc;
                    } else {
                        self.state = ScanState::Normal;
                    }
                }
                ScanState::OscBody => {
                    if b == 0x07 {
                        if let Some(code) = parse_osc_payload(&self.buf) {
                            detected = Some(code);
                        }
                        self.buf.clear();
                        self.state = ScanState::Normal;
                    } else if b == 0x1b {
                        self.state = ScanState::OscEsc;
                    } else if self.buf.len() < 128 {
                        self.buf.push(b);
                    } else {
                        // Oversized unrelated OSC sequence; ignore until terminated
                        self.buf.clear();
                        self.state = ScanState::Normal;
                    }
                }
                ScanState::OscEsc => {
                    if b == b'\\' {
                        if let Some(code) = parse_osc_payload(&self.buf) {
                            detected = Some(code);
                        }
                        self.buf.clear();
                        self.state = ScanState::Normal;
                    } else {
                        self.buf.clear();
                        self.state = if b == b']' {
                            ScanState::OscBody
                        } else {
                            ScanState::Normal
                        };
                    }
                }
            }
        }

        detected
    }
}

fn parse_osc_payload(raw: &[u8]) -> Option<i32> {
    let text = std::str::from_utf8(raw).ok()?.trim();

    // Custom sentinel: 9999;SL_DONE;<exit_code>
    if let Some(rest) = text.strip_prefix("9999;SL_DONE") {
        if rest.is_empty() {
            return Some(0);
        }
        if let Some(code_str) = rest.strip_prefix(';') {
            return Some(code_str.trim().parse::<i32>().unwrap_or(0));
        }
    }

    // Standard Shell Integration OSC 133;D or OSC 133;D;<exit_code>[;...]
    if let Some(rest) = text.strip_prefix("133;D") {
        if rest.is_empty() {
            return Some(0);
        }
        if let Some(after) = rest.strip_prefix(';') {
            let first_field = after.split(';').next().unwrap_or("0").trim();
            if first_field.is_empty() {
                return Some(0);
            }
            return Some(first_field.parse::<i32>().unwrap_or(0));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sl_done_and_osc_133_d_across_split_chunks() {
        let mut scanner = CommandDoneScanner::new();
        assert_eq!(scanner.feed(b"normal output\r\n"), None);

        // Split SL_DONE with BEL across two chunks
        assert_eq!(scanner.feed(b"done\x1b]9999;SL_"), None);
        assert_eq!(scanner.feed(b"DONE;0\x07more"), Some(0));

        // Non-zero exit code with ST terminator (ESC \)
        assert_eq!(scanner.feed(b"\x1b]9999;SL_DONE;42\x1b\\"), Some(42));

        // Standard OSC 133;D with exit code
        assert_eq!(scanner.feed(b"\x1b]133;D;1\x07"), Some(1));

        // Standard OSC 133;D without exit code (defaults to 0)
        assert_eq!(scanner.feed(b"\x1b]133;D\x1b\\"), Some(0));

        // Unrelated OSC (window title) must not trigger
        assert_eq!(scanner.feed(b"\x1b]0;PowerShell\x07"), None);
    }
}
