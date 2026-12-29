//! Dual-track adaptive filesystem scanner & incremental watcher.
//!
//! - **Track A (Elevated / Admin)**: Enumerates all fixed NTFS volumes (`C:`..`Z:`)
//!   via Windows MFT (`FSCTL_ENUM_USN_DATA`) with strict per-volume FRN isolation
//!   and topological parent-chain resolution (discarding orphan/deleted records and
//!   transitively pruning ignored subtrees).
//! - **Track B (Standard User Fallback)**: Parallel directory traversal via `jwalk`
//!   over user high-frequency directories (Desktop, Documents, Downloads, Pictures,
//!   Videos, CWD + configured `file_search_roots`) paired with `notify`
//!   (`ReadDirectoryChangesW`) real-time incremental updates.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Instant, UNIX_EPOCH};

use directories::UserDirs;
use jwalk::WalkDir;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::arena::{ArenaIndex, NO_PARENT};
use crate::filter_policy::FilterPolicy;

/// Per-volume upper bound on MFT records so huge volumes never starve other drives
/// while still comfortably indexing multi-million-file workspaces.
pub const MAX_ENTRIES_PER_VOLUME: usize = 2_500_000;

/// Which indexing backend is currently active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexBackend {
    /// NTFS MFT (`FSCTL_ENUM_USN_DATA`) high-speed index.
    NtfsMft,
    /// Standard-privilege parallel `jwalk` + `notify` watcher.
    JwalkNotify,
}

impl IndexBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::NtfsMft => "NTFS MFT",
            Self::JwalkNotify => "极速目录索引",
        }
    }
}

/// Per-volume / per-root diagnostic summary displayed in Settings -> 文件索引.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeIndexInfo {
    pub root: String,
    pub backend: String,
    pub entries: usize,
    pub duration_ms: u64,
    pub status: String,
}

/// Live progress snapshot reported while indexing is running.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexProgress {
    pub total_targets: usize,
    pub completed_targets: usize,
    pub current_target: String,
    pub scanned_entries: usize,
    pub elapsed_ms: u64,
}

/// Optional callback invoked periodically during scanning with live [`IndexProgress`].
pub type ProgressCallback<'a> = &'a (dyn Fn(IndexProgress) + Send + Sync);

/// Raw MFT record extracted from `FSCTL_ENUM_USN_DATA` prior to topological parent resolution.
#[derive(Debug, Clone)]
pub struct RawMftEntry {
    pub file_ref: u64,
    pub parent_ref: u64,
    pub name: String,
    pub is_dir: bool,
    pub modified_secs: u64,
}

/// NTFS root directory File Reference Number is always 5 on every NTFS volume.
pub const NTFS_ROOT_FRN: u64 = 5;

