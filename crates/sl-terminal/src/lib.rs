//! `sl-terminal`: `>` quick shell command execution, Windows ConPTY lifecycle
//! management with Win32 Job Object process-tree cleanup, TrueColor VTE screen
//! emulation (`alacritty_terminal`), and persistent command history.

pub mod history;
pub mod job;
pub mod manager;
pub mod sentinel;
pub mod shell;
pub mod vte;

pub use history::{
    MAX_HISTORY_ENTRIES, MAX_OUTPUT_BYTES, ShellHistoryEntry, ShellHistoryStore,
    UNREAD_COMPLETED_WINDOW_SECS, format_duration_compact, format_relative_time,
};
pub use manager::{SessionState, SessionSummary, TerminalEvent, TerminalManager};
pub use shell::{
    ParsedShellQuery, ShellCommandSpec, ShellKind, parse_shell_body, parse_shell_query,
    parse_shell_query_with_prefix,
};
pub use vte::{DEFAULT_BG, DEFAULT_FG, TerminalLine, TerminalSnapshot, TerminalSpan};
