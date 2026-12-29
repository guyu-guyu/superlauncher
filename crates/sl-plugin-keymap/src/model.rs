//! Keymap data model: virtual key codes, left/right-aware combos, application scopes,
//! rules, PowerToys-style keycap labels, and TOML config.

use std::fmt;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

// Standard Win32 Virtual-Key codes (defined locally so model & engine stay OS-agnostic).
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_PAUSE: u16 = 0x13;
pub const VK_CAPITAL: u16 = 0x14;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_SPACE: u16 = 0x20;
pub const VK_PRIOR: u16 = 0x21; // PageUp
pub const VK_NEXT: u16 = 0x22; // PageDown
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_SNAPSHOT: u16 = 0x2C; // PrintScreen
pub const VK_INSERT: u16 = 0x2D;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_APPS: u16 = 0x5D;
pub const VK_NUMLOCK: u16 = 0x90;
pub const VK_SCROLL: u16 = 0x91;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LMENU: u16 = 0xA4; // Left Alt
pub const VK_RMENU: u16 = 0xA5; // Right Alt
pub const VK_VOLUME_MUTE: u16 = 0xAD;
pub const VK_VOLUME_DOWN: u16 = 0xAE;
pub const VK_VOLUME_UP: u16 = 0xAF;
pub const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
pub const VK_MEDIA_PREV_TRACK: u16 = 0xB1;
pub const VK_MEDIA_PLAY_PAUSE: u16 = 0xB3;
pub const VK_OEM_1: u16 = 0xBA; // ;:
pub const VK_OEM_PLUS: u16 = 0xBB; // =+
pub const VK_OEM_COMMA: u16 = 0xBC; // ,<
pub const VK_OEM_MINUS: u16 = 0xBD; // -_
pub const VK_OEM_PERIOD: u16 = 0xBE; // .>
pub const VK_OEM_2: u16 = 0xBF; // /?
pub const VK_OEM_3: u16 = 0xC0; // `~
pub const VK_OEM_4: u16 = 0xDB; // [{
pub const VK_OEM_5: u16 = 0xDC; // \|
pub const VK_OEM_6: u16 = 0xDD; // ]}
pub const VK_OEM_7: u16 = 0xDE; // '"

/// Which side of a modifier key is required or emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModifierSide {
    /// Either Left or Right modifier matches (injects Left by default).
    Any,
    /// Specifically Left modifier (e.g. `Alt (Left)`).
    Left,
    /// Specifically Right modifier (e.g. `Alt (Right)`).
    Right,
}

impl ModifierSide {
    #[inline]
    pub fn matches(self, left_held: bool, right_held: bool) -> bool {
        match self {
            Self::Any => left_held || right_held,
            Self::Left => left_held && !right_held,
            Self::Right => right_held && !left_held,
        }
    }

    #[inline]
    pub fn label(self, base: &str) -> String {
        match self {
            Self::Any => base.to_string(),
            Self::Left => format!("{base} (Left)"),
            Self::Right => format!("{base} (Right)"),
        }
    }
}

/// Modifier specification for combo remappings (e.g. `Alt (Left) + Shift (Left) + A`, `Alt+J`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub ctrl: Option<ModifierSide>,
    pub alt: Option<ModifierSide>,
    pub shift: Option<ModifierSide>,
    pub win: Option<ModifierSide>,
}

impl KeyModifiers {
    pub const NONE: Self = Self {
        ctrl: None,
        alt: None,
        shift: None,
        win: None,
    };

    pub fn any(self) -> bool {
        self.ctrl.is_some() || self.alt.is_some() || self.shift.is_some() || self.win.is_some()
    }

    /// Match this modifier spec against exact physical Left/Right modifier states.
    #[allow(clippy::too_many_arguments)]
    pub fn matches_physical(
        self,
        lctrl: bool,
        rctrl: bool,
        lalt: bool,
        ralt: bool,
        lshift: bool,
        rshift: bool,
        lwin: bool,
        rwin: bool,
    ) -> bool {
        let check = |spec: Option<ModifierSide>, l: bool, r: bool| match spec {
            None => !l && !r,
            Some(side) => side.matches(l, r),
        };
        check(self.ctrl, lctrl, rctrl)
            && check(self.alt, lalt, ralt)
            && check(self.shift, lshift, rshift)
            && check(self.win, lwin, rwin)
    }

