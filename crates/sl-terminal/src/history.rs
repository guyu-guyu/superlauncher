//! Persistent recent `>` shell command history (`%AppData%\SuperLauncher\shell_history.json`)
//! retaining the latest 20 commands along with their captured plain-text outputs,
//! exit codes, completion timestamps, and unread/viewed status.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::shell::ShellKind;

/// Maximum number of recent commands (and their captured outputs) persisted.
pub const MAX_HISTORY_ENTRIES: usize = 20;
/// Maximum stored plain-text output size per command (48 KiB).
pub const MAX_OUTPUT_BYTES: usize = 48 * 1024;
/// Default unread display window in the Custom Widget Slot (5 minutes).
pub const UNREAD_COMPLETED_WINDOW_SECS: u64 = 300;

static HISTORY_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_history_id(now_unix: u64) -> String {
    let seq = HISTORY_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("hist-{now_unix}-{seq}")
}

/// A single recently executed `>` shell command and its captured result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellHistoryEntry {
    #[serde(default)]
    pub id: String,
    pub command: String,
    pub shell: ShellKind,
    pub working_dir: Option<String>,
    pub last_used_unix: u64,
    pub last_duration_ms: Option<u64>,
    pub run_count: u32,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub finished_at_epoch_secs: Option<u64>,
    #[serde(default)]
    pub output_text: Option<String>,
    #[serde(default)]
    pub output_summary: Option<String>,
    #[serde(default)]
    pub output_viewed: bool,
}

impl ShellHistoryEntry {
    /// Returns `true` when this entry has a captured execution result to inspect.
    pub fn has_output(&self) -> bool {
        self.finished_at_epoch_secs.is_some()
            || self
                .output_text
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
    }
}

/// Persisted list of up to 20 recently executed shell commands (most recent first).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ShellHistoryStore {
    entries: Vec<ShellHistoryEntry>,
}

