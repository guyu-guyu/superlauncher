//! Pinyin-aware fuzzy search engine powered by `nucleo-matcher`.
//!
//! Strictly searches only in-memory applications and built-in commands during
//! main panel typing — never triggers disk/file scanning. File search is exposed
//! strictly as a secondary recommendation item (`FileSearchTrigger`).

use std::collections::HashMap;
use std::path::PathBuf;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use sl_protocol::{AppEntry, SearchAction, SearchItem, SearchItemKind};

use crate::pinyin_util::{accent_color_for_name, badge_text_for_name, extract_pinyin};
use crate::usage::UsageStore;

/// Structured search result split into primary matches and secondary recommendations.
#[derive(Debug, Clone, Default)]
pub struct SearchOutput {
    /// Primary matched apps/commands (or recent apps when query is empty).
    pub primary: Vec<SearchItem>,
    /// Secondary recommendations shown in the "匹配推荐" section when typing
    /// (always includes the "文件搜索" secondary trigger).
    pub recommendations: Vec<SearchItem>,
    /// Total count of indexed apps (used for "展开 (N)" label in empty state).
    pub total_apps: usize,
}

/// In-memory application & command search engine.
pub struct SearchEngine {
    apps: Vec<AppEntry>,
}

impl SearchEngine {
    /// Build a search engine from discovered [`AppEntry`] items, precomputing
    /// pinyin full strings and initials once up front.
    pub fn new(mut apps: Vec<AppEntry>) -> Self {
        for app in &mut apps {
            if app.pinyin_full.is_empty() && app.pinyin_initials.is_empty() {
                let (full, initials) = extract_pinyin(&app.name);
                app.pinyin_full = full;
                app.pinyin_initials = initials;
            }
        }
        Self { apps }
    }

    pub fn app_count(&self) -> usize {
        self.apps.len()
    }

    /// Update cached icon paths discovered asynchronously in the background.
    pub fn update_icon_paths(&mut self, updates: &[(String, PathBuf)]) -> bool {
        if updates.is_empty() {
            return false;
        }
        let map: HashMap<&str, &PathBuf> = updates
            .iter()
            .map(|(id, path)| (id.as_str(), path))
            .collect();
        let mut changed = false;
        for app in &mut self.apps {
            if let Some(path) = map.get(app.id.as_str()) {
                if app.icon_path.as_ref() != Some(*path) {
                    app.icon_path = Some((*path).clone());
                    changed = true;
                }
            }
        }
        changed
    }

    /// Execute a query against the in-memory app & command index using default prefixes
    /// (`>` for shell, `@` for file search).
    pub fn search(&self, raw_query: &str, usage: &UsageStore) -> SearchOutput {
        self.search_with_prefixes(raw_query, usage, ">", "@")
    }