    /// Return PowerToys-style individual modifier keycap labels in canonical order.
    pub fn keycap_labels(self) -> Vec<String> {
        let mut out = Vec::with_capacity(4);
        if let Some(side) = self.ctrl {
            out.push(side.label("Ctrl"));
        }
        if let Some(side) = self.alt {
            out.push(side.label("Alt"));
        }
        if let Some(side) = self.shift {
            out.push(side.label("Shift"));
        }
        if let Some(side) = self.win {
            out.push(side.label("Win"));
        }
        out
    }
}

/// A parsed single key or modifier+key combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub modifiers: KeyModifiers,
    pub vk: u16,
}

impl KeyCombo {
    pub const fn single(vk: u16) -> Self {
        Self {
            modifiers: KeyModifiers::NONE,
            vk,
        }
    }

    pub const fn combo(modifiers: KeyModifiers, vk: u16) -> Self {
        Self { modifiers, vk }
    }

    /// Parse a key or shortcut string supporting both PowerToys display labels
    /// (`"Alt (Left) + Shift (Left) + A"`, `"Caps Lock"`, `"Ctrl (Right)"`) and
    /// compact names (`"CapsLock"`, `"Esc"`, `"Alt+J"`, `"Ctrl+Shift+V"`, `"RightAlt"`).
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("按键不能为空"));
        }

        let parts: Vec<&str> = trimmed
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            return Err(anyhow!("无效的按键表达式: {raw}"));
        }

        // Single token: could be a regular key OR a standalone modifier key (e.g. "Alt (Right)")
        if parts.len() == 1 {
            let vk = parse_single_vk(parts[0])
                .ok_or_else(|| anyhow!("无法识别的按键: {}", parts[0]))?;
            return Ok(Self::single(vk));
        }

        let mut mods = KeyModifiers::NONE;
        for &m in &parts[..parts.len() - 1] {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = Some(ModifierSide::Any),
                "ctrl (left)" | "lctrl" | "leftctrl" | "left ctrl" => {
                    mods.ctrl = Some(ModifierSide::Left);
                }
                "ctrl (right)" | "rctrl" | "rightctrl" | "right ctrl" => {
                    mods.ctrl = Some(ModifierSide::Right);
                }
                "alt" | "menu" => mods.alt = Some(ModifierSide::Any),
                "alt (left)" | "lalt" | "leftalt" | "left alt" => {
                    mods.alt = Some(ModifierSide::Left);
                }
                "alt (right)" | "ralt" | "rightalt" | "right alt" => {
                    mods.alt = Some(ModifierSide::Right);
                }
                "shift" => mods.shift = Some(ModifierSide::Any),
                "shift (left)" | "lshift" | "leftshift" | "left shift" => {
                    mods.shift = Some(ModifierSide::Left);
                }
                "shift (right)" | "rshift" | "rightshift" | "right shift" => {
                    mods.shift = Some(ModifierSide::Right);
                }
                "win" | "super" | "meta" => mods.win = Some(ModifierSide::Any),
                "win (left)" | "lwin" | "leftwin" | "left win" => {
                    mods.win = Some(ModifierSide::Left);
                }
                "win (right)" | "rwin" | "rightwin" | "right win" => {
                    mods.win = Some(ModifierSide::Right);
                }
                other => {
                    return Err(anyhow!("未知的修饰键: {other}（应为 Ctrl/Alt/Shift/Win）"));
                }
            }
        }

        let last = parts[parts.len() - 1];
        let vk = parse_single_vk(last).ok_or_else(|| anyhow!("无法识别的主按键: {last}"))?;
        Ok(Self::combo(mods, vk))
    }

    /// Return individual PowerToys-style keycap labels for rendering pill badges in UI.
    ///
    /// Example: `Alt (Left) + Shift (Left) + A` -> `["Alt (Left)", "Shift (Left)", "A"]`.
    pub fn keycap_labels(self) -> Vec<String> {
        let mut labels = self.modifiers.keycap_labels();
        labels.push(vk_to_name(self.vk));
        labels
    }

    /// Canonical display string (e.g. `"Caps Lock"`, `"Alt (Left) + Shift (Left) + A"`).
    pub fn display_string(self) -> String {
        self.keycap_labels().join(" + ")
    }

    /// Format this combo as a normalized global hotkey string suitable for Win32
    /// `RegisterHotKey` (e.g. `"Alt+Shift+A"`, `"Win+Ctrl+T"`, `"Alt+Space"`, `"F1"`).
    ///
    /// Rules:
    /// - Left/Right modifiers are normalized to `Win`, `Ctrl`, `Alt`, `Shift` in canonical order.
    /// - Primary key must not be a modifier key.
    /// - Requires at least one modifier OR a standalone function key `F1..=F12`.
    pub fn to_global_hotkey_string(self) -> Option<String> {
        if is_modifier_vk(self.vk) {
            return None;
        }
        let is_fn_key = (0x70..=0x7B).contains(&self.vk); // F1..=F12
        if !self.modifiers.any() && !is_fn_key {
            return None;
        }
        let key_name = vk_to_global_hotkey_name(self.vk)?;
        let mut parts = Vec::with_capacity(5);
        if self.modifiers.win.is_some() {
            parts.push("Win".to_string());
        }
        if self.modifiers.ctrl.is_some() {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.alt.is_some() {
            parts.push("Alt".to_string());
        }
        if self.modifiers.shift.is_some() {
            parts.push("Shift".to_string());
        }
        parts.push(key_name);
        Some(parts.join("+"))
    }
}

