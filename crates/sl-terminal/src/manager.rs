//! ConPTY session manager: spawns shells, binds Win32 Job Objects, streams output
//! into `alacritty_terminal`, auto-reclaims finished sessions, and maintains history.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use sl_protocol::{WidgetCard, WidgetKind, WidgetStatus};

use crate::history::{
    MAX_OUTPUT_BYTES, ShellHistoryEntry, ShellHistoryStore, UNREAD_COMPLETED_WINDOW_SECS,
    format_duration_compact, now_unix_secs,
};
use crate::job::ProcessJob;
use crate::sentinel::CommandDoneScanner;
use crate::shell::ShellKind;
use crate::vte::{TerminalSnapshot, VteScreen};

const DEFAULT_COLS: u16 = 96;
const DEFAULT_ROWS: u16 = 26;
const MAX_FINISHED_SESSIONS: usize = 16;
/// Coalescing window for high-frequency PTY screen updates (~120fps cap, 0ms leading edge).
const SCREEN_COALESCE_INTERVAL: Duration = Duration::from_millis(8);
/// Coalescing window for main-panel widget `last_line` summaries.
const SUMMARY_NOTIFY_INTERVAL: Duration = Duration::from_millis(120);
/// Sentinel value indicating no OSC `SL_DONE` exit code has been recorded yet.
const NO_SENTINEL_EXIT: i32 = i32::MIN;
/// Grace timeout after sending `exit\r` on `SL_DONE` before forcing Job Object termination.
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_millis(600);

/// Lifecycle state of a managed terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Running,
    WaitingInput,
    Exited(i32),
}

impl SessionState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Running | Self::WaitingInput)
    }
}

/// Lightweight read-only summary of a terminal session for UI rendering.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub shell: ShellKind,
    pub command: String,
    pub display_title: String,
    pub is_interactive: bool,
    pub working_dir: PathBuf,
    pub pid: Option<u32>,
    pub state: SessionState,
    pub elapsed_secs: u64,
    pub duration_ms: u64,
    pub last_line: String,
    pub auto_close: bool,
    pub cleaned_up: bool,
}

impl SessionSummary {
    /// Convert an active shell session into a `WidgetCard` for the main panel's
    /// Custom Widget Slot.
    pub fn to_widget_card(&self) -> WidgetCard {
        let status = match self.state {
            SessionState::Running => WidgetStatus::Running,
            SessionState::WaitingInput => WidgetStatus::WaitingInput,
            SessionState::Exited(0) => WidgetStatus::Completed,
            SessionState::Exited(_) => WidgetStatus::Error,
        };

        let subtitle = if self.last_line.is_empty() {
            match self.state {
                SessionState::Running => "正在执行...".into(),
                SessionState::WaitingInput => "等待输入".into(),
                SessionState::Exited(code) => format!("已退出 ({code})"),
            }
        } else {
            self.last_line.clone()
        };

        let badge = match self.state {
            SessionState::WaitingInput => Some("等待输入".into()),
            _ => Some(format_elapsed_mmss(self.elapsed_secs)),
        };

        WidgetCard {
            id: format!("shell:{}", self.id),
            title: self.display_title.clone(),
            subtitle,
            badge,
            status,
            elapsed_secs: self.elapsed_secs,
            kind: WidgetKind::ShellProcess {
                shell_name: self.shell.badge().into(),
                session_id: self.id.clone(),
                command: self.command.clone(),
            },
        }
    }

    pub fn formatted_elapsed(&self) -> String {
        format_elapsed_mmss(self.elapsed_secs)
    }

    pub fn formatted_duration(&self) -> String {
        format_duration_compact(self.duration_ms)
    }
}

/// Notifications pushed from background PTY reader/waiter threads to the UI layer.
#[derive(Debug, Clone)]
pub enum TerminalEvent {
    /// High-frequency VTE screen update for a single session (leading-edge 0ms + 8ms trailing coalesce).
    ScreenUpdated {
        session_id: String,
    },
    /// Low-frequency session list / metadata update (spawn, kill, exit, summary line change).
    SessionsChanged,
    SessionExited {
        session_id: String,
        exit_code: i32,
    },
}

/// Lock-free / decoupled metadata stored alongside each `Mutex<SessionRuntime>`.
struct SessionEntry {
    runtime: Arc<Mutex<SessionRuntime>>,
    /// Dedicated non-blocking channel to the session's PTY writer thread (zero lock contention with VTE).
    input_tx: Mutex<Option<flume::Sender<Vec<u8>>>>,
    /// Monotonically incremented whenever VTE screen content or scroll changes.
    screen_gen: Arc<AtomicU64>,
    /// Per-session "完结自动关闭" toggle (`true` by default for `>`, `false` by default for `+`).
    auto_close: Arc<AtomicBool>,
    /// True once a command has been submitted (`true` immediately for `>`, set on Enter for `+`).
    has_submitted_command: Arc<AtomicBool>,
    /// Exit code reported by `SL_DONE` / `OSC 133;D` when graceful `exit\r` is triggered.
    sentinel_exit_code: Arc<AtomicI32>,
    /// Set to `true` once the PTY reader loop drains to EOF.
    reader_eof: Arc<AtomicBool>,
}