    /// Execute a query against the in-memory app & command index with configurable
    /// trigger prefixes for quick shell mode and file search mode.
    ///
    /// - Empty query -> returns all apps sorted by recent usage (most recent first).
    /// - Non-empty query -> checks configured `shell_prefix` / `file_search_prefix` first,
    ///   then fuzzy-matches app name, full pinyin, pinyin initials, keywords, and symmetric
    ///   built-in entries ("文件搜索" / "快捷命令"), plus populates the "匹配推荐" strip
    ///   with both "文件搜索" and "快捷命令".
    pub fn search_with_prefixes(
        &self,
        raw_query: &str,
        usage: &UsageStore,
        shell_prefix: &str,
        file_search_prefix: &str,
    ) -> SearchOutput {
        let query = raw_query.trim();
        let total_apps = self.apps.len();

        if query.is_empty() {
            let mut ranked: Vec<&AppEntry> = self.apps.iter().collect();
            ranked.sort_by(|a, b| {
                usage
                    .recency_rank(&b.id)
                    .cmp(&usage.recency_rank(&a.id))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });

            let primary = ranked
                .into_iter()
                .map(|app| app_to_search_item(app, 0))
                .collect();

            return SearchOutput {
                primary,
                recommendations: Vec::new(),
                total_apps,
            };
        }

        // Configurable shell prefix routes directly to shell command mode
        if !shell_prefix.is_empty() {
            if let Some(cmd) = strip_trigger_prefix(raw_query.trim_start(), shell_prefix) {
                let trimmed_cmd = cmd.trim();
                let shell_item = SearchItem {
                    id: "builtin.shell_command".into(),
                    title: if trimmed_cmd.is_empty() {
                        "快捷命令".into()
                    } else {
                        format!("执行: {trimmed_cmd}")
                    },
                    subtitle: Some("原地切换快捷命令模式 · Enter 立即执行".into()),
                    kind: SearchItemKind::ShellCommand,
                    score: 10_000,
                    icon_path: None,
                    badge_text: ">_".into(),
                    accent_color: 0x06B6D4,
                    action: SearchAction::EnterShellMode {
                        initial_query: trimmed_cmd.to_string(),
                    },
                };
                return SearchOutput {
                    primary: vec![shell_item],
                    recommendations: vec![file_search_trigger_item(trimmed_cmd)],
                    total_apps,
                };
            }
        }

        // Configurable file search prefix routes directly to file search mode
        if !file_search_prefix.is_empty() {
            if let Some(rest) = strip_trigger_prefix(raw_query.trim_start(), file_search_prefix) {
                let trimmed_rest = rest.trim();
                let mut item = file_search_trigger_item(trimmed_rest);
                item.score = 10_000;
                item.subtitle = Some(if trimmed_rest.is_empty() {
                    "原地切换全盘文件搜索".into()
                } else {
                    format!("全盘搜索 “{trimmed_rest}”")
                });
                return SearchOutput {
                    primary: vec![item],
                    recommendations: vec![shell_trigger_item("")],
                    total_apps,
                };
            }
        }

        let mut matcher = Matcher::new(Config::DEFAULT);
        let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
        let mut buf = Vec::new();
        let query_lower = query.to_lowercase();

        let mut scored: Vec<(u32, SearchItem)> = Vec::new();
        for app in &self.apps {
            let mut best: Option<u32> = None;

            let candidates = [
                (app.name.as_str(), 120u32),
                (app.pinyin_full.as_str(), 90u32),
                (app.pinyin_initials.as_str(), 100u32),
            ];

            for (field, bonus) in candidates {
                if field.is_empty() {
                    continue;
                }
                if let Some(s) = pattern.score(Utf32Str::new(field, &mut buf), &mut matcher) {
                    let mut total = s.saturating_add(bonus);
                    if field.to_lowercase().starts_with(&query_lower) {
                        total = total.saturating_add(80);
                    }
                    if field.eq_ignore_ascii_case(query) {
                        total = total.saturating_add(150);
                    }
                    best = Some(best.map_or(total, |prev| prev.max(total)));
                }
            }

            for kw in &app.keywords {
                if let Some(s) = pattern.score(Utf32Str::new(kw.as_str(), &mut buf), &mut matcher) {
                    let total = s.saturating_add(60);
                    best = Some(best.map_or(total, |prev| prev.max(total)));
                }
            }

            if let Some(base_score) = best {
                let final_score = base_score.saturating_add(usage.score_boost(&app.id));
                scored.push((final_score, app_to_search_item(app, final_score)));
            }
        }

        // Match symmetric built-in entries ("文件搜索" & "快捷命令") by name, pinyin, or keywords
        for builtin in [
            (
                file_search_trigger_item(""),
                &[
                    "文件搜索",
                    "wenjiansousuo",
                    "wjss",
                    "wj",
                    "file",
                    "files",
                    "search",
                    "find",
                    "lumen",
                    "arke",
                ][..],
            ),
            (
                shell_trigger_item(""),
                &[
                    "快捷命令",
                    "kuaijiemingling",
                    "kjml",
                    "mingling",
                    "ml",
                    "shell",
                    "cmd",
                    "command",
                    "powershell",
                    "terminal",
                ][..],
            ),
        ] {
            let (mut item, aliases) = builtin;
            let mut best: Option<u32> = None;
            for (idx, alias) in aliases.iter().enumerate() {
                if let Some(s) = pattern.score(Utf32Str::new(alias, &mut buf), &mut matcher) {
                    let bonus = if idx == 0 { 120u32 } else { 95u32 };
                    let mut total = s.saturating_add(bonus);
                    if alias.to_lowercase().starts_with(&query_lower) {
                        total = total.saturating_add(80);
                    }
                    if alias.eq_ignore_ascii_case(query) {
                        total = total.saturating_add(160);
                    }
                    best = Some(best.map_or(total, |prev| prev.max(total)));
                }
            }
            if let Some(score) = best {
                item.score = score;
                scored.push((score, item));
            }
        }

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.title.to_lowercase().cmp(&b.1.title.to_lowercase()))
        });

        let primary: Vec<SearchItem> = scored.into_iter().take(16).map(|(_, item)| item).collect();

        // Always provide symmetric "文件搜索" and "快捷命令" triggers in "匹配推荐"
        let recommendations = vec![
            file_search_trigger_item(query),
            shell_trigger_item(""),
        ];

        SearchOutput {
            primary,
            recommendations,
            total_apps,
        }
    }
}

