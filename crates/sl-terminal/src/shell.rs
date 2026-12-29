//! Shell backend definitions, command parsing, and argument construction.

use serde::{Deserialize, Serialize};

/// Supported shell backends on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShellKind {
    #[default]
    PowerShell,
    Pwsh,
    Cmd,
    Wsl,
}

/// Concrete executable and argument list used to spawn a shell via ConPTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Result of parsing a `>` quick-command input from the launcher search bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShellQuery {
    pub shell: ShellKind,
    pub command: String,
}

impl ShellKind {
    /// Parse from a configuration string (e.g. `"powershell"`, `"pwsh"`, `"cmd"`, `"wsl"`).
    pub fn from_config(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pwsh" | "pwsh.exe" | "powershell7" | "ps7" => Self::Pwsh,
            "cmd" | "cmd.exe" => Self::Cmd,
            "wsl" | "wsl.exe" | "bash" => Self::Wsl,
            _ => Self::PowerShell,
        }
    }

    /// Config serialization key.
    pub fn config_key(&self) -> &'static str {
        match self {
            Self::PowerShell => "powershell",
            Self::Pwsh => "pwsh",
            Self::Cmd => "cmd",
            Self::Wsl => "wsl",
        }
    }

    /// Short badge label displayed in cards and session lists (`PS`, `PWSH`, `CMD`, `WSL`).
    pub fn badge(&self) -> &'static str {
        match self {
            Self::PowerShell => "PS",
            Self::Pwsh => "PWSH",
            Self::Cmd => "CMD",
            Self::Wsl => "WSL",
        }
    }

    /// Human-readable display name for UI headers and capsules.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell",
            Self::Pwsh => "PowerShell 7",
            Self::Cmd => "CMD",
            Self::Wsl => "WSL",
        }
    }

    /// Detailed shell version/type label for the terminal status bar.
    pub fn status_label(&self) -> &'static str {
        match self {
            Self::PowerShell => "PowerShell 5.1",
            Self::Pwsh => "PowerShell 7",
            Self::Cmd => "Command Prompt",
            Self::Wsl => "WSL",
        }
    }

    /// Accent color (RGB hex) for badges.
    pub fn accent_color(&self) -> u32 {
        match self {
            Self::PowerShell => 0x38BDF8,
            Self::Pwsh => 0x4F8CFF,
            Self::Cmd => 0x949BA8,
            Self::Wsl => 0xF59E0B,
        }
    }

    /// Build the raw executable + argument specification.
    ///
    /// - `command = Some(cmd)` builds a one-shot non-interactive invocation.
    /// - `command = None` builds an interactive shell session.
    pub fn build_command_spec(&self, command: Option<&str>) -> ShellCommandSpec {
        match (self, command) {
            (Self::PowerShell, Some(cmd)) => ShellCommandSpec {
                program: "powershell.exe".into(),
                args: vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-Command".into(),
                    cmd.to_string(),
                ],
            },
            (Self::PowerShell, None) => ShellCommandSpec {
                program: "powershell.exe".into(),
                args: vec!["-NoLogo".into()],
            },
            (Self::Pwsh, Some(cmd)) => ShellCommandSpec {
                program: "pwsh.exe".into(),
                args: vec![
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-Command".into(),
                    cmd.to_string(),
                ],
            },
            (Self::Pwsh, None) => ShellCommandSpec {
                program: "pwsh.exe".into(),
                args: vec!["-NoLogo".into()],
            },
            (Self::Cmd, Some(cmd)) => ShellCommandSpec {
                program: "cmd.exe".into(),
                args: vec!["/C".into(), cmd.to_string()],
            },
            (Self::Cmd, None) => ShellCommandSpec {
                program: "cmd.exe".into(),
                args: Vec::new(),
            },
            (Self::Wsl, Some(cmd)) => ShellCommandSpec {
                program: "wsl.exe".into(),
                args: vec!["--".into(), "sh".into(), "-lc".into(), cmd.to_string()],
            },
            (Self::Wsl, None) => ShellCommandSpec {
                program: "wsl.exe".into(),
                args: Vec::new(),
            },
        }
    }

    /// Build a sentinel-instrumented command spec that supports per-session dynamic
    /// `auto_close` toggling without disrupting Oh My Posh / PSReadLine prompts.
    ///
    /// - For `PowerShell` / `Pwsh` one-shot (`>`): runs with `-NoExit` and appends a
    ///   hidden OSC `9999;SL_DONE;<ec>` sentinel so if the user disables `auto_close`
    ///   mid-run, the shell stays open interactively; if `auto_close` remains `true`,
    ///   the manager closes it immediately upon seeing `SL_DONE`.
    /// - For interactive `PowerShell` / `Pwsh` (`+`): loads user `$PROFILE` (keeping
    ///   Oh My Posh intact) and lightly wraps `$function:prompt` to emit `SL_DONE`
    ///   after subsequent commands (never on initial startup prompt).
    pub fn build_managed_command_spec(&self, command: Option<&str>) -> ShellCommandSpec {
        match (self, command) {
            (Self::PowerShell | Self::Pwsh, Some(cmd)) => {
                let program = match self {
                    Self::Pwsh => "pwsh.exe",
                    _ => "powershell.exe",
                };
                // Force synchronous pipeline formatting via `Out-Default` and flush Console
                // streams BEFORE emitting `SL_DONE` so deferred Format-Table output (e.g.
                // `scoop status`) is never truncated or raced by auto-close.
                let wrapped = format!(
                    "$global:LASTEXITCODE = 0; $sl_ok = $true; try {{ & {{ {cmd} }} | Out-Default; $sl_ok = $? }} catch {{ $_ | Out-Default; $sl_ok = $false }}; $sl_ec = if (-not $sl_ok) {{ if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ $LASTEXITCODE }} else {{ 1 }} }} elseif ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {{ $LASTEXITCODE }} else {{ 0 }}; [Console]::Out.Flush(); [Console]::Error.Flush(); [Console]::Write(\"$([char]27)]9999;SL_DONE;$sl_ec$([char]7)\")"
                );
                ShellCommandSpec {
                    program: program.into(),
                    args: vec![
                        "-NoLogo".into(),
                        "-NoProfile".into(),
                        "-NoExit".into(),
                        "-Command".into(),
                        wrapped,
                    ],
                }
            }
            (Self::PowerShell | Self::Pwsh, None) => {
                let program = match self {
                    Self::Pwsh => "pwsh.exe",
                    _ => "powershell.exe",
                };
                // Preserve existing prompt (e.g. Oh My Posh) and emit hidden sentinel only after first prompt
                let prompt_hook = r#"$global:__sl_orig_prompt = $function:prompt; $global:__sl_prompt_ready = $false; function global:prompt { if ($global:__sl_prompt_ready) { $__sl_ec = if ($?) { 0 } else { if ($LASTEXITCODE) { $LASTEXITCODE } else { 1 } }; [Console]::Out.Flush(); [Console]::Error.Flush(); [Console]::Write("$([char]27)]9999;SL_DONE;$__sl_ec$([char]7)") } else { $global:__sl_prompt_ready = $true }; if ($global:__sl_orig_prompt) { & $global:__sl_orig_prompt } else { "PS $($executionContext.SessionState.Path.CurrentLocation)> " } }"#;
                ShellCommandSpec {
                    program: program.into(),
                    args: vec![
                        "-NoLogo".into(),
                        "-NoExit".into(),
                        "-Command".into(),
                        prompt_hook.into(),
                    ],
                }
            }
            _ => self.build_command_spec(command),
        }
    }
}

