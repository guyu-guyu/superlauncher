//! Development-time file logging with compile-time `dev-logging` Cargo feature gate.
//!
//! - When `feature = "dev-logging"` is enabled (default):
//!   Creates `%LocalAppData%\SuperLauncher\logs\superlauncher-YYYYMMDD-HHMMSS.log`
//!   on each launch, prunes older logs to keep at most 10 files, and also mirrors
//!   output to `stderr` in debug builds.
//! - When `feature = "dev-logging"` is disabled (`--no-default-features`):
//!   Compiles `dev_log!` / `dev_trace!` to no-ops and disables file logging for
//!   zero runtime I/O overhead in production release builds.

#[cfg(feature = "dev-logging")]
use std::fs::{self, File};
#[cfg(feature = "dev-logging")]
use std::io::{BufWriter, Write};
#[cfg(feature = "dev-logging")]
use std::path::PathBuf;

#[cfg(feature = "dev-logging")]
const MAX_LOG_FILES: usize = 10;

/// High-signal development lifecycle log (compiled out when `--no-default-features`).
#[macro_export]
macro_rules! dev_log {
    ($($arg:tt)*) => {
        #[cfg(feature = "dev-logging")]
        {
            log::info!(target: "sl_dev", $($arg)*);
        }
    };
}

/// Verbose development trace log (compiled out when `--no-default-features`).
#[macro_export]
macro_rules! dev_trace {
    ($($arg:tt)*) => {
        #[cfg(feature = "dev-logging")]
        {
            log::debug!(target: "sl_dev", $($arg)*);
        }
    };
}

/// Initialize the logging backend. Returns the active log file path when `dev-logging`
/// is enabled, or `None` when disabled.
#[cfg(feature = "dev-logging")]
pub fn init_logging() -> Option<PathBuf> {
    let log_dir = std::env::var_os("LOCALAPPDATA")
        .map(|base| PathBuf::from(base).join("SuperLauncher").join("logs"))
        .or_else(|| {
            directories::ProjectDirs::from("", "", "SuperLauncher")
                .map(|d| d.data_local_dir().join("logs"))
        })
        .unwrap_or_else(|| PathBuf::from(".superlauncher/logs"));

    if let Err(err) = fs::create_dir_all(&log_dir) {
        eprintln!("[SuperLauncher] Failed to create log dir {:?}: {err}", log_dir);
        return None;
    }

    prune_old_logs(&log_dir, MAX_LOG_FILES.saturating_sub(1));

    let (y, m, d, hh, mm, ss, _) = local_timestamp_parts();
    let filename = format!("superlauncher-{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}.log");
    let log_path = log_dir.join(filename);

    let file = match File::create(&log_path) {
        Ok(f) => f,
        Err(err) => {
            eprintln!(
                "[SuperLauncher] Failed to create log file {:?}: {err}",
                log_path
            );
            return None;
        }
    };

    let (tx, rx) = flume::unbounded::<String>();
    std::thread::Builder::new()
        .name("sl-dev-logger".into())
        .spawn(move || {
            let mut writer = BufWriter::new(file);
            while let Ok(first) = rx.recv() {
                let _ = writer.write_all(first.as_bytes());
                while let Ok(more) = rx.try_recv() {
                    let _ = writer.write_all(more.as_bytes());
                }
                let _ = writer.flush();
            }
        })
        .ok();

    let logger = Box::new(DevFileLogger { tx });

    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
        log::info!(
            target: "sl_dev",
            "Dev file logging initialized: {}",
            log_path.display()
        );
    }

    Some(log_path)
}

#[cfg(not(feature = "dev-logging"))]
pub fn init_logging() -> Option<std::path::PathBuf> {
    log::set_max_level(log::LevelFilter::Off);
    None
}

#[cfg(feature = "dev-logging")]
struct DevFileLogger {
    tx: flume::Sender<String>,
}

#[cfg(feature = "dev-logging")]
impl log::Log for DevFileLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        let target = metadata.target();
        let is_ours = target.starts_with("sl_")
            || target.starts_with("superlauncher")
            || target == "sl_dev";
        if is_ours {
            metadata.level() <= log::Level::Debug
        } else {
            metadata.level() <= log::Level::Warn
        }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let (y, m, d, hh, mm, ss, ms) = local_timestamp_parts();
        let line = format!(
            "[{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{ms:03}] [{:<5}] [{}] {}\n",
            record.level(),
            record.target(),
            record.args()
        );

        if cfg!(debug_assertions) {
            eprint!("{line}");
        }

        // Non-blocking send to background file writer so UI/input thread never waits on disk I/O
        let _ = self.tx.send(line);
    }

    fn flush(&self) {}
}

#[cfg(feature = "dev-logging")]
fn prune_old_logs(log_dir: &PathBuf, keep_existing: usize) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };

    let mut logs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("superlauncher-") && n.ends_with(".log"))
        })
        .collect();

    if logs.len() <= keep_existing {
        return;
    }

    // Filenames contain YYYYMMDD-HHMMSS so lexicographical order == chronological order.
    logs.sort();
    let remove_count = logs.len().saturating_sub(keep_existing);
    for old in logs.into_iter().take(remove_count) {
        let _ = fs::remove_file(old);
    }
}

#[cfg(all(feature = "dev-logging", target_os = "windows"))]
fn local_timestamp_parts() -> (u16, u16, u16, u16, u16, u16, u16) {
    unsafe {
        let st = windows::Win32::System::SystemInformation::GetLocalTime();
        (
            st.wYear,
            st.wMonth,
            st.wDay,
            st.wHour,
            st.wMinute,
            st.wSecond,
            st.wMilliseconds,
        )
    }
}

#[cfg(all(feature = "dev-logging", not(target_os = "windows")))]
fn local_timestamp_parts() -> (u16, u16, u16, u16, u16, u16, u16) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ss = (secs % 60) as u16;
    let mm = ((secs / 60) % 60) as u16;
    let hh = ((secs / 3600) % 24) as u16;
    (1970, 1, 1, hh, mm, ss, 0)
}
