//! Ultra-fast parallel SIMD Everything-style query engine with generation cancellation.
//!
//! Architecture (Arke / Everything inspired):
//! - **Phase 1 (Zero-allocation SIMD `memchr::memmem`)**: Partitions `arena.nodes()`
//!   across CPU cores via `std::thread::scope`, checks cancellation every 4096 nodes,
//!   matches pre-lowercased bytes via AVX2/SSE2 SIMD `Finder`, and maintains a bounded
//!   per-thread Top-K buffer (never allocates `String`s or sorts millions of items).
//! - **Phase 2 (On-demand CJK Pinyin fallback)**: Only runs when ASCII keywords yield
//!   fewer than `limit / 2` Phase 1 hits, and ONLY scans nodes marked `has_non_ascii()`
//!   (skipping 90%+ pure-ASCII files).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memchr::memmem::Finder;
use pinyin::ToPinyin;

use crate::arena::{ArenaIndex, FileKind, FileNode};

/// Cooperative cancellation token backed by a monotonically increasing generation counter.
#[derive(Clone, Copy)]
pub struct SearchCancel<'a> {
    counter: &'a AtomicU64,
    expected: u64,
}

impl<'a> SearchCancel<'a> {
    #[inline]
    pub fn new(counter: &'a AtomicU64, expected: u64) -> Self {
        Self { counter, expected }
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.counter.load(Ordering::Relaxed) != self.expected
    }
}

/// Entry type filter (`file:` or `folder:`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryTypeFilter {
    Any,
    FilesOnly,
    FoldersOnly,
}

/// Comparison operator for `size:` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeFilter {
    Gt(u64),
    Ge(u64),
    Lt(u64),
    Le(u64),
    Eq(u64),
}

impl SizeFilter {
    #[inline]
    pub fn matches(&self, size: u64) -> bool {
        match *self {
            Self::Gt(v) => size > v,
            Self::Ge(v) => size >= v,
            Self::Lt(v) => size < v,
            Self::Le(v) => size <= v,
            Self::Eq(v) => size == v,
        }
    }
}

/// Date-modified filter (`dm:today`, `dm:week`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateModifiedFilter {
    Today,
    Yesterday,
    Week,
    Month,
    Year,
}

impl DateModifiedFilter {
    pub fn min_timestamp_secs(self, now_secs: u64) -> u64 {
        let day = 86_400u64;
        match self {
            Self::Today => now_secs.saturating_sub(day),
            Self::Yesterday => now_secs.saturating_sub(2 * day),
            Self::Week => now_secs.saturating_sub(7 * day),
            Self::Month => now_secs.saturating_sub(30 * day),
            Self::Year => now_secs.saturating_sub(365 * day),
        }
    }
}

/// Parsed Everything-style query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFileQuery {
    pub extensions: Vec<String>,
    pub entry_type: EntryTypeFilter,
    pub size_filters: Vec<SizeFilter>,
    pub date_modified: Option<DateModifiedFilter>,
    pub keywords: Vec<String>,
}

impl ParsedFileQuery {
    pub fn parse(raw: &str) -> Self {
        let mut extensions = Vec::new();
        let mut entry_type = EntryTypeFilter::Any;
        let mut size_filters = Vec::new();
        let mut date_modified = None;
        let mut keywords = Vec::new();

        for token in raw.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if lower == "file:" {
                entry_type = EntryTypeFilter::FilesOnly;
                continue;
            }
            if lower == "folder:" || lower == "dir:" {
                entry_type = EntryTypeFilter::FoldersOnly;
                continue;
            }
            if let Some(exts) = lower.strip_prefix("ext:") {
                for ext in exts.split([';', ',']) {
                    let clean = ext.trim().trim_start_matches('.');
                    if !clean.is_empty() {
                        extensions.push(clean.to_string());
                    }
                }
                continue;
            }
            if let Some(size_expr) = lower.strip_prefix("size:") {
                if let Some(sf) = parse_size_filter(size_expr) {
                    size_filters.push(sf);
                    continue;
                }
            }
            if let Some(dm_expr) = lower.strip_prefix("dm:") {
                if let Some(dm) = parse_dm_filter(dm_expr) {
                    date_modified = Some(dm);
                    continue;
                }
            }
            keywords.push(token.to_string());
        }

