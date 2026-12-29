//! Event-driven AI Agent status monitor for SuperLauncher (M3).
//!
//! Runs a lightweight Windows Named Pipe server (`\\.\pipe\superlauncher-agent`)
//! with zero network ports, zero GPUI dependencies, and automatic stale/dead
//! process cleanup.

pub mod installer;
mod pipe;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use sl_platform_win::agent_window::is_process_alive;
use sl_protocol::{AgentHookPayload, AgentSession, AgentState};

pub use installer::{
    AgentHookDef, AgentHookRegistry, AgentHookStatus, DEFAULT_AGENT_HOOKS_TOML, InstallOutcome,
    InstallerKind, default_registry_path, expand_config_path, inspect_status, install_agent_hook,
    load_or_init_hook_registry, load_or_init_hook_registry_at, reset_hook_registry_to_default,
    uninstall_agent_hook,
};
pub use pipe::{DEFAULT_PIPE_NAME, send_hook_event};

/// Periodic liveness check interval (only performs work when sessions exist).
const GC_INTERVAL: Duration = Duration::from_secs(5);

/// Notification emitted whenever the active AI Agent session set changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentMonitorEvent {
    SessionsChanged,
}

/// Manages active AI Agent hook sessions and the background Named Pipe listener.
pub struct AgentMonitor {
    pipe_name: String,
    sessions: Arc<Mutex<HashMap<String, AgentSession>>>,
    event_tx: flume::Sender<AgentMonitorEvent>,
    event_rx: flume::Receiver<AgentMonitorEvent>,
    running: Arc<AtomicBool>,
    gc_signal: Arc<(Mutex<bool>, Condvar)>,
    server_thread: Mutex<Option<JoinHandle<()>>>,
    gc_thread: Mutex<Option<JoinHandle<()>>>,
}

impl AgentMonitor {
    /// Start monitoring on the default SuperLauncher Named Pipe (`\\.\pipe\superlauncher-agent`).
    pub fn start_default() -> Result<Self> {
        Self::start_with_pipe(DEFAULT_PIPE_NAME)
    }

