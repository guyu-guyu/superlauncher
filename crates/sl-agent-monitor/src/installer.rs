//! Config-file-driven AI Agent Hook installer & status inspector.
//!
//! Reads agent hook definitions from `%AppData%\SuperLauncher\agent_hooks.toml`
//! (auto-seeding `DEFAULT_AGENT_HOOKS_TOML` on first run) so users can freely edit
//! or add new `[[agents]]` entries and click "刷新" in Settings without recompiling.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

/// Built-in default `%AppData%\SuperLauncher\agent_hooks.toml` template.
pub const DEFAULT_AGENT_HOOKS_TOML: &str = r#"# SuperLauncher AI Agent Hook 注册表
# 可自由编辑现有条目或追加新的 [[agents]]，保存后在设置页点击「刷新」即时生效。
# 支持变量：
#   {{exe_path}}      当前运行的 superlauncher.exe 绝对路径（Windows 原生反斜杠路径，无需配置 PATH）
#   %USERPROFILE%     当前用户主目录
#   %APPDATA%         当前用户 Roaming AppData 目录
#   %LOCALAPPDATA%    当前用户 Local AppData 目录
#   ~                 当前用户主目录

[[agents]]
id = "antigravity"
name = "Antigravity"
description = "监听 Antigravity 桌面版会话启动、思考调用、工具执行与回合完成事件"
config_path = "%USERPROFILE%\\.gemini\\config\\hooks.json"
installer_kind = "antigravity_json_hooks"
root_key = "superlauncher"

[agents.events]
SessionStart = "\"{{exe_path}}\" hook agent --stdin --name \"Antigravity\" --title \"Antigravity\" --state working --summary \"Antigravity 会话已启动\""
PreInvocation = "\"{{exe_path}}\" hook agent --stdin --name \"Antigravity\" --title \"Antigravity\" --state working --summary \"Antigravity 思考与规划中\""
PreToolUse = "\"{{exe_path}}\" hook agent --stdin --name \"Antigravity\" --title \"Antigravity\" --state working"
PostToolUse = "\"{{exe_path}}\" hook agent --stdin --name \"Antigravity\" --title \"Antigravity\" --state working"
Stop = "\"{{exe_path}}\" hook agent --stdin --name \"Antigravity\" --title \"Antigravity\" --state completed --summary \"Antigravity 回合已完成\""

[[agents]]
id = "claude-code"
name = "Claude Code"
description = "监听思考执行、工具权限审批、通知与回合结束事件"
config_path = "%USERPROFILE%\\.claude\\settings.json"
installer_kind = "claude_json_hooks"
root_key = "hooks"

[agents.events]
UserPromptSubmit = "\"{{exe_path}}\" hook agent --stdin --name \"Claude Code\" --state working --summary \"思考与执行中\""
PermissionRequest = "\"{{exe_path}}\" hook agent --stdin --name \"Claude Code\" --state waiting_approval"
Notification = "\"{{exe_path}}\" hook agent --stdin --name \"Claude Code\""
Stop = "\"{{exe_path}}\" hook agent --stdin --name \"Claude Code\" --state completed --summary \"任务已完成\""
SessionEnd = "\"{{exe_path}}\" hook agent --stdin --name \"Claude Code\" --clear"

[[agents]]
id = "cursor"
name = "Cursor"
description = "监听 Cursor Agent 提示提交、终端审批、失败与回合结束状态"
config_path = "%USERPROFILE%\\.cursor\\hooks.json"
installer_kind = "json_hooks"
root_key = "hooks"

[agents.root_defaults]
version = 1

[agents.events]
beforeSubmitPrompt = "\"{{exe_path}}\" hook agent --stdin --name \"Cursor\" --state working --summary \"Cursor Agent 思考与执行中\""
beforeShellExecution = "\"{{exe_path}}\" hook agent --stdin --name \"Cursor\" --state waiting_approval --summary \"Cursor 请求执行终端命令\""
afterShellExecution = "\"{{exe_path}}\" hook agent --stdin --name \"Cursor\" --state working --summary \"Cursor 终端命令已执行\""
postToolUseFailure = "\"{{exe_path}}\" hook agent --stdin --name \"Cursor\" --state error --summary \"Cursor 工具执行失败\""
stop = "\"{{exe_path}}\" hook agent --stdin --name \"Cursor\" --state completed --summary \"Cursor 回合已完成\""
sessionEnd = "\"{{exe_path}}\" hook agent --stdin --name \"Cursor\" --clear"

[[agents]]
id = "gemini-cli"
name = "Gemini CLI"
description = "监听 Gemini CLI Agent 执行、通知与会话结束状态"
config_path = "%USERPROFILE%\\.gemini\\settings.json"
installer_kind = "claude_json_hooks"
root_key = "hooks"

[agents.events]
BeforeAgent = "\"{{exe_path}}\" hook agent --stdin --name \"Gemini CLI\" --state working --summary \"Gemini 思考与执行中\""
Notification = "\"{{exe_path}}\" hook agent --stdin --name \"Gemini CLI\""
AfterAgent = "\"{{exe_path}}\" hook agent --stdin --name \"Gemini CLI\" --state completed --summary \"Gemini 回合已完成\""
SessionEnd = "\"{{exe_path}}\" hook agent --stdin --name \"Gemini CLI\" --clear"

[[agents]]
id = "grok-cli"
name = "Grok CLI"
description = "监听 Grok Build / CLI 思考执行、工具权限审批、通知与回合结束事件"
config_path = "%USERPROFILE%\\.grok\\hooks\\superlauncher.json"
installer_kind = "claude_json_hooks"
root_key = "hooks"

