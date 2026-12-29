//! Visual design tokens supporting dynamic Dark Glass & Light Glass themes.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Hsla, rgb, rgba};
use sl_core::ThemeMode;
use sl_platform_win::window::system_prefers_dark_theme;

/// Global active dark-mode flag shared across all open GPUI windows.
static IS_DARK_MODE: AtomicBool = AtomicBool::new(true);

/// Set whether the application currently renders in dark mode (`true`) or light mode (`false`).
pub fn set_dark_mode(is_dark: bool) {
    IS_DARK_MODE.store(is_dark, Ordering::Relaxed);
}

/// Return `true` if the application is currently rendering in dark mode.
#[inline]
pub fn is_dark_mode() -> bool {
    IS_DARK_MODE.load(Ordering::Relaxed)
}

/// Resolve a `ThemeMode` preference into a concrete `is_dark` boolean.
pub fn resolve_is_dark(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => system_prefers_dark_theme(),
    }
}

#[inline]
fn pick_rgb(dark: u32, light: u32) -> Hsla {
    if is_dark_mode() {
        rgb(dark).into()
    } else {
        rgb(light).into()
    }
}

#[inline]
fn pick_rgba(dark: u32, light: u32) -> Hsla {
    if is_dark_mode() {
        rgba(dark).into()
    } else {
        rgba(light).into()
    }
}

/// Panel background: Dark `#16181D` frosted / Light `#F7F8FA` frosted.
pub fn panel_bg() -> Hsla {
    pick_rgba(0x16181DF2, 0xF7F8FAF7)
}

/// Terminal canvas background: Dark `#0E1015` / Light `#F8FAFC`.
pub fn terminal_bg() -> Hsla {
    pick_rgb(0x0E1015, 0xF8FAFC)
}

/// Default terminal text color: Dark `#E6EDF3` / Light `#1E293B`.
pub fn terminal_text_default() -> Hsla {
    pick_rgb(0xE6EDF3, 0x1E293B)
}

/// Resolve an ANSI span foreground color for the current terminal theme.
/// In light mode, maps the VTE default foreground (`0xE6EDF3`) to high-contrast `#1E293B`
/// and gently darkens overly pale unbacked ANSI colors so output remains crisp on `#F8FAFC`.
pub fn terminal_span_fg(fg_hex: u32, has_bg: bool) -> Hsla {
    if is_dark_mode() {
        return rgb(fg_hex).into();
    }
    if fg_hex == sl_terminal::DEFAULT_FG {
        return terminal_text_default();
    }
    if !has_bg {
        let r = ((fg_hex >> 16) & 0xFF) as f32;
        let g = ((fg_hex >> 8) & 0xFF) as f32;
        let b = (fg_hex & 0xFF) as f32;
        let luma = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0;
        if luma > 0.72 {
            // Scale down overly light foregrounds (e.g. bright yellow/cyan/white) on light canvas
            let factor = 0.45;
            let nr = ((r * factor) as u32).min(255);
            let ng = ((g * factor) as u32).min(255);
            let nb = ((b * factor) as u32).min(255);
            return rgb((nr << 16) | (ng << 8) | nb).into();
        }
    }
    rgb(fg_hex).into()
}

/// Left sidebar background: Dark `#181B21` / Light `#EFF1F5`.
pub fn sidebar_bg() -> Hsla {
    pick_rgb(0x181B21, 0xEFF1F5)
}

/// Secondary card / icon tile / header surface: Dark `#1C1F26` / Light `#FFFFFF`.
pub fn card_bg() -> Hsla {
    pick_rgb(0x1C1F26, 0xFFFFFF)
}

/// Selected grid item / highlight surface: Dark `#262B36` / Light `#E6EEFF`.
pub fn selected_bg() -> Hsla {
    pick_rgb(0x262B36, 0xE6EEFF)
}

/// Selected list / card row background (clipboard & file search): Dark `#1E2636` / Light `#E6EEFF`.
pub fn selected_card_bg() -> Hsla {
    pick_rgb(0x1E2636, 0xE6EEFF)
}

/// Hover tile surface: Dark `#20242E` / Light `#E8ECF3`.
pub fn hover_bg() -> Hsla {
    pick_rgb(0x20242E, 0xE8ECF3)
}

/// Offline preview pane surface: Dark `#13161C` / Light `#F1F4F9`.
pub fn preview_pane_bg() -> Hsla {
    pick_rgb(0x13161C, 0xF1F4F9)
}

/// Subtle zebra striping for table rows (e.g. Excel preview).
pub fn zebra_row_bg() -> Hsla {
    pick_rgba(0xFFFFFF06, 0x0F172A08)
}

/// Very subtle inset surface (e.g. code/markdown preview box).
pub fn subtle_surface_bg() -> Hsla {
    pick_rgba(0xFFFFFF04, 0x0F172A06)
}