/// Parse the body of a shell command (after the trigger prefix has been stripped,
/// or when already in `PanelMode::Shell`) into shell backend + command text.
///
/// Supports optional explicit backend override prefixes such as:
/// - `cmd: dir`
/// - `wsl: ls -la`
/// - `pwsh: $PSVersionTable`
/// - `ps: Get-Date`
pub fn parse_shell_body(raw_body: &str, default_shell: ShellKind) -> ParsedShellQuery {
    let body = raw_body.trim_start();

    if let Some((prefix, cmd)) = body.split_once(':') {
        let shell_override = match prefix.trim().to_ascii_lowercase().as_str() {
            "ps" | "powershell" => Some(ShellKind::PowerShell),
            "pwsh" | "ps7" => Some(ShellKind::Pwsh),
            "cmd" => Some(ShellKind::Cmd),
            "wsl" => Some(ShellKind::Wsl),
            _ => None,
        };
        if let Some(shell) = shell_override {
            return ParsedShellQuery {
                shell,
                // Preserve trailing spaces so UI cursor advances immediately per space keystroke.
                command: cmd.trim_start().to_string(),
            };
        }
    }

    ParsedShellQuery {
        shell: default_shell,
        // Preserve trailing spaces for live input rendering.
        command: body.to_string(),
    }
}

fn normalize_prefix_symbol(ch: char) -> char {
    match ch {
        '》' | '＞' => '>',
        '《' | '＜' => '<',
        '：' => ':',
        '；' => ';',
        '￥' | '＄' => '$',
        '＠' => '@',
        '＃' => '#',
        '！' => '!',
        '？' => '?',
        '、' | '／' => '/',
        '。' | '．' => '.',
        '，' => ',',
        '（' => '(',
        '）' => ')',
        '【' => '[',
        '】' => ']',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32((ch as u32) - 0xFEE0).unwrap_or(ch),
        _ => ch,
    }
}

