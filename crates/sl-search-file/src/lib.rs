//! `sl-search-file`: Arke-inspired ultra-lightweight compact Arena file index
//! with concurrent multi-volume NTFS MFT scanning (1 MiB buffer), parallel SIMD
//! `memchr::memmem` search with cooperative generation cancellation, Tab directory
//! scoping, and on-demand offline multi-format previews.
//!
//! Strictly zero `gpui` dependency so all indexing, searching, and preview logic
//! runs completely off the UI thread and can be tested headlessly.

pub mod arena;
pub mod filter_policy;
pub mod preview;
pub mod query;
pub mod scanner;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use notify::RecommendedWatcher;

pub use arena::{ArenaIndex, FileKind, FileNode};
pub use filter_policy::FilterPolicy;
pub use preview::{
    CellTone, FilePreview, FolderChildPreview, TableCell, format_file_size, format_unix_timestamp,
    load_preview,
};
pub use query::{
    DateModifiedFilter, EntryTypeFilter, FileSearchResult, ParsedFileQuery, SearchCancel,
    SizeFilter, search_arena, search_arena_at, search_arena_cancellable,
};
pub use scanner::{
    IndexBackend, IndexProgress, MAX_ENTRIES_PER_VOLUME, VolumeIndexInfo, default_scan_roots,
    is_elevated,
};

/// Live runtime statistics for the file search index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStats {
    pub total_entries: usize,
    pub approx_memory_bytes: usize,
    pub indexing: bool,
    pub backend: IndexBackend,
    pub last_scan_duration_ms: u64,
    pub volumes: Vec<VolumeIndexInfo>,
    pub progress: Option<IndexProgress>,
}

/// Asynchronous search request submitted from the UI thread (0ms blocking).
#[derive(Debug, Clone)]
struct SearchRequest {
    generation: u64,
    query: String,
    scope_dir: Option<PathBuf>,
    limit: usize,
}

/// Asynchronous search response delivered back to the UI thread.
#[derive(Debug, Clone)]
pub struct SearchResponse {
    pub generation: u64,
    pub query: String,
    pub results: Vec<FileSearchResult>,
    pub elapsed_us: u64,
}

/// Thread-safe background file search service shared with the GPUI launcher view.
pub struct FileSearchService {
    index: Arc<RwLock<ArenaIndex>>,
    indexing: Arc<AtomicBool>,
    backend: Arc<RwLock<IndexBackend>>,
    volumes: Arc<RwLock<Vec<VolumeIndexInfo>>>,
    last_scan_duration_ms: Arc<RwLock<u64>>,
    progress: Arc<RwLock<Option<IndexProgress>>>,
    extra_roots: Vec<PathBuf>,
    policy: FilterPolicy,
    changed_tx: flume::Sender<()>,
    changed_rx: flume::Receiver<()>,
    search_gen: Arc<AtomicU64>,
    search_req_tx: flume::Sender<SearchRequest>,
    search_res_rx: flume::Receiver<SearchResponse>,
    _watcher: Mutex<Option<RecommendedWatcher>>,
}

impl FileSearchService {
    /// Start indexing and the dedicated async search worker in background threads.
    ///
    /// Returns immediately so application startup has zero latency impact.
    pub fn start_background(extra_roots: Vec<PathBuf>, policy: FilterPolicy) -> Arc<Self> {
        let (changed_tx, changed_rx) = flume::bounded::<()>(16);
        let (search_req_tx, search_req_rx) = flume::unbounded::<SearchRequest>();
        let (search_res_tx, search_res_rx) = flume::unbounded::<SearchResponse>();
        let index = Arc::new(RwLock::new(ArenaIndex::new()));
        let search_gen = Arc::new(AtomicU64::new(0));

        Self::spawn_search_worker(
            Arc::clone(&index),
            Arc::clone(&search_gen),
            search_req_rx,
            search_res_tx,
        );

        let service = Arc::new(Self {
            index,
            indexing: Arc::new(AtomicBool::new(false)),
            backend: Arc::new(RwLock::new(IndexBackend::JwalkNotify)),
            volumes: Arc::new(RwLock::new(Vec::new())),
            last_scan_duration_ms: Arc::new(RwLock::new(0)),
            progress: Arc::new(RwLock::new(None)),
            extra_roots,
            policy,
            changed_tx,
            changed_rx,
            search_gen,
            search_req_tx,
            search_res_rx,
            _watcher: Mutex::new(None),
        });

        service.spawn_scan_thread();
        service
    }