        Self {
            extensions,
            entry_type,
            size_filters,
            date_modified,
            keywords,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty()
            && self.entry_type == EntryTypeFilter::Any
            && self.size_filters.is_empty()
            && self.date_modified.is_none()
            && self.keywords.is_empty()
    }
}

fn parse_dm_filter(expr: &str) -> Option<DateModifiedFilter> {
    match expr.trim() {
        "today" | "1d" => Some(DateModifiedFilter::Today),
        "yesterday" | "2d" => Some(DateModifiedFilter::Yesterday),
        "week" | "thisweek" | "7d" => Some(DateModifiedFilter::Week),
        "month" | "thismonth" | "30d" => Some(DateModifiedFilter::Month),
        "year" | "thisyear" | "365d" => Some(DateModifiedFilter::Year),
        _ => None,
    }
}

fn parse_size_filter(expr: &str) -> Option<SizeFilter> {
    let expr = expr.trim();
    if let Some(rest) = expr.strip_prefix(">=") {
        return parse_byte_size(rest).map(SizeFilter::Ge);
    }
    if let Some(rest) = expr.strip_prefix("<=") {
        return parse_byte_size(rest).map(SizeFilter::Le);
    }
    if let Some(rest) = expr.strip_prefix('>') {
        return parse_byte_size(rest).map(SizeFilter::Gt);
    }
    if let Some(rest) = expr.strip_prefix('<') {
        return parse_byte_size(rest).map(SizeFilter::Lt);
    }
    parse_byte_size(expr).map(SizeFilter::Eq)
}

fn parse_byte_size(raw: &str) -> Option<u64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let (num_str, mult): (&str, u64) = if let Some(n) = s.strip_suffix("gb") {
        (n, 1024 * 1024 * 1024)
    } else if let Some(n) = s.strip_suffix('g') {
        (n, 1024 * 1024 * 1024)
    } else if let Some(n) = s.strip_suffix("mb") {
        (n, 1024 * 1024)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 1024 * 1024)
    } else if let Some(n) = s.strip_suffix("kb") {
        (n, 1024)
    } else if let Some(n) = s.strip_suffix('k') {
        (n, 1024)
    } else if let Some(n) = s.strip_suffix('b') {
        (n, 1)
    } else {
        (s.as_str(), 1)
    };
    let val: f64 = num_str.trim().parse().ok()?;
    if val < 0.0 {
        return None;
    }
    Some((val * mult as f64) as u64)
}

/// A single search hit returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSearchResult {
    pub node_id: u32,
    pub name: String,
    pub parent_dir: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub kind: FileKind,
    pub size: u64,
    pub modified_secs: u64,
    pub score: u32,
    /// Byte ranges `(start, end)` inside `name` that should be highlighted in blue.
    pub highlight_ranges: Vec<(usize, usize)>,
}

/// Search the compact [`ArenaIndex`] using Everything syntax and an optional directory scope.
pub fn search_arena(
    arena: &ArenaIndex,
    raw_query: &str,
    scope_dir: Option<&Path>,
    limit: usize,
) -> Vec<FileSearchResult> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    search_arena_cancellable(arena, raw_query, scope_dir, limit, now_secs, None)
        .unwrap_or_default()
}

/// Deterministic variant of [`search_arena`] taking `now_secs` (ideal for unit tests).
pub fn search_arena_at(
    arena: &ArenaIndex,
    raw_query: &str,
    scope_dir: Option<&Path>,
    limit: usize,
    now_secs: u64,
) -> Vec<FileSearchResult> {
    search_arena_cancellable(arena, raw_query, scope_dir, limit, now_secs, None)
        .unwrap_or_default()
}

