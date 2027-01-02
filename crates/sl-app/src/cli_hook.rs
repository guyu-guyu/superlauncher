//! Ultra-fast headless CLI subcommand: `superlauncher hook agent ...`
//!
//! Invoked at the very start of `main()` before initializing GPUI, logging,
//! or the system tray so external AI Agent hooks finish in < 10 ms without
//! spawning any GUI window.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use sl_agent_monitor::{DEFAULT_PIPE_NAME, send_hook_event};
use sl_platform_win::agent_window::find_host_agent_pid;
use sl_protocol::{AgentHookPayload, AgentState};

/// Parsed CLI invocation for `superlauncher hook agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHookCli {
    pub pipe_name: String,
    pub payload: AgentHookPayload,
    pub read_stdin: bool,
    pub stdin_event_name: Option<String>,
}

/// Entry point for `superlauncher hook agent <args...>`. Returns process exit code.
pub fn run_agent_hook_cli(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_usage();
        return 0;
    }

    let wants_stdin = args.iter().any(|a| a == "--stdin");
    let stdin_json = if wants_stdin {
        let mut buf = String::new();
        if let Err(err) = std::io::stdin().read_to_string(&mut buf) {
            eprintln!("superlauncher hook agent: failed to read stdin: {err}");
            None
        } else {
            Some(buf)
        }
    } else {
        None
    };

    let auto_pid = find_host_agent_pid(std::process::id());
    let parsed = match parse_agent_hook_args(args, stdin_json.as_deref(), auto_pid) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("superlauncher hook agent: {err}");
            if wants_stdin {
                emit_hook_stdout_response(None);
                return 0;
            }
            return 2;
        }
    };

    let send_res = send_hook_event(&parsed.pipe_name, &parsed.payload);
    if let Err(err) = &send_res {
        eprintln!("superlauncher hook agent: {err}");
    }

    if wants_stdin {
        emit_hook_stdout_response(parsed.stdin_event_name.as_deref());
        // Never block Cursor / Claude Code hook pipelines even if SuperLauncher is closed.
        return 0;
    }

    if send_res.is_ok() { 0 } else { 1 }
}

/// Emit the expected JSON response to stdout for Cursor / Claude Code stdin hooks.
pub fn format_hook_stdout_response(stdin_event_name: Option<&str>) -> &'static str {
    if stdin_event_name.is_some_and(|ev| ev.eq_ignore_ascii_case("beforeSubmitPrompt")) {
        r#"{"continue":true}"#
    } else {
        "{}"
    }
}

fn emit_hook_stdout_response(stdin_event_name: Option<&str>) {
    println!("{}", format_hook_stdout_response(stdin_event_name));
}