fn strip_prefix_cjk_insensitive<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        return None;
    }
    let mut in_chars = input.char_indices();
    let mut matched_end = 0usize;
    for p_ch in prefix.chars() {
        let (byte_idx, i_ch) = in_chars.next()?;
        if normalize_prefix_symbol(i_ch) != normalize_prefix_symbol(p_ch) {
            return None;
        }
        matched_end = byte_idx + i_ch.len_utf8();
    }
    Some(&input[matched_end..])
}

/// Parse a launcher query starting with a configurable prefix (e.g. `>`, `:`, `$`)
/// into shell backend + command text, ignoring Chinese/English symbol differences.
pub fn parse_shell_query_with_prefix(
    raw: &str,
    prefix: &str,
    default_shell: ShellKind,
) -> Option<ParsedShellQuery> {
    let trimmed = raw.trim_start();
    let rest = strip_prefix_cjk_insensitive(trimmed, prefix)?;
    Some(parse_shell_body(rest, default_shell))
}

/// Parse a launcher query starting with `>` into shell backend + command text.
///
/// Supports optional explicit backend override prefixes such as:
/// - `> cmd: dir`
/// - `> wsl: ls -la`
/// - `> pwsh: $PSVersionTable`
/// - `> ps: Get-Date`
pub fn parse_shell_query(raw: &str, default_shell: ShellKind) -> Option<ParsedShellQuery> {
    parse_shell_query_with_prefix(raw, ">", default_shell)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_and_override_shell_queries() {
        assert_eq!(parse_shell_query("chrome", ShellKind::PowerShell), None);

        let basic = parse_shell_query("> cargo build --release", ShellKind::PowerShell)
            .expect("should parse >");
        assert_eq!(basic.shell, ShellKind::PowerShell);
        assert_eq!(basic.command, "cargo build --release");

        let empty = parse_shell_query(">   ", ShellKind::PowerShell).expect("empty >");
        assert_eq!(empty.shell, ShellKind::PowerShell);
        assert_eq!(empty.command, "");

        let wsl = parse_shell_query("> wsl: docker compose up -d", ShellKind::PowerShell)
            .expect("wsl override");
        assert_eq!(wsl.shell, ShellKind::Wsl);
        assert_eq!(wsl.command, "docker compose up -d");

        let cmd = parse_shell_query("> cmd: ipconfig /flushdns", ShellKind::PowerShell)
            .expect("cmd override");
        assert_eq!(cmd.shell, ShellKind::Cmd);
        assert_eq!(cmd.command, "ipconfig /flushdns");

        // Regular commands containing ':' (like paths or URLs) should NOT be misparsed
        let path_cmd = parse_shell_query("> ls C:\\Users", ShellKind::PowerShell).expect("path");
        assert_eq!(path_cmd.shell, ShellKind::PowerShell);
        assert_eq!(path_cmd.command, "ls C:\\Users");

        // Trailing spaces must be preserved for immediate visual feedback in input box
        let trailing = parse_shell_query("> ping -n 5   ", ShellKind::PowerShell)
            .expect("trailing spaces");
        assert_eq!(trailing.command, "ping -n 5   ");

        let wsl_trailing = parse_shell_query("> wsl: echo hi  ", ShellKind::PowerShell)
            .expect("wsl trailing");
        assert_eq!(wsl_trailing.shell, ShellKind::Wsl);
        assert_eq!(wsl_trailing.command, "echo hi  ");
    }

    #[test]
    fn builds_correct_args_for_each_shell_backend() {
        let ps_one = ShellKind::PowerShell.build_command_spec(Some("echo hi"));
        assert_eq!(ps_one.program, "powershell.exe");
        assert_eq!(
            ps_one.args,
            vec!["-NoLogo", "-NoProfile", "-Command", "echo hi"]
        );

        let ps_int = ShellKind::PowerShell.build_command_spec(None);
        assert_eq!(ps_int.program, "powershell.exe");
        assert_eq!(ps_int.args, vec!["-NoLogo"]);

        let pwsh_one = ShellKind::Pwsh.build_command_spec(Some("Get-Date"));
        assert_eq!(pwsh_one.program, "pwsh.exe");
        assert_eq!(
            pwsh_one.args,
            vec!["-NoLogo", "-NoProfile", "-Command", "Get-Date"]
        );

        let cmd_one = ShellKind::Cmd.build_command_spec(Some("dir"));
        assert_eq!(cmd_one.program, "cmd.exe");
        assert_eq!(cmd_one.args, vec!["/C", "dir"]);

        let wsl_one = ShellKind::Wsl.build_command_spec(Some("uname -a"));
        assert_eq!(wsl_one.program, "wsl.exe");
        assert_eq!(wsl_one.args, vec!["--", "sh", "-lc", "uname -a"]);
    }
}