/// High-speed parallel SIMD search with cooperative cancellation.
///
/// Returns `None` if cancelled mid-flight by a newer query generation.
pub fn search_arena_cancellable(
    arena: &ArenaIndex,
    raw_query: &str,
    scope_dir: Option<&Path>,
    limit: usize,
    now_secs: u64,
    cancel: Option<SearchCancel<'_>>,
) -> Option<Vec<FileSearchResult>> {
    if limit == 0 || arena.nodes().is_empty() {
        return Some(Vec::new());
    }
    if cancel.is_some_and(|c| c.is_cancelled()) {
        return None;
    }

    let parsed = ParsedFileQuery::parse(raw_query);

    let scope_id = match scope_dir {
        Some(dir) => match arena.find_dir_id(dir) {
            Some(id) => Some(id),
            None => return Some(Vec::new()),
        },
        None => None,
    };

    let min_dm = parsed.date_modified.map(|dm| dm.min_timestamp_secs(now_secs));
    let kw_lowers: Vec<String> = parsed
        .keywords
        .iter()
        .map(|k| k.to_ascii_lowercase())
        .collect();
    let ext_dot_bytes: Vec<Vec<u8>> = parsed
        .extensions
        .iter()
        .map(|e| format!(".{}", e.to_ascii_lowercase()).into_bytes())
        .collect();

    let total_nodes = arena.nodes().len();
    let top_k_per_worker = limit.saturating_mul(2).max(64);

    // Phase 1: Parallel zero-allocation SIMD `memchr::memmem` scan
    let mut merged_hits: Vec<(u32, u32)> = if total_nodes >= 16_384 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);
        let chunk_size = total_nodes.div_ceil(num_threads);

        let partial_results: Vec<Option<Vec<(u32, u32)>>> = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(num_threads);
            for t in 0..num_threads {
                let start = t * chunk_size;
                if start >= total_nodes {
                    break;
                }
                let end = (start + chunk_size).min(total_nodes);
                let kw_ref = &kw_lowers;
                let ext_ref = &ext_dot_bytes;
                let parsed_ref = &parsed;
                handles.push(s.spawn(move || {
                    scan_range_phase1(
                        arena,
                        start,
                        end,
                        parsed_ref,
                        kw_ref,
                        ext_ref,
                        scope_id,
                        min_dm,
                        top_k_per_worker,
                        cancel,
                    )
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(None))
                .collect()
        });

        let mut all = Vec::with_capacity(top_k_per_worker * 2);
        for part in partial_results {
            match part {
                Some(v) => all.extend(v),
                None => return None, // Cancelled!
            }
        }
        all
    } else {
        scan_range_phase1(
            arena,
            0,
            total_nodes,
            &parsed,
            &kw_lowers,
            &ext_dot_bytes,
            scope_id,
            min_dm,
            top_k_per_worker,
            cancel,
        )?
    };

    if cancel.is_some_and(|c| c.is_cancelled()) {
        return None;
    }

    // Phase 2: On-demand CJK pinyin fallback ONLY when ASCII keywords returned < limit/2 hits
    let need_pinyin = !kw_lowers.is_empty()
        && kw_lowers.iter().all(|k| k.is_ascii())
        && merged_hits.len() < (limit / 2).max(8);

    if need_pinyin {
        let existing: HashSet<u32> = merged_hits.iter().map(|&(_, id)| id).collect();
        let pinyin_hits = scan_pinyin_phase2(
            arena,
            &parsed,
            &kw_lowers,
            &ext_dot_bytes,
            scope_id,
            min_dm,
            &existing,
            limit,
            cancel,
        )?;
        merged_hits.extend(pinyin_hits);
    }

    if cancel.is_some_and(|c| c.is_cancelled()) {
        return None;
    }

    // Final sort on the tiny merged Top-K set (<= ~1280 items, takes < 0.05ms)
    merged_hits.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            let na = &arena.nodes()[a.1 as usize];
            let nb = &arena.nodes()[b.1 as usize];
            nb.is_dir()
                .cmp(&na.is_dir())
                .then_with(|| nb.modified_secs.cmp(&na.modified_secs))
        })
    });
    merged_hits.truncate(limit);

    // Reconstruct full paths and highlight ranges ONLY for the final winning results
    let results = merged_hits
        .into_iter()
        .map(|(score, node_id)| {
            let node = &arena.nodes()[node_id as usize];
            let name = arena.node_name(node).to_string();
            let highlight_ranges = compute_highlight_ranges(&name, &kw_lowers);
            let path = arena.reconstruct_path(node_id);
            let parent_dir = arena.reconstruct_parent_dir(node_id);
            FileSearchResult {
                node_id,
                name,
                parent_dir,
                path,
                is_dir: node.is_dir(),
                kind: node.kind(),
                size: node.size,
                modified_secs: node.modified_secs,
                score,
                highlight_ranges,
            }
        })
        .collect();

    Some(results)
}