struct SessionRuntime {
    id: String,
    shell: ShellKind,
    command: String,
    is_interactive: bool,
    working_dir: PathBuf,
    pid: Option<u32>,
    started_at: Instant,
    finished_at: Option<Instant>,
    last_output_at: Instant,
    state: SessionState,
    last_line: String,
    cleaned_up: bool,
    vte: VteScreen,
    master: Option<Box<dyn MasterPty + Send>>,
    job: Option<ProcessJob>,
}

impl SessionRuntime {
    fn summary(&self, auto_close: bool) -> SessionSummary {
        let now = Instant::now();
        let elapsed = match self.finished_at {
            Some(done) => done.saturating_duration_since(self.started_at),
            None => now.saturating_duration_since(self.started_at),
        };

        let effective_state = match self.state {
            SessionState::Running
                if now.saturating_duration_since(self.last_output_at)
                    > Duration::from_millis(1200)
                    && looks_like_input_prompt(&self.last_line) =>
            {
                SessionState::WaitingInput
            }
            other => other,
        };

        let display_title = if self.command.trim().is_empty() {
            self.shell.display_name().to_string()
        } else {
            self.command.clone()
        };

        SessionSummary {
            id: self.id.clone(),
            shell: self.shell,
            command: self.command.clone(),
            display_title,
            is_interactive: self.is_interactive,
            working_dir: self.working_dir.clone(),
            pid: self.pid,
            state: effective_state,
            elapsed_secs: elapsed.as_secs(),
            duration_ms: elapsed.as_millis() as u64,
            last_line: self.last_line.clone(),
            auto_close,
            cleaned_up: self.cleaned_up,
        }
    }

    fn reclaim_resources(&mut self) {
        self.master = None;
        if let Some(job) = self.job.take() {
            job.terminate();
            drop(job);
        }
        self.cleaned_up = true;
    }
}

/// Shared leading-edge + 8ms trailing-edge notifier ensuring the first keystroke chunk
/// triggers a 0ms immediate UI redraw and any follow-up ConPTY chunks arrive within <= 8ms.
struct ScreenNotifier {
    dirty: Mutex<(HashSet<String>, bool)>,
    cv: Condvar,
}

impl ScreenNotifier {
    fn spawn(event_tx: flume::Sender<TerminalEvent>) -> Arc<Self> {
        let notifier = Arc::new(Self {
            dirty: Mutex::new((HashSet::new(), false)),
            cv: Condvar::new(),
        });
        let worker_ref = Arc::clone(&notifier);
        std::thread::Builder::new()
            .name("sl-term-coalescer".into())
            .spawn(move || {
                let mut last_flush = Instant::now() - Duration::from_secs(1);
                loop {
                    let batch: Vec<String> = {
                        let mut guard = worker_ref.dirty.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.0.is_empty() && !guard.1 {
                            guard = worker_ref.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.1 && guard.0.is_empty() {
                            break;
                        }

                        // Leading-edge: if >= 8ms since last flush, deliver immediately (0ms wait!).
                        // Trailing-edge: if < 8ms, wait only the remaining window so follow-up
                        // ConPTY chunks (e.g. echoed char + cursor show) are NEVER dropped.
                        let elapsed = last_flush.elapsed();
                        if elapsed < SCREEN_COALESCE_INTERVAL {
                            let wait_dur = SCREEN_COALESCE_INTERVAL - elapsed;
                            let (g, _) = worker_ref
                                .cv
                                .wait_timeout(guard, wait_dur)
                                .unwrap_or_else(|e| e.into_inner());
                            guard = g;
                        }
                        guard.0.drain().collect()
                    };

                    last_flush = Instant::now();
                    for session_id in batch {
                        let _ = event_tx.send(TerminalEvent::ScreenUpdated { session_id });
                    }
                }
            })
            .ok();
        notifier
    }

    fn mark_dirty(&self, session_id: &str) {
        let mut guard = self.dirty.lock().unwrap_or_else(|e| e.into_inner());
        let was_empty = guard.0.is_empty();
        guard.0.insert(session_id.to_string());
        if was_empty {
            self.cv.notify_one();
        }
    }

    fn shutdown(&self) {
        let mut guard = self.dirty.lock().unwrap_or_else(|e| e.into_inner());
        guard.1 = true;
        self.cv.notify_all();
    }
}

/// Thread-safe manager owning all ConPTY shell sessions and command history.
pub struct TerminalManager {
    sessions: Arc<Mutex<HashMap<String, Arc<SessionEntry>>>>,
    session_order: Arc<Mutex<Vec<String>>>,
    next_id: AtomicU64,
    default_shell: Mutex<ShellKind>,
    history: Arc<Mutex<ShellHistoryStore>>,
    history_path: PathBuf,
    event_tx: flume::Sender<TerminalEvent>,
    event_rx: flume::Receiver<TerminalEvent>,
    screen_notifier: Arc<ScreenNotifier>,
}

impl TerminalManager {
    pub fn new(default_shell: ShellKind, history_path: PathBuf) -> Self {
        let history = ShellHistoryStore::load_or_default(&history_path);
        let (event_tx, event_rx) = flume::unbounded();
        let screen_notifier = ScreenNotifier::spawn(event_tx.clone());

        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            session_order: Arc::new(Mutex::new(Vec::new())),
            next_id: AtomicU64::new(1),
            default_shell: Mutex::new(default_shell),
            history: Arc::new(Mutex::new(history)),
            history_path,
            event_tx,
            event_rx,
            screen_notifier,
        }
    }

