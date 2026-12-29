//! Windows Named Pipe server & client for zero-port, zero-polling AI Agent hooks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use sl_protocol::AgentHookPayload;

/// Default Windows Named Pipe path for SuperLauncher AI Agent hooks.
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\superlauncher-agent";

/// Maximum client connect timeout so external Agent hooks never hang when SuperLauncher is closed.
const CLIENT_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);

/// Maximum bytes accepted per single client connection (64 KiB).
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Send a single `AgentHookPayload` JSON line to the running SuperLauncher Named Pipe server.
///
/// Fails quickly (within ~150 ms) if SuperLauncher is not running so external AI Agents never block.
pub fn send_hook_event(pipe_name: &str, payload: &AgentHookPayload) -> Result<()> {
    let mut line = serde_json::to_string(payload).context("serialize AgentHookPayload")?;
    line.push('\n');

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
            FlushFileBuffers, OPEN_EXISTING, WriteFile,
        };
        use windows::Win32::System::Pipes::WaitNamedPipeW;
        use windows::core::PCWSTR;

        let wide = to_wide_null(pipe_name);
        let deadline = Instant::now() + CLIENT_CONNECT_TIMEOUT;

        let handle = loop {
            let res = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    FILE_GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            };

            match res {
                Ok(h) => break h,
                Err(err) => {
                    let is_busy = err.code() == ERROR_PIPE_BUSY.to_hresult();
                    if is_busy {
                        let now = Instant::now();
                        if now < deadline {
                            let rem_ms = deadline.duration_since(now).as_millis().max(1) as u32;
                            let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), rem_ms) };
                            continue;
                        }
                    }
                    return Err(anyhow!(
                        "failed to connect to SuperLauncher pipe '{pipe_name}': {err}"
                    ));
                }
            }
        };

        let bytes = line.as_bytes();
        let mut written_total = 0usize;
        let write_result = (|| -> Result<()> {
            while written_total < bytes.len() {
                let mut written: u32 = 0;
                unsafe {
                    WriteFile(
                        handle,
                        Some(&bytes[written_total..]),
                        Some(&mut written),
                        None,
                    )
                }
                .context("WriteFile to agent named pipe")?;
                if written == 0 {
                    return Err(anyhow!("short write (0 bytes) to agent named pipe"));
                }
                written_total += written as usize;
            }
            let _ = unsafe { FlushFileBuffers(handle) };
            Ok(())
        })();

        let _ = unsafe { CloseHandle(handle) };
        write_result
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pipe_name, line);
        Err(anyhow!("Windows Named Pipes are only supported on Windows"))
    }
}

/// Spawn the background Named Pipe server thread. Waits until the pipe handle is created
/// before returning so callers (and tests) can connect immediately with zero race condition.
pub(crate) fn spawn_pipe_server<F>(
    pipe_name: String,
    running: Arc<AtomicBool>,
    on_payload: F,
) -> Result<JoinHandle<()>>
where
    F: Fn(AgentHookPayload) + Send + 'static,
{
    let (ready_tx, ready_rx) = flume::bounded::<Result<(), String>>(1);

    let handle = std::thread::Builder::new()
        .name("sl-agent-pipe-server".into())
        .spawn(move || {
            run_pipe_server_loop(&pipe_name, &running, &ready_tx, &on_payload);
        })
        .context("spawn sl-agent-pipe-server thread")?;

    match ready_rx.recv() {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(msg)) => {
            let _ = handle.join();
            Err(anyhow!(msg))
        }
        Err(_) => {
            let _ = handle.join();
            Err(anyhow!("pipe server thread exited before ready"))
        }
    }
}

/// Briefly connect and close the pipe so a blocked `ConnectNamedPipe` wakes up on shutdown.
pub(crate) fn wake_pipe_server(pipe_name: &str) {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
            OPEN_EXISTING,
        };
        use windows::core::PCWSTR;

        let wide = to_wide_null(pipe_name);
        if let Ok(handle) = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) {
            let _ = CloseHandle(handle);
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = pipe_name;
    }
}

#[cfg(target_os = "windows")]
fn run_pipe_server_loop<F>(
    pipe_name: &str,
    running: &Arc<AtomicBool>,
    ready_tx: &flume::Sender<Result<(), String>>,
    on_payload: &F,
) where
    F: Fn(AgentHookPayload),
{
    use windows::Win32::Foundation::{CloseHandle, ERROR_BROKEN_PIPE, ERROR_PIPE_CONNECTED};
    use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_INBOUND, ReadFile};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::core::PCWSTR;

    let wide = to_wide_null(pipe_name);
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_INBOUND,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            150,
            None,
        )
    };

    if pipe.is_invalid() {
        let err = windows::core::Error::from_thread();
        let _ = ready_tx.send(Err(format!(
            "CreateNamedPipeW failed for '{pipe_name}': {err}"
        )));
        return;
    }

    let _ = ready_tx.send(Ok(()));

    let mut chunk = [0u8; 4096];
    let mut buf = Vec::with_capacity(1024);

    while running.load(Ordering::SeqCst) {
        let connect_res = unsafe { ConnectNamedPipe(pipe, None) };
        let connected = match connect_res {
            Ok(()) => true,
            Err(err) => err.code() == ERROR_PIPE_CONNECTED.to_hresult(),
        };

        if !running.load(Ordering::SeqCst) {
            if connected {
                let _ = unsafe { DisconnectNamedPipe(pipe) };
            }
            break;
        }

        if !connected {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }

        buf.clear();
        loop {
            let mut bytes_read: u32 = 0;
            let read_res = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut bytes_read), None) };
            match read_res {
                Ok(()) => {
                    if bytes_read == 0 {
                        break;
                    }
                    let take = (bytes_read as usize).min(MAX_MESSAGE_BYTES.saturating_sub(buf.len()));
                    buf.extend_from_slice(&chunk[..take]);
                    if buf.len() >= MAX_MESSAGE_BYTES {
                        break;
                    }
                }
                Err(err) => {
                    if err.code() != ERROR_BROKEN_PIPE.to_hresult() {
                        log::debug!("Agent pipe ReadFile ended with: {err}");
                    }
                    break;
                }
            }
        }

        let _ = unsafe { DisconnectNamedPipe(pipe) };

        if !buf.is_empty() {
            let text = String::from_utf8_lossy(&buf);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<AgentHookPayload>(trimmed) {
                    Ok(payload) => on_payload(payload),
                    Err(err) => {
                        log::warn!("Ignoring malformed agent hook JSON: {err}");
                    }
                }
            }
        }
    }

    let _ = unsafe { CloseHandle(pipe) };
}

#[cfg(not(target_os = "windows"))]
fn run_pipe_server_loop<F>(
    _pipe_name: &str,
    _running: &Arc<AtomicBool>,
    ready_tx: &flume::Sender<Result<(), String>>,
    _on_payload: &F,
) where
    F: Fn(AgentHookPayload),
{
    let _ = ready_tx.send(Ok(()));
}