#[allow(clippy::too_many_arguments)]
fn scan_range_phase1(
    arena: &ArenaIndex,
    start: usize,
    end: usize,
    parsed: &ParsedFileQuery,
    kw_lowers: &[String],
    ext_dot_bytes: &[Vec<u8>],
    scope_id: Option<u32>,
    min_dm: Option<u64>,
    top_k_cap: usize,
    cancel: Option<SearchCancel<'_>>,
) -> Option<Vec<(u32, u32)>> {
    let finders: Vec<Finder<'_>> = kw_lowers
        .iter()
        .map(|k| Finder::new(k.as_bytes()))
        .collect();
    let has_keywords = !finders.is_empty();
    let has_exts = !ext_dot_bytes.is_empty();
    let has_sizes = !parsed.size_filters.is_empty();
    let nodes = arena.nodes();

    let mut top_k: Vec<(u32, u32)> = Vec::with_capacity(top_k_cap + 16);
    let mut min_threshold: u32 = 0;

    for idx in start..end {
        // Check cooperative cancellation every 4096 nodes
        if (idx & 4095) == 0 && cancel.is_some_and(|c| c.is_cancelled()) {
            return None;
        }

        let node = &nodes[idx];
        if node.is_deleted() {
            continue;
        }

        match parsed.entry_type {
            EntryTypeFilter::Any => {}
            EntryTypeFilter::FilesOnly => {
                if node.is_dir() {
                    continue;
                }
            }
            EntryTypeFilter::FoldersOnly => {
                if !node.is_dir() {
                    continue;
                }
            }
        }

        if has_sizes {
            if node.is_dir() || !parsed.size_filters.iter().all(|sf| sf.matches(node.size)) {
                continue;
            }
        }

        if let Some(min_ts) = min_dm {
            if node.modified_secs < min_ts {
                continue;
            }
        }

        let lower_bytes = arena.node_name_lower_bytes(node);
        if lower_bytes.is_empty() {
            continue;
        }

        if has_exts {
            if node.is_dir() || !ext_dot_bytes.iter().any(|dot_ext| lower_bytes.ends_with(dot_ext)) {
                continue;
            }
        }

        // Fast SIMD keyword AND match (zero heap allocations)
        let score = if has_keywords {
            let mut total: u32 = 0;
            let mut matched_all = true;
            for (finder, kw) in finders.iter().zip(kw_lowers.iter()) {
                let Some(pos) = finder.find(lower_bytes) else {
                    matched_all = false;
                    break;
                };
                let mut s = 300u32;
                if pos == 0 {
                    s += 200;
                    if lower_bytes.len() == kw.len() {
                        s += 400;
                    }
                } else {
                    let prev = lower_bytes[pos - 1];
                    if matches!(prev, b'_' | b'-' | b' ' | b'.' | b'(' | b'[') {
                        s += 100;
                    }
                }
                total = total.saturating_add(s);
            }
            if !matched_all {
                continue;
            }
            // Prefer shorter, cleaner filenames & folders slightly
            let len_bonus = 64u32.saturating_sub(lower_bytes.len().min(64) as u32);
            let dir_bonus = if node.is_dir() { 20 } else { 0 };
            total.saturating_add(len_bonus).saturating_add(dir_bonus)
        } else {
            base_recency_score(node)
        };

        // Reject early before expensive scope walk if below current Top-K floor
        if top_k.len() >= top_k_cap && score <= min_threshold {
            continue;
        }

        let node_id = idx as u32;
        if let Some(sid) = scope_id {
            if !arena.is_descendant_of(node_id, sid) {
                continue;
            }
        }

        top_k.push((score, node_id));
        if top_k.len() >= top_k_cap * 2 {
            top_k.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            top_k.truncate(top_k_cap);
            min_threshold = top_k.last().map(|x| x.0).unwrap_or(0);
        }
    }

    if top_k.len() > top_k_cap {
        top_k.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        top_k.truncate(top_k_cap);
    }

    Some(top_k)
}