[agents.events]
UserPromptSubmit = "\"{{exe_path}}\" hook agent --stdin --name \"Grok CLI\" --state working --summary \"Grok 思考与执行中\""
PermissionRequest = "\"{{exe_path}}\" hook agent --stdin --name \"Grok CLI\" --state waiting_approval --summary \"Grok 请求权限审批\""
PostToolUse = "\"{{exe_path}}\" hook agent --stdin --name \"Grok CLI\" --state working --summary \"Grok 继续执行中\""
Notification = "\"{{exe_path}}\" hook agent --stdin --name \"Grok CLI\""
Stop = "\"{{exe_path}}\" hook agent --stdin --name \"Grok CLI\" --state completed --summary \"Grok 回合已完成\""
SessionEnd = "\"{{exe_path}}\" hook agent --stdin --name \"Grok CLI\" --clear"

[[agents]]
id = "codex-cli"
name = "Codex CLI"
description = "通过 Codex config.toml 的 notify 回调通知回合完成"
config_path = "%USERPROFILE%\\.codex\\config.toml"
installer_kind = "toml_notify"
target_key = "notify"
command_args = [
    "{{exe_path}}",
    "hook",
    "agent",
    "--name",
    "Codex CLI",
    "--state",
    "completed",
    "--summary",
    "Codex 回合已完成",
]
"#;

/// Top-level registry parsed from `agent_hooks.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentHookRegistry {
    #[serde(default)]
    pub agents: Vec<AgentHookDef>,
}

/// Supported installer strategies driven by `agent_hooks.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallerKind {
    /// Nested JSON hooks array (`{ "hooks": { "<Event>": [ { "hooks": [ { "type": "command", "command": "..." } ] } ] } }`),
    /// used by Claude Code and Gemini CLI.
    ClaudeJsonHooks,
    /// Flat JSON hooks array (`{ "hooks": { "<Event>": [ { "command": "..." } ] } }`),
    /// used by Cursor and similar JSON hook schemas.
    JsonHooks,
    /// Antigravity Desktop `hooks.json` schema (`{ "<hook_name>": { "<Event>": [...] } }`),
    /// where `PreToolUse`/`PostToolUse` use `{ "matcher": "*", "hooks": [...] }` and other
    /// events use flat `{ "type": "command", "command": "..." }` objects.
    AntigravityJsonHooks,
    /// TOML notify command array (`notify = ["<exe>", "hook", "agent", ...]`),
    /// used by Codex CLI.
    TomlNotify,
    /// Read-only snippet template with `{{exe_path}}` rendering and one-click copy.
    Snippet,
}

/// Single `[[agents]]` definition loaded from `agent_hooks.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentHookDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub config_path: String,
    pub installer_kind: InstallerKind,
    /// JSON top-level key holding the hook map (defaults to `"hooks"`).
    #[serde(default = "default_root_key")]
    pub root_key: String,
    /// Optional default top-level fields inserted into JSON config if absent (e.g. `version = 1`).
    #[serde(default)]
    pub root_defaults: BTreeMap<String, toml::Value>,
    /// Event name -> command template map (for `claude_json_hooks` / `json_hooks`).
    #[serde(default)]
    pub events: BTreeMap<String, String>,
    /// TOML key for `toml_notify` (defaults to `"notify"`).
    #[serde(default = "default_target_key")]
    pub target_key: String,
    /// Command argv template for `toml_notify`.
    #[serde(default)]
    pub command_args: Vec<String>,
    /// Raw snippet template for `snippet` (optional override for other kinds too).
    #[serde(default)]
    pub snippet: Option<String>,
}

fn default_root_key() -> String {
    "hooks".into()
}

fn default_target_key() -> String {
    "notify".into()
}

/// Current installation inspection result for a single `AgentHookDef`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHookStatus {
    pub config_exists: bool,
    pub installed: bool,
    pub resolved_path: PathBuf,
    pub rendered_snippet: String,
}

/// Result of installing or uninstalling a hook configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub target_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub message: String,
}

/// Return the default `agent_hooks.toml` path (`%AppData%\SuperLauncher\agent_hooks.toml`).
pub fn default_registry_path() -> PathBuf {
    ProjectDirs::from("", "", "SuperLauncher")
        .map(|d| d.config_dir().join("agent_hooks.toml"))
        .unwrap_or_else(|| PathBuf::from(".superlauncher").join("agent_hooks.toml"))
}

/// Load `%AppData%\SuperLauncher\agent_hooks.toml`, seeding it with `DEFAULT_AGENT_HOOKS_TOML`
/// if it does not yet exist.
pub fn load_or_init_hook_registry() -> Result<(PathBuf, AgentHookRegistry)> {
    let path = default_registry_path();
    let mut registry = load_or_init_hook_registry_at(&path)?;
    // Ensure newly added built-in Antigravity entry appears even for existing agent_hooks.toml files.
    if !registry.agents.iter().any(|a| a.id == "antigravity") {
        if let Ok(default_reg) = toml::from_str::<AgentHookRegistry>(DEFAULT_AGENT_HOOKS_TOML) {
            if let Some(ag) = default_reg.agents.into_iter().find(|a| a.id == "antigravity") {
                registry.agents.insert(0, ag);
            }
        }
    }
    Ok((path, registry))
}

/// Load or initialize an `agent_hooks.toml` registry at an explicit path.
pub fn load_or_init_hook_registry_at(path: &Path) -> Result<AgentHookRegistry> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create registry directory '{}'", parent.display()))?;
        }
        std::fs::write(path, DEFAULT_AGENT_HOOKS_TOML)
            .with_context(|| format!("write default agent_hooks.toml to '{}'", path.display()))?;
    }

    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read agent_hooks.toml from '{}'", path.display()))?;
    let registry: AgentHookRegistry = toml::from_str(&raw)
        .with_context(|| format!("parse agent_hooks.toml at '{}'", path.display()))?;
    Ok(registry)
}

