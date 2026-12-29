//! Pure data structures, traits, and protocol schemas for SuperLauncher.
//!
//! This crate intentionally has **zero** UI/GPUI or OS-specific dependencies so
//! all core logic and plugins can be tested cleanly without a windowing system.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A discovered desktop application entry (Start Menu shortcut, executable, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    /// Stable normalized identifier (typically lowercased canonical target or shortcut path).
    pub id: String,
    /// User-facing display name (e.g. "Visual Studio Code", "微信").
    pub name: String,
    /// Executable or target path to launch.
    pub target_path: PathBuf,
    /// Optional launch arguments from `.lnk`.
    pub arguments: Option<String>,
    /// Optional working directory from `.lnk`.
    pub working_dir: Option<PathBuf>,
    /// Original `.lnk` shortcut path if discovered from Start Menu.
    pub shortcut_path: Option<PathBuf>,
    /// Optional cached icon image path.
    pub icon_path: Option<PathBuf>,
    /// Precomputed full pinyin without tone marks (e.g. "weixin").
    pub pinyin_full: String,
    /// Precomputed pinyin initials (e.g. "wx").
    pub pinyin_initials: String,
    /// Additional searchable keywords / aliases.
    pub keywords: Vec<String>,
}

/// Classification of a search result item rendered in the main launcher panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchItemKind {
    App,
    Command,
    /// Secondary trigger that hands off the current query to the file search view.
    FileSearchTrigger,
    /// Symmetric trigger that switches the main panel in-place to quick shell command mode.
    ShellTrigger,
    /// Direct shell command execution item.
    ShellCommand,
    Plugin {
        plugin_id: String,
    },
}

/// Action executed when the user confirms a [`SearchItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchAction {
    LaunchApp {
        app_id: String,
        target_path: PathBuf,
        arguments: Option<String>,
        working_dir: Option<PathBuf>,
        shortcut_path: Option<PathBuf>,
    },
    OpenFileSearch {
        query: String,
    },
    EnterShellMode {
        initial_query: String,
    },
    RunShell {
        command: String,
    },
    TriggerPlugin {
        plugin_id: String,
        query: String,
    },
    /// Custom action dispatched to an external WASM plugin's `sl_execute`.
    Custom {
        plugin_id: String,
        action_id: String,
        payload: String,
    },
    OpenSettings,
}

/// Unified item rendered in the main panel's icon grid or recommendation strip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchItem {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub kind: SearchItemKind,
    pub score: u32,
    /// Optional cached PNG icon path for native app icon rendering.
    pub icon_path: Option<PathBuf>,
    /// Short icon badge text (e.g. "VS", "微", "🔍") when no bitmap icon is loaded yet.
    pub badge_text: String,
    /// Accent RGB hex color (e.g. `0x4F8CFF`) for icon badge styling.
    pub accent_color: u32,
    pub action: SearchAction,
}

/// Operational state of a live widget card in the Custom Widget Slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum WidgetStatus {
    /// Highest priority: needs immediate user approval (amber highlight, pinned to top).
    WaitingApproval,
    /// Needs user input (amber highlight).
    WaitingInput,
    /// Failed / errored (coral red).
    Error,
    /// Actively executing (blue/emerald).
    Running,
    /// Finished cleanly (emerald).
    Completed,
}

/// Lifecycle state of an externally monitored AI Agent (M3).
///
/// Variant ordering defines display priority:
/// `WaitingApproval > WaitingInput > Error > Working > Completed`
/// (smaller enum discriminant = higher priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    WaitingApproval,
    WaitingInput,
    Error,
    Working,
    Completed,
}

impl AgentState {
    /// Parse a state string case-insensitively, accepting common aliases from external hooks.
    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "waiting_approval" | "waiting-approval" | "approval" | "permission" | "approve" => {
                Some(Self::WaitingApproval)
            }
            "waiting_input" | "waiting-input" | "input" | "waiting" | "prompt" | "question"
            | "idle" => Some(Self::WaitingInput),
            "error" | "err" | "failed" | "fail" | "crashed" => Some(Self::Error),
            "working" | "running" | "busy" | "active" | "thinking" | "in_progress"
            | "in-progress" => Some(Self::Working),
            "completed" | "complete" | "done" | "finished" | "success" | "ok" => {
                Some(Self::Completed)
            }
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingInput => "waiting_input",
            Self::Error => "error",
            Self::Working => "working",
            Self::Completed => "completed",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::WaitingApproval => "等待审批",
            Self::WaitingInput => "等待输入",
            Self::Error => "出错",
            Self::Working => "运行中",
            Self::Completed => "已完成",
        }
    }

    pub fn to_widget_status(self) -> WidgetStatus {
        match self {
            Self::WaitingApproval => WidgetStatus::WaitingApproval,
            Self::WaitingInput => WidgetStatus::WaitingInput,
            Self::Error => WidgetStatus::Error,
            Self::Working => WidgetStatus::Running,
            Self::Completed => WidgetStatus::Completed,
        }
    }
}