/// Resolve a single volume's raw MFT entries into `arena` with strict per-volume
/// FRN isolation and topological parent-chain resolution:
///
/// - Directories may appear in arbitrary (non-topological) order in the MFT.
/// - Any directory whose ancestor chain does NOT reach `NTFS_ROOT_FRN (5)` is an
///   orphan/deleted MFT record and is discarded (prevents ghost `os error 3` paths).
/// - Any directory matching `policy.should_skip_dir_name` transitively prunes its
///   entire subtree (both child directories and child files).
///
/// Returns the number of entries added to `arena` for this volume.
pub fn resolve_mft_volume_entries(
    volume_letter: char,
    raw_entries: &[RawMftEntry],
    policy: &FilterPolicy,
    arena: &mut ArenaIndex,
) -> usize {
    let before_len = arena.len();
    let root_str = format!("{volume_letter}:");
    let root_node_id = arena.push_node(NO_PARENT, &root_str, true, 0, 0);
    arena.register_dir_path(Path::new(&format!("{volume_letter}:\\")), root_node_id);

    // Per-volume map: dir FRN -> index into `raw_entries`
    let mut dir_map: HashMap<u64, usize> = HashMap::with_capacity(raw_entries.len() / 6);
    for (idx, entry) in raw_entries.iter().enumerate() {
        if entry.is_dir {
            dir_map.insert(entry.file_ref, idx);
        }
    }

    // Memoized resolution: dir FRN -> Some(arena_node_id) if valid & non-skipped, None if pruned/orphan
    let mut resolved: HashMap<u64, Option<u32>> = HashMap::with_capacity(dir_map.len() + 1);
    resolved.insert(NTFS_ROOT_FRN, Some(root_node_id));

    let mut stack: Vec<u64> = Vec::with_capacity(32);

    // Resolve all directories topologically via iterative parent-chain walk
    for &dir_frn in dir_map.keys() {
        if resolved.contains_key(&dir_frn) {
            continue;
        }
        stack.clear();
        let mut cur = dir_frn;
        let mut anchor_valid = false;
        let mut depth = 0usize;

        while depth < 128 {
            if let Some(&res) = resolved.get(&cur) {
                anchor_valid = res.is_some();
                break;
            }
            let Some(&entry_idx) = dir_map.get(&cur) else {
                // Parent FRN is missing from MFT -> orphan/deleted subtree
                anchor_valid = false;
                break;
            };
            let entry = &raw_entries[entry_idx];
            if policy.should_skip_dir_name(&entry.name) {
                // Prune this directory and all descendants
                resolved.insert(cur, None);
                anchor_valid = false;
                break;
            }
            if stack.contains(&cur) {
                // Guard against corrupt self-referential MFT cycles
                anchor_valid = false;
                break;
            }
            stack.push(cur);
            cur = entry.parent_ref;
            depth += 1;
        }

        if !anchor_valid {
            for frn in stack.drain(..) {
                resolved.insert(frn, None);
            }
            continue;
        }

        // Unwind top-down (parent -> child) so every parent node ID exists before its child
        for frn in stack.drain(..).rev() {
            let entry = &raw_entries[dir_map[&frn]];
            let Some(Some(parent_node_id)) = resolved.get(&entry.parent_ref).copied() else {
                resolved.insert(frn, None);
                continue;
            };
            let nid = arena.push_node(parent_node_id, &entry.name, true, 0, entry.modified_secs);
            let full = arena.reconstruct_path(nid);
            arena.register_dir_path(&full, nid);
            resolved.insert(frn, Some(nid));
        }
    }

    // Insert all non-directory files whose parent directory resolved to a valid node
    for entry in raw_entries.iter().filter(|e| !e.is_dir) {
        let Some(Some(parent_node_id)) = resolved.get(&entry.parent_ref).copied() else {
            continue;
        };
        if let Some(ext) = entry.name.rsplit_once('.').map(|(_, e)| e) {
            if policy.should_skip_path(Path::new(&format!("f.{ext}"))) {
                continue;
            }
        }
        arena.push_node(parent_node_id, &entry.name, false, 0, entry.modified_secs);
    }

    arena.len().saturating_sub(before_len)
}

/// Discover default high-frequency user directories (Desktop, Documents, Downloads,
/// Pictures, Videos, CWD) merged with user-configured `extra_roots`.
pub fn default_scan_roots(extra_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_unique = |p: PathBuf| {
        if !p.exists() || !p.is_dir() {
            return;
        }
        let key = p.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            roots.push(p);
        }
    };

    for r in extra_roots {
        push_unique(r.clone());
    }

    if let Some(ud) = UserDirs::new() {
        if let Some(d) = ud.desktop_dir() {
            push_unique(d.to_path_buf());
        }
        if let Some(d) = ud.document_dir() {
            push_unique(d.to_path_buf());
        }
        if let Some(d) = ud.download_dir() {
            push_unique(d.to_path_buf());
        }
        if let Some(d) = ud.picture_dir() {
            push_unique(d.to_path_buf());
        }
        if let Some(d) = ud.video_dir() {
            push_unique(d.to_path_buf());
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        push_unique(cwd);
    }

    roots
}

/// Scan `roots` in parallel via `jwalk` respecting `policy`, returning the built
/// `ArenaIndex` and per-root [`VolumeIndexInfo`] diagnostics.
pub fn scan_roots_jwalk_with_stats(
    roots: &[PathBuf],
    policy: &FilterPolicy,
    max_entries_per_root: usize,
) -> (ArenaIndex, Vec<VolumeIndexInfo>) {
    scan_roots_jwalk_with_progress(roots, policy, max_entries_per_root, None)
}