/// Reset an `agent_hooks.toml` registry file back to `DEFAULT_AGENT_HOOKS_TOML`
/// (backing up any existing file to `.bak` first).
pub fn reset_hook_registry_to_default(path: &Path) -> Result<(Option<PathBuf>, AgentHookRegistry)> {
    let backup = backup_if_exists(path)?;
    atomic_write(path, DEFAULT_AGENT_HOOKS_TOML.as_bytes())?;
    let registry: AgentHookRegistry = toml::from_str(DEFAULT_AGENT_HOOKS_TOML)
        .context("parse built-in DEFAULT_AGENT_HOOKS_TOML")?;
    Ok((backup, registry))
}

/// Expand `%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%`, generic `%VAR%`, and leading `~`.
pub fn expand_config_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }

    let mut expanded = String::with_capacity(trimmed.len() + 32);
    let mut rest = trimmed;

    if let Some(after_tilde) = rest
        .strip_prefix("~/")
        .or_else(|| rest.strip_prefix("~\\"))
    {
        if let Some(home) = home_dir_string() {
            expanded.push_str(&home);
            expanded.push(std::path::MAIN_SEPARATOR);
            rest = after_tilde;
        }
    } else if rest == "~" {
        if let Some(home) = home_dir_string() {
            return PathBuf::from(home);
        }
    }

    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = rest[i + 1..].find('%') {
                let var_name = &rest[i + 1..i + 1 + rel_end];
                if !var_name.is_empty() {
                    if let Some(val) = lookup_env_var_ci(var_name) {
                        expanded.push_str(&val);
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
        }
        let ch = rest[i..].chars().next().unwrap();
        expanded.push(ch);
        i += ch.len_utf8();
    }

    PathBuf::from(expanded)
}

fn home_dir_string() -> Option<String> {
    lookup_env_var_ci("USERPROFILE").or_else(|| lookup_env_var_ci("HOME"))
}

fn lookup_env_var_ci(name: &str) -> Option<String> {
    if let Ok(val) = std::env::var(name) {
        return Some(val);
    }
    std::env::vars()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

/// Format an executable path for template substitution.
///
/// On Windows, preserves native backslashes (`\`) because `cmd.exe /c` rejects
/// quoted executable paths containing forward slashes (`/`). `serde_json` and
/// `toml` handle escaping automatically when serializing into config files.
pub fn format_exe_path_for_template(exe_path: &Path) -> String {
    #[cfg(target_os = "windows")]
    {
        exe_path.to_string_lossy().replace('/', "\\")
    }
    #[cfg(not(target_os = "windows"))]
    {
        exe_path.to_string_lossy().into_owned()
    }
}

/// Substitute `{{exe_path}}` inside a template string.
pub fn render_template(template: &str, exe_path: &Path) -> String {
    let formatted = format_exe_path_for_template(exe_path);
    template.replace("{{exe_path}}", &formatted)
}

/// Precisely identify commands injected by SuperLauncher (`superlauncher` + `hook agent`).
pub fn is_superlauncher_hook_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    lower.contains("superlauncher") && lower.contains("hook agent")
}

/// Inspect the current installation status and render a copyable snippet for `def`.
pub fn inspect_status(def: &AgentHookDef, exe_path: &Path) -> AgentHookStatus {
    let resolved_path = expand_config_path(&def.config_path);
    let config_exists = !resolved_path.as_os_str().is_empty() && resolved_path.exists();
    let rendered_snippet = render_snippet(def, exe_path);

    let installed = if !config_exists {
        false
    } else {
        match def.installer_kind {
            InstallerKind::ClaudeJsonHooks
            | InstallerKind::JsonHooks
            | InstallerKind::AntigravityJsonHooks => inspect_json_installed(&resolved_path, def),
            InstallerKind::TomlNotify => inspect_toml_notify_installed(&resolved_path, def),
            InstallerKind::Snippet => false,
        }
    };

    AgentHookStatus {
        config_exists,
        installed,
        resolved_path,
        rendered_snippet,
    }
}

/// Install (or idempotently update) SuperLauncher's hook entries into the agent's config file.
///
/// Preserves all existing user settings and unrelated hooks; creates a `.bak` backup if the
/// target file already exists; writes atomically via a temporary sibling file.
pub fn install_agent_hook(def: &AgentHookDef, exe_path: &Path) -> Result<InstallOutcome> {
    match def.installer_kind {
        InstallerKind::ClaudeJsonHooks
        | InstallerKind::JsonHooks
        | InstallerKind::AntigravityJsonHooks => install_json_hooks(def, exe_path),
        InstallerKind::TomlNotify => install_toml_notify(def, exe_path),
        InstallerKind::Snippet => {
            bail!(
                "{} 为只读片段模板，请点击「复制配置」手动粘贴",
                def.name
            )
        }
    }
}

/// Precisely remove only SuperLauncher-injected hook entries from the agent's config file.
///
/// Preserves all other user settings and third-party hooks 100% intact and creates a `.bak`
/// backup before modifying the file.
pub fn uninstall_agent_hook(def: &AgentHookDef) -> Result<InstallOutcome> {
    match def.installer_kind {
        InstallerKind::ClaudeJsonHooks
        | InstallerKind::JsonHooks
        | InstallerKind::AntigravityJsonHooks => uninstall_json_hooks(def),
        InstallerKind::TomlNotify => uninstall_toml_notify(def),
        InstallerKind::Snippet => {
            bail!("{} 为只读片段模板，无需自动卸载", def.name)
        }
    }
}

