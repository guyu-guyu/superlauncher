//! Win32 helpers for AI Agent liveness checks, parent-process tree lookup,
//! and reliable top-level window restoration & foreground focus (M3).

/// Maximum number of parent-process hops when resolving the host terminal/IDE
/// window for a CLI AI Agent process.
const MAX_PARENT_HOPS: usize = 10;

/// Check whether the process with `pid` is still alive.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // Win32 STILL_ACTIVE == STATUS_PENDING == 259.
        const STILL_ACTIVE: u32 = 259;

        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut exit_code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut exit_code).is_ok();
        let _ = CloseHandle(handle);
        ok && exit_code == STILL_ACTIVE
    }

    #[cfg(not(target_os = "windows"))]
    {
        pid == std::process::id()
    }
}

/// Short-lived shell wrapper executables that should be skipped when resolving
/// the long-lived host AI Agent / IDE / terminal process PID.
const EPHEMERAL_SHELL_EXES: &[&str] = &[
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "bash.exe",
    "sh.exe",
    "conhost.exe",
];

/// Return whether `exe_name` is a short-lived shell wrapper process.
pub fn is_ephemeral_shell_exe(exe_name: &str) -> bool {
    let lower = exe_name.trim().to_ascii_lowercase();
    EPHEMERAL_SHELL_EXES.iter().any(|&s| s == lower)
}

/// Walk up the parent process tree from `self_pid` to find the nearest long-lived
/// host agent/IDE/terminal process, skipping short-lived shell wrappers like
/// `cmd.exe`, `powershell.exe`, `pwsh.exe`, `bash.exe`, `sh.exe`, and `conhost.exe`.
pub fn find_host_agent_pid(self_pid: u32) -> Option<u32> {
    if self_pid == 0 {
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        use std::collections::HashSet;

        let proc_map = snapshot_process_map();
        let mut chain: Vec<(u32, String)> = Vec::new();
        let mut visited: HashSet<u32> = HashSet::new();
        visited.insert(self_pid);

        let mut current = self_pid;
        for _ in 0..MAX_PARENT_HOPS {
            let Some(&(parent_pid, _)) = proc_map.get(&current) else {
                break;
            };
            if parent_pid == 0 || !visited.insert(parent_pid) {
                break;
            }
            let parent_exe = proc_map
                .get(&parent_pid)
                .map(|(_, name)| name.clone())
                .unwrap_or_default();
            chain.push((parent_pid, parent_exe));
            current = parent_pid;
        }

        let windowed_pids: HashSet<u32> = enumerate_visible_top_level_windows()
            .into_iter()
            .map(|w| w.pid)
            .collect();

        pick_host_pid_from_chain(&chain, &windowed_pids)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = self_pid;
        None
    }
}

fn pick_host_pid_from_chain(
    chain: &[(u32, String)],
    windowed_pids: &std::collections::HashSet<u32>,
) -> Option<u32> {
    // 1. Prefer the nearest ancestor owning a visible top-level window (e.g. Herdr.exe,
    //    WindowsTerminal.exe, Cursor.exe, Code.exe, wezterm-gui.exe) so short-lived
    //    windowless child processes never trigger premature liveness pruning and clicking
    //    the card jumps directly back to the host window.
    if let Some((pid, _)) = chain.iter().find(|(pid, _)| windowed_pids.contains(pid)) {
        return Some(*pid);
    }
    // 2. Fallback: nearest ancestor that is NOT a short-lived shell wrapper.
    if let Some((pid, _)) = chain
        .iter()
        .find(|(_, exe)| !exe.is_empty() && !is_ephemeral_shell_exe(exe))
    {
        return Some(*pid);
    }
    // 3. Final fallback: highest ancestor in the chain.
    chain.last().map(|(pid, _)| *pid)
}

/// Return the parent PID of `pid` using `CreateToolhelp32Snapshot`, if available.
pub fn parent_process_id(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        let parents = snapshot_process_map();
        parents
            .get(&pid)
            .map(|(ppid, _)| *ppid)
            .filter(|&ppid| ppid != 0 && ppid != pid)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = pid;
        None
    }
}

/// Locate and focus an AI Agent's window.
///
/// Resolution order:
/// 1. Explicit `hwnd` if it refers to a valid visible window.
/// 2. Explicit `pid`: look up a visible top-level window owned by `pid`; if none,
///    walk up the parent-process tree (up to 8 levels) to find the nearest host
///    window (e.g. Windows Terminal or VS Code).
/// 3. Fallback fuzzy substring match on visible top-level window titles using `window_title`.
///
/// Returns `Ok(true)` if a matching window was found and focused, `Ok(false)` otherwise.
pub fn focus_agent_window(
    hwnd: Option<isize>,
    pid: Option<u32>,
    window_title: Option<&str>,
) -> anyhow::Result<bool> {
    #[cfg(target_os = "windows")]
    {
        let target = resolve_target_hwnd(hwnd, pid, window_title);
        let Some(target_hwnd) = target else {
            return Ok(false);
        };
        restore_and_focus_hwnd(target_hwnd);
        Ok(true)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (hwnd, pid, window_title);
        Ok(false)
    }
}

#[cfg(target_os = "windows")]
fn snapshot_process_map() -> std::collections::HashMap<u32, (u32, String)> {
    use std::collections::HashMap;
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut map = HashMap::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };

        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let nul_pos = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name =
                    String::from_utf16_lossy(&entry.szExeFile[..nul_pos]).to_ascii_lowercase();
                map.insert(entry.th32ProcessID, (entry.th32ParentProcessID, exe_name));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }

        let _ = CloseHandle(snapshot);
    }
    map
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
struct TopLevelWindow {
    hwnd: isize,
    pid: u32,
    title: String,
    is_unowned: bool,
}