/// Same as [`scan_roots_jwalk_with_stats`], optionally reporting live [`IndexProgress`]
/// without altering scanning behavior.
pub fn scan_roots_jwalk_with_progress(
    roots: &[PathBuf],
    policy: &FilterPolicy,
    max_entries_per_root: usize,
    on_progress: Option<ProgressCallback<'_>>,
) -> (ArenaIndex, Vec<VolumeIndexInfo>) {
    let mut arena = ArenaIndex::with_capacity(16_384);
    let mut volume_infos = Vec::with_capacity(roots.len());
    let total_started = Instant::now();
    let total_targets = roots.len();
    let mut last_report = Instant::now();

    if let Some(cb) = on_progress {
        cb(IndexProgress {
            total_targets,
            completed_targets: 0,
            current_target: roots
                .first()
                .map(|r| r.display().to_string())
                .unwrap_or_default(),
            scanned_entries: 0,
            elapsed_ms: 0,
        });
    }

    for (root_idx, root) in roots.iter().enumerate() {
        let root_label = root.display().to_string();
        if let Some(cb) = on_progress {
            cb(IndexProgress {
                total_targets,
                completed_targets: root_idx,
                current_target: root_label.clone(),
                scanned_entries: arena.len(),
                elapsed_ms: total_started.elapsed().as_millis() as u64,
            });
            last_report = Instant::now();
        }

        let started = Instant::now();
        if !root.exists() {
            volume_infos.push(VolumeIndexInfo {
                root: root_label,
                backend: "目录扫描".into(),
                entries: 0,
                duration_ms: 0,
                status: "跳过: 路径不存在".into(),
            });
            continue;
        }

        let before = arena.len();
        let mut count = 0usize;
        let policy_clone = policy.clone();
        let walker = WalkDir::new(root)
            .skip_hidden(false)
            .follow_links(false)
            .max_depth(10)
            .process_read_dir(move |_depth, _path, _state, children| {
                children.retain(|entry_res| {
                    let Ok(entry) = entry_res else {
                        return false;
                    };
                    let name = entry.file_name().to_string_lossy();
                    if entry.file_type().is_dir() && policy_clone.should_skip_dir_name(&name) {
                        return false;
                    }
                    true
                });
            });

        for entry_res in walker {
            if count >= max_entries_per_root {
                break;
            }
            let Ok(entry) = entry_res else {
                continue;
            };
            let path = entry.path();
            let is_dir = entry.file_type().is_dir();

            if !is_dir && policy.is_cloud_placeholder(&path) {
                continue;
            }

            let (size, modified_secs) = entry
                .metadata()
                .ok()
                .map(|m| {
                    let sz = if is_dir { 0 } else { m.len() };
                    let mtime = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    (sz, mtime)
                })
                .unwrap_or((0, 0));

            arena.upsert_path(&path, is_dir, size, modified_secs);
            count += 1;

            if let Some(cb) = on_progress {
                if count % 1024 == 0 && last_report.elapsed().as_millis() >= 180 {
                    cb(IndexProgress {
                        total_targets,
                        completed_targets: root_idx,
                        current_target: root_label.clone(),
                        scanned_entries: arena.len(),
                        elapsed_ms: total_started.elapsed().as_millis() as u64,
                    });
                    last_report = Instant::now();
                }
            }
        }

        let added = arena.len().saturating_sub(before);
        let elapsed = started.elapsed().as_millis() as u64;
        log::info!(
            "jwalk indexed root '{}' -> {} entries in {} ms",
            root.display(),
            added,
            elapsed
        );
        volume_infos.push(VolumeIndexInfo {
            root: root_label.clone(),
            backend: "目录扫描".into(),
            entries: added,
            duration_ms: elapsed,
            status: "就绪".into(),
        });

        if let Some(cb) = on_progress {
            cb(IndexProgress {
                total_targets,
                completed_targets: root_idx + 1,
                current_target: root_label,
                scanned_entries: arena.len(),
                elapsed_ms: total_started.elapsed().as_millis() as u64,
            });
            last_report = Instant::now();
        }
    }

    (arena, volume_infos)
}

