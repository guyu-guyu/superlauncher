//! Configuration model and hotkey parser for `sl-plugin-screenshot`.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use directories::UserDirs;
use serde::{Deserialize, Serialize};

/// Win32 `RegisterHotKey` modifier constants.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Persistent configuration for Snow-Shot style Screenshot & Pin plugin
/// (`%AppData%\SuperLauncher\plugins\official.screenshot.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    /// Global hotkey to start region screenshot (default `"Alt+A"`).
    pub capture_hotkey: String,
    /// Global hotkey to pin the current clipboard image to desktop (default `"Alt+S"`).
    pub pin_hotkey: String,
    /// Global hotkey to capture a region and immediately run offline OCR (default `"Alt+O"`).
    pub ocr_hotkey: String,
    /// Directory where saved PNG screenshots are written.
    pub save_dir: String,
    /// Automatically snap to visible desktop window boundaries while hovering before drag.
    pub smart_window_detect: bool,
    /// Also copy the image to clipboard when saving to disk.
    pub auto_copy_on_save: bool,
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            capture_hotkey: "Alt+A".into(),
            pin_hotkey: "Alt+S".into(),
            ocr_hotkey: "Alt+O".into(),
            save_dir: default_save_dir().to_string_lossy().into_owned(),
            smart_window_detect: true,
            auto_copy_on_save: true,
        }
    }
}

/// Default screenshot save directory: `%USERPROFILE%\Pictures\SuperLauncher`.
pub fn default_save_dir() -> PathBuf {
    if let Some(dirs) = UserDirs::new() {
        if let Some(pic) = dirs.picture_dir() {
            return pic.join("SuperLauncher");
        }
        return dirs.home_dir().join("Pictures").join("SuperLauncher");
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile)
                .join("Pictures")
                .join("SuperLauncher");
        }
    }
    PathBuf::from("Pictures").join("SuperLauncher")
}

impl ScreenshotConfig {
    /// Resolve `save_dir` (expanding `%USERPROFILE%` if present, falling back to default when empty).
    pub fn resolved_save_dir(&self) -> PathBuf {
        let trimmed = self.save_dir.trim();
        if trimmed.is_empty() {
            return default_save_dir();
        }
        if trimmed.contains("%USERPROFILE%") {
            if let Ok(profile) = std::env::var("USERPROFILE") {
                return PathBuf::from(trimmed.replace("%USERPROFILE%", &profile));
            }
        }
        PathBuf::from(trimmed)
    }

    /// Deserialize from a `toml::Table` managed by `sl-plugin-host`.
    pub fn from_toml_table(table: &toml::Table) -> Self {
        let mut copy = table.clone();
        copy.remove("enabled");
        if copy.is_empty() {
            return Self::default();
        }
        let mut cfg = toml::Value::Table(copy)
            .try_into::<Self>()
            .unwrap_or_default();
        if cfg.save_dir.trim().is_empty() {
            cfg.save_dir = default_save_dir().to_string_lossy().into_owned();
        }
        cfg
    }

    /// Serialize into a `toml::Table` suitable for `PluginHost::update_config`.
    pub fn to_toml_table(&self) -> Result<toml::Table> {
        match toml::Value::try_from(self)? {
            toml::Value::Table(t) => Ok(t),
            _ => Err(anyhow!(
                "failed to serialize ScreenshotConfig as TOML table"
            )),
        }
    }
}

/// Parse a hotkey spec such as `"Alt+A"`, `"Ctrl+Shift+A"`, `"Win+Shift+S"`, or `"F1"` into
/// `(win32_modifiers | MOD_NOREPEAT, virtual_key)`.
pub fn parse_hotkey_spec(spec: &str) -> Result<(u32, u32)> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(anyhow!("热键不能为空"));
    }
    if parts.len() == 1 {
        if let Some(vk) = parse_function_key_vk(parts[0]) {
            return Ok((MOD_NOREPEAT, vk));
        }
        return Err(anyhow!("热键必须包含至少一个修饰键和主键（如 Alt+A），或使用功能键 F1~F12"));
    }

    let mut mods: u32 = MOD_NOREPEAT;
    for &part in &parts[..parts.len() - 1] {
        match part.to_ascii_lowercase().as_str() {
            "alt" | "alt (left)" | "alt (right)" | "lalt" | "ralt" | "menu" => mods |= MOD_ALT,
            "ctrl" | "control" | "ctrl (left)" | "ctrl (right)" | "lctrl" | "rctrl" => {
                mods |= MOD_CONTROL
            }
            "shift" | "shift (left)" | "shift (right)" | "lshift" | "rshift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" | "win (left)" | "win (right)" | "lwin" | "rwin" => {
                mods |= MOD_WIN
            }
            other => return Err(anyhow!("未知的修饰键: {other}")),
        }
    }

    if mods == MOD_NOREPEAT {
        return Err(anyhow!("热键缺少有效修饰键"));
    }

    let key = parts[parts.len() - 1];
    let vk = parse_hotkey_vk(key).ok_or_else(|| anyhow!("无法识别的主按键: {key}"))?;
    Ok((mods, vk))
}

fn parse_function_key_vk(raw: &str) -> Option<u32> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with('f') && lower.len() >= 2 && lower.len() <= 3 {
        let num: u32 = lower[1..].parse().ok()?;
        if (1..=24).contains(&num) {
            return Some(0x70 + (num - 1));
        }
    }
    None
}

fn parse_hotkey_vk(raw: &str) -> Option<u32> {
    if let Some(fn_vk) = parse_function_key_vk(raw) {
        return Some(fn_vk);
    }
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "space" | "spacebar" => Some(0x20),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "esc" | "escape" => Some(0x1B),
        "printscreen" | "print screen" | "prtsc" | "snapshot" => Some(0x2C),
        "pause" => Some(0x13),
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        "insert" | "ins" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "page up" | "pgup" => Some(0x21),
        "pagedown" | "page down" | "pgdn" => Some(0x22),
        ";" | "semicolon" => Some(0xBA),
        "=" | "equal" => Some(0xBB),
        "," | "comma" => Some(0xBC),
        "-" | "minus" => Some(0xBD),
        "." | "period" => Some(0xBE),
        "/" | "slash" => Some(0xBF),
        "`" | "backtick" | "grave" => Some(0xC0),
        "[" | "lbracket" => Some(0xDB),
        "\\" | "backslash" => Some(0xDC),
        "]" | "rbracket" => Some(0xDD),
        "'" | "quote" => Some(0xDE),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0].to_ascii_uppercase();
            if b.is_ascii_uppercase() || b.is_ascii_digit() {
                Some(b as u32)
            } else {
                None
            }
        }
        _ => None,
    }
}
