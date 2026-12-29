//! Application configuration (`config.toml`) loading and persistence.

use std::path::{Path, PathBuf};

use anyhow::Result;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

/// Visual theme preference persisted in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
    System,
}

/// Persistent user configuration for SuperLauncher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Global hotkey for toggling the main launcher panel.
    pub hotkey: String,
    /// Seconds to wait after hiding the panel before trimming process working set.
    pub idle_trim_secs: u64,
    /// Number of columns in the main icon grid (default 8, per ZTools-style design).
    pub grid_columns: usize,
    /// Default shell backend for quick commands.
    pub default_shell: String,
    /// Configurable trigger prefix for quick shell command mode (default `">"`).
    /// Empty string disables prefix-based triggering (icon entry still works).
    pub shell_prefix: String,
    /// Configurable trigger prefix for file search mode (default `"@"`).
    /// Empty string disables prefix-based triggering (icon entry still works).
    pub file_search_prefix: String,
    /// Additional user-configured root directories for standard-privilege file search.
    pub file_search_roots: Vec<String>,
    /// Persisted toggle state for the right-hand offline preview pane in File Search (`Ctrl+P`).
    pub file_search_preview_open: bool,
    /// Optional explicit font family override for the built-in mini terminal.
    /// When `None`, SuperLauncher auto-detects installed Nerd Fonts (falling back to Cascadia Mono / Consolas).
    pub terminal_font_family: Option<String>,
    /// Visual theme preference (`"light"` / `"dark"` / `"system"`, default `"dark"`).
    #[serde(default)]
    pub theme: ThemeMode,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Space".into(),
            idle_trim_secs: 5,
            grid_columns: 8,
            default_shell: "powershell".into(),
            shell_prefix: ">".into(),
            file_search_prefix: "@".into(),
            file_search_roots: Vec::new(),
            file_search_preview_open: true,
            terminal_font_family: None,
            theme: ThemeMode::Dark,
        }
    }
}

impl AppConfig {
    /// Return the default configuration directory (`%AppData%\SuperLauncher`).
    pub fn default_data_dir() -> PathBuf {
        ProjectDirs::from("", "", "SuperLauncher")
            .map(|d| d.config_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".superlauncher"))
    }

    /// Return the default `config.toml` path.
    pub fn default_path() -> PathBuf {
        Self::default_data_dir().join("config.toml")
    }

    /// Load configuration from disk, falling back to defaults if the file does not exist.
    pub fn load_or_default(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(content) => toml::from_str(&content).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Save configuration to disk, creating parent directories if needed.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_partial_toml_with_defaults() {
        let raw = r#"
            hotkey = "Ctrl+Space"
            idle_trim_secs = 8
        "#;
        let cfg: AppConfig = toml::from_str(raw).expect("parse config");
        assert_eq!(cfg.hotkey, "Ctrl+Space");
        assert_eq!(cfg.idle_trim_secs, 8);
        assert_eq!(cfg.grid_columns, 8);
        assert_eq!(cfg.default_shell, "powershell");
        assert_eq!(cfg.shell_prefix, ">");
        assert_eq!(cfg.file_search_prefix, "@");
        assert!(cfg.file_search_roots.is_empty());
        assert!(cfg.file_search_preview_open);
    }

    #[test]
    fn parses_custom_prefixes_and_roots() {
        let raw = r#"
            shell_prefix = ":"
            file_search_prefix = "/"
            file_search_roots = ["F:\\Projects", "D:\\Documents"]
            file_search_preview_open = false
        "#;
        let cfg: AppConfig = toml::from_str(raw).expect("parse custom prefixes");
        assert_eq!(cfg.shell_prefix, ":");
        assert_eq!(cfg.file_search_prefix, "/");
        assert_eq!(cfg.file_search_roots.len(), 2);
        assert!(!cfg.file_search_preview_open);

        let serialized = toml::to_string(&cfg).expect("serialize config");
        let roundtrip: AppConfig = toml::from_str(&serialized).expect("roundtrip config");
        assert!(!roundtrip.file_search_preview_open);
    }

    #[test]
    fn theme_mode_toml_roundtrip_and_default() {
        // Missing `theme` field defaults to Dark for backward compatibility
        let missing: AppConfig = toml::from_str("hotkey = \"Alt+Space\"\n").expect("parse");
        assert_eq!(missing.theme, ThemeMode::Dark);

        for (raw_val, expected) in [
            ("light", ThemeMode::Light),
            ("dark", ThemeMode::Dark),
            ("system", ThemeMode::System),
        ] {
            let input = format!("theme = \"{raw_val}\"\n");
            let parsed: AppConfig = toml::from_str(&input).expect("parse theme");
            assert_eq!(parsed.theme, expected);

            let serialized = toml::to_string(&parsed).expect("serialize theme");
            assert!(
                serialized.contains(&format!("theme = \"{raw_val}\"")),
                "expected serialized TOML to contain theme = \"{raw_val}\", got:\n{serialized}"
            );
            let roundtrip: AppConfig = toml::from_str(&serialized).expect("roundtrip theme");
            assert_eq!(roundtrip.theme, expected);
        }
    }
}