    /// Start monitoring on a custom Named Pipe path (useful for isolated tests).
    pub fn start_with_pipe(pipe_name: impl Into<String>) -> Result<Self> {
        let pipe_name = pipe_name.into();
        let sessions = Arc::new(Mutex::new(HashMap::<String, AgentSession>::new()));
        let (event_tx, event_rx) = flume::unbounded();
        let running = Arc::new(AtomicBool::new(true));
        let gc_signal = Arc::new((Mutex::new(false), Condvar::new()));

        let sessions_for_pipe = Arc::clone(&sessions);
        let tx_for_pipe = event_tx.clone();
        let server_handle = pipe::spawn_pipe_server(
            pipe_name.clone(),
            Arc::clone(&running),
            move |payload| {
                if apply_payload_to_map(&sessions_for_pipe, payload, unix_now_secs()) {
                    let _ = tx_for_pipe.send(AgentMonitorEvent::SessionsChanged);
                }
            },
        )?;

        let sessions_for_gc = Arc::clone(&sessions);
        let tx_for_gc = event_tx.clone();
        let running_for_gc = Arc::clone(&running);
        let signal_for_gc = Arc::clone(&gc_signal);
        let gc_handle = std::thread::Builder::new()
            .name("sl-agent-gc".into())
            .spawn(move || {
                let (lock, cvar) = &*signal_for_gc;
                while running_for_gc.load(Ordering::SeqCst) {
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(guard, GC_INTERVAL)
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard || !running_for_gc.load(Ordering::SeqCst) {
                        break;
                    }
                    drop(guard);

                    if prune_stale_sessions(&sessions_for_gc, unix_now_secs(), is_process_alive) {
                        let _ = tx_for_gc.send(AgentMonitorEvent::SessionsChanged);
                    }
                }
            })?;

        Ok(Self {
            pipe_name,
            sessions,
            event_tx,
            event_rx,
            running,
            gc_signal,
            server_thread: Mutex::new(Some(server_handle)),
            gc_thread: Mutex::new(Some(gc_handle)),
        })
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn event_receiver(&self) -> flume::Receiver<AgentMonitorEvent> {
        self.event_rx.clone()
    }

    /// Return all active sessions sorted by priority (`WaitingApproval > WaitingInput > Error > Working > Completed`).
    pub fn active_sessions(&self) -> Vec<AgentSession> {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<AgentSession> = guard.values().cloned().collect();
        AgentSession::sort_by_priority(&mut list);
        list
    }

    pub fn has_active_sessions(&self) -> bool {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        !guard.is_empty()
    }

    /// Apply a hook payload directly in-process and notify UI listeners on change.
    pub fn apply_payload(&self, payload: AgentHookPayload) -> bool {
        let changed = apply_payload_to_map(&self.sessions, payload, unix_now_secs());
        if changed {
            let _ = self.event_tx.send(AgentMonitorEvent::SessionsChanged);
        }
        changed
    }

    /// Remove a session by ID (e.g. dismissing a `Completed` card after clicking it).
    pub fn remove_session(&self, id: &str) -> bool {
        let removed = {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(id).is_some()
        };
        if removed {
            let _ = self.event_tx.send(AgentMonitorEvent::SessionsChanged);
        }
        removed
    }

    /// Gracefully stop the Named Pipe server and GC thread.
    pub fn shutdown(&self) {
        if !self.running.swap(false, Ordering::SeqCst) {
            return;
        }

        // Wake GC condvar
        let (lock, cvar) = &*self.gc_signal;
        if let Ok(mut stop) = lock.lock() {
            *stop = true;
            cvar.notify_all();
        }

        // Wake blocked ConnectNamedPipe
        pipe::wake_pipe_server(&self.pipe_name);

        if let Some(handle) = self
            .server_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
        if let Some(handle) = self
            .gc_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for AgentMonitor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Current Unix epoch seconds.
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn apply_payload_to_map(
    sessions: &Mutex<HashMap<String, AgentSession>>,
    payload: AgentHookPayload,
    now_secs: u64,
) -> bool {
    let id = payload.id.trim().to_string();
    if id.is_empty() {
        return false;
    }

    let mut guard = sessions.lock().unwrap_or_else(|e| e.into_inner());

    if payload.clear {
        return guard.remove(&id).is_some();
    }

    if let Some(existing) = guard.get_mut(&id) {
        if let Some(name) = payload.name.filter(|s| !s.trim().is_empty()) {
            existing.name = name;
        }
        if let Some(project) = payload.project.filter(|s| !s.trim().is_empty()) {
            existing.project = project;
        }
        if let Some(summary) = payload.summary {
            existing.summary = summary;
        }
        if let Some(pid) = payload.pid.filter(|&p| p != 0) {
            existing.pid = Some(pid);
        }
        if let Some(hwnd) = payload.hwnd.filter(|&h| h != 0) {
            existing.hwnd = Some(hwnd);
        }
        if let Some(title) = payload.window_title.filter(|s| !s.trim().is_empty()) {
            existing.window_title = Some(title);
        }
        if let Some(next_state) = payload.state {
            // Reset elapsed timer when a previously finished/errored session starts working again.
            if next_state == AgentState::Working
                && matches!(existing.state, AgentState::Completed | AgentState::Error)
            {
                existing.started_at_secs = now_secs;
            }
            existing.state = next_state;
        }
        existing.updated_at_secs = now_secs;
    } else {
        let name = payload
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let session = AgentSession {
            id: id.clone(),
            name,
            project: payload.project.unwrap_or_default(),
            state: payload.state.unwrap_or(AgentState::Working),
            summary: payload.summary.unwrap_or_default(),
            pid: payload.pid.filter(|&p| p != 0),
            hwnd: payload.hwnd.filter(|&h| h != 0),
            window_title: payload.window_title.filter(|s| !s.trim().is_empty()),
            started_at_secs: now_secs,
            updated_at_secs: now_secs,
        };
        guard.insert(id, session);
    }

    true
}

fn prune_stale_sessions<F>(
    sessions: &Mutex<HashMap<String, AgentSession>>,
    _now_secs: u64,
    check_alive: F,
) -> bool
where
    F: Fn(u32) -> bool,
{
    let mut guard = sessions.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_empty() {
        return false;
    }

    let before = guard.len();
    guard.retain(|_, sess| {
        if let Some(pid) = sess.pid {
            if !check_alive(pid) {
                log::info!(
                    target: "sl_dev",
                    "Pruning dead AI Agent session '{}' (pid={})",
                    sess.id,
                    pid
                );
                return false;
            }
        }
        true
    });

    guard.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    fn unique_test_pipe() -> String {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        format!(
            r"\\.\pipe\superlauncher-agent-test-{}-{}",
            std::process::id(),
            n
        )
    }

    #[test]
    fn named_pipe_end_to_end_upsert_update_and_clear() {
        let pipe = unique_test_pipe();
        let monitor = AgentMonitor::start_with_pipe(&pipe).expect("start monitor");
        let rx = monitor.event_receiver();

        // 1. Report a Working agent
        send_hook_event(
            &pipe,
            &AgentHookPayload {
                id: "ag-1".into(),
                name: Some("Antigravity".into()),
                project: Some("superlauncher".into()),
                state: Some(AgentState::Working),
                summary: Some("原型设计".into()),
                pid: Some(std::process::id()),
                ..Default::default()
            },
        )
        .expect("send working event");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).expect("event 1"),
            AgentMonitorEvent::SessionsChanged
        );

        // 2. Report a WaitingApproval agent (should sort ahead of Working)
        send_hook_event(
            &pipe,
            &AgentHookPayload {
                id: "claude-1".into(),
                name: Some("Claude Code".into()),
                project: Some("api-server".into()),
                state: Some(AgentState::WaitingApproval),
                summary: Some("npm test".into()),
                pid: Some(std::process::id()),
                ..Default::default()
            },
        )
        .expect("send waiting_approval event");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).expect("event 2"),
            AgentMonitorEvent::SessionsChanged
        );