    /// Event receiver for subscribing to session output/lifecycle updates.
    pub fn event_receiver(&self) -> flume::Receiver<TerminalEvent> {
        self.event_rx.clone()
    }

    pub fn default_shell(&self) -> ShellKind {
        *self.default_shell.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_default_shell(&self, shell: ShellKind) {
        *self.default_shell.lock().unwrap_or_else(|e| e.into_inner()) = shell;
    }

    /// Toggle per-session "完结自动关闭" without affecting any other session.
    /// Returns the new `auto_close` value if the session exists.
    pub fn toggle_session_auto_close(&self, session_id: &str) -> Option<bool> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        }?;
        let prev = entry.auto_close.fetch_xor(true, Ordering::SeqCst);
        let next = !prev;
        let _ = self.event_tx.send(TerminalEvent::SessionsChanged);
        Some(next)
    }

    /// Explicitly set per-session "完结自动关闭" without affecting other sessions.
    pub fn set_session_auto_close(&self, session_id: &str, enabled: bool) -> Option<bool> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        }?;
        entry.auto_close.store(enabled, Ordering::SeqCst);
        let _ = self.event_tx.send(TerminalEvent::SessionsChanged);
        Some(enabled)
    }

    /// Spawn a one-shot `>` shell command in ConPTY and record it in history.
    pub fn spawn_command(
        &self,
        command: &str,
        shell: Option<ShellKind>,
        working_dir: Option<PathBuf>,
    ) -> Result<String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("命令不能为空"));
        }
        let shell = shell.unwrap_or_else(|| self.default_shell());
        let cwd = working_dir.unwrap_or_else(default_working_dir);

        // Persist command history immediately
        {
            let mut hist = self.history.lock().unwrap_or_else(|e| e.into_inner());
            hist.record(trimmed, shell, Some(cwd.to_string_lossy().into_owned()));
            if let Err(err) = hist.save(&self.history_path) {
                log::warn!("Failed to persist shell history: {err}");
            }
        }

        self.spawn_internal(shell, Some(trimmed.to_string()), cwd)
    }

    /// Spawn a new interactive shell session (used by the `+` button in the terminal sidebar).
    pub fn spawn_interactive(
        &self,
        shell: Option<ShellKind>,
        working_dir: Option<PathBuf>,
    ) -> Result<String> {
        let shell = shell.unwrap_or_else(|| self.default_shell());
        let cwd = working_dir.unwrap_or_else(default_working_dir);
        self.spawn_internal(shell, None, cwd)
    }

    fn spawn_internal(
        &self,
        shell: ShellKind,
        command: Option<String>,
        working_dir: PathBuf,
    ) -> Result<String> {
        let is_interactive = command.is_none();
        // `>` quick commands default to auto_close = true; manual `+` interactive shells default to false.
        let default_auto_close = !is_interactive;
        let spec = shell.build_managed_command_spec(command.as_deref());
        let session_id = format!("shell-{}", self.next_id.fetch_add(1, Ordering::SeqCst));

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: DEFAULT_ROWS,
                cols: DEFAULT_COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("Failed to open ConPTY")?;

        let mut cmd_builder = CommandBuilder::new(&spec.program);
        for arg in &spec.args {
            cmd_builder.arg(arg);
        }
        if working_dir.is_dir() {
            cmd_builder.cwd(&working_dir);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd_builder)
            .with_context(|| format!("Failed to spawn {} via ConPTY", spec.program))?;
        drop(pair.slave);

        let pid = child.process_id();
        let job = match ProcessJob::new() {
            Ok(j) => {
                if let Some(p) = pid {
                    if let Err(err) = j.assign_pid(p) {
                        log::warn!(
                            "Failed to assign PID {p} to Job Object for session {session_id}: {err}"
                        );
                    }
                }
                Some(j)
            }
            Err(err) => {
                log::warn!("Failed to create Win32 Job Object for session {session_id}: {err}");
                None
            }
        };

        let mut reader = pair
            .master
            .try_clone_reader()
            .context("Failed to clone ConPTY reader")?;
        let mut writer = pair
            .master
            .take_writer()
            .context("Failed to take ConPTY writer")?;

        // Dedicated non-blocking channel for BOTH user keystrokes AND VTE DSR replies.
        let (input_tx, input_rx) = flume::unbounded::<Vec<u8>>();
        let vte = VteScreen::new(DEFAULT_COLS, DEFAULT_ROWS, input_tx.clone());
        let screen_gen = Arc::new(AtomicU64::new(1));
        let auto_close_flag = Arc::new(AtomicBool::new(default_auto_close));
        let has_submitted_flag = Arc::new(AtomicBool::new(!is_interactive));
        let sentinel_exit_code = Arc::new(AtomicI32::new(NO_SENTINEL_EXIT));
        let reader_eof = Arc::new(AtomicBool::new(false));

        let runtime = Arc::new(Mutex::new(SessionRuntime {
            id: session_id.clone(),
            shell,
            command: command.clone().unwrap_or_default(),
            is_interactive,
            working_dir,
            pid,
            started_at: Instant::now(),
            finished_at: None,
            last_output_at: Instant::now(),
            state: SessionState::Running,
            last_line: String::new(),
            cleaned_up: false,
            vte,
            master: Some(pair.master),
            job,
        }));

        let entry = Arc::new(SessionEntry {
            runtime: Arc::clone(&runtime),
            input_tx: Mutex::new(Some(input_tx)),
            screen_gen: Arc::clone(&screen_gen),
            auto_close: Arc::clone(&auto_close_flag),
            has_submitted_command: Arc::clone(&has_submitted_flag),
            sentinel_exit_code: Arc::clone(&sentinel_exit_code),
            reader_eof: Arc::clone(&reader_eof),
        });

        {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.insert(session_id.clone(), Arc::clone(&entry));
        }
        {
            let mut order = self.session_order.lock().unwrap_or_else(|e| e.into_inner());
            order.insert(0, session_id.clone());
        }

        log::info!(
            "Spawned ConPTY session {} (shell={}, pid={:?}, interactive={}, auto_close={}, cmd={:?})",
            session_id,
            shell.badge(),
            pid,
            is_interactive,
            default_auto_close,
            command
        );

        let _ = self.event_tx.send(TerminalEvent::SessionsChanged);

        // Background thread 1: dedicated non-blocking PTY writer (keyboard input + VTE replies)
        {
            std::thread::Builder::new()
                .name(format!("pty-write-{session_id}"))
                .spawn(move || {
                    while let Ok(bytes) = input_rx.recv() {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                        while let Ok(more) = input_rx.try_recv() {
                            if writer.write_all(&more).is_err() {
                                return;
                            }
                        }
                        if writer.flush().is_err() {
                            break;
                        }
                    }
                })
                .ok();
        }

        // Background thread 2: stream ConPTY stdout/stderr into `alacritty_terminal` & scan OSC sentinels
        {
            let entry_ref = Arc::clone(&entry);
            let runtime_ref = Arc::clone(&runtime);
            let gen_ref = Arc::clone(&screen_gen);
            let notifier_ref = Arc::clone(&self.screen_notifier);
            let event_tx = self.event_tx.clone();
            let history_ref = Arc::clone(&self.history);
            let history_path = self.history_path.clone();
            let sessions_ref = Arc::clone(&self.sessions);
            let order_ref = Arc::clone(&self.session_order);
            let sid = session_id.clone();

            std::thread::Builder::new()
                .name(format!("pty-read-{sid}"))
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    let mut scanner = CommandDoneScanner::new();
                    let mut last_summary_notify = Instant::now() - Duration::from_secs(1);

                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let chunk = &buf[..n];
                                let done_exit_code = scanner.feed(chunk);

                                let summary_changed = {
                                    let mut guard =
                                        runtime_ref.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.vte.advance(chunk);
                                    guard.last_output_at = Instant::now();
                                    if guard.state == SessionState::WaitingInput {
                                        guard.state = SessionState::Running;
                                    }
                                    let latest = guard.vte.latest_non_empty_line();
                                    if !latest.is_empty() && latest != guard.last_line {
                                        guard.last_line = latest;
                                        true
                                    } else {
                                        false
                                    }
                                };

                                // Leading-edge 0ms / <= 8ms trailing-edge screen redraw
                                gen_ref.fetch_add(1, Ordering::Release);
                                notifier_ref.mark_dirty(&sid);

                                // Handle hidden OSC command-completion sentinel (`SL_DONE` / `OSC 133;D`)
                                if let Some(exit_code) = done_exit_code {
                                    if entry_ref.has_submitted_command.load(Ordering::Acquire) {
                                        if entry_ref.auto_close.load(Ordering::Acquire) {
                                            // Record exact command exit code and ask shell to exit
                                            // gracefully (`exit\r`) so ConPTY drains all remaining
                                            // buffered bytes cleanly before EOF.
                                            let prev = entry_ref.sentinel_exit_code.swap(
                                                exit_code,
                                                Ordering::SeqCst,
                                            );
                                            if prev == NO_SENTINEL_EXIT {
                                                let tx_opt = entry_ref
                                                    .input_tx
                                                    .lock()
                                                    .unwrap_or_else(|e| e.into_inner())
                                                    .clone();
                                                if let Some(tx) = tx_opt {
                                                    let _ = tx.send(b"exit\r".to_vec());
                                                }
                                                // Fallback timeout: force-finalize if shell ignores `exit\r`
                                                let fb_sid = sid.clone();
                                                let fb_entry = Arc::clone(&entry_ref);
                                                let fb_rt = Arc::clone(&runtime_ref);
                                                let fb_gen = Arc::clone(&gen_ref);
                                                let fb_not = Arc::clone(&notifier_ref);
                                                let fb_ev = event_tx.clone();
                                                let fb_hist = Arc::clone(&history_ref);
                                                let fb_hpath = history_path.clone();
                                                let fb_sess = Arc::clone(&sessions_ref);
                                                let fb_ord = Arc::clone(&order_ref);
                                                std::thread::Builder::new()
                                                    .name(format!("pty-grace-{fb_sid}"))
                                                    .spawn(move || {
                                                        std::thread::sleep(GRACEFUL_EXIT_TIMEOUT);
                                                        finalize_session_on_done(
                                                            &fb_sid,
                                                            exit_code,
                                                            &fb_entry,
                                                            &fb_rt,
                                                            &fb_gen,
                                                            &fb_not,
                                                            &fb_ev,
                                                            &fb_hist,
                                                            &fb_hpath,
                                                            &fb_sess,
                                                            &fb_ord,
                                                        );
                                                    })
                                                    .ok();
                                            }
                                        } else {
                                            // Keep interactive shell open; wait for next submitted command
                                            entry_ref
                                                .has_submitted_command
                                                .store(false, Ordering::Release);
                                        }
                                    }
                                }

                                if summary_changed
                                    && last_summary_notify.elapsed() >= SUMMARY_NOTIFY_INTERVAL
                                {
                                    last_summary_notify = Instant::now();
                                    let _ = event_tx.send(TerminalEvent::SessionsChanged);
                                }
                            }
                            Err(_) => break,
                        }
                    }

                    entry_ref.reader_eof.store(true, Ordering::Release);
                    gen_ref.fetch_add(1, Ordering::Release);
                    notifier_ref.mark_dirty(&sid);
                    let _ = event_tx.send(TerminalEvent::SessionsChanged);
                })
                .ok();
        }

        // Background thread 3: await natural child exit and auto-reclaim ConPTY + Job Object
        {
            let entry_ref = Arc::clone(&entry);
            let runtime_ref = Arc::clone(&runtime);
            let gen_ref = Arc::clone(&screen_gen);
            let notifier_ref = Arc::clone(&self.screen_notifier);
            let event_tx = self.event_tx.clone();
            let history_ref = Arc::clone(&self.history);
            let history_path = self.history_path.clone();
            let sessions_ref = Arc::clone(&self.sessions);
            let order_ref = Arc::clone(&self.session_order);
            let sid = session_id.clone();

            std::thread::Builder::new()
                .name(format!("pty-wait-{sid}"))
                .spawn(move || {
                    let process_exit_code = match child.wait() {
                        Ok(status) => status.exit_code() as i32,
                        Err(_) => -1,
                    };

                    // Wait for reader thread to drain ConPTY EOF (up to 250ms) so zero trailing
                    // output lines are lost before capturing `full_text_output()`.
                    let drain_deadline = Instant::now() + Duration::from_millis(250);
                    while !entry_ref.reader_eof.load(Ordering::Acquire)
                        && Instant::now() < drain_deadline
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }

                    let sentinel_code = entry_ref.sentinel_exit_code.load(Ordering::Acquire);
                    let final_exit_code = if sentinel_code != NO_SENTINEL_EXIT {
                        sentinel_code
                    } else {
                        process_exit_code
                    };

                    finalize_session_on_done(
                        &sid,
                        final_exit_code,
                        &entry_ref,
                        &runtime_ref,
                        &gen_ref,
                        &notifier_ref,
                        &event_tx,
                        &history_ref,
                        &history_path,
                        &sessions_ref,
                        &order_ref,
                    );
                })
                .ok();
        }

        Ok(session_id)
    }

    /// Lock-free / non-blocking write of keyboard/control bytes to the session's PTY writer thread.
    pub fn send_input(&self, session_id: &str, data: &[u8]) -> Result<()> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        }
        .ok_or_else(|| anyhow!("会话不存在: {session_id}"))?;

        if data.contains(&b'\r') || data.contains(&b'\n') {
            entry.has_submitted_command.store(true, Ordering::Release);
        }

        let tx_opt = entry
            .input_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(tx) = tx_opt {
            tx.send(data.to_vec())
                .map_err(|_| anyhow!("会话已结束，无法输入"))?;
            Ok(())
        } else {
            Err(anyhow!("会话已结束，无法输入"))
        }
    }

    /// Lock-free screen content generation counter for snapshot caching in the UI layer.
    pub fn screen_generation(&self, session_id: &str) -> u64 {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        };
        entry
            .map(|e| e.screen_gen.load(Ordering::Acquire))
            .unwrap_or(0)
    }

    /// Resize both ConPTY and `alacritty_terminal` grid.
    pub fn resize(&self, session_id: &str, cols: u16, rows: u16) -> Result<()> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        };
        if let Some(entry) = entry {
            let mut guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
            guard.vte.resize(cols, rows);
            if let Some(master) = guard.master.as_ref() {
                let _ = master.resize(PtySize {
                    rows: rows.max(5),
                    cols: cols.max(20),
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
            entry.screen_gen.fetch_add(1, Ordering::Release);
            self.screen_notifier.mark_dirty(session_id);
        }
        Ok(())
    }

    /// Scroll a session's terminal viewport (`delta > 0` up into scrollback, `delta < 0` down).
    pub fn scroll(&self, session_id: &str, delta: i32) {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        };
        if let Some(entry) = entry {
            let mut guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
            guard.vte.scroll_display(delta);
            entry.screen_gen.fetch_add(1, Ordering::Release);
        }
    }

    /// Explicitly terminate a session and kill its entire process tree via Job Object.
    pub fn kill_session(&self, session_id: &str) -> bool {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        };
        let Some(entry) = entry else {
            return false;
        };

        entry
            .input_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();

        {
            let mut guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if guard.state.is_active() {
                guard.state = SessionState::Exited(-1);
                guard.finished_at = Some(Instant::now());
            }
            guard.reclaim_resources();
        }
        entry.screen_gen.fetch_add(1, Ordering::Release);

        log::info!("Terminated ConPTY session {} via Job Object", session_id);
        let _ = self.event_tx.send(TerminalEvent::SessionsChanged);
        true
    }

    /// Terminate all active sessions (called when the application exits).
    pub fn kill_all(&self) {
        let entries: Vec<Arc<SessionEntry>> = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.values().cloned().collect()
        };
        for entry in entries {
            entry
                .input_tx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let mut guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if guard.state.is_active() {
                guard.state = SessionState::Exited(-1);
                guard.finished_at = Some(Instant::now());
            }
            guard.reclaim_resources();
        }
        self.screen_notifier.shutdown();
    }

    /// Return summaries of currently active (running / waiting input) sessions.
    pub fn active_sessions(&self) -> Vec<SessionSummary> {
        self.all_sessions_ordered()
            .into_iter()
            .filter(|s| s.state.is_active())
            .collect()
    }

    /// Return summaries of finished/exited sessions.
    pub fn finished_sessions(&self) -> Vec<SessionSummary> {
        self.all_sessions_ordered()
            .into_iter()
            .filter(|s| !s.state.is_active())
            .collect()
    }

    /// Lookup a single session summary by ID.
    pub fn session_summary(&self, session_id: &str) -> Option<SessionSummary> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        }?;
        let auto_close = entry.auto_close.load(Ordering::Acquire);
        let guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
        Some(guard.summary(auto_close))
    }

    /// Capture a GPUI-ready snapshot of the session's TrueColor VTE screen.
    pub fn snapshot(&self, session_id: &str) -> Option<TerminalSnapshot> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        }?;
        let guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
        Some(guard.vte.snapshot())
    }

    /// Read all visible text of a session (primarily for diagnostics and automated tests).
    pub fn visible_text(&self, session_id: &str) -> Option<String> {
        let entry = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            sessions.get(session_id).cloned()
        }?;
        let guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
        Some(guard.vte.visible_text())
    }

    /// Query recent persisted `>` commands filtered by substring (up to 20 retained).
    pub fn recent_history(&self, filter: &str, limit: usize) -> Vec<ShellHistoryEntry> {
        let hist = self.history.lock().unwrap_or_else(|e| e.into_inner());
        hist.recent(filter, limit)
    }

    /// Return commands finished within the last 5 minutes (300s) whose output has
    /// not yet been viewed by the user.
    pub fn recent_unread_completed(&self) -> Vec<ShellHistoryEntry> {
        let hist = self.history.lock().unwrap_or_else(|e| e.into_inner());
        hist.recent_unread_completed(now_unix_secs(), UNREAD_COMPLETED_WINDOW_SECS)
    }

    /// Mark a history entry's output as viewed and persist `shell_history.json`.
    pub fn mark_history_viewed(&self, entry_id: &str) {
        let mut hist = self.history.lock().unwrap_or_else(|e| e.into_inner());
        if hist.mark_output_viewed(entry_id) {
            if let Err(err) = hist.save(&self.history_path) {
                log::warn!("Failed to persist viewed state to shell_history.json: {err}");
            }
        }
    }

    /// Look up a single persisted history entry by ID.
    pub fn history_entry(&self, entry_id: &str) -> Option<ShellHistoryEntry> {
        let hist = self.history.lock().unwrap_or_else(|e| e.into_inner());
        hist.get_by_id(entry_id)
    }

    fn all_sessions_ordered(&self) -> Vec<SessionSummary> {
        let order = self.session_order.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::with_capacity(order.len());
        for id in order {
            if let Some(entry) = sessions.get(&id) {
                let auto_close = entry.auto_close.load(Ordering::Acquire);
                let guard = entry.runtime.lock().unwrap_or_else(|e| e.into_inner());
                out.push(guard.summary(auto_close));
            }
        }
        out
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// Idempotent session completion handler invoked either when a hidden OSC sentinel
/// triggers auto-close or when the child process exits naturally.
#[allow(clippy::too_many_arguments)]
fn finalize_session_on_done(
    sid: &str,
    exit_code: i32,
    entry_ref: &Arc<SessionEntry>,
    runtime_ref: &Arc<Mutex<SessionRuntime>>,
    gen_ref: &Arc<AtomicU64>,
    notifier_ref: &Arc<ScreenNotifier>,
    event_tx: &flume::Sender<TerminalEvent>,
    history_ref: &Arc<Mutex<ShellHistoryStore>>,
    history_path: &PathBuf,
    sessions_ref: &Arc<Mutex<HashMap<String, Arc<SessionEntry>>>>,
    order_ref: &Arc<Mutex<Vec<String>>>,
) {
    let maybe_completed = {
        let mut guard = runtime_ref.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.state.is_active() {
            // Already finalized by the other thread (sentinel vs child.wait) or explicit kill
            None
        } else {
            let mut captured_output = guard.vte.full_text_output(MAX_OUTPUT_BYTES);
            if entry_ref.sentinel_exit_code.load(Ordering::Acquire) != NO_SENTINEL_EXIT {
                captured_output = strip_trailing_exit_prompt(&captured_output);
            }
            let summary_line = captured_output
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_string())
                .unwrap_or_else(|| guard.last_line.clone());
            if !summary_line.is_empty() {
                guard.last_line = summary_line.clone();
            }
            let finished = Instant::now();
            guard.finished_at = Some(finished);
            guard.state = SessionState::Exited(exit_code);
            let dur = finished
                .saturating_duration_since(guard.started_at)
                .as_millis() as u64;
            guard.reclaim_resources();
            Some((
                guard.command.clone(),
                guard.shell,
                dur,
                captured_output,
                summary_line,
            ))
        }
    };

    let Some((cmd_for_hist, shell_for_hist, duration_ms, full_output, summary_line)) =
        maybe_completed
    else {
        return;
    };

    entry_ref
        .input_tx
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();

    let hist_cmd = if cmd_for_hist.is_empty() {
        shell_for_hist.display_name().to_string()
    } else {
        cmd_for_hist
    };
    {
        let mut hist = history_ref.lock().unwrap_or_else(|e| e.into_inner());
        hist.record_completion(
            &hist_cmd,
            shell_for_hist,
            exit_code,
            duration_ms,
            full_output,
            summary_line,
            now_unix_secs(),
        );
        let _ = hist.save(history_path);
    }

    log::info!(
        "ConPTY session {} finished & reclaimed (code={}, duration={}ms)",
        sid,
        exit_code,
        duration_ms
    );

    prune_old_finished_sessions(sessions_ref, order_ref);

    gen_ref.fetch_add(1, Ordering::Release);
    notifier_ref.mark_dirty(sid);
    let _ = event_tx.send(TerminalEvent::SessionExited {
        session_id: sid.to_string(),
        exit_code,
    });
    let _ = event_tx.send(TerminalEvent::SessionsChanged);
}

