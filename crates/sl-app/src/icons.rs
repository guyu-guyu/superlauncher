//! Unified vector SVG icon helper (`IconName` + `icon(name, size_px, color)`).

use gpui::{Hsla, Styled, Svg, px, svg};

/// All built-in Lucide-style vector icons embedded in `SlAssets`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum IconName {
    Zap,
    Search,
    Settings,
    X,
    Plus,
    Check,
    CheckCircle,
    Copy,
    Trash,
    Refresh,
    ChevronUp,
    ChevronDown,
    ArrowUpRight,
    ArrowRight,
    Sliders,
    Pencil,
    FolderOpen,
    AlertTriangle,
    Sparkles,
    Terminal,
    History,
    Folder,
    FolderSearch,
    File,
    FileText,
    FileCode,
    FileSpreadsheet,
    FileImage,
    Bot,
    Keyboard,
    Pin,
    Clipboard,
    Link,
    Code,
    Image,
    Scissors,
    ScanText,
    Puzzle,
    LayoutPanelLeft,
    LayoutList,
}

impl IconName {
    /// Asset path inside `SlAssets`.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Zap => "icons/zap.svg",
            Self::Search => "icons/search.svg",
            Self::Settings => "icons/settings.svg",
            Self::X => "icons/x.svg",
            Self::Plus => "icons/plus.svg",
            Self::Check => "icons/check.svg",
            Self::CheckCircle => "icons/check-circle.svg",
            Self::Copy => "icons/copy.svg",
            Self::Trash => "icons/trash.svg",
            Self::Refresh => "icons/refresh.svg",
            Self::ChevronUp => "icons/chevron-up.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
            Self::ArrowUpRight => "icons/arrow-up-right.svg",
            Self::ArrowRight => "icons/arrow-right.svg",
            Self::Sliders => "icons/sliders.svg",
            Self::Pencil => "icons/pencil.svg",
            Self::FolderOpen => "icons/folder-open.svg",
            Self::AlertTriangle => "icons/alert-triangle.svg",
            Self::Sparkles => "icons/sparkles.svg",
            Self::Terminal => "icons/terminal.svg",
            Self::History => "icons/history.svg",
            Self::Folder => "icons/folder.svg",
            Self::FolderSearch => "icons/folder-search.svg",
            Self::File => "icons/file.svg",
            Self::FileText => "icons/file-text.svg",
            Self::FileCode => "icons/file-code.svg",
            Self::FileSpreadsheet => "icons/file-spreadsheet.svg",
            Self::FileImage => "icons/file-image.svg",
            Self::Bot => "icons/bot.svg",
            Self::Keyboard => "icons/keyboard.svg",
            Self::Pin => "icons/pin.svg",
            Self::Clipboard => "icons/clipboard.svg",
            Self::Link => "icons/link.svg",
            Self::Code => "icons/code.svg",
            Self::Image => "icons/image.svg",
            Self::Scissors => "icons/scissors.svg",
            Self::ScanText => "icons/scan-text.svg",
            Self::Puzzle => "icons/puzzle.svg",
            Self::LayoutPanelLeft => "icons/layout-panel-left.svg",
            Self::LayoutList => "icons/layout-list.svg",
        }
    }

    #[cfg(test)]
    pub const ALL: &'static [IconName] = &[
        Self::Zap,
        Self::Search,
        Self::Settings,
        Self::X,
        Self::Plus,
        Self::Check,
        Self::CheckCircle,
        Self::Copy,
        Self::Trash,
        Self::Refresh,
        Self::ChevronUp,
        Self::ChevronDown,
        Self::ArrowUpRight,
        Self::ArrowRight,
        Self::Sliders,
        Self::Pencil,
        Self::FolderOpen,
        Self::AlertTriangle,
        Self::Sparkles,
        Self::Terminal,
        Self::History,
        Self::Folder,
        Self::FolderSearch,
        Self::File,
        Self::FileText,
        Self::FileCode,
        Self::FileSpreadsheet,
        Self::FileImage,
        Self::Bot,
        Self::Keyboard,
        Self::Pin,
        Self::Clipboard,
        Self::Link,
        Self::Code,
        Self::Image,
        Self::Scissors,
        Self::ScanText,
        Self::Puzzle,
        Self::LayoutPanelLeft,
        Self::LayoutList,
    ];
}

/// Render a crisp vector SVG icon from `SlAssets` at `size_px` tinted with `color`.
pub fn icon(name: IconName, size_px: f32, color: Hsla) -> Svg {
    svg()
        .path(name.path())
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(color)
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource;

    use super::IconName;
    use crate::assets::SlAssets;

    #[test]
    fn all_icons_exist_and_are_valid_svg() {
        let assets = SlAssets;
        for &name in IconName::ALL {
            let bytes = assets
                .load(name.path())
                .expect("asset load should not error")
                .unwrap_or_else(|| panic!("missing embedded icon: {}", name.path()));
            assert!(!bytes.is_empty(), "empty svg: {}", name.path());
            let text = std::str::from_utf8(&bytes)
                .unwrap_or_else(|_| panic!("invalid utf-8 in svg: {}", name.path()));
            assert!(
                text.trim_start().starts_with("<svg ") && text.contains("</svg>"),
                "invalid svg markup in {}",
                name.path()
            );
            assert!(
                text.contains("stroke=\"currentColor\""),
                "svg should use currentColor stroke: {}",
                name.path()
            );
        }
        assert_eq!(
            assets.list("icons").expect("list icons").len(),
            IconName::ALL.len()
        );
    }

    #[test]
    fn app_icon_ico_exists_and_has_valid_header() {
        let ico_bytes: &[u8] = include_bytes!("../assets/app_icon.ico");
        assert!(ico_bytes.len() > 64, "app_icon.ico should be non-trivial");
        // Standard Windows ICO header: reserved=0x0000, type=0x0001 (ICON)
        assert_eq!(&ico_bytes[0..4], &[0x00, 0x00, 0x01, 0x00]);
        let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]);
        assert!(count >= 6, "expected >= 6 icon frames, got {count}");
    }
}