    fn spawn_search_worker(
        index: Arc<RwLock<ArenaIndex>>,
        search_gen: Arc<AtomicU64>,
        req_rx: flume::Receiver<SearchRequest>,
        res_tx: flume::Sender<SearchResponse>,
    ) {
        let _ = std::thread::Builder::new()
            .name("sl-file-searcher".into())
            .spawn(move || {
                while let Ok(mut req) = req_rx.recv() {
                    // Coalesce burst typing: always jump straight to the newest queued request
                    while let Ok(newer) = req_rx.try_recv() {
                        req = newer;
                    }
                    if req.generation != search_gen.load(Ordering::Relaxed) {
                        continue;
                    }

                    let started = Instant::now();
                    let now_secs = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let cancel = SearchCancel::new(&search_gen, req.generation);

                    let maybe_results = match index.read() {
                        Ok(guard) => query::search_arena_cancellable(
                            &guard,
                            &req.query,
                            req.scope_dir.as_deref(),
                            req.limit,
                            now_secs,
                            Some(cancel),
                        ),
                        Err(_) => Some(Vec::new()),
                    };

                    if let Some(results) = maybe_results {
                        if req.generation == search_gen.load(Ordering::Relaxed) {
                            let _ = res_tx.send(SearchResponse {
                                generation: req.generation,
                                query: req.query,
                                results,
                                elapsed_us: started.elapsed().as_micros() as u64,
                            });
                        }
                    }
                }
            });
    }

    /// Submit a non-blocking search request from the UI thread (returns in < 1 µs).
    ///
    /// Automatically cancels any older in-flight query via `search_gen`.
    pub fn submit_search(
        &self,
        query: String,
        scope_dir: Option<PathBuf>,
        limit: usize,
    ) -> u64 {
        let generation = self.search_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.search_req_tx.send(SearchRequest {
            generation,
            query,
            scope_dir,
            limit,
        });
        generation
    }

    /// Receiver for completed asynchronous search responses.
    pub fn search_result_receiver(&self) -> flume::Receiver<SearchResponse> {
        self.search_res_rx.clone()
    }

    /// Trigger an asynchronous full rebuild of the file index (e.g. from Settings -> 立即重建索引).
    /// No-op if a scan is already in progress.
    pub fn rebuild_index(self: &Arc<Self>) -> bool {
        if self.indexing.load(Ordering::SeqCst) {
            return false;
        }
        self.spawn_scan_thread();
        true
    }

