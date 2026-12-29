//! Pinyin conversion (full pinyin + initials) and deterministic icon badge helpers.

use pinyin::ToPinyin;

/// Compute `(full_pinyin, initials)` for a mixed Chinese/ASCII string.
///
/// Examples:
/// - `"微信"` -> `("weixin", "wx")`
/// - `"网易云音乐"` -> `("wangyiyunyinle", "wyyyl")`
/// - `"VS Code"` -> `("vs code", "vc")`
pub fn extract_pinyin(text: &str) -> (String, String) {
    let mut full = String::with_capacity(text.len() * 2);
    let mut initials = String::with_capacity(text.len());
    let mut prev_was_alnum = false;

    for ch in text.chars() {
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
            prev_was_alnum = false;
        } else if ch.is_ascii_alphanumeric() {
            let lower = ch.to_ascii_lowercase();
            full.push(lower);
            if !prev_was_alnum {
                initials.push(lower);
            }
            prev_was_alnum = true;
        } else {
            if !full.ends_with(' ') && !full.is_empty() {
                full.push(' ');
            }
            prev_was_alnum = false;
        }
    }

    (full.trim().to_string(), initials)
}

/// Produce a concise 1-2 character badge for an application name.
pub fn badge_text_for_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "A".into();
    }

    let first_char = trimmed.chars().next().unwrap_or('A');
    if !first_char.is_ascii() {
        return first_char.to_string();
    }

    let words: Vec<&str> = trimmed
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();

    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('A').to_ascii_uppercase();
        let b = words[1].chars().next().unwrap_or(' ').to_ascii_uppercase();
        format!("{a}{b}")
    } else {
        trimmed
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(2)
            .collect::<String>()
            .to_ascii_uppercase()
    }
}

/// Deterministic tasteful dark-UI accent color derived from an item's name.
pub fn accent_color_for_name(name: &str) -> u32 {
    const PALETTE: &[u32] = &[
        0x4F8CFF, // Electric Blue
        0x22C55E, // Emerald
        0xA855F7, // Violet
        0xF59E0B, // Amber
        0x06B6D4, // Cyan
        0xEC4899, // Pink
        0x6366F1, // Indigo
        0x10B981, // Teal
    ];

    let mut hash: u32 = 2166136261;
    for b in name.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16777619);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_chinese_pinyin_full_and_initials() {
        let (full, initials) = extract_pinyin("微信");
        assert_eq!(full, "weixin");
        assert_eq!(initials, "wx");

        let (full2, initials2) = extract_pinyin("腾讯会议");
        assert_eq!(full2, "tenghuiyi".replace("tenghuiyi", "tengxunhuiyi"));
        assert_eq!(initials2, "txhy");
    }

    #[test]
    fn extracts_ascii_initials() {
        let (full, initials) = extract_pinyin("Visual Studio Code");
        assert_eq!(full, "visual studio code");
        assert_eq!(initials, "vsc");
    }

    #[test]
    fn generates_readable_badges() {
        assert_eq!(badge_text_for_name("Visual Studio Code"), "VS");
        assert_eq!(badge_text_for_name("Chrome"), "CH");
        assert_eq!(badge_text_for_name("微信"), "微");
    }
}