fn prune_old_finished_sessions(
    sessions_ref: &Arc<Mutex<HashMap<String, Arc<SessionEntry>>>>,
    order_ref: &Arc<Mutex<Vec<String>>>,
) {
    let mut order = order_ref.lock().unwrap_or_else(|e| e.into_inner());
    let mut sessions = sessions_ref.lock().unwrap_or_else(|e| e.into_inner());

    let mut finished_count = 0usize;
    let mut to_remove = Vec::new();
    for id in order.iter() {
        if let Some(entry) = sessions.get(id) {
            let is_active = entry
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .state
                .is_active();
            if !is_active {
                finished_count += 1;
                if finished_count > MAX_FINISHED_SESSIONS {
                    to_remove.push(id.clone());
                }
            }
        }
    }

    for id in &to_remove {
        sessions.remove(id);
    }
    order.retain(|id| !to_remove.contains(id));
}

/// Remove the synthetic `PS ...> exit` / `PS ...>` prompt line printed when
/// sending graceful `exit\r` after `SL_DONE`.
fn strip_trailing_exit_prompt(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.lines().collect();
    while let Some(last) = lines.last() {
        let trimmed = last.trim();
        if trimmed.is_empty()
            || (trimmed.starts_with("PS ") && (trimmed.ends_with("> exit") || trimmed.ends_with('>')))
            || trimmed == "exit"
        {
            lines.pop();
        } else {
            break;
        }
    }
    lines.join("\n")
}