#[allow(clippy::too_many_arguments)]
fn scan_pinyin_phase2(
    arena: &ArenaIndex,
    parsed: &ParsedFileQuery,
    kw_lowers: &[String],
    ext_dot_bytes: &[Vec<u8>],
    scope_id: Option<u32>,
    min_dm: Option<u64>,
    existing: &HashSet<u32>,
    limit: usize,
    cancel: Option<SearchCancel<'_>>,
) -> Option<Vec<(u32, u32)>> {
    let nodes = arena.nodes();
    let has_exts = !ext_dot_bytes.is_empty();
    let has_sizes = !parsed.size_filters.is_empty();
    let mut hits: Vec<(u32, u32)> = Vec::with_capacity(limit);
    let mut non_ascii_checked = 0usize;

    for (idx, node) in nodes.iter().enumerate() {
        // Fast skip: 90%+ of files on disk are pure ASCII
        if !node.has_non_ascii() || node.is_deleted() {
            continue;
        }
        non_ascii_checked += 1;
        if (non_ascii_checked & 1023) == 0 && cancel.is_some_and(|c| c.is_cancelled()) {
            return None;
        }

        let node_id = idx as u32;
        if existing.contains(&node_id) {
            continue;
        }

        match parsed.entry_type {
            EntryTypeFilter::Any => {}
            EntryTypeFilter::FilesOnly => {
                if node.is_dir() {
                    continue;
                }
            }
            EntryTypeFilter::FoldersOnly => {
                if !node.is_dir() {
                    continue;
                }
            }
        }
        if has_sizes && (node.is_dir() || !parsed.size_filters.iter().all(|sf| sf.matches(node.size)))
        {
            continue;
        }
        if let Some(min_ts) = min_dm {
            if node.modified_secs < min_ts {
                continue;
            }
        }
        let lower_bytes = arena.node_name_lower_bytes(node);
        if has_exts && (node.is_dir() || !ext_dot_bytes.iter().any(|d| lower_bytes.ends_with(d))) {
            continue;
        }
        if let Some(sid) = scope_id {
            if !arena.is_descendant_of(node_id, sid) {
                continue;
            }
        }

        let name = arena.node_name(node);
        let (py_full, py_init) = extract_name_pinyin(name);
        let mut total = 0u32;
        let mut matched_all = true;
        for kw in kw_lowers {
            if py_init.contains(kw.as_str()) {
                total = total.saturating_add(260);
            } else if py_full.contains(kw.as_str()) {
                total = total.saturating_add(220);
            } else {
                matched_all = false;
                break;
            }
        }
        if matched_all {
            hits.push((total, node_id));
            if hits.len() >= limit * 2 {
                break;
            }
        }
    }

    Some(hits)
}