impl ShellHistoryStore {
    /// Default persistence path: `%AppData%\SuperLauncher\shell_history.json`.
    pub fn default_path() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(|base| {
                PathBuf::from(base)
                    .join("SuperLauncher")
                    .join("shell_history.json")
            })
            .or_else(|| {
                ProjectDirs::from("", "", "SuperLauncher")
                    .map(|d| d.config_dir().join("shell_history.json"))
            })
            .unwrap_or_else(|| PathBuf::from(".superlauncher/shell_history.json"))
    }

    pub fn load_or_default(path: &Path) -> Self {
        let mut store: Self = match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        };
        // Backfill missing IDs for older shell_history.json files
        for entry in &mut store.entries {
            if entry.id.is_empty() {
                entry.id = next_history_id(entry.last_used_unix);
            }
        }
        store.entries.truncate(MAX_HISTORY_ENTRIES);
        store
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }

    /// Record a newly launched shell command, deduplicating and moving it to the top.
    /// Returns the entry's stable ID.
    pub fn record(&mut self, command: &str, shell: ShellKind, working_dir: Option<String>) -> String {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let now = now_unix_secs();

        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.command == trimmed && e.shell == shell)
        {
            let mut existing = self.entries.remove(pos);
            let new_id = next_history_id(now);
            existing.id = new_id.clone();
            existing.last_used_unix = now;
            existing.run_count = existing.run_count.saturating_add(1);
            if working_dir.is_some() {
                existing.working_dir = working_dir;
            }
            self.entries.insert(0, existing);
            new_id
        } else {
            let new_id = next_history_id(now);
            self.entries.insert(
                0,
                ShellHistoryEntry {
                    id: new_id.clone(),
                    command: trimmed.to_string(),
                    shell,
                    working_dir,
                    last_used_unix: now,
                    last_duration_ms: None,
                    run_count: 1,
                    exit_code: None,
                    finished_at_epoch_secs: None,
                    output_text: None,
                    output_summary: None,
                    output_viewed: false,
                },
            );
            if self.entries.len() > MAX_HISTORY_ENTRIES {
                self.entries.truncate(MAX_HISTORY_ENTRIES);
            }
            new_id
        }
    }

    /// Record the final execution result (exit code, duration, plain-text output, summary)
    /// for a finished command, marking `output_viewed = false`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_completion(
        &mut self,
        command: &str,
        shell: ShellKind,
        exit_code: i32,
        duration_ms: u64,
        output_text: String,
        output_summary: String,
        finished_at_epoch_secs: u64,
    ) -> Option<String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return None;
        }
        let capped_output = cap_output_bytes(&output_text, MAX_OUTPUT_BYTES);
        let summary = if output_summary.trim().is_empty() {
            capped_output
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_string()
        } else {
            output_summary.trim().to_string()
        };

        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.command == trimmed && e.shell == shell)
        {
            let mut entry = self.entries.remove(pos);
            if entry.id.is_empty() {
                entry.id = next_history_id(finished_at_epoch_secs);
            }
            entry.last_duration_ms = Some(duration_ms);
            entry.exit_code = Some(exit_code);
            entry.finished_at_epoch_secs = Some(finished_at_epoch_secs);
            entry.output_text = Some(capped_output);
            entry.output_summary = Some(summary);
            entry.output_viewed = false;
            let id = entry.id.clone();
            self.entries.insert(0, entry);
            self.entries.truncate(MAX_HISTORY_ENTRIES);
            Some(id)
        } else {
            let id = next_history_id(finished_at_epoch_secs);
            self.entries.insert(
                0,
                ShellHistoryEntry {
                    id: id.clone(),
                    command: trimmed.to_string(),
                    shell,
                    working_dir: None,
                    last_used_unix: finished_at_epoch_secs,
                    last_duration_ms: Some(duration_ms),
                    run_count: 1,
                    exit_code: Some(exit_code),
                    finished_at_epoch_secs: Some(finished_at_epoch_secs),
                    output_text: Some(capped_output),
                    output_summary: Some(summary),
                    output_viewed: false,
                },
            );
            self.entries.truncate(MAX_HISTORY_ENTRIES);
            Some(id)
        }
    }

    /// Mark an entry's output as viewed so it won't auto-appear in the Custom Widget Slot
    /// the next time the launcher panel is opened.
    pub fn mark_output_viewed(&mut self, entry_id: &str) -> bool {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == entry_id) {
            if !entry.output_viewed {
                entry.output_viewed = true;
                return true;
            }
        }
        false
    }

    /// Lookup a history entry by its unique ID.
    pub fn get_by_id(&self, entry_id: &str) -> Option<ShellHistoryEntry> {
        self.entries.iter().find(|e| e.id == entry_id).cloned()
    }

    /// Return commands finished within `window_secs` (e.g. 300s = 5 min) whose output
    /// has NOT yet been viewed (`output_viewed == false`).
    pub fn recent_unread_completed(
        &self,
        now_unix: u64,
        window_secs: u64,
    ) -> Vec<ShellHistoryEntry> {
        self.entries
            .iter()
            .filter(|e| {
                !e.output_viewed
                    && e.finished_at_epoch_secs
                        .is_some_and(|done| now_unix.saturating_sub(done) <= window_secs)
            })
            .cloned()
            .collect()
    }

    /// Return recent commands optionally filtered by case-insensitive substring.
    pub fn recent(&self, filter: &str, limit: usize) -> Vec<ShellHistoryEntry> {
        let q = filter.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|e| q.is_empty() || e.command.to_ascii_lowercase().contains(&q))
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn cap_output_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let suffix = "\n… (输出过长，已截断)";
    let budget = max_bytes.saturating_sub(suffix.len());
    let mut end = budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str(suffix);
    out
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format a human-readable relative time label (e.g. `"刚刚"`, `"5 分钟前"`, `"2 小时前"`, `"昨天"`).
pub fn format_relative_time(last_used_unix: u64) -> String {
    let now = now_unix_secs();
    let delta = now.saturating_sub(last_used_unix);
    if delta < 60 {
        "刚刚".into()
    } else if delta < 3600 {
        format!("{} 分钟前", delta / 60)
    } else if delta < 86_400 {
        format!("{} 小时前", delta / 3600)
    } else if delta < 172_800 {
        "昨天".into()
    } else {
        format!("{} 天前", delta / 86_400)
    }
}