fn app_to_search_item(app: &AppEntry, score: u32) -> SearchItem {
    SearchItem {
        id: app.id.clone(),
        title: app.name.clone(),
        subtitle: Some(app.target_path.to_string_lossy().into_owned()),
        kind: SearchItemKind::App,
        score,
        icon_path: app.icon_path.clone(),
        badge_text: badge_text_for_name(&app.name),
        accent_color: accent_color_for_name(&app.name),
        action: SearchAction::LaunchApp {
            app_id: app.id.clone(),
            target_path: app.target_path.clone(),
            arguments: app.arguments.clone(),
            working_dir: app.working_dir.clone(),
            shortcut_path: app.shortcut_path.clone(),
        },
    }
}

fn file_search_trigger_item(query: &str) -> SearchItem {
    SearchItem {
        id: "builtin.file_search".into(),
        title: "文件搜索".into(),
        subtitle: Some(if query.is_empty() {
            "全盘极速文件检索与离线预览".into()
        } else {
            format!("在全盘中搜索 “{query}”")
        }),
        kind: SearchItemKind::FileSearchTrigger,
        score: 0,
        icon_path: None,
        badge_text: "搜".into(),
        accent_color: 0x4F8CFF,
        action: SearchAction::OpenFileSearch {
            query: query.to_string(),
        },
    }
}

fn shell_trigger_item(initial_query: &str) -> SearchItem {
    SearchItem {
        id: "builtin.shell_trigger".into(),
        title: "快捷命令".into(),
        subtitle: Some("原地切换 Shell 命令执行模式".into()),
        kind: SearchItemKind::ShellTrigger,
        score: 0,
        icon_path: None,
        badge_text: ">_".into(),
        accent_color: 0x06B6D4,
        action: SearchAction::EnterShellMode {
            initial_query: initial_query.to_string(),
        },
    }
}

/// Normalize Chinese / full-width punctuation symbols to their ASCII equivalents
/// so trigger prefixes like `>`, `:`, `$`, `@`, `/` work seamlessly even when a
/// Chinese IME is active (e.g. `》` -> `>`, `：` -> `:`, `￥` -> `$`, `、` -> `/`).
pub fn normalize_prefix_symbol(ch: char) -> char {
    match ch {
        '》' | '＞' => '>',
        '《' | '＜' => '<',
        '：' => ':',
        '；' => ';',
        '￥' | '＄' => '$',
        '＠' => '@',
        '＃' => '#',
        '！' => '!',
        '？' => '?',
        '、' | '／' => '/',
        '。' | '．' => '.',
        '，' => ',',
        '（' => '(',
        '）' => ')',
        '【' => '[',
        '】' => ']',
        '·' => '`',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32((ch as u32) - 0xFEE0).unwrap_or(ch),
        _ => ch,
    }
}