        let list = monitor.active_sessions();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "claude-1");
        assert_eq!(list[0].state, AgentState::WaitingApproval);
        assert_eq!(list[1].id, "ag-1");
        assert_eq!(list[1].state, AgentState::Working);

        // 3. Update claude-1 to Completed (now ag-1 Working sorts ahead of Completed)
        send_hook_event(
            &pipe,
            &AgentHookPayload {
                id: "claude-1".into(),
                state: Some(AgentState::Completed),
                summary: Some("测试全部通过".into()),
                ..Default::default()
            },
        )
        .expect("send completed update");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).expect("event 3"),
            AgentMonitorEvent::SessionsChanged
        );

        let list = monitor.active_sessions();
        assert_eq!(list[0].id, "ag-1");
        assert_eq!(list[1].id, "claude-1");
        assert_eq!(list[1].state, AgentState::Completed);
        assert_eq!(list[1].name, "Claude Code");
        assert_eq!(list[1].project, "api-server");
        assert_eq!(list[1].summary, "测试全部通过");

        // 4. Clear claude-1
        send_hook_event(
            &pipe,
            &AgentHookPayload {
                id: "claude-1".into(),
                clear: true,
                ..Default::default()
            },
        )
        .expect("send clear event");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).expect("event 4"),
            AgentMonitorEvent::SessionsChanged
        );

        let list = monitor.active_sessions();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "ag-1");

        monitor.shutdown();
    }

    #[test]
    fn client_fails_fast_when_pipe_not_running() {
        let pipe = unique_test_pipe();
        let start = Instant::now();
        let res = send_hook_event(
            &pipe,
            &AgentHookPayload {
                id: "ghost".into(),
                state: Some(AgentState::Working),
                ..Default::default()
            },
        );
        assert!(res.is_err());
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn prune_removes_dead_pids_but_keeps_completed_sessions() {
        let map = Mutex::new(HashMap::new());
        apply_payload_to_map(
            &map,
            AgentHookPayload {
                id: "dead".into(),
                state: Some(AgentState::Working),
                pid: Some(999999),
                ..Default::default()
            },
            1000,
        );
        apply_payload_to_map(
            &map,
            AgentHookPayload {
                id: "old-done".into(),
                state: Some(AgentState::Completed),
                pid: Some(42),
                ..Default::default()
            },
            1000,
        );
        apply_payload_to_map(
            &map,
            AgentHookPayload {
                id: "alive".into(),
                state: Some(AgentState::Working),
                pid: Some(42),
                ..Default::default()
            },
            1000,
        );

        // Even well past 5 minutes (1000 -> 2000), alive Completed sessions must stay visible.
        let changed = prune_stale_sessions(&map, 2000, |pid| pid == 42);
        assert!(changed);
        let guard = map.lock().unwrap();
        assert_eq!(guard.len(), 2);
        assert!(guard.contains_key("alive"));
        assert!(guard.contains_key("old-done"));
        assert!(!guard.contains_key("dead"));
    }
}