/// Parse CLI arguments and optional `--stdin` JSON into a [`ParsedHookCli`].
pub fn parse_agent_hook_args(
    args: &[String],
    stdin_json: Option<&str>,
    auto_parent_pid: Option<u32>,
) -> Result<ParsedHookCli> {
    let mut pipe_name = DEFAULT_PIPE_NAME.to_string();
    let mut read_stdin = false;
    let mut stdin_event_name: Option<String> = None;

    let mut payload = if let Some(raw) = stdin_json
        .map(|s| s.trim_start_matches('\u{FEFF}').trim())
        .filter(|s| !s.is_empty())
    {
        match parse_stdin_hook_json(raw) {
            Ok((p, ev_name)) => {
                stdin_event_name = ev_name;
                p
            }
            Err(err) => {
                // Never fail or block Cursor / Claude Code on unexpected stdin payloads;
                // log to stderr and safely fall back to CLI flags.
                eprintln!("superlauncher hook agent: ignoring malformed --stdin JSON: {err}");
                AgentHookPayload::default()
            }
        }
    } else {
        AgentHookPayload::default()
    };

    let mut pid_explicit = payload.pid.is_some();
    let mut idx = 0usize;

    while idx < args.len() {
        let flag = args[idx].as_str();
        let next_val = |i: &mut usize, name: &str| -> Result<String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| anyhow!("missing value for {name}"))
        };

        match flag {
            "--id" => {
                payload.id = next_val(&mut idx, "--id")?;
            }
            "--name" => {
                payload.name = Some(next_val(&mut idx, "--name")?);
            }
            "--project" => {
                payload.project = Some(next_val(&mut idx, "--project")?);
            }
            "--state" => {
                let raw = next_val(&mut idx, "--state")?;
                let parsed = AgentState::parse_loose(&raw).ok_or_else(|| {
                    anyhow!(
                        "invalid --state '{raw}' (expected working|waiting_approval|waiting_input|completed|error)"
                    )
                })?;
                payload.state = Some(parsed);
            }
            "--summary" => {
                payload.summary = Some(next_val(&mut idx, "--summary")?);
            }
            "--pid" => {
                let raw = next_val(&mut idx, "--pid")?;
                let pid = raw
                    .trim()
                    .parse::<u32>()
                    .with_context(|| format!("invalid --pid '{raw}'"))?;
                payload.pid = Some(pid);
                pid_explicit = true;
            }
            "--hwnd" => {
                let raw = next_val(&mut idx, "--hwnd")?;
                let hwnd = parse_hwnd_value(&raw)?;
                payload.hwnd = Some(hwnd);
            }
            "--title" | "--window-title" => {
                payload.window_title = Some(next_val(&mut idx, flag)?);
            }
            "--pipe" => {
                pipe_name = next_val(&mut idx, "--pipe")?;
            }
            "--clear" => {
                payload.clear = true;
            }
            "--stdin" => {
                read_stdin = true;
            }
            other => {
                return Err(anyhow!("unknown argument '{other}'"));
            }
        }
        idx += 1;
    }

    if !payload.clear && !pid_explicit {
        payload.pid = auto_parent_pid;
    }

    if payload.id.trim().is_empty() {
        payload.id = match payload.pid {
            Some(pid) if pid != 0 => format!("agent-{pid}"),
            _ => "default-agent".to_string(),
        };
    }

    if !payload.clear && payload.state.is_none() {
        payload.state = Some(AgentState::Working);
    }

    Ok(ParsedHookCli {
        pipe_name,
        payload,
        read_stdin,
        stdin_event_name,
    })
}

fn parse_hwnd_value(raw: &str) -> Result<isize> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        isize::from_str_radix(hex, 16).with_context(|| format!("invalid hex --hwnd '{raw}'"))
    } else {
        trimmed
            .parse::<isize>()
            .with_context(|| format!("invalid --hwnd '{raw}'"))
    }
}

fn extract_dir_name(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim().trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return None;
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Best-effort parser for `--stdin` JSON. Supports native `AgentHookPayload`,
/// Cursor Agent Hooks (`conversation_id`, `workspace_roots`, `hook_event_name`, `command`),
/// and Claude Code / Gemini CLI Hook JSON (`session_id`, `hook_event_name`, `cwd`, `tool_name`, `message`).
fn parse_stdin_hook_json(raw: &str) -> Result<(AgentHookPayload, Option<String>)> {
    let cleaned = raw.trim_start_matches('\u{FEFF}').trim();
    let val: serde_json::Value =
        serde_json::from_str(cleaned).context("failed to parse --stdin JSON")?;
    let Some(obj) = val.as_object() else {
        return Err(anyhow!("--stdin JSON must be an object"));
    };

    let get_str = |key: &str| -> Option<String> {
        obj.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };

    let event_name = get_str("hook_event_name").or_else(|| get_str("hookEventName"));

    let id = get_str("id")
        .or_else(|| get_str("conversation_id"))
        .or_else(|| get_str("conversationId"))
        .or_else(|| get_str("session_id"))
        .unwrap_or_default();

    let name = get_str("name").or_else(|| {
        if obj.contains_key("conversationId")
            || obj.contains_key("hookEventName")
            || obj.contains_key("workspacePaths")
        {
            Some("Antigravity".to_string())
        } else if obj.contains_key("conversation_id") || obj.contains_key("workspace_roots") {
            Some("Cursor".to_string())
        } else if obj.contains_key("hook_event_name") || obj.contains_key("session_id") {
            Some("Claude Code".to_string())
        } else {
            None
        }
    });

    let project = get_str("project")
        .or_else(|| {
            obj.get("workspacePaths")
                .or_else(|| obj.get("workspace_roots"))
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.iter().find_map(|item| item.as_str()))
                .and_then(extract_dir_name)
        })
        .or_else(|| get_str("cwd").and_then(|cwd| extract_dir_name(&cwd)));

    let (inferred_state, inferred_clear) = infer_hook_state_and_clear(obj);
    let state = get_str("state")
        .and_then(|s| AgentState::parse_loose(&s))
        .or(inferred_state);

    let tool_call_summary = obj.get("toolCall").and_then(|tc| {
        let tname = tc.get("name").and_then(|v| v.as_str()).map(str::trim)?;
        if tname.is_empty() {
            return None;
        }
        if tname == "run_command" {
            if let Some(cmd) = tc
                .get("args")
                .and_then(|a| a.get("CommandLine"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let short: String = cmd.chars().take(48).collect();
                return Some(format!("命令: {short}"));
            }
        }
        Some(format!("调用 {tname}"))
    });

    let summary = get_str("summary")
        .or_else(|| get_str("message"))
        .or_else(|| get_str("command"))
        .or(tool_call_summary)
        .or_else(|| get_str("tool_name").map(|t| format!("执行 {t}")))
        .or_else(|| {
            get_str("lastUserInput").map(|s| {
                let short: String = s.chars().take(40).collect();
                short
            })
        })
        .or_else(|| get_str("title"));

    let pid = obj
        .get("pid")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok());

    let hwnd = obj
        .get("hwnd")
        .and_then(|v| v.as_i64())
        .and_then(|n| isize::try_from(n).ok());

    let window_title = get_str("window_title").or_else(|| get_str("title"));
    let clear = obj
        .get("clear")
        .and_then(|v| v.as_bool())
        .unwrap_or(inferred_clear);

    Ok((
        AgentHookPayload {
            id,
            name,
            project,
            state,
            summary,
            pid,
            hwnd,
            window_title,
            clear,
        },
        event_name,
    ))
}

