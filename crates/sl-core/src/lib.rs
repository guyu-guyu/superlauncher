//! Core business logic for SuperLauncher (UI-agnostic, zero GPUI dependency).
//!
//! Provides configuration loading, pinyin-aware fuzzy application search,
//! recent usage tracking & persistence, and the Custom Widget Slot store.

pub mod config;
pub mod pinyin_util;
pub mod search;
pub mod text_input;
pub mod usage;
pub mod widgets;

pub use config::{AppConfig, ThemeMode};
pub use search::{SearchEngine, SearchOutput, strip_trigger_prefix};
pub use text_input::{DisplaySegments, TextInputState};
pub use usage::UsageStore;
pub use widgets::WidgetStore;