/// JSON event payload sent over Named Pipe by `superlauncher hook agent` or external hooks.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentHookPayload {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub state: Option<AgentState>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub hwnd: Option<isize>,
    #[serde(default)]
    pub window_title: Option<String>,
    #[serde(default)]
    pub clear: bool,
}

/// Live snapshot of an active AI Agent session rendered in the Custom Widget Slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: String,
    pub name: String,
    pub project: String,
    pub state: AgentState,
    pub summary: String,
    pub pid: Option<u32>,
    pub hwnd: Option<isize>,
    pub window_title: Option<String>,
    /// Unix timestamp (seconds) when this session (or current working phase) started.
    pub started_at_secs: u64,
    /// Unix timestamp (seconds) of the latest hook event.
    pub updated_at_secs: u64,
}

impl AgentSession {
    /// Elapsed seconds since `started_at_secs` relative to `now_secs`.
    pub fn elapsed_secs(&self, now_secs: u64) -> u64 {
        now_secs.saturating_sub(self.started_at_secs)
    }

    /// Format elapsed time as `MM:SS` (or `HH:MM:SS` when >= 1 hour).
    pub fn formatted_elapsed(&self, now_secs: u64) -> String {
        let total = self.elapsed_secs(now_secs);
        let hours = total / 3600;
        let mins = (total % 3600) / 60;
        let secs = total % 60;
        if hours > 0 {
            format!("{hours:02}:{mins:02}:{secs:02}")
        } else {
            format!("{mins:02}:{secs:02}")
        }
    }

    /// Sort sessions in-place by priority (`WaitingApproval > WaitingInput > Error > Working > Completed`),
    /// then by most recently updated descending, then by `id` ascending.
    pub fn sort_by_priority(sessions: &mut [Self]) {
        sessions.sort_by(|a, b| {
            a.state
                .cmp(&b.state)
                .then_with(|| b.updated_at_secs.cmp(&a.updated_at_secs))
                .then_with(|| a.id.cmp(&b.id))
        });
    }
}

/// Semantic kind of a widget card, enabling M2 (Shell) and M3 (AI Agent) integrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WidgetKind {
    AgentSession {
        project: String,
        pid: Option<u32>,
        hwnd: Option<isize>,
    },
    ShellProcess {
        shell_name: String,
        session_id: String,
        command: String,
    },
    Custom {
        plugin_id: String,
    },
}

/// A live status card shown in the Custom Widget Slot beneath the main icon grid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetCard {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub badge: Option<String>,
    pub status: WidgetStatus,
    pub elapsed_secs: u64,
    pub kind: WidgetKind,
}

/// Supported plugin execution models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginKind {
    Headless,
    DeclarativeUi,
    NativeOverlay,
}

/// Trigger binding declared by a plugin manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginTrigger {
    pub keyword: Option<String>,
    pub hotkey: Option<String>,
    pub description: String,
}

/// Static metadata describing a plugin (`plugin.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    pub description: String,
    pub triggers: Vec<PluginTrigger>,
}

/// Declarative setting field primitive for unified "Settings -> Plugin Settings" UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingFieldKind {
    Toggle { default_value: bool },
    Hotkey { default_value: String },
    ColorPicker { default_hex: String },
    Number { default_value: i64, min: i64, max: i64 },
    Select { options: Vec<String>, default_index: usize },
    Text { default_value: String, placeholder: String },
}

/// Declarative configuration field exposed by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingField {
    pub key: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: SettingFieldKind,
}

/// Host capabilities passed to a plugin during lifecycle callbacks.
#[derive(Debug, Default, Clone)]
pub struct PluginContext {
    pub data_dir: PathBuf,
}

// ---------------------------------------------------------------------------
// SuperLauncher WASM Plugin ABI v1 Protocol Types
// ---------------------------------------------------------------------------

/// Current SuperLauncher WASM plugin ABI version.
pub const WASM_ABI_VERSION: u32 = 1;

fn default_wasm_entry() -> String {
    "plugin.wasm".to_string()
}

fn default_wasm_score() -> u32 {
    800
}

/// Manifest schema parsed from an external plugin's `plugin.toml`.
///
/// Supports both flat top-level keys and `[plugin]` section + `[[triggers]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalPluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_wasm_entry")]
    pub entry: String,
    #[serde(default)]
    pub triggers: Vec<PluginTrigger>,
}

#[derive(Debug, Deserialize)]
struct NestedExternalPluginFile {
    plugin: NestedExternalPluginSection,
    #[serde(default)]
    triggers: Vec<PluginTrigger>,
}

#[derive(Debug, Deserialize)]
struct NestedExternalPluginSection {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_wasm_entry")]
    entry: String,
}