/// Convenience wrapper for tests.
pub fn scan_roots_jwalk(
    roots: &[PathBuf],
    policy: &FilterPolicy,
    max_entries: usize,
) -> ArenaIndex {
    scan_roots_jwalk_with_stats(roots, policy, max_entries).0
}

/// Start a lightweight `notify` (`ReadDirectoryChangesW`) watcher on `roots` that
/// applies incremental create/modify/remove events to `index`.
pub fn spawn_notify_watcher(
    roots: Vec<PathBuf>,
    policy: FilterPolicy,
    index: Arc<RwLock<ArenaIndex>>,
    changed_tx: flume::Sender<()>,
) -> Option<RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        let Ok(event) = res else {
            return;
        };
        let mut dirty = false;
        match event.kind {
            EventKind::Create(_) | EventKind::Modify(_) => {
                if let Ok(mut guard) = index.write() {
                    for path in &event.paths {
                        if policy.should_skip_path(path) {
                            continue;
                        }
                        if let Ok(meta) = std::fs::symlink_metadata(path) {
                            let is_dir = meta.is_dir();
                            if !is_dir && policy.is_cloud_placeholder(path) {
                                continue;
                            }
                            let size = if is_dir { 0 } else { meta.len() };
                            let mtime = meta
                                .modified()
                                .ok()
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            guard.upsert_path(path, is_dir, size, mtime);
                            dirty = true;
                        }
                    }
                }
            }
            EventKind::Remove(_) => {
                if let Ok(mut guard) = index.write() {
                    for path in &event.paths {
                        if guard.remove_path(path) {
                            dirty = true;
                        }
                    }
                }
            }
            _ => {}
        }
        if dirty {
            let _ = changed_tx.try_send(());
        }
    })
    .ok()?;

    for root in &roots {
        if root.exists() {
            let _ = watcher.watch(root, RecursiveMode::Recursive);
        }
    }
    Some(watcher)
}

/// Check whether the current process has Administrator privileges on Windows.
pub fn is_elevated() -> bool {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::ffi::c_void;
        use std::mem::size_of;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }

    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Attempt Track A: NTFS MFT enumeration via `FSCTL_ENUM_USN_DATA` across ALL fixed
/// NTFS volumes when running elevated.
///
/// Returns `Some((ArenaIndex, Vec<VolumeIndexInfo>))` on success, or `None` to fall back to Track B.
pub fn try_scan_ntfs_mft(
    policy: &FilterPolicy,
    max_entries_per_volume: usize,
) -> Option<(ArenaIndex, Vec<VolumeIndexInfo>)> {
    try_scan_ntfs_mft_with_progress(policy, max_entries_per_volume, None)
}

/// Same as [`try_scan_ntfs_mft`], optionally reporting live [`IndexProgress`].
pub fn try_scan_ntfs_mft_with_progress(
    policy: &FilterPolicy,
    max_entries_per_volume: usize,
    on_progress: Option<ProgressCallback<'_>>,
) -> Option<(ArenaIndex, Vec<VolumeIndexInfo>)> {
    if !is_elevated() {
        log::info!("FileSearch: process is not elevated; using standard jwalk+notify backend");
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        ntfs_mft_impl::scan_all_ntfs_volumes(policy, max_entries_per_volume, on_progress)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (policy, max_entries_per_volume, on_progress);
        None
    }
}