fn default_working_dir() -> PathBuf {
    std::env::current_dir()
        .or_else(|_| {
            directories::UserDirs::new()
                .map(|u| u.home_dir().to_path_buf())
                .ok_or_else(|| std::io::Error::other("no home dir"))
        })
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn format_elapsed_mmss(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    format!("{mins:02}:{rem:02}")
}

fn looks_like_input_prompt(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.ends_with("[y/n]")
        || lower.ends_with("(y/n)")
        || lower.ends_with("password:")
        || lower.ends_with("passphrase:")
        || lower.ends_with('?')
        || lower.contains("press any key")
        || trimmed.contains("按任意键")
        || trimmed.contains("是否继续")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_short_command_via_conpty_captures_output_and_auto_reclaims() {
        let temp_history = std::env::temp_dir().join(format!(
            "sl-terminal-test-history-{}.json",
            std::process::id()
        ));
        let mgr = TerminalManager::new(ShellKind::Cmd, temp_history.clone());

        let sid = mgr
            .spawn_command("echo hello_superlauncher_m2", Some(ShellKind::Cmd), None)
            .expect("spawn cmd echo via ConPTY");

        // Wait up to 8 seconds for the short command to finish and auto-reclaim
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut final_summary = None;
        while Instant::now() < deadline {
            if let Some(summary) = mgr.session_summary(&sid) {
                if !summary.state.is_active() && summary.cleaned_up {
                    final_summary = Some(summary);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let summary = final_summary.expect("command should exit and auto-reclaim within 8s");
        assert_eq!(summary.state, SessionState::Exited(0));
        assert!(summary.cleaned_up, "ConPTY and Job Object must be reclaimed");

        let text = mgr.visible_text(&sid).unwrap_or_default();
        assert!(
            text.contains("hello_superlauncher_m2")
                || summary.last_line.contains("hello_superlauncher_m2"),
            "expected captured output to contain marker, got screen={text:?}, last_line={:?}",
            summary.last_line
        );

        let history = mgr.recent_history("hello_superlauncher", 5);
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].command, "echo hello_superlauncher_m2");
        assert_eq!(history[0].exit_code, Some(0));
        assert!(!history[0].output_viewed);
        assert!(
            history[0]
                .output_text
                .as_deref()
                .unwrap_or("")
                .contains("hello_superlauncher_m2"),
            "captured history output should include command output"
        );

        let unread = mgr.recent_unread_completed();
        assert_eq!(unread.len(), 1);
        mgr.mark_history_viewed(&unread[0].id);
        assert!(mgr.recent_unread_completed().is_empty());

        let _ = std::fs::remove_file(&temp_history);
    }

    #[test]
    fn kills_long_running_session_cleanly_via_job_object() {
        let temp_history = std::env::temp_dir().join(format!(
            "sl-terminal-kill-history-{}.json",
            std::process::id()
        ));
        let mgr = TerminalManager::new(ShellKind::Cmd, temp_history.clone());

        let sid = mgr
            .spawn_command("ping -n 30 127.0.0.1", Some(ShellKind::Cmd), None)
            .expect("spawn ping");

        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(mgr.active_sessions().len(), 1);

        assert!(mgr.kill_session(&sid));
        let summary = mgr.session_summary(&sid).expect("summary exists");
        assert!(!summary.state.is_active());
        assert!(summary.cleaned_up);
        assert!(mgr.active_sessions().is_empty());

        let _ = std::fs::remove_file(&temp_history);
    }

    #[test]
    fn per_session_auto_close_defaults_and_isolated_toggling() {
        let temp_history = std::env::temp_dir().join(format!(
            "sl-terminal-autoclose-history-{}.json",
            std::process::id()
        ));
        let mgr = TerminalManager::new(ShellKind::Cmd, temp_history.clone());

        // `>` quick command session defaults to auto_close = true
        let cmd_sid = mgr
            .spawn_command("ping -n 30 127.0.0.1", Some(ShellKind::Cmd), None)
            .expect("spawn cmd");
        // Manual `+` interactive session defaults to auto_close = false
        let int_sid = mgr
            .spawn_interactive(Some(ShellKind::Cmd), None)
            .expect("spawn interactive");

        assert!(mgr.session_summary(&cmd_sid).expect("cmd").auto_close);
        assert!(!mgr.session_summary(&int_sid).expect("int").auto_close);

        // Toggle only cmd_sid -> int_sid remains unaffected
        assert_eq!(mgr.toggle_session_auto_close(&cmd_sid), Some(false));
        assert!(!mgr.session_summary(&cmd_sid).expect("cmd").auto_close);
        assert!(!mgr.session_summary(&int_sid).expect("int").auto_close);

        // Toggle only int_sid -> cmd_sid remains unaffected
        assert_eq!(mgr.toggle_session_auto_close(&int_sid), Some(true));
        assert!(!mgr.session_summary(&cmd_sid).expect("cmd").auto_close);
        assert!(mgr.session_summary(&int_sid).expect("int").auto_close);

        mgr.kill_all();
        let _ = std::fs::remove_file(&temp_history);
    }

    #[test]
    fn powershell_object_table_output_is_fully_captured_without_truncation() {
        let temp_history = std::env::temp_dir().join(format!(
            "sl-terminal-ps-table-history-{}.json",
            std::process::id()
        ));
        let mgr = TerminalManager::new(ShellKind::PowerShell, temp_history.clone());

        let cmd = r#"Write-Host "WARN header line"; 1..5 | ForEach-Object { [pscustomobject]@{ Id = $_; Name = "item_$_" } }"#;
        let sid = mgr
            .spawn_command(cmd, Some(ShellKind::PowerShell), None)
            .expect("spawn powershell object table command");

        let deadline = Instant::now() + Duration::from_secs(12);
        let mut done_summary = None;
        while Instant::now() < deadline {
            if let Some(summary) = mgr.session_summary(&sid) {
                if !summary.state.is_active() && summary.cleaned_up {
                    done_summary = Some(summary);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let summary = done_summary.expect("PowerShell command should finish and auto-close");
        assert_eq!(summary.state, SessionState::Exited(0));
        assert!(summary.cleaned_up);

        let history = mgr.recent_history("item_", 5);
        assert_eq!(history.len(), 1);
        let captured = history[0].output_text.as_deref().unwrap_or("");
        assert!(
            captured.contains("WARN header line"),
            "missing Write-Host header in captured output: {captured:?}"
        );
        assert!(
            captured.contains("Id") && captured.contains("Name"),
            "missing Format-Table headers in captured output: {captured:?}"
        );
        for i in 1..=5 {
            let marker = format!("item_{i}");
            assert!(
                captured.contains(&marker),
                "missing table row {marker} in captured output: {captured:?}"
            );
        }

        let _ = std::fs::remove_file(&temp_history);
    }
}