/// Strip `prefix` from the start of `input`, ignoring Chinese/English symbol
/// width differences (e.g. `》dir` matches `>` and returns `"dir"`).
pub fn strip_trigger_prefix<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        return None;
    }
    let mut in_chars = input.char_indices();
    let mut matched_end = 0usize;
    for p_ch in prefix.chars() {
        let (byte_idx, i_ch) = in_chars.next()?;
        if normalize_prefix_symbol(i_ch) != normalize_prefix_symbol(p_ch) {
            return None;
        }
        matched_end = byte_idx + i_ch.len_utf8();
    }
    Some(&input[matched_end..])
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn sample_app(name: &str, exe: &str) -> AppEntry {
        AppEntry {
            id: format!("app.{}", name.to_lowercase()),
            name: name.into(),
            target_path: PathBuf::from(exe),
            arguments: None,
            working_dir: None,
            shortcut_path: None,
            icon_path: None,
            pinyin_full: String::new(),
            pinyin_initials: String::new(),
            keywords: vec![],
        }
    }

    #[test]
    fn matches_chinese_by_full_pinyin_and_initials() {
        let engine = SearchEngine::new(vec![
            sample_app("微信", "C:\\WeChat\\WeChat.exe"),
            sample_app("网易云音乐", "C:\\CloudMusic\\cloudmusic.exe"),
            sample_app("Visual Studio Code", "C:\\VSCode\\Code.exe"),
        ]);
        let usage = UsageStore::default();

        let by_initial = engine.search("wx", &usage);
        assert_eq!(by_initial.primary.first().map(|i| i.title.as_str()), Some("微信"));
        assert_eq!(by_initial.recommendations.len(), 2);
        assert_eq!(
            by_initial.recommendations[0].kind,
            SearchItemKind::FileSearchTrigger
        );
        assert_eq!(
            by_initial.recommendations[1].kind,
            SearchItemKind::ShellTrigger
        );

        let by_full = engine.search("wangyi", &usage);
        assert_eq!(
            by_full.primary.first().map(|i| i.title.as_str()),
            Some("网易云音乐")
        );

        let by_english = engine.search("vsc", &usage);
        assert_eq!(
            by_english.primary.first().map(|i| i.title.as_str()),
            Some("Visual Studio Code")
        );
    }

    #[test]
    fn empty_query_sorts_by_recent_usage() {
        let engine = SearchEngine::new(vec![
            sample_app("Alpha", "C:\\Alpha.exe"),
            sample_app("Beta", "C:\\Beta.exe"),
            sample_app("Gamma", "C:\\Gamma.exe"),
        ]);
        let mut usage = UsageStore::default();
        usage.record_launch_at("app.gamma", 500);
        usage.record_launch_at("app.beta", 900);

        let out = engine.search("", &usage);
        let names: Vec<&str> = out.primary.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(names, vec!["Beta", "Gamma", "Alpha"]);
        assert!(out.recommendations.is_empty());
    }

    #[test]
    fn matches_zhongduan_by_zd_and_full_pinyin() {
        let engine = SearchEngine::new(vec![
            sample_app("终端", "shell:AppsFolder\\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            sample_app("计算器", "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            sample_app("Visual Studio Code", "C:\\VSCode\\Code.exe"),
        ]);
        let usage = UsageStore::default();

        let by_initials = engine.search("zd", &usage);
        assert_eq!(
            by_initials.primary.first().map(|i| i.title.as_str()),
            Some("终端")
        );

        let by_full = engine.search("zhongduan", &usage);
        assert_eq!(
            by_full.primary.first().map(|i| i.title.as_str()),
            Some("终端")
        );

        let by_calc = engine.search("jsq", &usage);
        assert_eq!(
            by_calc.primary.first().map(|i| i.title.as_str()),
            Some("计算器")
        );
    }

    #[test]
    fn shell_prefix_routes_to_shell_command_item() {
        let engine = SearchEngine::new(vec![sample_app("Chrome", "C:\\chrome.exe")]);
        let usage = UsageStore::default();
        let out = engine.search("> cargo test", &usage);
        assert_eq!(out.primary.len(), 1);
        assert_eq!(out.primary[0].kind, SearchItemKind::ShellCommand);
        assert_eq!(
            out.primary[0].action,
            SearchAction::EnterShellMode {
                initial_query: "cargo test".into()
            }
        );
    }

    #[test]
    fn custom_prefixes_route_to_shell_and_file_search() {
        let engine = SearchEngine::new(vec![sample_app("Chrome", "C:\\chrome.exe")]);
        let usage = UsageStore::default();

        // Custom `:` shell prefix and `@` file search prefix
        let shell_out = engine.search_with_prefixes(": git status", &usage, ":", "@");
        assert_eq!(shell_out.primary.len(), 1);
        assert_eq!(shell_out.primary[0].kind, SearchItemKind::ShellCommand);
        assert_eq!(
            shell_out.primary[0].action,
            SearchAction::EnterShellMode {
                initial_query: "git status".into()
            }
        );

        let file_out = engine.search_with_prefixes("@ 预算 ext:xlsx", &usage, ":", "@");
        assert_eq!(file_out.primary.len(), 1);
        assert_eq!(file_out.primary[0].kind, SearchItemKind::FileSearchTrigger);
        assert_eq!(
            file_out.primary[0].action,
            SearchAction::OpenFileSearch {
                query: "预算 ext:xlsx".into()
            }
        );

        // Disabled prefix (empty string) should not trigger
        let disabled = engine.search_with_prefixes("@chrome", &usage, "", "");
        assert!(
            disabled
                .primary
                .iter()
                .all(|i| i.kind != SearchItemKind::FileSearchTrigger)
        );
    }

    #[test]
    fn symmetric_builtin_icons_searchable_by_pinyin_and_keywords() {
        let engine = SearchEngine::new(vec![sample_app("Chrome", "C:\\chrome.exe")]);
        let usage = UsageStore::default();

        for kw in ["ml", "mingling", "shell", "cmd"] {
            let out = engine.search(kw, &usage);
            assert!(
                out.primary.iter().any(|i| i.kind == SearchItemKind::ShellTrigger),
                "expected 快捷命令 to match '{kw}'"
            );
        }

        for kw in ["wj", "file", "lumen"] {
            let out = engine.search(kw, &usage);
            assert!(
                out.primary
                    .iter()
                    .any(|i| i.kind == SearchItemKind::FileSearchTrigger),
                "expected 文件搜索 to match '{kw}'"
            );
        }
    }

    #[test]
    fn strip_trigger_prefix_ignores_chinese_english_symbol_differences() {
        assert_eq!(strip_trigger_prefix("》dir", ">"), Some("dir"));
        assert_eq!(strip_trigger_prefix("＞dir", ">"), Some("dir"));
        assert_eq!(strip_trigger_prefix("：ping", ":"), Some("ping"));
        assert_eq!(strip_trigger_prefix("￥ls", "$"), Some("ls"));
        assert_eq!(strip_trigger_prefix("＠预算", "@"), Some("预算"));
        assert_eq!(strip_trigger_prefix("、预算", "/"), Some("预算"));
        assert_eq!(strip_trigger_prefix("》", ">"), Some(""));
        assert_eq!(strip_trigger_prefix("hello", ">"), None);
    }
}