impl ExternalPluginManifest {
    /// Parse `plugin.toml` supporting both `[plugin]`-nested and flat layouts.
    pub fn parse_toml(raw: &str) -> anyhow::Result<Self> {
        if let Ok(nested) = toml::from_str::<NestedExternalPluginFile>(raw) {
            return Ok(Self {
                id: nested.plugin.id,
                name: nested.plugin.name,
                version: nested.plugin.version,
                description: nested.plugin.description,
                entry: nested.plugin.entry,
                triggers: nested.triggers,
            });
        }
        let flat: Self = toml::from_str(raw)?;
        Ok(flat)
    }

    /// Convert into the unified [`PluginManifest`] used by `PluginHost`.
    pub fn into_plugin_manifest(self) -> PluginManifest {
        PluginManifest {
            id: self.id,
            name: self.name,
            version: self.version,
            kind: PluginKind::Headless,
            description: self.description,
            triggers: self.triggers,
        }
    }
}

/// JSON request passed to WASM export `sl_search(ptr, len) -> i64`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmSearchRequest {
    pub query: String,
}

/// JSON item returned as `Vec<WasmSearchItem>` from WASM export `sl_search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmSearchItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default = "default_wasm_score")]
    pub score: u32,
    #[serde(default)]
    pub action_id: String,
    #[serde(default)]
    pub action_payload: String,
}

/// JSON request passed to WASM export `sl_execute(ptr, len) -> i64`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmExecuteRequest {
    pub action_id: String,
    #[serde(default)]
    pub payload: String,
}

/// Safe host-executed action returned as JSON from WASM export `sl_execute`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WasmActionResult {
    CopyText { text: String },
    OpenUrl { url: String },
    ShowToast { message: String },
    #[default]
    None,
}

/// Core trait implemented by official, native, and external WASM plugins.
pub trait SlPlugin: Send + Sync {
    fn manifest(&self) -> PluginManifest;
    fn settings_schema(&self) -> Vec<SettingField> {
        Vec::new()
    }
    fn on_load(&mut self, _ctx: &PluginContext) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_unload(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_config_changed(&mut self, _cfg: &toml::Table) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_hotkey(&mut self, _hotkey_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn search(&self, _query: &str) -> Vec<SearchItem> {
        Vec::new()
    }
    /// Execute a custom action (used by external WASM plugins).
    fn execute_action(&self, _action_id: &str, _payload: &str) -> anyhow::Result<WasmActionResult> {
        Ok(WasmActionResult::None)
    }
    /// Return optional lightweight widget cards for the main panel's Custom Widget Slot.
    fn widgets(&self) -> Vec<WidgetCard> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_status_priority_orders_waiting_before_running_and_completed() {
        assert!(WidgetStatus::WaitingApproval < WidgetStatus::WaitingInput);
        assert!(WidgetStatus::WaitingInput < WidgetStatus::Error);
        assert!(WidgetStatus::Error < WidgetStatus::Running);
        assert!(WidgetStatus::Running < WidgetStatus::Completed);
    }

    #[test]
    fn agent_state_priority_and_session_sorting() {
        assert!(AgentState::WaitingApproval < AgentState::WaitingInput);
        assert!(AgentState::WaitingInput < AgentState::Error);
        assert!(AgentState::Error < AgentState::Working);
        assert!(AgentState::Working < AgentState::Completed);

        let mk = |id: &str, state: AgentState, updated_at_secs: u64| AgentSession {
            id: id.into(),
            name: id.into(),
            project: "proj".into(),
            state,
            summary: String::new(),
            pid: None,
            hwnd: None,
            window_title: None,
            started_at_secs: 100,
            updated_at_secs,
        };

        let mut list = vec![
            mk("done", AgentState::Completed, 999),
            mk("work-old", AgentState::Working, 200),
            mk("work-new", AgentState::Working, 300),
            mk("err", AgentState::Error, 150),
            mk("input", AgentState::WaitingInput, 120),
            mk("approval", AgentState::WaitingApproval, 110),
        ];
        AgentSession::sort_by_priority(&mut list);

        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["approval", "input", "err", "work-new", "work-old", "done"]
        );
    }

    #[test]
    fn plugin_manifest_roundtrips_toml() {
        let manifest = PluginManifest {
            id: "official.clipboard".into(),
            name: "剪贴板历史".into(),
            version: "0.1.0".into(),
            kind: PluginKind::DeclarativeUi,
            description: "CopyBox 风格剪贴板工作台".into(),
            triggers: vec![PluginTrigger {
                keyword: Some("cb".into()),
                hotkey: Some("Alt+V".into()),
                description: "打开剪贴板历史".into(),
            }],
        };

        let serialized = toml::to_string(&manifest).expect("serialize manifest");
        let parsed: PluginManifest = toml::from_str(&serialized).expect("deserialize manifest");
        assert_eq!(manifest, parsed);
    }
}