/// Format a Win32 Virtual-Key code into a clean primary-key token for global hotkeys.
fn vk_to_global_hotkey_name(vk: u16) -> Option<String> {
    match vk {
        VK_SPACE => Some("Space".into()),
        VK_TAB => Some("Tab".into()),
        VK_RETURN => Some("Enter".into()),
        VK_ESCAPE => Some("Esc".into()),
        VK_SNAPSHOT => Some("PrintScreen".into()),
        VK_PAUSE => Some("Pause".into()),
        VK_INSERT => Some("Insert".into()),
        VK_DELETE => Some("Delete".into()),
        VK_HOME => Some("Home".into()),
        VK_END => Some("End".into()),
        VK_PRIOR => Some("PageUp".into()),
        VK_NEXT => Some("PageDown".into()),
        VK_UP => Some("Up".into()),
        VK_DOWN => Some("Down".into()),
        VK_LEFT => Some("Left".into()),
        VK_RIGHT => Some("Right".into()),
        VK_OEM_1 => Some(";".into()),
        VK_OEM_PLUS => Some("=".into()),
        VK_OEM_COMMA => Some(",".into()),
        VK_OEM_MINUS => Some("-".into()),
        VK_OEM_PERIOD => Some(".".into()),
        VK_OEM_2 => Some("/".into()),
        VK_OEM_3 => Some("`".into()),
        VK_OEM_4 => Some("[".into()),
        VK_OEM_5 => Some("\\".into()),
        VK_OEM_6 => Some("]".into()),
        VK_OEM_7 => Some("'".into()),
        0x70..=0x87 => Some(format!("F{}", vk - 0x70 + 1)),
        0x30..=0x39 | 0x41..=0x5A => Some((vk as u8 as char).to_string()),
        _ => None,
    }
}

/// Normalize a single captured keycap label for global hotkey live preview
/// (strips `(Left)` / `(Right)` suffixes from modifier names).
pub fn normalize_global_hotkey_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ctrl (left)" | "ctrl (right)" | "ctrl" | "control" => "Ctrl".into(),
        "alt (left)" | "alt (right)" | "alt" | "menu" => "Alt".into(),
        "shift (left)" | "shift (right)" | "shift" => "Shift".into(),
        "win (left)" | "win (right)" | "win" | "super" | "meta" => "Win".into(),
        "pgup" | "pageup" | "page up" => "PageUp".into(),
        "pgdn" | "pagedown" | "page down" => "PageDown".into(),
        _ => raw.trim().to_string(),
    }
}