fn infer_hook_state_and_clear(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> (Option<AgentState>, bool) {
    let notif = obj
        .get("notification_type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if notif.contains("permission") || notif.contains("approval") {
        return (Some(AgentState::WaitingApproval), false);
    }
    if notif.contains("idle") || notif.contains("input") || notif.contains("elicitation") {
        return (Some(AgentState::WaitingInput), false);
    }

    let event = obj
        .get("hook_event_name")
        .or_else(|| obj.get("hookEventName"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let has_error = obj
        .get("error")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    let term_reason = obj
        .get("terminationReason")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    match event {
        "beforeShellExecution" | "PermissionRequest" => (Some(AgentState::WaitingApproval), false),
        "Notification" => (Some(AgentState::WaitingInput), false),
        "postToolUseFailure" => (Some(AgentState::Error), false),
        "stop" | "Stop" | "SubagentStop" | "AfterAgent" => {
            if has_error || term_reason.eq_ignore_ascii_case("ERROR") {
                (Some(AgentState::Error), false)
            } else {
                (Some(AgentState::Completed), false)
            }
        }
        "PostToolUse" | "postToolUse" => {
            if has_error {
                (Some(AgentState::Error), false)
            } else {
                (Some(AgentState::Working), false)
            }
        }
        "beforeSubmitPrompt"
        | "UserPromptSubmit"
        | "preToolUse"
        | "PreToolUse"
        | "afterShellExecution"
        | "BeforeAgent"
        | "SessionStart"
        | "PreInvocation"
        | "PostInvocation" => (Some(AgentState::Working), false),
        "sessionEnd" | "SessionEnd" => (None, true),
        _ => (None, false),
    }
}

fn print_usage() {
    eprintln!(
        "Usage: superlauncher hook agent [OPTIONS]\n\
         \n\
         Options:\n\
           --id <ID>              Unique agent session identifier\n\
           --name <NAME>          Agent display name (e.g. \"Claude Code\")\n\
           --project <PROJECT>    Project or workspace name\n\
           --state <STATE>        working | waiting_approval | waiting_input | completed | error\n\
           --summary <TEXT>       Current step or action summary\n\
           --pid <PID>            Process ID (defaults to host agent PID)\n\
           --hwnd <HWND>          Optional target HWND (decimal or 0x hex)\n\
           --title <TITLE>        Optional fallback window title substring\n\
           --clear                Remove this agent session card\n\
           --stdin                Read JSON payload from stdin (compatible with Cursor / Claude Code hooks)\n\
           --pipe <PIPE>          Override Named Pipe path (default: {DEFAULT_PIPE_NAME})"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parses_full_flags_and_state_aliases() {
        let parsed = parse_agent_hook_args(
            &s(&[
                "--id",
                "claude-api",
                "--name",
                "Claude Code",
                "--project",
                "api-server",
                "--state",
                "waiting-approval",
                "--summary",
                "npm test",
                "--pid",
                "12345",
                "--hwnd",
                "0x1A2B",
                "--title",
                "Windows Terminal",
            ]),
            None,
            Some(999),
        )
        .expect("parse args");

        assert_eq!(parsed.pipe_name, DEFAULT_PIPE_NAME);
        assert_eq!(parsed.payload.id, "claude-api");
        assert_eq!(parsed.payload.name.as_deref(), Some("Claude Code"));
        assert_eq!(parsed.payload.project.as_deref(), Some("api-server"));
        assert_eq!(parsed.payload.state, Some(AgentState::WaitingApproval));
        assert_eq!(parsed.payload.summary.as_deref(), Some("npm test"));
        assert_eq!(parsed.payload.pid, Some(12345));
        assert_eq!(parsed.payload.hwnd, Some(0x1A2B));
        assert_eq!(
            parsed.payload.window_title.as_deref(),
            Some("Windows Terminal")
        );
        assert!(!parsed.payload.clear);
    }

    #[test]
    fn parses_defaults_clear_and_state_aliases() {
        // Default state = Working, auto host PID, fallback id
        let def = parse_agent_hook_args(&s(&[]), None, Some(4242)).expect("default parse");
        assert_eq!(def.payload.id, "agent-4242");
        assert_eq!(def.payload.pid, Some(4242));
        assert_eq!(def.payload.state, Some(AgentState::Working));

        // --clear does not force default state or parent PID
        let cleared = parse_agent_hook_args(&s(&["--id", "c1", "--clear"]), None, Some(4242))
            .expect("clear parse");
        assert!(cleared.payload.clear);
        assert_eq!(cleared.payload.id, "c1");
        assert_eq!(cleared.payload.state, None);
        assert_eq!(cleared.payload.pid, None);

        // Aliases
        for (raw, expected) in [
            ("working", AgentState::Working),
            ("running", AgentState::Working),
            ("waiting_approval", AgentState::WaitingApproval),
            ("permission", AgentState::WaitingApproval),
            ("waiting_input", AgentState::WaitingInput),
            ("prompt", AgentState::WaitingInput),
            ("completed", AgentState::Completed),
            ("done", AgentState::Completed),
            ("error", AgentState::Error),
            ("failed", AgentState::Error),
        ] {
            let p = parse_agent_hook_args(&s(&["--id", "a", "--state", raw]), None, None)
                .unwrap_or_else(|e| panic!("failed to parse state '{raw}': {e}"));
            assert_eq!(p.payload.state, Some(expected));
        }
    }

    #[test]
    fn merges_claude_code_stdin_json_with_cli_overrides() {
        let stdin = r#"{
            "session_id": "cc-99",
            "hook_event_name": "PermissionRequest",
            "cwd": "F:\\Projects\\api-server",
            "tool_name": "Bash"
        }"#;
        let parsed = parse_agent_hook_args(
            &s(&["--stdin", "--summary", "请求执行 npm test"]),
            Some(stdin),
            Some(8888),
        )
        .expect("stdin merge");

        assert!(parsed.read_stdin);
        assert_eq!(parsed.payload.id, "cc-99");
        assert_eq!(parsed.payload.name.as_deref(), Some("Claude Code"));
        assert_eq!(parsed.payload.project.as_deref(), Some("api-server"));
        assert_eq!(parsed.payload.state, Some(AgentState::WaitingApproval));
        assert_eq!(
            parsed.payload.summary.as_deref(),
            Some("请求执行 npm test")
        );
        assert_eq!(parsed.payload.pid, Some(8888));
    }

    #[test]
    fn parses_cursor_utf8_bom_stdin_and_stdout_response() {
        // UTF-8 BOM + Cursor beforeShellExecution payload
        let bom_stdin = "\u{FEFF}{\
            \"conversation_id\": \"cur-conv-42\",\
            \"hook_event_name\": \"beforeShellExecution\",\
            \"workspace_roots\": [\"F:\\\\Projects\\\\superlauncher\"],\
            \"command\": \"cargo test\"\
        }";
        let parsed = parse_agent_hook_args(&s(&["--stdin"]), Some(bom_stdin), Some(7777))
            .expect("parse Cursor BOM stdin");

        assert_eq!(parsed.payload.id, "cur-conv-42");
        assert_eq!(parsed.payload.name.as_deref(), Some("Cursor"));
        assert_eq!(parsed.payload.project.as_deref(), Some("superlauncher"));
        assert_eq!(parsed.payload.state, Some(AgentState::WaitingApproval));
        assert_eq!(parsed.payload.summary.as_deref(), Some("cargo test"));
        assert_eq!(parsed.payload.pid, Some(7777));
        assert_eq!(
            format_hook_stdout_response(parsed.stdin_event_name.as_deref()),
            "{}"
        );

        // beforeSubmitPrompt must return {"continue":true}
        let submit_stdin = "\u{FEFF}{\"conversation_id\":\"cur-conv-42\",\"hook_event_name\":\"beforeSubmitPrompt\"}";
        let submit_parsed =
            parse_agent_hook_args(&s(&["--stdin"]), Some(submit_stdin), Some(7777))
                .expect("parse beforeSubmitPrompt");
        assert_eq!(submit_parsed.payload.state, Some(AgentState::Working));
        assert_eq!(
            format_hook_stdout_response(submit_parsed.stdin_event_name.as_deref()),
            r#"{"continue":true}"#
        );

        // sessionEnd sets clear = true
        let end_stdin = r#"{"conversation_id":"cur-conv-42","hook_event_name":"sessionEnd"}"#;
        let end_parsed = parse_agent_hook_args(&s(&["--stdin"]), Some(end_stdin), Some(7777))
            .expect("parse sessionEnd");
        assert!(end_parsed.payload.clear);

        // Malformed JSON safely falls back to CLI flags instead of failing
        let fallback = parse_agent_hook_args(
            &s(&["--stdin", "--name", "Cursor", "--state", "working"]),
            Some("\u{FEFF}not valid json"),
            Some(5555),
        )
        .expect("malformed stdin must fall back gracefully");
        assert_eq!(fallback.payload.name.as_deref(), Some("Cursor"));
        assert_eq!(fallback.payload.state, Some(AgentState::Working));
        assert_eq!(fallback.payload.pid, Some(5555));
    }

    #[test]
    fn parses_antigravity_camel_case_stdin_events() {
        let pre_tool = r#"{
            "conversationId": "ag-conv-123",
            "workspacePaths": ["E:\\Projects\\superlauncher"],
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "tool_1",
                "name": "run_command",
                "args": { "CommandLine": "cargo test --workspace" }
            }
        }"#;
        let parsed = parse_agent_hook_args(&s(&["--stdin"]), Some(pre_tool), Some(6666))
            .expect("parse Antigravity PreToolUse");
        assert_eq!(parsed.payload.id, "ag-conv-123");
        assert_eq!(parsed.payload.name.as_deref(), Some("Antigravity"));
        assert_eq!(parsed.payload.project.as_deref(), Some("superlauncher"));
        assert_eq!(parsed.payload.state, Some(AgentState::Working));
        assert_eq!(
            parsed.payload.summary.as_deref(),
            Some("命令: cargo test --workspace")
        );
        assert_eq!(
            format_hook_stdout_response(parsed.stdin_event_name.as_deref()),
            "{}"
        );

        let stop_ok = r#"{
            "conversationId": "ag-conv-123",
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL"
        }"#;
        let parsed_stop = parse_agent_hook_args(&s(&["--stdin"]), Some(stop_ok), Some(6666))
            .expect("parse Antigravity Stop");
        assert_eq!(parsed_stop.payload.state, Some(AgentState::Completed));

        let stop_err = r#"{
            "conversationId": "ag-conv-123",
            "hookEventName": "Stop",
            "terminationReason": "ERROR",
            "error": "tool timeout"
        }"#;
        let parsed_err = parse_agent_hook_args(&s(&["--stdin"]), Some(stop_err), Some(6666))
            .expect("parse Antigravity Stop error");
        assert_eq!(parsed_err.payload.state, Some(AgentState::Error));
    }
}