// ---------------------------------------------------------------------------
// Snippet rendering
// ---------------------------------------------------------------------------

fn render_snippet(def: &AgentHookDef, exe_path: &Path) -> String {
    if let Some(custom) = def.snippet.as_deref().filter(|s| !s.trim().is_empty()) {
        return render_template(custom, exe_path);
    }

    match def.installer_kind {
        InstallerKind::ClaudeJsonHooks
        | InstallerKind::JsonHooks
        | InstallerKind::AntigravityJsonHooks => {
            let mut root = JsonMap::new();
            insert_root_defaults(&mut root, &def.root_defaults);
            let mut hooks_map = JsonMap::new();
            for (event, cmd_tpl) in &def.events {
                let cmd = render_template(cmd_tpl, exe_path);
                let entry = build_json_hook_entry(def.installer_kind, event, &cmd);
                hooks_map.insert(event.clone(), JsonValue::Array(vec![entry]));
            }
            root.insert(def.root_key.clone(), JsonValue::Object(hooks_map));
            serde_json::to_string_pretty(&JsonValue::Object(root)).unwrap_or_default()
        }
        InstallerKind::TomlNotify => {
            let args: Vec<toml::Value> = def
                .command_args
                .iter()
                .map(|a| toml::Value::String(render_template(a, exe_path)))
                .collect();
            let mut table = toml::Table::new();
            table.insert(def.target_key.clone(), toml::Value::Array(args));
            toml::to_string_pretty(&table).unwrap_or_default()
        }
        InstallerKind::Snippet => String::new(),
    }
}

// ---------------------------------------------------------------------------
// JSON hooks installer (`claude_json_hooks` / `json_hooks`)
// ---------------------------------------------------------------------------

fn build_json_hook_entry(kind: InstallerKind, event_name: &str, command: &str) -> JsonValue {
    match kind {
        InstallerKind::ClaudeJsonHooks => serde_json::json!({
            "hooks": [
                {
                    "type": "command",
                    "command": command
                }
            ]
        }),
        InstallerKind::JsonHooks => serde_json::json!({
            "command": command
        }),
        InstallerKind::AntigravityJsonHooks => {
            if matches!(event_name, "PreToolUse" | "PostToolUse") {
                serde_json::json!({
                    "matcher": "*",
                    "hooks": [
                        {
                            "type": "command",
                            "command": command
                        }
                    ]
                })
            } else {
                serde_json::json!({
                    "type": "command",
                    "command": command
                })
            }
        }
        _ => JsonValue::Null,
    }
}

fn toml_value_to_json(val: &toml::Value) -> JsonValue {
    match val {
        toml::Value::String(s) => JsonValue::String(s.clone()),
        toml::Value::Integer(i) => JsonValue::Number((*i).into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(JsonValue::Number)
            .unwrap_or(JsonValue::Null),
        toml::Value::Boolean(b) => JsonValue::Bool(*b),
        toml::Value::Datetime(dt) => JsonValue::String(dt.to_string()),
        toml::Value::Array(arr) => JsonValue::Array(arr.iter().map(toml_value_to_json).collect()),
        toml::Value::Table(tbl) => {
            let mut map = JsonMap::new();
            for (k, v) in tbl {
                map.insert(k.clone(), toml_value_to_json(v));
            }
            JsonValue::Object(map)
        }
    }
}

fn insert_root_defaults(root: &mut JsonMap<String, JsonValue>, defaults: &BTreeMap<String, toml::Value>) {
    for (k, v) in defaults {
        if !root.contains_key(k) {
            root.insert(k.clone(), toml_value_to_json(v));
        }
    }
}

fn json_entry_has_superlauncher(entry: &JsonValue) -> bool {
    let Some(obj) = entry.as_object() else {
        return false;
    };
    if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
        if is_superlauncher_hook_command(cmd) {
            return true;
        }
    }
    if let Some(inner) = obj.get("hooks").and_then(|v| v.as_array()) {
        for item in inner {
            if let Some(cmd) = item.get("command").and_then(|v| v.as_str()) {
                if is_superlauncher_hook_command(cmd) {
                    return true;
                }
            }
        }
    }
    false
}

fn inspect_json_installed(path: &Path, def: &AgentHookDef) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    if raw.trim().is_empty() {
        return false;
    }
    let Ok(JsonValue::Object(root)) = serde_json::from_str::<JsonValue>(&raw) else {
        return false;
    };
    let Some(JsonValue::Object(hooks_map)) = root.get(&def.root_key) else {
        return false;
    };

    for val in hooks_map.values() {
        if let Some(arr) = val.as_array() {
            if arr.iter().any(json_entry_has_superlauncher) {
                return true;
            }
        }
    }
    false
}

fn load_or_create_json_root(path: &Path) -> Result<JsonMap<String, JsonValue>> {
    if !path.exists() {
        return Ok(JsonMap::new());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读取配置文件 '{}' 失败", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(JsonMap::new());
    }
    let parsed: JsonValue = serde_json::from_str(&raw)
        .with_context(|| format!("解析 JSON 文件 '{}' 失败，请检查语法", path.display()))?;
    match parsed {
        JsonValue::Object(map) => Ok(map),
        _ => bail!("配置文件 '{}' 根节点不是 JSON 对象", path.display()),
    }
}