/// Split a global hotkey string into normalized display keycap pills
/// (e.g. `"Win+Ctrl+T"` -> `["Win", "Ctrl", "T"]`).
pub fn global_hotkey_keycap_labels(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(combo) = KeyCombo::parse(trimmed) {
        if let Some(norm) = combo.to_global_hotkey_string() {
            return norm.split('+').map(String::from).collect();
        }
    }
    trimmed
        .split('+')
        .map(normalize_global_hotkey_label)
        .filter(|s| !s.is_empty())
        .collect()
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_string())
    }
}

/// Parse a string into individual keycap labels for UI display (gracefully falls back
/// to splitting by `+` if the string is somehow unparseable).
pub fn keycap_labels_for_str(raw: &str) -> Vec<String> {
    if let Ok(combo) = KeyCombo::parse(raw) {
        combo.keycap_labels()
    } else {
        raw.split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    }
}

/// Whether a single virtual key is a modifier key.
pub fn is_modifier_vk(vk: u16) -> bool {
    matches!(
        vk,
        VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LWIN
            | VK_RWIN
            | 0x10
            | 0x11
            | 0x12
    )
}

/// Whether a virtual key requires the `KEYEVENTF_EXTENDEDKEY` flag in `SendInput`.
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_RCONTROL
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_APPS
            | VK_SNAPSHOT
            | VK_NUMLOCK
    )
}