#[cfg(target_os = "windows")]
mod ntfs_mft_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::Instant;

    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GetLastError, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
        OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, MFT_ENUM_DATA_V0, USN_JOURNAL_DATA_V0,
    };
    use windows_core::HSTRING;

    use crate::arena::ArenaIndex;
    use crate::filter_policy::FilterPolicy;

    use super::{
        IndexProgress, ProgressCallback, RawMftEntry, VolumeIndexInfo, resolve_mft_volume_entries,
    };

    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOVABLE: u32 = 2;

    #[repr(C)]
    struct UsnRecordV2Header {
        record_length: u32,
        major_version: u16,
        minor_version: u16,
        file_ref: u64,
        parent_file_ref: u64,
        usn: i64,
        timestamp: i64,
        reason: u32,
        source_info: u32,
        security_id: u32,
        file_attributes: u32,
        file_name_length: u16,
        file_name_offset: u16,
    }

    pub fn scan_all_ntfs_volumes(
        policy: &FilterPolicy,
        max_entries_per_volume: usize,
        on_progress: Option<ProgressCallback<'_>>,
    ) -> Option<(ArenaIndex, Vec<VolumeIndexInfo>)> {
        let mask = unsafe { GetLogicalDrives() };
        if mask == 0 {
            return None;
        }

        let mut ntfs_letters: Vec<char> = Vec::new();
        let mut skipped_infos: Vec<VolumeIndexInfo> = Vec::new();

        for bit in 0..26u32 {
            if (mask & (1 << bit)) == 0 {
                continue;
            }
            let letter = (b'A' + bit as u8) as char;
            let root_label = format!("{letter}:\\");
            let root_h = HSTRING::from(root_label.as_str());
            let drive_type = unsafe { GetDriveTypeW(&root_h) };

            if drive_type != DRIVE_FIXED && drive_type != DRIVE_REMOVABLE {
                log::info!(
                    "FileSearch MFT: skipping {} (drive_type={})",
                    root_label,
                    drive_type
                );
                skipped_infos.push(VolumeIndexInfo {
                    root: root_label,
                    backend: "已跳过".into(),
                    entries: 0,
                    duration_ms: 0,
                    status: format!("跳过: 非本地固定盘 (type={drive_type})"),
                });
                continue;
            }

            let fs_name = volume_fs_name(letter);
            if !fs_name.eq_ignore_ascii_case("NTFS") {
                log::info!(
                    "FileSearch MFT: skipping {} (filesystem='{}')",
                    root_label,
                    fs_name
                );
                skipped_infos.push(VolumeIndexInfo {
                    root: root_label,
                    backend: "已跳过".into(),
                    entries: 0,
                    duration_ms: 0,
                    status: format!(
                        "跳过: 文件系统 {}",
                        if fs_name.is_empty() { "未知" } else { &fs_name }
                    ),
                });
                continue;
            }

            ntfs_letters.push(letter);
        }

        // Scan ALL fixed/removable NTFS volumes CONCURRENTLY across threads (zero lock contention)
        let total_started = Instant::now();
        let total_targets = ntfs_letters.len();
        let completed_targets = std::sync::atomic::AtomicUsize::new(0);
        let scanned_entries = std::sync::atomic::AtomicUsize::new(0);

        if let Some(cb) = on_progress {
            let drives_label = ntfs_letters
                .iter()
                .map(|c| format!("{c}:\\"))
                .collect::<Vec<_>>()
                .join(", ");
            cb(IndexProgress {
                total_targets,
                completed_targets: 0,
                current_target: if drives_label.is_empty() {
                    "正在检测 NTFS 卷...".into()
                } else {
                    format!("并发扫描 {drives_label}")
                },
                scanned_entries: 0,
                elapsed_ms: 0,
            });
        }

        let parallel_results: Vec<(Option<ArenaIndex>, VolumeIndexInfo)> = std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(ntfs_letters.len());
            let completed_ref = &completed_targets;
            let scanned_ref = &scanned_entries;
            for letter in ntfs_letters {
                handles.push(s.spawn(move || {
                    let root_label = format!("{letter}:\\");
                    let started = Instant::now();
                    match scan_single_volume_isolated(
                        letter,
                        policy,
                        max_entries_per_volume,
                        scanned_ref,
                        completed_ref,
                        total_targets,
                        total_started,
                        on_progress,
                    ) {
                        Ok((vol_arena, mft_ms, resolve_ms)) => {
                            let added = vol_arena.len();
                            let total_ms = started.elapsed().as_millis() as u64;
                            let done = completed_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            if let Some(cb) = on_progress {
                                cb(IndexProgress {
                                    total_targets,
                                    completed_targets: done,
                                    current_target: format!("已完成 {root_label}"),
                                    scanned_entries: scanned_ref.load(std::sync::atomic::Ordering::Relaxed),
                                    elapsed_ms: total_started.elapsed().as_millis() as u64,
                                });
                            }
                            log::info!(
                                "FileSearch MFT: indexed {} -> {} entries (mft={}ms, resolve={}ms, total={}ms)",
                                root_label,
                                added,
                                mft_ms,
                                resolve_ms,
                                total_ms
                            );
                            (
                                Some(vol_arena),
                                VolumeIndexInfo {
                                    root: root_label,
                                    backend: "NTFS MFT".into(),
                                    entries: added,
                                    duration_ms: total_ms,
                                    status: "就绪".into(),
                                },
                            )
                        }
                        Err(reason) => {
                            let elapsed = started.elapsed().as_millis() as u64;
                            let done = completed_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            if let Some(cb) = on_progress {
                                cb(IndexProgress {
                                    total_targets,
                                    completed_targets: done,
                                    current_target: format!("跳过 {root_label}"),
                                    scanned_entries: scanned_ref.load(std::sync::atomic::Ordering::Relaxed),
                                    elapsed_ms: total_started.elapsed().as_millis() as u64,
                                });
                            }
                            log::warn!(
                                "FileSearch MFT: failed {} in {} ms: {}",
                                root_label,
                                elapsed,
                                reason
                            );
                            (
                                None,
                                VolumeIndexInfo {
                                    root: root_label,
                                    backend: "NTFS MFT".into(),
                                    entries: 0,
                                    duration_ms: elapsed,
                                    status: format!("失败: {reason}"),
                                },
                            )
                        }
                    }
                }));
            }
            handles
                .into_iter()
                .filter_map(|h| h.join().ok())
                .collect()
        });

        let total_nodes: usize = parallel_results
            .iter()
            .filter_map(|(a, _)| a.as_ref().map(|x| x.len()))
            .sum();
        let merge_start = Instant::now();
        let mut master = ArenaIndex::with_capacity(total_nodes);
        let mut volume_infos = Vec::with_capacity(parallel_results.len() + skipped_infos.len());
        let mut any_volume = false;

        for (vol_arena, info) in parallel_results {
            if let Some(a) = vol_arena {
                if !a.is_empty() {
                    master.merge_from(a);
                    any_volume = true;
                }
            }
            volume_infos.push(info);
        }
        volume_infos.extend(skipped_infos);
        volume_infos.sort_by(|a, b| a.root.cmp(&b.root));

        log::info!(
            "FileSearch MFT: merged {} total entries across {} volumes in {} ms",
            master.len(),
            volume_infos.len(),
            merge_start.elapsed().as_millis()
        );

        if any_volume && !master.is_empty() {
            Some((master, volume_infos))
        } else {
            None
        }
    }

    fn volume_fs_name(letter: char) -> String {
        let root = HSTRING::from(format!("{letter}:\\"));
        let mut fs_name = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(&root, None, None, None, None, Some(&mut fs_name)).is_ok()
        };
        if !ok {
            return String::new();
        }
        let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
        String::from_utf16_lossy(&fs_name[..len])
    }

    fn scan_single_volume_isolated(
        letter: char,
        policy: &FilterPolicy,
        max_entries_per_volume: usize,
        scanned_entries: &std::sync::atomic::AtomicUsize,
        completed_targets: &std::sync::atomic::AtomicUsize,
        total_targets: usize,
        total_started: Instant,
        on_progress: Option<ProgressCallback<'_>>,
    ) -> Result<(ArenaIndex, u64, u64), String> {
        let mft_started = Instant::now();
        let vol_path = HSTRING::from(format!("\\\\.\\{letter}:"));
        let handle: HANDLE = unsafe {
            CreateFileW(
                &vol_path,
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                None,
            )
        }
        .map_err(|e| format!("无法打开卷句柄 ({e})"))?;

        // Query USN Journal for exact HighUsn; if the secondary drive has no active USN journal,
        // fall back to `i64::MAX` so `FSCTL_ENUM_USN_DATA` still enumerates the entire MFT!
        let mut journal = USN_JOURNAL_DATA_V0::default();
        let mut bytes_ret = 0u32;
        let high_usn = unsafe {
            if DeviceIoControl(
                handle,
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some(&mut journal as *mut _ as *mut c_void),
                size_of::<USN_JOURNAL_DATA_V0>() as u32,
                Some(&mut bytes_ret),
                None,
            )
            .is_ok()
            {
                journal.NextUsn
            } else {
                log::info!(
                    "FileSearch MFT: {}:\\ USN journal inactive (err={:?}), using HighUsn=i64::MAX",
                    letter,
                    GetLastError()
                );
                i64::MAX
            }
        };

        let mut enum_data = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: high_usn,
        };

        // 1 MiB kernel buffer dramatically reduces DeviceIoControl syscall overhead (16x vs 64 KiB)
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut raw_entries: Vec<RawMftEntry> = Vec::with_capacity(131_072);
        let mut last_report = Instant::now();
        let mut unreported_count = 0usize;

        while raw_entries.len() < max_entries_per_volume {
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    handle,
                    FSCTL_ENUM_USN_DATA,
                    Some(&enum_data as *const _ as *const c_void),
                    size_of::<MFT_ENUM_DATA_V0>() as u32,
                    Some(buffer.as_mut_ptr() as *mut c_void),
                    buffer.len() as u32,
                    Some(&mut returned),
                    None,
                )
                .is_ok()
            };
            if !ok || returned <= 8 {
                break;
            }

            let before_batch = raw_entries.len();
            let next_ref = u64::from_le_bytes(buffer[0..8].try_into().unwrap_or([0; 8]));
            let mut offset = 8usize;
            while offset + size_of::<UsnRecordV2Header>() <= returned as usize {
                let hdr = unsafe { &*(buffer.as_ptr().add(offset) as *const UsnRecordV2Header) };
                if hdr.record_length == 0 || offset + hdr.record_length as usize > returned as usize
                {
                    break;
                }
                if hdr.major_version == 2 {
                    let is_dir = (hdr.file_attributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    if !FilterPolicy::is_cloud_placeholder_attrs(hdr.file_attributes) {
                        let name_start = offset + hdr.file_name_offset as usize;
                        let name_end = name_start + hdr.file_name_length as usize;
                        if name_end <= returned as usize && hdr.file_name_length % 2 == 0 {
                            let u16_slice = unsafe {
                                std::slice::from_raw_parts(
                                    buffer.as_ptr().add(name_start) as *const u16,
                                    (hdr.file_name_length / 2) as usize,
                                )
                            };
                            let name = String::from_utf16_lossy(u16_slice);
                            if !name.is_empty() && !name.starts_with('$') {
                                let unix_secs = if hdr.timestamp > 116_444_736_000_000_000 {
                                    ((hdr.timestamp - 116_444_736_000_000_000) / 10_000_000) as u64
                                } else {
                                    0
                                };
                                raw_entries.push(RawMftEntry {
                                    file_ref: hdr.file_ref & 0x0000_FFFF_FFFF_FFFF,
                                    parent_ref: hdr.parent_file_ref & 0x0000_FFFF_FFFF_FFFF,
                                    name,
                                    is_dir,
                                    modified_secs: unix_secs,
                                });
                            }
                        }
                    }
                }
                offset += hdr.record_length as usize;
            }
            unreported_count += raw_entries.len().saturating_sub(before_batch);
            if let Some(cb) = on_progress {
                if unreported_count > 0 && last_report.elapsed().as_millis() >= 180 {
                    let total_scanned = scanned_entries
                        .fetch_add(unreported_count, std::sync::atomic::Ordering::Relaxed)
                        + unreported_count;
                    unreported_count = 0;
                    cb(IndexProgress {
                        total_targets,
                        completed_targets: completed_targets
                            .load(std::sync::atomic::Ordering::Relaxed),
                        current_target: format!("正在读取 {letter}:\\ MFT..."),
                        scanned_entries: total_scanned,
                        elapsed_ms: total_started.elapsed().as_millis() as u64,
                    });
                    last_report = Instant::now();
                }
            }
            enum_data.StartFileReferenceNumber = next_ref;
        }
        if unreported_count > 0 {
            scanned_entries.fetch_add(unreported_count, std::sync::atomic::Ordering::Relaxed);
        }

        unsafe {
            let _ = CloseHandle(handle);
        }

        let mft_ms = mft_started.elapsed().as_millis() as u64;
        let resolve_started = Instant::now();
        let mut vol_arena = ArenaIndex::with_capacity(raw_entries.len());
        resolve_mft_volume_entries(letter, &raw_entries, policy, &mut vol_arena);
        let resolve_ms = resolve_started.elapsed().as_millis() as u64;

        Ok((vol_arena, mft_ms, resolve_ms))
    }
}