    fn spawn_scan_thread(self: &Arc<Self>) {
        if self
            .indexing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let svc = Arc::clone(self);
        let _ = svc.changed_tx.try_send(());

        let _ = std::thread::Builder::new()
            .name("sl-file-indexer".into())
            .spawn(move || {
                let started = Instant::now();
                let report_progress = |p: IndexProgress| {
                    if let Ok(mut slot) = svc.progress.write() {
                        *slot = Some(p);
                    }
                    let _ = svc.changed_tx.try_send(());
                };

                // Track A: Concurrent multi-volume NTFS MFT scan (1 MiB buffer) when elevated
                if let Some((mft_arena, vol_infos)) = scanner::try_scan_ntfs_mft_with_progress(
                    &svc.policy,
                    MAX_ENTRIES_PER_VOLUME,
                    Some(&report_progress),
                ) {
                    let total_ms = started.elapsed().as_millis() as u64;
                    if let Ok(mut guard) = svc.index.write() {
                        *guard = mft_arena;
                    }
                    if let Ok(mut b) = svc.backend.write() {
                        *b = IndexBackend::NtfsMft;
                    }
                    if let Ok(mut v) = svc.volumes.write() {
                        *v = vol_infos;
                    }
                    if let Ok(mut d) = svc.last_scan_duration_ms.write() {
                        *d = total_ms;
                    }
                    if let Ok(mut slot) = svc.progress.write() {
                        *slot = None;
                    }
                    svc.indexing.store(false, Ordering::SeqCst);
                    let _ = svc.changed_tx.try_send(());

                    let roots = scanner::default_scan_roots(&svc.extra_roots);
                    if let Some(w) = scanner::spawn_notify_watcher(
                        roots,
                        svc.policy.clone(),
                        Arc::clone(&svc.index),
                        svc.changed_tx.clone(),
                    ) {
                        if let Ok(mut slot) = svc._watcher.lock() {
                            *slot = Some(w);
                        }
                    }
                    return;
                }

                // Track B: Standard-privilege parallel jwalk + notify watcher
                let roots = scanner::default_scan_roots(&svc.extra_roots);
                let (built, vol_infos) = scanner::scan_roots_jwalk_with_progress(
                    &roots,
                    &svc.policy,
                    250_000,
                    Some(&report_progress),
                );
                let total_ms = started.elapsed().as_millis() as u64;
                if let Ok(mut guard) = svc.index.write() {
                    *guard = built;
                }
                if let Ok(mut b) = svc.backend.write() {
                    *b = IndexBackend::JwalkNotify;
                }
                if let Ok(mut v) = svc.volumes.write() {
                    *v = vol_infos;
                }
                if let Ok(mut d) = svc.last_scan_duration_ms.write() {
                    *d = total_ms;
                }
                if let Ok(mut slot) = svc.progress.write() {
                    *slot = None;
                }
                svc.indexing.store(false, Ordering::SeqCst);
                let _ = svc.changed_tx.try_send(());

                if let Some(w) = scanner::spawn_notify_watcher(
                    roots,
                    svc.policy.clone(),
                    Arc::clone(&svc.index),
                    svc.changed_tx.clone(),
                ) {
                    if let Ok(mut slot) = svc._watcher.lock() {
                        *slot = Some(w);
                    }
                }
            });
    }

    /// Build a synchronous in-memory service over explicit roots (used for unit tests).
    pub fn from_roots_sync(roots: &[PathBuf], policy: FilterPolicy) -> Self {
        let (built, vol_infos) = scanner::scan_roots_jwalk_with_stats(roots, &policy, 250_000);
        let (tx, rx) = flume::bounded(4);
        let (req_tx, req_rx) = flume::unbounded();
        let (res_tx, res_rx) = flume::unbounded();
        let index = Arc::new(RwLock::new(built));
        let search_gen = Arc::new(AtomicU64::new(0));
        Self::spawn_search_worker(Arc::clone(&index), Arc::clone(&search_gen), req_rx, res_tx);
        Self {
            index,
            indexing: Arc::new(AtomicBool::new(false)),
            backend: Arc::new(RwLock::new(IndexBackend::JwalkNotify)),
            volumes: Arc::new(RwLock::new(vol_infos)),
            last_scan_duration_ms: Arc::new(RwLock::new(0)),
            progress: Arc::new(RwLock::new(None)),
            extra_roots: roots.to_vec(),
            policy,
            changed_tx: tx,
            changed_rx: rx,
            search_gen,
            search_req_tx: req_tx,
            search_res_rx: res_rx,
            _watcher: Mutex::new(None),
        }
    }

    /// Receiver notified whenever initial indexing finishes, rebuild starts/ends, or file changes arrive.
    pub fn change_receiver(&self) -> flume::Receiver<()> {
        self.changed_rx.clone()
    }