/// Modal dialog backdrop scrim.
pub fn modal_scrim() -> Hsla {
    pick_rgba(0x0B0D12CC, 0x0F172A59)
}

/// Subtle 1px border & divider: Dark `#2A2F3A` / Light `#DCE1EA`.
pub fn border_subtle() -> Hsla {
    pick_rgb(0x2A2F3A, 0xDCE1EA)
}

/// Hairline table divider.
pub fn divider_hairline() -> Hsla {
    pick_rgba(0x2A2F3A66, 0xDCE1EA99)
}

/// Highlighted border for selected/focused elements: Dark `#4F8CFF` / Light `#2563EB` (translucent).
pub fn border_accent() -> Hsla {
    pick_rgba(0x4F8CFF88, 0x2563EB88)
}

/// Keycap background: Dark `#232834` / Light `#E8ECF3`.
pub fn keycap_bg() -> Hsla {
    pick_rgb(0x232834, 0xE8ECF3)
}

/// Subtle emerald pill background (`完结自动关闭` / active status).
pub fn pill_emerald_bg() -> Hsla {
    pick_rgb(0x132A20, 0xDCFCE7)
}

/// Subtle emerald pill border.
pub fn pill_emerald_border() -> Hsla {
    pick_rgba(0x22C55E66, 0x16A34A55)
}

/// Subtle blue pill background (`> PowerShell` capsule).
pub fn pill_blue_bg() -> Hsla {
    pick_rgb(0x18263C, 0xDBEAFE)
}

/// Subtle blue/cyan pill border.
pub fn pill_blue_border() -> Hsla {
    pick_rgba(0x38BDF844, 0x2563EB44)
}

/// Subtle amber pill border.
pub fn pill_amber_border() -> Hsla {
    pick_rgba(0xF59E0B55, 0xD9770655)
}

/// Subtle red pill border.
pub fn pill_red_border() -> Hsla {
    pick_rgba(0xEF444466, 0xDC262655)
}

/// Subtle amber status dot halo.
pub fn status_amber_halo() -> Hsla {
    pick_rgba(0xF59E0B33, 0xD9770626)
}

/// Subtle emerald status dot halo.
pub fn status_emerald_halo() -> Hsla {
    pick_rgba(0x22C55E33, 0x16A34A26)
}

/// Subtle violet badge background (e.g. `WASM ABI v1`).
pub fn pill_violet_bg() -> Hsla {
    pick_rgba(0xA855F724, 0x7C3AED1A)
}

/// Violet badge text.
pub fn pill_violet_text() -> Hsla {
    pick_rgb(0xC084FC, 0x7C3AED)
}

/// Terminal cursor cell highlight background.
pub fn cursor_highlight_bg() -> Hsla {
    pick_rgba(0x4F8CFF66, 0x2563EB44)
}

/// Subtle red hover background for terminate `×` button.
pub fn danger_hover_bg() -> Hsla {
    pick_rgb(0x3B1D22, 0xFEE2E2)
}

/// Stronger red hover background for destructive actions (e.g. clear history).
pub fn danger_strong_hover_bg() -> Hsla {
    pick_rgb(0x4C2229, 0xFECACA)
}

/// Primary text: Dark `#F3F5F9` / Light `#111827`.
pub fn text_primary() -> Hsla {
    pick_rgb(0xF3F5F9, 0x111827)
}

/// High-contrast white text on solid accent buttons (always `#FFFFFF`).
pub fn on_accent_text() -> Hsla {
    rgb(0xFFFFFF).into()
}

/// Secondary text: Dark `#949BA8` / Light `#4B5563`.
pub fn text_secondary() -> Hsla {
    pick_rgb(0x949BA8, 0x4B5563)
}

/// Muted placeholder / hint text: Dark `#626A78` / Light `#6B7280`.
pub fn text_muted() -> Hsla {
    pick_rgb(0x626A78, 0x6B7280)
}

/// Electric Blue accent: Dark `#4F8CFF` / Light `#2563EB`.
pub fn accent_blue() -> Hsla {
    pick_rgb(0x4F8CFF, 0x2563EB)
}

/// Hover state for solid blue primary action buttons.
pub fn accent_blue_hover() -> Hsla {
    pick_rgb(0x5E97FF, 0x1D4ED8)
}

/// Cyan accent: Dark `#38BDF8` / Light `#0284C7`.
pub fn accent_cyan() -> Hsla {
    pick_rgb(0x38BDF8, 0x0284C7)
}

/// Emerald Green: Dark `#22C55E` / Light `#16A34A`.
pub fn accent_emerald() -> Hsla {
    pick_rgb(0x22C55E, 0x16A34A)
}

/// Amber Orange: Dark `#F59E0B` / Light `#D97706`.
pub fn accent_amber() -> Hsla {
    pick_rgb(0xF59E0B, 0xD97706)
}