#[inline]
fn base_recency_score(node: &FileNode) -> u32 {
    let dir_bonus: u32 = if node.is_dir() { 100 } else { 0 };
    let recency = (node.modified_secs / 3600).min(100_000) as u32;
    dir_bonus.saturating_add(recency)
}

/// Build mixed pinyin strings preserving all non-CJK characters (ASCII letters,
/// digits, `.`, `-`, `_`, spaces) in their exact original order:
/// - `物品表.xlsx` -> full: `"wupinbiao.xlsx"`, initials: `"wpb.xlsx"`
/// - `2026-预算.xlsx` -> full: `"2026-yusuan.xlsx"`, initials: `"2026-ys.xlsx"`
fn extract_name_pinyin(name: &str) -> (String, String) {
    let mut full = String::with_capacity(name.len() * 2);
    let mut initials = String::with_capacity(name.len());
    for ch in name.chars() {
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            full.push_str(plain);
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
        } else {
            let lc = ch.to_ascii_lowercase();
            full.push(lc);
            initials.push(lc);
        }
    }
    (full, initials)
}

/// Build mixed pinyin string + per-byte mapping back to original UTF-8 byte ranges in `name`,
/// enabling accurate blue highlighting for mixed pinyin hits like `wpb.xlsx` -> `物品表.xlsx`.
fn extract_name_pinyin_with_spans(
    name: &str,
    use_full: bool,
) -> (String, Vec<(usize, usize)>) {
    let mut out = String::with_capacity(name.len() * 2);
    let mut spans: Vec<(usize, usize)> = Vec::with_capacity(name.len() * 2);

    for (byte_start, ch) in name.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            if use_full {
                for b in plain.bytes() {
                    out.push(b as char);
                    spans.push((byte_start, byte_end));
                }
            } else if let Some(first) = plain.chars().next() {
                out.push(first);
                for _ in 0..first.len_utf8() {
                    spans.push((byte_start, byte_end));
                }
            }
        } else {
            let lc = ch.to_ascii_lowercase();
            out.push(lc);
            for _ in 0..lc.len_utf8() {
                spans.push((byte_start, byte_end));
            }
        }
    }

    (out, spans)
}