/// Format a duration in milliseconds compactly (e.g. `"0.4s"`, `"14s"`, `"01:24"`).
pub fn format_duration_compact(duration_ms: u64) -> String {
    if duration_ms < 10_000 {
        format!("{:.1}s", duration_ms as f64 / 1000.0)
    } else {
        let secs = duration_ms / 1000;
        if secs < 60 {
            format!("00:{secs:02}")
        } else {
            format!("{:02}:{:02}", secs / 60, secs % 60)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_and_filters_history() {
        let mut store = ShellHistoryStore::default();
        store.record("git status -sb", ShellKind::PowerShell, None);
        store.record("ipconfig /flushdns", ShellKind::PowerShell, None);
        store.record(
            "cargo build --release",
            ShellKind::PowerShell,
            Some("f:\\Projects\\superlauncher".into()),
        );
        store.record("git status -sb", ShellKind::PowerShell, None);

        let all = store.recent("", 10);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].command, "git status -sb");
        assert_eq!(all[0].run_count, 2);

        let filtered = store.recent("cargo", 10);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].command, "cargo build --release");
    }

    #[test]
    fn retains_only_latest_20_outputs_and_persists_roundtrip() {
        let mut store = ShellHistoryStore::default();
        let big_output = "a".repeat(MAX_OUTPUT_BYTES + 2048);

        for i in 1..=25 {
            let cmd = format!("cmd-{i}");
            store.record(&cmd, ShellKind::PowerShell, None);
            store.record_completion(
                &cmd,
                ShellKind::PowerShell,
                0,
                120 * i,
                if i == 25 {
                    big_output.clone()
                } else {
                    format!("output-{i}")
                },
                format!("summary-{i}"),
                1_000 + i,
            );
        }

        assert_eq!(store.len(), MAX_HISTORY_ENTRIES);
        let recent = store.recent("", 30);
        assert_eq!(recent.len(), 20);
        assert_eq!(recent[0].command, "cmd-25");
        assert_eq!(recent[19].command, "cmd-6");

        // Verify huge output was truncated within budget
        let newest_output = recent[0].output_text.as_deref().unwrap_or("");
        assert!(newest_output.len() <= MAX_OUTPUT_BYTES);
        assert!(newest_output.contains("已截断"));

        // Verify JSON persistence roundtrip
        let tmp = std::env::temp_dir().join(format!(
            "sl-history-20-test-{}.json",
            std::process::id()
        ));
        store.save(&tmp).expect("save history");
        let loaded = ShellHistoryStore::load_or_default(&tmp);
        assert_eq!(loaded.len(), 20);
        assert_eq!(loaded.recent("", 1)[0].command, "cmd-25");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn filters_5min_unread_completed_and_hides_after_marking_viewed() {
        let mut store = ShellHistoryStore::default();
        let now = 10_000u64;

        // Completed 60s ago -> unread, within 5 minutes -> should appear
        store.record("scoop status", ShellKind::PowerShell, None);
        let id_recent = store
            .record_completion(
                "scoop status",
                ShellKind::PowerShell,
                0,
                8400,
                "Everything is ok!".into(),
                "Everything is ok!".into(),
                now - 60,
            )
            .expect("id_recent");

        // Completed 400s ago -> older than 5 minutes -> should NOT appear
        store.record("old cmd", ShellKind::PowerShell, None);
        store.record_completion(
            "old cmd",
            ShellKind::PowerShell,
            0,
            500,
            "done".into(),
            "done".into(),
            now - 400,
        );

        let unread = store.recent_unread_completed(now, UNREAD_COMPLETED_WINDOW_SECS);
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].id, id_recent);
        assert_eq!(unread[0].command, "scoop status");

        // Mark viewed -> no longer appears in unread default list, but stays in recent 20
        assert!(store.mark_output_viewed(&id_recent));
        let unread_after = store.recent_unread_completed(now, UNREAD_COMPLETED_WINDOW_SECS);
        assert!(unread_after.is_empty());

        let still_in_history = store.get_by_id(&id_recent).expect("still persisted");
        assert!(still_in_history.output_viewed);
        assert_eq!(
            still_in_history.output_text.as_deref(),
            Some("Everything is ok!")
        );
    }
}