/// Coral Red: Dark `#EF4444` / Light `#DC2626`.
pub fn accent_red() -> Hsla {
    pick_rgb(0xEF4444, 0xDC2626)
}

/// Violet: Dark `#8B5CF6` / Light `#7C3AED`.
#[allow(dead_code)]
pub fn accent_violet() -> Hsla {
    pick_rgb(0x8B5CF6, 0x7C3AED)
}

// --- M3 AI Agent Monitor Card Tokens ---

/// Amber WaitingApproval / WaitingInput card background.
pub fn agent_amber_bg() -> Hsla {
    pick_rgb(0x221D16, 0xFFFBEB)
}

/// Amber WaitingApproval / WaitingInput card hover background.
pub fn agent_amber_hover_bg() -> Hsla {
    pick_rgb(0x2B241A, 0xFEF3C7)
}

/// Amber WaitingApproval / WaitingInput card border.
pub fn agent_amber_border() -> Hsla {
    pick_rgb(0xD97706, 0xF59E0B)
}

/// Amber pill background.
pub fn agent_amber_pill_bg() -> Hsla {
    pick_rgb(0x3B2A14, 0xFEF3C7)
}

/// Tech Blue Working card background.
pub fn agent_blue_bg() -> Hsla {
    pick_rgb(0x181E2B, 0xEFF6FF)
}

/// Tech Blue Working card hover background.
pub fn agent_blue_hover_bg() -> Hsla {
    pick_rgb(0x1E2638, 0xDBEAFE)
}

/// Tech Blue Working card border.
pub fn agent_blue_border() -> Hsla {
    pick_rgb(0x2D3A52, 0x93C5FD)
}

/// Tech Blue icon pill background.
pub fn agent_blue_pill_bg() -> Hsla {
    pick_rgb(0x1D2C45, 0xDBEAFE)
}

/// Coral Red Error card background.
pub fn agent_red_bg() -> Hsla {
    pick_rgb(0x26181A, 0xFEF2F2)
}

/// Coral Red Error card hover background.
pub fn agent_red_hover_bg() -> Hsla {
    pick_rgb(0x311E21, 0xFEE2E2)
}

/// Coral Red Error card border.
pub fn agent_red_border() -> Hsla {
    pick_rgb(0xDC2626, 0xF87171)
}

/// Emerald Completed card background.
pub fn agent_green_bg() -> Hsla {
    pick_rgb(0x14231C, 0xF0FDF4)
}

/// Emerald Completed card hover background.
pub fn agent_green_hover_bg() -> Hsla {
    pick_rgb(0x1A2E25, 0xDCFCE7)
}

/// Emerald Completed card border.
pub fn agent_green_border() -> Hsla {
    pick_rgb(0x1F5E3B, 0x86EFAC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_light_palettes_have_distinct_high_contrast_tokens() {
        // Dark mode: dark background + light text
        set_dark_mode(true);
        assert!(is_dark_mode());
        let dark_panel = panel_bg();
        let dark_text = text_primary();
        let dark_term_bg = terminal_bg();
        let dark_term_fg = terminal_text_default();
        assert!(
            dark_panel.l < 0.20,
            "dark panel lightness should be low, got {}",
            dark_panel.l
        );
        assert!(
            dark_text.l > 0.85,
            "dark primary text lightness should be high, got {}",
            dark_text.l
        );
        assert!(
            dark_term_bg.l < 0.15 && dark_term_fg.l > 0.80,
            "dark terminal contrast should be high"
        );

        // Light mode: light background + dark text
        set_dark_mode(false);
        assert!(!is_dark_mode());
        let light_panel = panel_bg();
        let light_card = card_bg();
        let light_text = text_primary();
        let light_term_bg = terminal_bg();
        let light_term_fg = terminal_text_default();
        assert!(
            light_panel.l > 0.90 && light_card.l > 0.95,
            "light surfaces should be bright, got panel={} card={}",
            light_panel.l,
            light_card.l
        );
        assert!(
            light_text.l < 0.20,
            "light primary text should be dark for crisp contrast, got {}",
            light_text.l
        );
        assert!(
            light_term_bg.l > 0.92 && light_term_fg.l < 0.25,
            "light terminal contrast should be high, got bg={} fg={}",
            light_term_bg.l,
            light_term_fg.l
        );
        // Terminal default FG remaps to dark text in light mode
        let mapped_default = terminal_span_fg(sl_terminal::DEFAULT_FG, false);
        assert!(
            mapped_default.l < 0.25,
            "VTE DEFAULT_FG must remap to dark text in light mode, got {}",
            mapped_default.l
        );

        // Restore default dark mode for any subsequent tests
        set_dark_mode(true);
    }

    #[test]
    fn resolve_is_dark_respects_explicit_modes() {
        assert!(resolve_is_dark(ThemeMode::Dark));
        assert!(!resolve_is_dark(ThemeMode::Light));
    }
}
