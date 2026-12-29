//! Configuration model, hotkey parsing, and excluded-app matching for `sl-plugin-ontop`.

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

/// Win32 `RegisterHotKey` modifier constants.
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Persistent configuration for Always On Top (`plugins/official.ontop.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlwaysOnTopConfig {
    /// Global hotkey to toggle topmost on the foreground window (default `"Win+Ctrl+T"`).
    pub hotkey: String,
    /// Whether to draw a colored rounded highlight border around pinned windows.
    pub show_border: bool,
    /// Border color in 0xRRGGBB format (default `0x4F8CFF` Electric Blue).
    pub border_color: u32,
    /// Border thickness in physical pixels, clamped to `1..=6` (default `2`).
    pub border_thickness: u32,
    /// Play a subtle system chime when pinning/unpinning a window.
    pub play_sound: bool,
    /// Process executable names excluded from pinning (case-insensitive, e.g. `game.exe`).
    pub excluded_apps: Vec<String>,
}

impl Default for AlwaysOnTopConfig {
    fn default() -> Self {
        Self {
            hotkey: "Win+Ctrl+T".into(),
            show_border: true,
            border_color: 0x4F8CFF,
            border_thickness: 2,
            play_sound: false,
            excluded_apps: Vec::new(),
        }
    }
}

impl AlwaysOnTopConfig {
    /// Return border thickness clamped to the valid `1..=6` range.
    pub fn clamped_thickness(&self) -> u32 {
        self.border_thickness.clamp(1, 6)
    }

    /// Check whether `exe_name` matches any entry in `excluded_apps` (case-insensitive).
    pub fn is_excluded(&self, exe_name: &str) -> bool {
        let target = normalize_exe(exe_name);
        if target.is_empty() {
            return false;
        }
        self.excluded_apps.iter().any(|entry| {
            let norm = normalize_exe(entry);
            !norm.is_empty() && norm == target
        })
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
        cfg.border_thickness = cfg.border_thickness.clamp(1, 6);
        cfg
    }

    /// Serialize into a `toml::Table` suitable for `PluginHost::update_config`.
    pub fn to_toml_table(&self) -> Result<toml::Table> {
        let mut normalized = self.clone();
        normalized.border_thickness = normalized.clamped_thickness();
        match toml::Value::try_from(&normalized)? {
            toml::Value::Table(t) => Ok(t),
            _ => Err(anyhow!("failed to serialize AlwaysOnTopConfig as TOML table")),
        }
    }
}

fn normalize_exe(raw: &str) -> String {
    let base = raw
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// Parse a hotkey spec such as `"Win+Ctrl+T"`, `"Alt+T"`, `"Ctrl+Alt+P"`, or `"F1"` into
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
        return Err(anyhow!("热键必须包含至少一个修饰键和主键（如 Win+Ctrl+T），或使用功能键 F1~F12"));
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