#[cfg(target_os = "windows")]
fn is_valid_visible_window(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};

        let hwnd = HWND(hwnd_raw as *mut c_void);
        IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool()
    }
}

#[cfg(target_os = "windows")]
fn enumerate_visible_top_level_windows() -> Vec<TopLevelWindow> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW,
        GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
    };
    use windows_core::BOOL;

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return BOOL(1);
            }

            let len = GetWindowTextLengthW(hwnd);
            let title = if len > 0 {
                let mut buf = vec![0u16; (len as usize) + 1];
                let copied = GetWindowTextW(hwnd, &mut buf);
                String::from_utf16_lossy(&buf[..copied as usize])
            } else {
                String::new()
            };

            let is_unowned = GetWindow(hwnd, GW_OWNER).map(|h| h.0.is_null()).unwrap_or(true);

            let out = &mut *(lparam.0 as *mut Vec<TopLevelWindow>);
            out.push(TopLevelWindow {
                hwnd: hwnd.0 as isize,
                pid,
                title,
                is_unowned,
            });
            BOOL(1)
        }
    }

    let mut windows = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut windows as *mut _ as isize));
    }
    windows
}

#[cfg(target_os = "windows")]
fn pick_best_window_for_pid(
    windows: &[TopLevelWindow],
    target_pid: u32,
    title_hint: Option<&str>,
) -> Option<isize> {
    let hint_lower = title_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut best: Option<(u8, isize)> = None;
    for w in windows.iter().filter(|w| w.pid == target_pid) {
        let mut score: u8 = 0;
        if w.is_unowned {
            score += 4;
        }
        if !w.title.trim().is_empty() {
            score += 2;
        }
        if let Some(hint) = &hint_lower {
            if w.title.to_ascii_lowercase().contains(hint) {
                score += 8;
            }
        }
        match best {
            Some((best_score, _)) if score <= best_score => {}
            _ => best = Some((score, w.hwnd)),
        }
    }
    best.map(|(_, hwnd)| hwnd)
}

#[cfg(target_os = "windows")]
fn resolve_target_hwnd(
    hwnd: Option<isize>,
    pid: Option<u32>,
    window_title: Option<&str>,
) -> Option<isize> {
    // 1. Direct HWND check
    if let Some(raw) = hwnd {
        if is_valid_visible_window(raw) {
            return Some(raw);
        }
    }

    let self_pid = std::process::id();
    let windows = enumerate_visible_top_level_windows();

    // 2. PID + parent-process chain (up to MAX_PARENT_HOPS)
    if let Some(start_pid) = pid.filter(|&p| p != 0) {
        if let Some(found) = pick_best_window_for_pid(&windows, start_pid, window_title) {
            return Some(found);
        }

        let parent_map = snapshot_process_map();
        let mut current = start_pid;
        for _ in 0..MAX_PARENT_HOPS {
            let Some(&(parent, _)) = parent_map.get(&current) else {
                break;
            };
            if parent == 0 || parent == current {
                break;
            }
            if parent != self_pid {
                if let Some(found) = pick_best_window_for_pid(&windows, parent, window_title) {
                    return Some(found);
                }
            }
            current = parent;
        }
    }

    // 3. Fuzzy substring match on visible top-level window titles
    if let Some(query) = window_title.map(str::trim).filter(|s| !s.is_empty()) {
        let q_lower = query.to_ascii_lowercase();
        let mut best: Option<(u8, usize, isize)> = None;
        for w in windows.iter().filter(|w| w.pid != self_pid && !w.title.is_empty()) {
            let t_lower = w.title.to_ascii_lowercase();
            if t_lower.contains(&q_lower) {
                let rank = if t_lower == q_lower {
                    2
                } else if w.is_unowned {
                    1
                } else {
                    0
                };
                match best {
                    Some((best_rank, best_len, _))
                        if rank < best_rank || (rank == best_rank && w.title.len() >= best_len) => {}
                    _ => best = Some((rank, w.title.len(), w.hwnd)),
                }
            }
        }
        if let Some((_, _, found)) = best {
            return Some(found);
        }
    }

    None
}

#[cfg(target_os = "windows")]
fn restore_and_focus_hwnd(hwnd_raw: isize) {
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
            SW_RESTORE, SetForegroundWindow, ShowWindow,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);

        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }

        let fg = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let cur_tid = GetCurrentThreadId();
        let target_tid = GetWindowThreadProcessId(hwnd, None);

        let attached_fg = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(fg_tid, cur_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(target_tid, cur_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached_target {
            let _ = AttachThreadInput(target_tid, cur_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(fg_tid, cur_tid, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_alive() {
        assert!(is_process_alive(std::process::id()));
        assert!(!is_process_alive(0));
    }

    #[test]
    fn host_pid_prefers_visible_window_then_non_ephemeral() {
        let chain = vec![
            (1001, "cmd.exe".to_string()),
            (1002, "powershell.exe".to_string()),
            (1003, "cursor-agent.exe".to_string()),
            (1004, "herdr.exe".to_string()),
        ];

        // When a visible top-level window ancestor exists, prefer it directly.
        let mut windowed = std::collections::HashSet::new();
        windowed.insert(1004);
        assert_eq!(pick_host_pid_from_chain(&chain, &windowed), Some(1004));

        // When no visible window exists in the chain, fall back to the first non-ephemeral process.
        let empty_windows = std::collections::HashSet::new();
        assert_eq!(pick_host_pid_from_chain(&chain, &empty_windows), Some(1003));
    }
}