/// Helper to check whether `path` is inside any of `roots`.
pub fn is_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| path.starts_with(r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::search_arena;

    #[test]
    fn mft_multi_volume_frn_isolation_and_topological_resolution() {
        let policy = FilterPolicy::default_lumen();
        let mut arena = ArenaIndex::new();

        // Volume C: child dir (FRN 100) appears BEFORE parent dir (FRN 42), plus orphan dir (FRN 999)
        // and skipped dir `node_modules` (FRN 200) whose child `sub` (FRN 201) appears BEFORE `node_modules`.
        let vol_c = vec![
            RawMftEntry {
                file_ref: 100,
                parent_ref: 42,
                name: "SubC".into(),
                is_dir: true,
                modified_secs: 1000,
            },
            RawMftEntry {
                file_ref: 101,
                parent_ref: 100,
                name: "Item.csv".into(),
                is_dir: false,
                modified_secs: 1000,
            },
            RawMftEntry {
                file_ref: 42,
                parent_ref: NTFS_ROOT_FRN,
                name: "WorkC".into(),
                is_dir: true,
                modified_secs: 1000,
            },
            // Orphan whose parent 8888 does not exist -> must be discarded
            RawMftEntry {
                file_ref: 999,
                parent_ref: 8888,
                name: "CoreTemp.ghost".into(),
                is_dir: true,
                modified_secs: 1000,
            },
            RawMftEntry {
                file_ref: 998,
                parent_ref: 999,
                name: "orphan.txt".into(),
                is_dir: false,
                modified_secs: 1000,
            },
            // Skipped subtree appearing out-of-order -> must be transitively pruned
            RawMftEntry {
                file_ref: 201,
                parent_ref: 200,
                name: "nested".into(),
                is_dir: true,
                modified_secs: 1000,
            },
            RawMftEntry {
                file_ref: 202,
                parent_ref: 201,
                name: "Item.csv".into(),
                is_dir: false,
                modified_secs: 1000,
            },
            RawMftEntry {
                file_ref: 200,
                parent_ref: 42,
                name: "node_modules".into(),
                is_dir: true,
                modified_secs: 1000,
            },
        ];

        // Volume G: intentionally uses the EXACT SAME FRNs (42, 100, 101) as Volume C!
        let vol_g = vec![
            RawMftEntry {
                file_ref: 100,
                parent_ref: 42,
                name: "Config".into(),
                is_dir: true,
                modified_secs: 2000,
            },
            RawMftEntry {
                file_ref: 101,
                parent_ref: 100,
                name: "Item.csv".into(),
                is_dir: false,
                modified_secs: 2000,
            },
            RawMftEntry {
                file_ref: 42,
                parent_ref: NTFS_ROOT_FRN,
                name: "PUBGM_trunk".into(),
                is_dir: true,
                modified_secs: 2000,
            },
        ];

        resolve_mft_volume_entries('C', &vol_c, &policy, &mut arena);
        resolve_mft_volume_entries('G', &vol_g, &policy, &mut arena);

        let hits = search_arena(&arena, "Item.csv", None, 20);
        assert_eq!(hits.len(), 2, "should find exactly 1 Item.csv on C: and 1 on G:");

        let paths: Vec<String> = hits
            .iter()
            .map(|h| h.path.to_string_lossy().to_ascii_lowercase())
            .collect();
        assert!(paths.contains(&"c:\\workc\\subc\\item.csv".to_string()));
        assert!(paths.contains(&"g:\\pubgm_trunk\\config\\item.csv".to_string()));

        // Orphan and skipped subtree must NOT exist
        assert!(search_arena(&arena, "orphan.txt", None, 10).is_empty());
        assert!(search_arena(&arena, "CoreTemp.ghost", None, 10).is_empty());
    }
}