/// Compute non-overlapping sorted byte ranges `(start, end)` in `name` matching any keyword
/// (including mixed pinyin hits like `wpb.xlsx` -> `物品表.xlsx`).
pub fn compute_highlight_ranges(name: &str, kw_lowers: &[String]) -> Vec<(usize, usize)> {
    if kw_lowers.is_empty() || name.is_empty() {
        return Vec::new();
    }

    let chars: Vec<(usize, char)> = name.char_indices().collect();
    let lower_chars: Vec<char> = chars
        .iter()
        .map(|(_, c)| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut init_spans_cache: Option<(String, Vec<(usize, usize)>)> = None;
    let mut full_spans_cache: Option<(String, Vec<(usize, usize)>)> = None;

    for kw in kw_lowers {
        if kw.is_empty() {
            continue;
        }
        let kw_chars: Vec<char> = kw.chars().collect();
        let mut matched_direct = false;
        if kw_chars.len() <= lower_chars.len() {
            for start_ci in 0..=(lower_chars.len() - kw_chars.len()) {
                if lower_chars[start_ci..start_ci + kw_chars.len()] == kw_chars[..] {
                    let byte_start = chars[start_ci].0;
                    let end_ci = start_ci + kw_chars.len();
                    let byte_end = if end_ci < chars.len() {
                        chars[end_ci].0
                    } else {
                        name.len()
                    };
                    ranges.push((byte_start, byte_end));
                    matched_direct = true;
                    break;
                }
            }
        }

        // Mixed pinyin highlight fallback for CJK filenames
        if !matched_direct && !name.is_ascii() && kw.is_ascii() {
            let (init_str, init_spans) =
                init_spans_cache.get_or_insert_with(|| extract_name_pinyin_with_spans(name, false));
            if let Some(pos) = init_str.find(kw.as_str()) {
                let end = pos + kw.len();
                if pos < init_spans.len() && end <= init_spans.len() {
                    let orig_start = init_spans[pos].0;
                    let orig_end = init_spans[end - 1].1;
                    ranges.push((orig_start, orig_end));
                    continue;
                }
            }

            let (full_str, full_spans) =
                full_spans_cache.get_or_insert_with(|| extract_name_pinyin_with_spans(name, true));
            if let Some(pos) = full_str.find(kw.as_str()) {
                let end = pos + kw.len();
                if pos < full_spans.len() && end <= full_spans.len() {
                    let orig_start = full_spans[pos].0;
                    let orig_end = full_spans[end - 1].1;
                    ranges.push((orig_start, orig_end));
                }
            }
        }
    }

    if ranges.is_empty() {
        return ranges;
    }

    ranges.sort_by_key(|r| r.0);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Instant;

    use super::*;

    fn build_sample_arena() -> ArenaIndex {
        let mut arena = ArenaIndex::new();
        let now = 1_700_000_000u64;
        arena.upsert_path(Path::new("D:\\Work\\Finance"), true, 0, now - 100);
        arena.upsert_path(
            Path::new("D:\\Work\\Finance\\2026-预算与季度营收对比.xlsx"),
            false,
            15 * 1024 * 1024,
            now - 3600,
        );
        arena.upsert_path(
            Path::new("D:\\Work\\Finance\\华东区预算复盘.md"),
            false,
            8 * 1024,
            now - 3 * 86_400,
        );
        arena.upsert_path(
            Path::new("D:\\Work\\Finance\\财务预算归档"),
            true,
            0,
            now - 200,
        );
        arena.upsert_path(
            Path::new("D:\\Work\\Design\\architecture.pdf"),
            false,
            2 * 1024 * 1024,
            now - 40 * 86_400,
        );
        arena
    }

    #[test]
    fn parses_everything_syntax_tokens() {
        let q = ParsedFileQuery::parse("ext:xlsx;csv file: size:>10mb dm:today 预算 2026");
        assert_eq!(q.extensions, vec!["xlsx", "csv"]);
        assert_eq!(q.entry_type, EntryTypeFilter::FilesOnly);
        assert_eq!(q.size_filters, vec![SizeFilter::Gt(10 * 1024 * 1024)]);
        assert_eq!(q.date_modified, Some(DateModifiedFilter::Today));
        assert_eq!(q.keywords, vec!["预算", "2026"]);
    }

    #[test]
    fn filters_by_ext_type_size_date_and_scope() {
        let arena = build_sample_arena();
        let now = 1_700_000_000u64;

        let pdfs = search_arena_at(&arena, "ext:pdf", None, 20, now);
        assert_eq!(pdfs.len(), 1);
        assert_eq!(pdfs[0].name, "architecture.pdf");

        let folders = search_arena_at(&arena, "folder: 预算", None, 20, now);
        assert_eq!(folders.len(), 1);
        assert!(folders[0].is_dir);
        assert_eq!(folders[0].name, "财务预算归档");

        let big_today = search_arena_at(&arena, "file: size:>10mb dm:today", None, 20, now);
        assert_eq!(big_today.len(), 1);
        assert_eq!(big_today[0].name, "2026-预算与季度营收对比.xlsx");

        let scoped = search_arena_at(
            &arena,
            "ext:pdf",
            Some(Path::new("D:\\Work\\Finance")),
            20,
            now,
        );
        assert!(scoped.is_empty());

        let scoped_budget = search_arena_at(
            &arena,
            "预算",
            Some(Path::new("D:\\Work\\Finance")),
            20,
            now,
        );
        assert_eq!(scoped_budget.len(), 3);
        assert!(!scoped_budget[0].highlight_ranges.is_empty());

        // Chinese pinyin fallback via FLAG_HAS_NON_ASCII (`ys` and `yusuan` -> `预算`)
        let pinyin_init = search_arena_at(&arena, "ys", None, 20, now);
        assert_eq!(pinyin_init.len(), 3);
        let pinyin_full = search_arena_at(&arena, "yusuan", None, 20, now);
        assert_eq!(pinyin_full.len(), 3);
    }

    #[test]
    fn searches_100k_entries_under_50ms_and_supports_cancellation() {
        let mut arena = ArenaIndex::with_capacity(100_010);
        let root = arena.push_node(crate::arena::NO_PARENT, "G:", true, 0, 1000);
        let dir = arena.push_node(root, "PUBGM_trunk", true, 0, 1000);

        for i in 0..100_000u32 {
            let name = if i == 77_777 {
                "Item.csv".to_string()
            } else if i == 88_888 {
                "2026-预算表.xlsx".to_string()
            } else {
                format!("asset_bundle_module_{i:06}.uasset")
            };
            arena.push_node(dir, &name, false, 4096, 1_700_000_000);
        }

        // 1. SIMD search latency & correctness on 100k entries
        let started = Instant::now();
        let hits = search_arena(&arena, "Item.csv", None, 80);
        let elapsed_ms = started.elapsed().as_millis();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "Item.csv");
        assert!(
            elapsed_ms < 50,
            "100k SIMD search took {elapsed_ms}ms (expected < 50ms)"
        );

        // 2. Pinyin fallback only scans non-ASCII nodes -> finds `2026-预算表.xlsx`
        let py_hits = search_arena(&arena, "ys", None, 80);
        assert!(py_hits.iter().any(|h| h.name == "2026-预算表.xlsx"));

        // 3. Cancellation token immediately aborts stale generation
        let counter = AtomicU64::new(5);
        let stale_cancel = SearchCancel::new(&counter, 4);
        let aborted = search_arena_cancellable(
            &arena,
            "asset",
            None,
            80,
            1_700_000_000,
            Some(stale_cancel),
        );
        assert!(aborted.is_none());
    }

    #[test]
    fn mixed_pinyin_and_symbols_match_and_highlight() {
        let mut arena = ArenaIndex::new();
        arena.upsert_path(Path::new("G:\\Game\\物品表.xlsx"), false, 1024, 1_700_000_000);
        arena.upsert_path(Path::new("D:\\Finance\\2026-预算.xlsx"), false, 2048, 1_700_000_000);

        // `wpb.xlsx` -> `物品表.xlsx`
        let hit1 = search_arena(&arena, "wpb.xlsx", None, 20);
        assert_eq!(hit1.len(), 1);
        assert_eq!(hit1[0].name, "物品表.xlsx");
        assert_eq!(hit1[0].highlight_ranges, vec![(0, "物品表.xlsx".len())]);

        // `wupinbiao.xlsx` -> `物品表.xlsx`
        let hit2 = search_arena(&arena, "wupinbiao.xlsx", None, 20);
        assert_eq!(hit2.len(), 1);
        assert_eq!(hit2[0].name, "物品表.xlsx");
        assert_eq!(hit2[0].highlight_ranges, vec![(0, "物品表.xlsx".len())]);

        // `2026-ys.xlsx` -> `2026-预算.xlsx`
        let hit3 = search_arena(&arena, "2026-ys.xlsx", None, 20);
        assert_eq!(hit3.len(), 1);
        assert_eq!(hit3[0].name, "2026-预算.xlsx");
        assert_eq!(hit3[0].highlight_ranges, vec![(0, "2026-预算.xlsx".len())]);
    }
}