fn install_json_hooks(def: &AgentHookDef, exe_path: &Path) -> Result<InstallOutcome> {
    let target_path = expand_config_path(&def.config_path);
    if target_path.as_os_str().is_empty() {
        bail!("{} 未配置有效的 config_path", def.name);
    }
    if def.events.is_empty() {
        bail!("{} 未配置任何 events 映射", def.name);
    }

    let mut root = load_or_create_json_root(&target_path)?;
    insert_root_defaults(&mut root, &def.root_defaults);

    let hooks_entry = root
        .entry(def.root_key.clone())
        .or_insert_with(|| JsonValue::Object(JsonMap::new()));
    let hooks_obj = hooks_entry
        .as_object_mut()
        .ok_or_else(|| anyhow!("字段 '{}' 不是 JSON 对象", def.root_key))?;

    for (event_name, cmd_tpl) in &def.events {
        let rendered_cmd = render_template(cmd_tpl, exe_path);
        let new_entry = build_json_hook_entry(def.installer_kind, event_name, &rendered_cmd);

        let arr_val = hooks_obj
            .entry(event_name.clone())
            .or_insert_with(|| JsonValue::Array(Vec::new()));
        let arr = arr_val
            .as_array_mut()
            .ok_or_else(|| anyhow!("Hook 事件 '{}' 不是 JSON 数组", event_name))?;

        // Idempotent upsert: update existing SuperLauncher entry in place without duplicating,
        // while preserving every user-owned entry in the same array.
        let mut updated_existing = false;
        for item in arr.iter_mut() {
            if let Some(obj) = item.as_object_mut() {
                if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
                    if is_superlauncher_hook_command(cmd) {
                        *item = new_entry.clone();
                        updated_existing = true;
                        break;
                    }
                }
                if let Some(inner) = obj.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                    if let Some(existing_hook) = inner.iter_mut().find(|h| {
                        h.get("command")
                            .and_then(|v| v.as_str())
                            .is_some_and(is_superlauncher_hook_command)
                    }) {
                        *existing_hook = serde_json::json!({
                            "type": "command",
                            "command": rendered_cmd
                        });
                        updated_existing = true;
                        break;
                    }
                }
            }
        }

        if !updated_existing {
            arr.push(new_entry);
        }
    }

    let backup_path = backup_if_exists(&target_path)?;
    let serialized = serde_json::to_string_pretty(&JsonValue::Object(root))
        .context("序列化更新后的 JSON 配置失败")?;
    atomic_write(&target_path, format!("{serialized}\n").as_bytes())?;

    let message = match &backup_path {
        Some(bak) => format!("已为 {} 安装 Hook（原配置已备份至 {}）", def.name, bak.display()),
        None => format!("已为 {} 创建配置并安装 Hook", def.name),
    };

    Ok(InstallOutcome {
        target_path,
        backup_path,
        message,
    })
}

fn uninstall_json_hooks(def: &AgentHookDef) -> Result<InstallOutcome> {
    let target_path = expand_config_path(&def.config_path);
    if !target_path.exists() {
        return Ok(InstallOutcome {
            target_path,
            backup_path: None,
            message: format!("{} 配置文件不存在，无需卸载", def.name),
        });
    }

    let mut root = load_or_create_json_root(&target_path)?;
    let mut removed_any = false;

    if let Some(hooks_obj) = root.get_mut(&def.root_key).and_then(|v| v.as_object_mut()) {
        let mut empty_events: Vec<String> = Vec::new();

        for (event_name, val) in hooks_obj.iter_mut() {
            let Some(arr) = val.as_array_mut() else {
                continue;
            };
            let mut event_changed = false;
            let mut kept: Vec<JsonValue> = Vec::with_capacity(arr.len());

            for mut entry in arr.drain(..) {
                let mut drop_entry = false;
                if let Some(obj) = entry.as_object_mut() {
                    // Case 1: flat entry `{ "command": "..." }`
                    if obj
                        .get("command")
                        .and_then(|v| v.as_str())
                        .is_some_and(is_superlauncher_hook_command)
                    {
                        drop_entry = true;
                        event_changed = true;
                        removed_any = true;
                    }
                    // Case 2: nested entry `{ "hooks": [ { "type": "command", "command": "..." } ] }`
                    if !drop_entry {
                        if let Some(inner) = obj.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                            let before = inner.len();
                            inner.retain(|h| {
                                !h.get("command")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(is_superlauncher_hook_command)
                            });
                            if inner.len() != before {
                                event_changed = true;
                                removed_any = true;
                                if inner.is_empty() {
                                    drop_entry = true;
                                }
                            }
                        }
                    }
                }
                if !drop_entry {
                    kept.push(entry);
                }
            }

            *arr = kept;
            if event_changed && arr.is_empty() {
                empty_events.push(event_name.clone());
            }
        }

        for ev in empty_events {
            hooks_obj.remove(&ev);
        }

        if removed_any && hooks_obj.is_empty() {
            root.remove(&def.root_key);
        }
    }

    if !removed_any {
        return Ok(InstallOutcome {
            target_path,
            backup_path: None,
            message: format!("{} 中未检测到 SuperLauncher Hook", def.name),
        });
    }

    let backup_path = backup_if_exists(&target_path)?;
    let serialized = serde_json::to_string_pretty(&JsonValue::Object(root))
        .context("序列化卸载后的 JSON 配置失败")?;
    atomic_write(&target_path, format!("{serialized}\n").as_bytes())?;

    let message = match &backup_path {
        Some(bak) => format!("已卸载 {} 的 Hook（已备份至 {}）", def.name, bak.display()),
        None => format!("已卸载 {} 的 Hook", def.name),
    };

    Ok(InstallOutcome {
        target_path,
        backup_path,
        message,
    })
}

// ---------------------------------------------------------------------------
// TOML notify installer (`toml_notify`, e.g. Codex CLI)
// ---------------------------------------------------------------------------

fn toml_value_is_superlauncher_notify(val: &toml::Value) -> bool {
    match val {
        toml::Value::Array(arr) => {
            let joined = arr
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            is_superlauncher_hook_command(&joined)
        }
        toml::Value::String(s) => is_superlauncher_hook_command(s),
        _ => false,
    }
}

