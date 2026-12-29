//! Static embedded GPUI `AssetSource` for SuperLauncher vector SVG icons.
//! Zero runtime filesystem dependencies — every icon is compiled directly into the binary.

use std::borrow::Cow;

use anyhow::Result;
use gpui::{AssetSource, SharedString};

/// Static asset registry for `icons/*.svg`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SlAssets;

const EMBEDDED_ICONS: &[(&str, &[u8])] = &[
    ("icons/zap.svg", include_bytes!("../assets/icons/zap.svg")),
    ("icons/search.svg", include_bytes!("../assets/icons/search.svg")),
    ("icons/settings.svg", include_bytes!("../assets/icons/settings.svg")),
    ("icons/x.svg", include_bytes!("../assets/icons/x.svg")),
    ("icons/plus.svg", include_bytes!("../assets/icons/plus.svg")),
    ("icons/check.svg", include_bytes!("../assets/icons/check.svg")),
    ("icons/check-circle.svg", include_bytes!("../assets/icons/check-circle.svg")),
    ("icons/copy.svg", include_bytes!("../assets/icons/copy.svg")),
    ("icons/trash.svg", include_bytes!("../assets/icons/trash.svg")),
    ("icons/refresh.svg", include_bytes!("../assets/icons/refresh.svg")),
    ("icons/chevron-up.svg", include_bytes!("../assets/icons/chevron-up.svg")),
    ("icons/chevron-down.svg", include_bytes!("../assets/icons/chevron-down.svg")),
    ("icons/arrow-up-right.svg", include_bytes!("../assets/icons/arrow-up-right.svg")),
    ("icons/arrow-right.svg", include_bytes!("../assets/icons/arrow-right.svg")),
    ("icons/sliders.svg", include_bytes!("../assets/icons/sliders.svg")),
    ("icons/pencil.svg", include_bytes!("../assets/icons/pencil.svg")),
    ("icons/folder-open.svg", include_bytes!("../assets/icons/folder-open.svg")),
    ("icons/alert-triangle.svg", include_bytes!("../assets/icons/alert-triangle.svg")),
    ("icons/sparkles.svg", include_bytes!("../assets/icons/sparkles.svg")),
    ("icons/terminal.svg", include_bytes!("../assets/icons/terminal.svg")),
    ("icons/history.svg", include_bytes!("../assets/icons/history.svg")),
    ("icons/folder.svg", include_bytes!("../assets/icons/folder.svg")),
    ("icons/folder-search.svg", include_bytes!("../assets/icons/folder-search.svg")),
    ("icons/file.svg", include_bytes!("../assets/icons/file.svg")),
    ("icons/file-text.svg", include_bytes!("../assets/icons/file-text.svg")),
    ("icons/file-code.svg", include_bytes!("../assets/icons/file-code.svg")),
    ("icons/file-spreadsheet.svg", include_bytes!("../assets/icons/file-spreadsheet.svg")),
    ("icons/file-image.svg", include_bytes!("../assets/icons/file-image.svg")),
    ("icons/bot.svg", include_bytes!("../assets/icons/bot.svg")),
    ("icons/keyboard.svg", include_bytes!("../assets/icons/keyboard.svg")),
    ("icons/pin.svg", include_bytes!("../assets/icons/pin.svg")),
    ("icons/clipboard.svg", include_bytes!("../assets/icons/clipboard.svg")),
    ("icons/link.svg", include_bytes!("../assets/icons/link.svg")),
    ("icons/code.svg", include_bytes!("../assets/icons/code.svg")),
    ("icons/image.svg", include_bytes!("../assets/icons/image.svg")),
    ("icons/scissors.svg", include_bytes!("../assets/icons/scissors.svg")),
    ("icons/scan-text.svg", include_bytes!("../assets/icons/scan-text.svg")),
    ("icons/puzzle.svg", include_bytes!("../assets/icons/puzzle.svg")),
    ("icons/layout-panel-left.svg", include_bytes!("../assets/icons/layout-panel-left.svg")),
    ("icons/layout-list.svg", include_bytes!("../assets/icons/layout-list.svg")),
];

impl AssetSource for SlAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(EMBEDDED_ICONS
            .iter()
            .find(|(key, _)| *key == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        Ok(EMBEDDED_ICONS
            .iter()
            .filter(|(key, _)| prefix.is_empty() || key.starts_with(prefix))
            .map(|(key, _)| SharedString::from(*key))
            .collect())
    }
}
