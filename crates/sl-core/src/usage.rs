//! Recent usage tracking and local JSON persistence.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub launch_count: u32,
    pub last_used_unix: u64,
}

/// Tracks application launch frequency and recency for ranking "最近使用" and search results.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageStore {
    records: HashMap<String, UsageRecord>,
}

impl UsageStore {
    pub fn default_path() -> PathBuf {
        AppConfig::default_data_dir().join("usage.json")
    }

    pub fn load_or_default(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }

    /// Record a launch of `item_id` using the current wall-clock timestamp.
    pub fn record_launch(&mut self, item_id: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.record_launch_at(item_id, now);
    }

    /// Deterministic variant for tests.
    pub fn record_launch_at(&mut self, item_id: &str, unix_secs: u64) {
        let entry = self.records.entry(item_id.to_string()).or_default();
        entry.launch_count = entry.launch_count.saturating_add(1);
        entry.last_used_unix = entry.last_used_unix.max(unix_secs);
    }

    pub fn get(&self, item_id: &str) -> Option<&UsageRecord> {
        self.records.get(item_id)
    }

    /// Compute a frequency/recency boost added to fuzzy search scores.
    pub fn score_boost(&self, item_id: &str) -> u32 {
        self.records
            .get(item_id)
            .map(|r| r.launch_count.min(50) * 12)
            .unwrap_or(0)
    }

    /// Sort key where larger tuples represent more recently / frequently used items.
    pub fn recency_rank(&self, item_id: &str) -> (u64, u32) {
        self.records
            .get(item_id)
            .map(|r| (r.last_used_unix, r.launch_count))
            .unwrap_or((0, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_launch_count_and_recency_order() {
        let mut store = UsageStore::default();
        store.record_launch_at("app.a", 100);
        store.record_launch_at("app.b", 200);
        store.record_launch_at("app.a", 150);

        assert_eq!(store.get("app.a").unwrap().launch_count, 2);
        assert_eq!(store.get("app.a").unwrap().last_used_unix, 150);
        assert!(store.recency_rank("app.b") > store.recency_rank("app.a"));
        assert!(store.score_boost("app.a") > store.score_boost("app.b"));
    }
}