fn inspect_toml_notify_installed(path: &Path, def: &AgentHookDef) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    if raw.trim().is_empty() {
        return false;
    }
    let Ok(table) = toml::from_str::<toml::Table>(&raw) else {
        return false;
    };
    table
        .get(&def.target_key)
        .is_some_and(toml_value_is_superlauncher_notify)
}

fn load_or_create_toml_table(path: &Path) -> Result<toml::Table> {
    if !path.exists() {
        return Ok(toml::Table::new());
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读取 TOML 配置文件 '{}' 失败", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(toml::Table::new());
    }
    toml::from_str::<toml::Table>(&raw)
        .with_context(|| format!("解析 TOML 文件 '{}' 失败，请检查语法", path.display()))
}

fn install_toml_notify(def: &AgentHookDef, exe_path: &Path) -> Result<InstallOutcome> {
    let target_path = expand_config_path(&def.config_path);
    if target_path.as_os_str().is_empty() {
        bail!("{} 未配置有效的 config_path", def.name);
    }
    if def.command_args.is_empty() {
        bail!("{} 未配置 command_args", def.name);
    }

    let mut table = load_or_create_toml_table(&target_path)?;
    let args: Vec<toml::Value> = def
        .command_args
        .iter()
        .map(|arg| toml::Value::String(render_template(arg, exe_path)))
        .collect();
    table.insert(def.target_key.clone(), toml::Value::Array(args));

    let backup_path = backup_if_exists(&target_path)?;
    let serialized = toml::to_string_pretty(&table).context("序列化 TOML 配置失败")?;
    atomic_write(&target_path, serialized.as_bytes())?;

    let message = match &backup_path {
        Some(bak) => format!("已为 {} 安装 Hook（原配置已备份至 {}）", def.name, bak.display()),
        None => format!("已为 {} 创建配置并安装 Hook", def.name),
    };

    Ok(InstallOutcome {
        target_path,
        backup_path,
        message,
    })
}

fn uninstall_toml_notify(def: &AgentHookDef) -> Result<InstallOutcome> {
    let target_path = expand_config_path(&def.config_path);
    if !target_path.exists() {
        return Ok(InstallOutcome {
            target_path,
            backup_path: None,
            message: format!("{} 配置文件不存在，无需卸载", def.name),
        });
    }

    let mut table = load_or_create_toml_table(&target_path)?;
    let matches_sl = table
        .get(&def.target_key)
        .is_some_and(toml_value_is_superlauncher_notify);

    if !matches_sl {
        return Ok(InstallOutcome {
            target_path,
            backup_path: None,
            message: format!("{} 中未检测到 SuperLauncher Hook", def.name),
        });
    }

    table.remove(&def.target_key);

    let backup_path = backup_if_exists(&target_path)?;
    let serialized = toml::to_string_pretty(&table).context("序列化卸载后的 TOML 配置失败")?;
    atomic_write(&target_path, serialized.as_bytes())?;

    let message = match &backup_path {
        Some(bak) => format!("已卸载 {} 的 Hook（已备份至 {}）", def.name, bak.display()),
        None => format!("已卸载 {} 的 Hook", def.name),
    };

    Ok(InstallOutcome {
        target_path,
        backup_path,
        message,
    })
}

// ---------------------------------------------------------------------------
// Backup & atomic write helpers
// ---------------------------------------------------------------------------

fn backup_if_exists(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let file_name = path
        .file_name()
        .map(|n| format!("{}.bak", n.to_string_lossy()))
        .unwrap_or_else(|| "config.bak".into());
    let backup_path = path.with_file_name(file_name);
    std::fs::copy(path, &backup_path).with_context(|| {
        format!(
            "备份原配置 '{}' 到 '{}' 失败",
            path.display(),
            backup_path.display()
        )
    })?;
    Ok(Some(backup_path))
}