    /// Execute a synchronous Everything-style query (primarily for unit tests).
    pub fn search(
        &self,
        query: &str,
        scope_dir: Option<&Path>,
        limit: usize,
    ) -> Vec<FileSearchResult> {
        let Ok(guard) = self.index.read() else {
            return Vec::new();
        };
        query::search_arena(&guard, query, scope_dir, limit)
    }

    /// Return current index statistics including per-volume diagnostics.
    pub fn stats(&self) -> IndexStats {
        let (total_entries, approx_memory_bytes) = self
            .index
            .read()
            .map(|g| (g.len(), g.approx_memory_bytes()))
            .unwrap_or((0, 0));
        let backend = self
            .backend
            .read()
            .map(|b| *b)
            .unwrap_or(IndexBackend::JwalkNotify);
        let volumes = self
            .volumes
            .read()
            .map(|v| v.clone())
            .unwrap_or_default();
        let last_scan_duration_ms = self
            .last_scan_duration_ms
            .read()
            .map(|d| *d)
            .unwrap_or(0);
        let progress = self.progress.read().ok().and_then(|p| p.clone());
        IndexStats {
            total_entries,
            approx_memory_bytes,
            indexing: self.indexing.load(Ordering::SeqCst),
            backend,
            last_scan_duration_ms,
            volumes,
            progress,
        }
    }

    /// Load an on-demand offline preview for a single selected file.
    pub fn load_preview(&self, path: &Path, sheet_index: usize) -> FilePreview {
        preview::load_preview(path, sheet_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_temp_tree_skips_noise_and_supports_scope_drilldown() {
        let tmp = std::env::temp_dir().join(format!("sl_search_svc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Finance")).expect("mkdir Finance");
        std::fs::create_dir_all(tmp.join("Design")).expect("mkdir Design");
        std::fs::create_dir_all(tmp.join("node_modules/pkg")).expect("mkdir node_modules");
        std::fs::create_dir_all(tmp.join(".git/objects")).expect("mkdir .git");

        std::fs::write(tmp.join("Finance/2026-预算对比.csv"), "a,b\n1,2\n").expect("write csv");
        std::fs::write(tmp.join("Finance/华东区预算复盘.md"), "# 复盘").expect("write md");
        std::fs::write(tmp.join("Design/2026-预算海报.png"), [0u8; 16]).expect("write png");
        std::fs::write(tmp.join("node_modules/pkg/预算.js"), "console.log(1)").expect("write nm");
        std::fs::write(tmp.join(".git/objects/预算"), "git").expect("write git");

        let svc = FileSearchService::from_roots_sync(&[tmp.clone()], FilterPolicy::default_lumen());
        let stats = svc.stats();
        assert!(!stats.indexing);
        assert!(stats.total_entries >= 4);
        assert_eq!(stats.volumes.len(), 1);

        // node_modules and .git must be skipped
        let all_budget = svc.search("预算", None, 20);
        assert_eq!(all_budget.len(), 3);
        assert!(
            all_budget
                .iter()
                .all(|r| !r.path.to_string_lossy().contains("node_modules")
                    && !r.path.to_string_lossy().contains(".git"))
        );

        // Tab directory scope to Finance: only 2 files inside Finance
        let finance_budget = svc.search("预算", Some(&tmp.join("Finance")), 20);
        assert_eq!(finance_budget.len(), 2);

        // Extension filter inside Finance
        let finance_md = svc.search("ext:md 预算", Some(&tmp.join("Finance")), 20);
        assert_eq!(finance_md.len(), 1);
        assert_eq!(finance_md[0].name, "华东区预算复盘.md");

        // Async worker roundtrip test
        let rx = svc.search_result_receiver();
        let gen_id = svc.submit_search("ext:md 预算".into(), Some(tmp.join("Finance")), 20);
        let resp = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("receive async search response");
        assert_eq!(resp.generation, gen_id);
        assert_eq!(resp.results.len(), 1);
        assert_eq!(resp.results[0].name, "华东区预算复盘.md");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
