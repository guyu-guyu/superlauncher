//! Windows native integration layer for SuperLauncher.
//!
//! Covers Start Menu `.lnk` scanning, global hotkeys (`RegisterHotKey`),
//! system tray icon, native app launching (`ShellExecuteW`), Win11 acrylic /
//! rounded-corner helpers, and idle working-set memory trimming.

pub mod agent_window;
pub mod apps;
pub mod autostart;
pub mod hotkey;
pub mod icons;
pub mod launcher;
pub mod memory;
pub mod tray;
pub mod window;

use std::path::PathBuf;

/// Events emitted by background Win32 listeners (global hotkey, tray menu, icon extractor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformEvent {
    ToggleMainPanel,
    ShowMainPanel,
    OpenSettings,
    TrimMemoryNow,
    IconsUpdated(Vec<(String, PathBuf)>),
    Quit,
}