fn atomic_write(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录 '{}' 失败", parent.display()))?;
        }
    }

    let tmp_name = path
        .file_name()
        .map(|n| format!("{}.sl-tmp.{}", n.to_string_lossy(), std::process::id()))
        .unwrap_or_else(|| format!("config.sl-tmp.{}", std::process::id()));
    let tmp_path = path.with_file_name(tmp_name);

    std::fs::write(&tmp_path, content)
        .with_context(|| format!("写入临时文件 '{}' 失败", tmp_path.display()))?;

    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "原子替换配置文件 '{}' 失败",
                path.display()
            )
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(1);
        let seq = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "sl-agent-installer-test-{}-{}-{}",
            label,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn default_registry_toml_parses_all_six_agents() {
        let dir = make_temp_dir("default-reg");
        let reg_path = dir.join("agent_hooks.toml");

        let reg = load_or_init_hook_registry_at(&reg_path).expect("init & parse default registry");
        assert!(reg_path.exists());
        assert_eq!(reg.agents.len(), 6);

        let ids: Vec<&str> = reg.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "antigravity",
                "claude-code",
                "cursor",
                "gemini-cli",
                "grok-cli",
                "codex-cli"
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_hooks_json_install_inspect_and_uninstall_preserves_other_hooks() {
        let dir = make_temp_dir("antigravity-hooks");
        let cfg_path = dir.join(".gemini").join("config").join("hooks.json");
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(
            &cfg_path,
            r#"{"my-custom-hook":{"Stop":[{"type":"command","command":"echo custom"}]}}"#,
        )
        .unwrap();

        let exe = PathBuf::from(r"E:\Projects\superlauncher\target\release\superlauncher.exe");
        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");
        let ag = reg
            .agents
            .iter_mut()
            .find(|a| a.id == "antigravity")
            .expect("antigravity entry");
        ag.config_path = cfg_path.to_string_lossy().into_owned();

        assert!(!inspect_status(ag, &exe).installed);
        install_agent_hook(ag, &exe).expect("install antigravity hooks");
        assert!(inspect_status(ag, &exe).installed);

        let raw = std::fs::read_to_string(&cfg_path).unwrap();
        let parsed: JsonValue = serde_json::from_str(&raw).unwrap();
        // Custom hook preserved
        assert!(parsed.get("my-custom-hook").is_some());
        // PreToolUse uses matcher + hooks wrapper; Stop uses flat handler object
        let sl = parsed.get("superlauncher").expect("superlauncher hook");
        assert_eq!(sl["PreToolUse"][0]["matcher"], "*");
        assert!(sl["PreToolUse"][0]["hooks"][0]["command"].is_string());
        assert_eq!(sl["Stop"][0]["type"], "command");

        uninstall_agent_hook(ag).expect("uninstall antigravity hooks");
        assert!(!inspect_status(ag, &exe).installed);
        let after: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(after.get("my-custom-hook").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_hooks_install_inspect_idempotent_and_uninstall_from_missing_file() {
        let dir = make_temp_dir("claude-empty");
        let cfg_path = dir.join(".claude").join("settings.json");
        let exe = PathBuf::from(r"F:\Projects\superlauncher\target\release\superlauncher.exe");

        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");
        let claude = reg
            .agents
            .iter_mut()
            .find(|a| a.id == "claude-code")
            .unwrap();
        claude.config_path = cfg_path.to_string_lossy().into_owned();

        // Initially missing
        let st0 = inspect_status(claude, &exe);
        assert!(!st0.config_exists);
        assert!(!st0.installed);
        let expected_exe = format_exe_path_for_template(&exe);
        let snippet_json: JsonValue =
            serde_json::from_str(&st0.rendered_snippet).expect("rendered snippet must be valid JSON");
        let stop_cmd = snippet_json["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(stop_cmd.contains(&expected_exe));

        // Install creates file and marks installed
        let out1 = install_agent_hook(claude, &exe).expect("install claude");
        assert!(out1.backup_path.is_none());
        let st1 = inspect_status(claude, &exe);
        assert!(st1.config_exists);
        assert!(st1.installed);

        // Repeat install is strictly idempotent (no duplicate entries)
        let out2 = install_agent_hook(claude, &exe).expect("re-install claude");
        assert!(out2.backup_path.is_some());
        let parsed: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        let stop_arr = parsed["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop_arr.len(), 1);

        // Uninstall removes SuperLauncher entries cleanly
        uninstall_agent_hook(claude).expect("uninstall claude");
        let st2 = inspect_status(claude, &exe);
        assert!(st2.config_exists);
        assert!(!st2.installed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_hooks_preserve_user_settings_and_custom_hooks_with_backup() {
        let dir = make_temp_dir("claude-preserve");
        let cfg_path = dir.join("settings.json");
        let exe = PathBuf::from(r"C:\Program Files\SuperLauncher\superlauncher.exe");

        let original = serde_json::json!({
            "theme": "dark",
            "permissions": {
                "allow": ["Read", "Grep"]
            },
            "hooks": {
                "Stop": [
                    {
                        "hooks": [
                            {
                                "type": "command",
                                "command": "echo user-custom-stop-hook"
                            }
                        ]
                    }
                ],
                "PreToolUse": [
                    {
                        "matcher": "Bash",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "my-audit-script.ps1"
                            }
                        ]
                    }
                ]
            }
        });
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&original).unwrap()).unwrap();

        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");
        let claude = reg
            .agents
            .iter_mut()
            .find(|a| a.id == "claude-code")
            .unwrap();
        claude.config_path = cfg_path.to_string_lossy().into_owned();

        // Install
        let outcome = install_agent_hook(claude, &exe).expect("install on existing");
        let bak = outcome.backup_path.expect("must create .bak backup");
        assert!(bak.exists());
        assert_eq!(
            serde_json::from_str::<JsonValue>(&std::fs::read_to_string(&bak).unwrap()).unwrap(),
            original
        );

        let after_install: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(after_install["theme"], "dark");
        assert_eq!(after_install["permissions"]["allow"][0], "Read");
        assert_eq!(after_install["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        // Stop should have both user hook and SuperLauncher hook
        assert_eq!(after_install["hooks"]["Stop"].as_array().unwrap().len(), 2);

        // Re-install idempotency: still 2 entries in Stop
        install_agent_hook(claude, &exe).expect("re-install");
        let after_reinstall: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(after_reinstall["hooks"]["Stop"].as_array().unwrap().len(), 2);

        // Uninstall must restore exact original user fields & custom hooks
        uninstall_agent_hook(claude).expect("uninstall");
        let after_uninstall: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(after_uninstall, original);
        assert!(!inspect_status(claude, &exe).installed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cursor_flat_json_hooks_preserve_existing_entries() {
        let dir = make_temp_dir("cursor-preserve");
        let cfg_path = dir.join("hooks.json");
        let exe = PathBuf::from(r"D:\Tools\superlauncher.exe");

        let original = serde_json::json!({
            "version": 1,
            "customFlag": true,
            "hooks": {
                "stop": [
                    { "command": "node my-cursor-hook.js" }
                ]
            }
        });
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&original).unwrap()).unwrap();

        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");
        let cursor = reg.agents.iter_mut().find(|a| a.id == "cursor").unwrap();
        cursor.config_path = cfg_path.to_string_lossy().into_owned();

        let out = install_agent_hook(cursor, &exe).expect("install cursor");
        assert!(out.backup_path.as_ref().is_some_and(|p| p.exists()));
        assert!(inspect_status(cursor, &exe).installed);

        // Idempotent second install
        install_agent_hook(cursor, &exe).expect("re-install cursor");
        let installed_val: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(installed_val["hooks"]["stop"].as_array().unwrap().len(), 2);
        assert_eq!(installed_val["customFlag"], true);

        // Uninstall preserves original exactly
        uninstall_agent_hook(cursor).expect("uninstall cursor");
        let after_uninstall: JsonValue =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(after_uninstall, original);
        assert!(!inspect_status(cursor, &exe).installed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toml_notify_preserves_user_fields_and_is_idempotent() {
        let dir = make_temp_dir("codex-toml");
        let cfg_path = dir.join("config.toml");
        let exe = PathBuf::from(r"F:\Apps\superlauncher.exe");

        let original_toml = r#"model = "o3"
approval_policy = "on-request"

[profiles.fast]
model = "o4-mini"
"#;
        std::fs::write(&cfg_path, original_toml).unwrap();

        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");
        let codex = reg.agents.iter_mut().find(|a| a.id == "codex-cli").unwrap();
        codex.config_path = cfg_path.to_string_lossy().into_owned();

        assert!(!inspect_status(codex, &exe).installed);

        let out = install_agent_hook(codex, &exe).expect("install codex");
        assert!(out.backup_path.as_ref().is_some_and(|p| p.exists()));
        assert!(inspect_status(codex, &exe).installed);

        // Re-install idempotently
        install_agent_hook(codex, &exe).expect("re-install codex");
        let after_install: toml::Table =
            toml::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(after_install["model"].as_str(), Some("o3"));
        assert_eq!(
            after_install["profiles"]["fast"]["model"].as_str(),
            Some("o4-mini")
        );
        let notify_arr = after_install["notify"].as_array().unwrap();
        assert_eq!(
            notify_arr[0].as_str(),
            Some(format_exe_path_for_template(&exe).as_str())
        );

        // Uninstall removes notify while keeping all user keys & sub-tables
        uninstall_agent_hook(codex).expect("uninstall codex");
        assert!(!inspect_status(codex, &exe).installed);
        let after_uninstall: toml::Table =
            toml::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert!(!after_uninstall.contains_key("notify"));
        assert_eq!(after_uninstall["model"].as_str(), Some("o3"));
        assert_eq!(
            after_uninstall["profiles"]["fast"]["model"].as_str(),
            Some("o4-mini")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toml_notify_does_not_remove_third_party_notify() {
        let dir = make_temp_dir("codex-third-party");
        let cfg_path = dir.join("config.toml");
        let exe = PathBuf::from(r"F:\Apps\superlauncher.exe");

        let original_toml = r#"notify = ["python", "my_custom_notifier.py"]
"#;
        std::fs::write(&cfg_path, original_toml).unwrap();

        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");
        let codex = reg.agents.iter_mut().find(|a| a.id == "codex-cli").unwrap();
        codex.config_path = cfg_path.to_string_lossy().into_owned();

        assert!(!inspect_status(codex, &exe).installed);
        uninstall_agent_hook(codex).expect("uninstall should be no-op");
        let after: toml::Table =
            toml::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(
            after["notify"].as_array().unwrap()[0].as_str(),
            Some("python")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_backslash_exe_path_renders_valid_json_and_toml_with_full_cursor_events() {
        let dir = make_temp_dir("win-backslash");
        let cursor_path = dir.join("hooks.json");
        let codex_path = dir.join("config.toml");
        let exe = PathBuf::from(r"F:\Projects\superlauncher\target\release\superlauncher.exe");

        let mut reg: AgentHookRegistry =
            toml::from_str(DEFAULT_AGENT_HOOKS_TOML).expect("parse default");

        // Verify Cursor has all 6 lifecycle events and valid JSON backslash escaping
        let cursor = reg.agents.iter_mut().find(|a| a.id == "cursor").unwrap();
        cursor.config_path = cursor_path.to_string_lossy().into_owned();
        for ev in [
            "beforeSubmitPrompt",
            "beforeShellExecution",
            "afterShellExecution",
            "postToolUseFailure",
            "stop",
            "sessionEnd",
        ] {
            assert!(
                cursor.events.contains_key(ev),
                "Cursor default template missing event '{ev}'"
            );
        }
        install_agent_hook(cursor, &exe).expect("install cursor");
        let cursor_raw = std::fs::read_to_string(&cursor_path).unwrap();
        let cursor_json: JsonValue =
            serde_json::from_str(&cursor_raw).expect("cursor hooks.json must be valid JSON");
        let cmd = cursor_json["hooks"]["beforeSubmitPrompt"][0]["command"]
            .as_str()
            .unwrap();
        #[cfg(target_os = "windows")]
        {
            assert!(cmd.contains(r"F:\Projects\superlauncher\target\release\superlauncher.exe"));
            assert!(!cmd.contains("F:/Projects/"));
        }

        // Verify Codex TOML notify also serializes backslashes validly
        let codex = reg.agents.iter_mut().find(|a| a.id == "codex-cli").unwrap();
        codex.config_path = codex_path.to_string_lossy().into_owned();
        install_agent_hook(codex, &exe).expect("install codex");
        let codex_raw = std::fs::read_to_string(&codex_path).unwrap();
        let codex_toml: toml::Table =
            toml::from_str(&codex_raw).expect("codex config.toml must be valid TOML");
        let notify0 = codex_toml["notify"].as_array().unwrap()[0].as_str().unwrap();
        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                notify0,
                r"F:\Projects\superlauncher\target\release\superlauncher.exe"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