/// Parse a single key name into its Win32 Virtual-Key code.
pub fn parse_single_vk(raw: &str) -> Option<u16> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "caps lock" | "capslock" | "caps" | "capital" => Some(VK_CAPITAL),
        "esc" | "escape" => Some(VK_ESCAPE),
        "tab" => Some(VK_TAB),
        "enter" | "return" => Some(VK_RETURN),
        "space" | "spacebar" => Some(VK_SPACE),
        "backspace" | "back" | "bs" => Some(VK_BACK),
        "delete" | "del" => Some(VK_DELETE),
        "insert" | "ins" => Some(VK_INSERT),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pageup" | "page up" | "pgup" | "prior" => Some(VK_PRIOR),
        "pagedown" | "page down" | "pgdn" | "next" => Some(VK_NEXT),
        "left" | "←" => Some(VK_LEFT),
        "right" | "→" => Some(VK_RIGHT),
        "up" | "↑" => Some(VK_UP),
        "down" | "↓" => Some(VK_DOWN),
        "ctrl (left)" | "leftctrl" | "left ctrl" | "lctrl" | "ctrl" | "control" => {
            Some(VK_LCONTROL)
        }
        "ctrl (right)" | "rightctrl" | "right ctrl" | "rctrl" => Some(VK_RCONTROL),
        "alt (left)" | "leftalt" | "left alt" | "lalt" | "alt" => Some(VK_LMENU),
        "alt (right)" | "rightalt" | "right alt" | "ralt" => Some(VK_RMENU),
        "shift (left)" | "leftshift" | "left shift" | "lshift" | "shift" => Some(VK_LSHIFT),
        "shift (right)" | "rightshift" | "right shift" | "rshift" => Some(VK_RSHIFT),
        "win (left)" | "leftwin" | "left win" | "lwin" | "win" | "super" => Some(VK_LWIN),
        "win (right)" | "rightwin" | "right win" | "rwin" => Some(VK_RWIN),
        "apps" | "menu" => Some(VK_APPS),
        "printscreen" | "print screen" | "prtsc" | "snapshot" => Some(VK_SNAPSHOT),
        "pause" => Some(VK_PAUSE),
        "scrolllock" | "scroll lock" => Some(VK_SCROLL),
        "numlock" | "num lock" => Some(VK_NUMLOCK),
        "volumemute" | "volume mute" | "mute" => Some(VK_VOLUME_MUTE),
        "volumedown" | "volume down" | "voldown" => Some(VK_VOLUME_DOWN),
        "volumeup" | "volume up" | "volup" => Some(VK_VOLUME_UP),
        "medianext" | "media next" | "nexttrack" => Some(VK_MEDIA_NEXT_TRACK),
        "mediaprev" | "media prev" | "prevtrack" => Some(VK_MEDIA_PREV_TRACK),
        "mediaplaypause" | "media play/pause" | "playpause" => Some(VK_MEDIA_PLAY_PAUSE),
        ";" | "semicolon" => Some(VK_OEM_1),
        "=" | "equal" | "plus" => Some(VK_OEM_PLUS),
        "," | "comma" => Some(VK_OEM_COMMA),
        "-" | "minus" => Some(VK_OEM_MINUS),
        "." | "period" => Some(VK_OEM_PERIOD),
        "/" | "slash" => Some(VK_OEM_2),
        "`" | "backtick" | "grave" => Some(VK_OEM_3),
        "[" | "lbracket" => Some(VK_OEM_4),
        "\\" | "backslash" => Some(VK_OEM_5),
        "]" | "rbracket" => Some(VK_OEM_6),
        "'" | "quote" => Some(VK_OEM_7),
        s if s.starts_with('f') && s.len() >= 2 && s.len() <= 3 => {
            let num: u16 = s[1..].parse().ok()?;
            if (1..=24).contains(&num) {
                Some(0x70 + (num - 1))
            } else {
                None
            }
        }
        s if s.len() == 1 => {
            let ch = s.as_bytes()[0].to_ascii_uppercase();
            if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
                Some(ch as u16)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Format a Win32 Virtual-Key code into a canonical PowerToys-style human-readable label.
pub fn vk_to_name(vk: u16) -> String {
    match vk {
        VK_CAPITAL => "Caps Lock".into(),
        VK_ESCAPE => "Esc".into(),
        VK_TAB => "Tab".into(),
        VK_RETURN => "Enter".into(),
        VK_SPACE => "Space".into(),
        VK_BACK => "Backspace".into(),
        VK_DELETE => "Delete".into(),
        VK_INSERT => "Insert".into(),
        VK_HOME => "Home".into(),
        VK_END => "End".into(),
        VK_PRIOR => "PgUp".into(),
        VK_NEXT => "PgDn".into(),
        VK_LEFT => "Left".into(),
        VK_RIGHT => "Right".into(),
        VK_UP => "Up".into(),
        VK_DOWN => "Down".into(),
        VK_LCONTROL => "Ctrl (Left)".into(),
        VK_RCONTROL => "Ctrl (Right)".into(),
        VK_LMENU => "Alt (Left)".into(),
        VK_RMENU => "Alt (Right)".into(),
        VK_LSHIFT => "Shift (Left)".into(),
        VK_RSHIFT => "Shift (Right)".into(),
        VK_LWIN => "Win (Left)".into(),
        VK_RWIN => "Win (Right)".into(),
        VK_APPS => "Apps".into(),
        VK_SNAPSHOT => "PrintScreen".into(),
        VK_PAUSE => "Pause".into(),
        VK_SCROLL => "ScrollLock".into(),
        VK_NUMLOCK => "NumLock".into(),
        VK_VOLUME_MUTE => "VolumeMute".into(),
        VK_VOLUME_DOWN => "VolumeDown".into(),
        VK_VOLUME_UP => "VolumeUp".into(),
        VK_MEDIA_NEXT_TRACK => "MediaNext".into(),
        VK_MEDIA_PREV_TRACK => "MediaPrev".into(),
        VK_MEDIA_PLAY_PAUSE => "MediaPlayPause".into(),
        VK_OEM_1 => ";".into(),
        VK_OEM_PLUS => "=".into(),
        VK_OEM_COMMA => ",".into(),
        VK_OEM_MINUS => "-".into(),
        VK_OEM_PERIOD => ".".into(),
        VK_OEM_2 => "/".into(),
        VK_OEM_3 => "`".into(),
        VK_OEM_4 => "[".into(),
        VK_OEM_5 => "\\".into(),
        VK_OEM_6 => "]".into(),
        VK_OEM_7 => "'".into(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        other => format!("VK_0x{other:02X}"),
    }
}

/// Application scope for a keymap rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "apps", rename_all = "snake_case")]
pub enum RuleScope {
    /// Active across all applications.
    Global,
    /// Active only when the foreground process matches one of the listed `.exe` names (case-insensitive).
    OnlyApps(Vec<String>),
}

impl RuleScope {
    /// Return true if this scope applies to the given foreground process executable name.
    pub fn matches(&self, fg_exe: &str) -> bool {
        match self {
            Self::Global => true,
            Self::OnlyApps(apps) => {
                if apps.is_empty() {
                    return true;
                }
                let fg_norm = normalize_exe_name(fg_exe);
                if fg_norm.is_empty() {
                    return false;
                }
                apps.iter().any(|app| {
                    let app_norm = normalize_exe_name(app);
                    !app_norm.is_empty() && fg_norm == app_norm
                })
            }
        }
    }

    /// Parse a user-entered scope string: empty / `"全局"` / `"global"` -> `Global`,
    /// otherwise comma-separated executable names.
    pub fn from_input(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("global")
            || trimmed == "全局"
        {
            return Self::Global;
        }
        let apps: Vec<String> = trimmed
            .split([',', '，', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.to_ascii_lowercase().ends_with(".exe") {
                    s.to_string()
                } else {
                    format!("{s}.exe")
                }
            })
            .collect();
        if apps.is_empty() {
            Self::Global
        } else {
            Self::OnlyApps(apps)
        }
    }

    /// Human-readable label for Settings UI.
    pub fn display_label(&self) -> String {
        match self {
            Self::Global => "全局".into(),
            Self::OnlyApps(apps) if apps.is_empty() => "全局".into(),
            Self::OnlyApps(apps) => apps.join(", "),
        }
    }

    /// Raw comma-separated app string for editing in the modal input box.
    pub fn apps_input_string(&self) -> String {
        match self {
            Self::Global => String::new(),
            Self::OnlyApps(apps) => apps.join(", "),
        }
    }
}

fn normalize_exe_name(raw: &str) -> String {
    let base = raw
        .trim()
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// A single user-configured key or shortcut remapping rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapRule {
    pub id: String,
    pub enabled: bool,
    pub from: String,
    pub to: String,
    pub scope: RuleScope,
    #[serde(default)]
    pub label: String,
}

/// Persistent configuration for `sl-plugin-keymap` (`plugins/official.keymap.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeymapConfig {
    /// Automatically pass through raw keys when a fullscreen game/app is in the foreground.
    pub pause_in_fullscreen_games: bool,
    /// User-defined remapping rules.
    pub rules: Vec<KeymapRule>,
}

impl Default for KeymapConfig {
    fn default() -> Self {
        Self {
            pause_in_fullscreen_games: true,
            rules: default_example_rules(),
        }
    }
}

/// Two safe default example rules (disabled by default so first launch never surprises the user).
pub fn default_example_rules() -> Vec<KeymapRule> {
    vec![
        KeymapRule {
            id: "preset-caps-to-esc".into(),
            enabled: false,
            from: "Caps Lock".into(),
            to: "Esc".into(),
            scope: RuleScope::Global,
            label: "Caps Lock → Esc".into(),
        },
        KeymapRule {
            id: "preset-alt-j-down".into(),
            enabled: false,
            from: "Alt (Left) + J".into(),
            to: "Down".into(),
            scope: RuleScope::OnlyApps(vec![
                "Code.exe".into(),
                "WindowsTerminal.exe".into(),
            ]),
            label: "Alt (Left) + J → Down".into(),
        },
    ]
}

impl KeymapConfig {
    /// Update an existing rule in-place by index, returning `true` if updated.
    pub fn update_rule_at(
        &mut self,
        index: usize,
        from: KeyCombo,
        to: KeyCombo,
        scope: RuleScope,
    ) -> bool {
        let Some(rule) = self.rules.get_mut(index) else {
            return false;
        };
        let from_str = from.display_string();
        let to_str = to.display_string();
        rule.from = from_str.clone();
        rule.to = to_str.clone();
        rule.scope = scope;
        rule.label = format!("{from_str} → {to_str}");
        true
    }

    /// Deserialize from a `toml::Table` managed by `sl-plugin-host`.
    pub fn from_toml_table(table: &toml::Table) -> Self {
        let mut copy = table.clone();
        copy.remove("enabled");
        if copy.is_empty() {
            return Self::default();
        }
        toml::Value::Table(copy)
            .try_into::<Self>()
            .unwrap_or_default()
    }

    /// Serialize into a `toml::Table` suitable for `PluginHost::update_config`.
    pub fn to_toml_table(&self) -> Result<toml::Table> {
        match toml::Value::try_from(self)? {
            toml::Value::Table(t) => Ok(t),
            _ => Err(anyhow!("failed to serialize KeymapConfig as TOML table")),
        }
    }
}
