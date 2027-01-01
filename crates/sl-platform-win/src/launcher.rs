//! Native Windows application launcher:
//! - Instant focus/restore for already-running desktop applications (avoids slow
//!   duplicate process spawn + single-instance IPC round-trips).
//! - Direct `IApplicationActivationManager` COM activation for UWP/MSIX apps
//!   (falls back to `explorer.exe shell:AppsFolder\<AUMID>`).
//! - `ShellExecuteW` fallback for `.lnk`, `.exe`, URLs, and documents.

use std::path::Path;

use anyhow::{Result, bail};

use crate::apps::APPS_FOLDER_PREFIX;

/// Grant any process permission to take foreground focus (call while SuperLauncher
/// is still the foreground window, right before hiding and launching on a background thread).
pub fn allow_any_foreground() {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Generic shell/runtime wrappers where focusing an arbitrary existing window is
/// usually undesired (user expects a new instance or specific argument target).
#[cfg(target_os = "windows")]
const MULTI_INSTANCE_OR_WRAPPER_EXES: &[&str] = &[
    "explorer.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "wt.exe",
    "update.exe",
    "javaw.exe",
    "java.exe",
    "python.exe",
    "pythonw.exe",
];

/// If `target_path` is a desktop `.exe` (with no custom launch arguments) that already
/// has a visible, non-cloaked top-level window on the current desktop, restore and focus
/// it immediately without spawning a duplicate process via `ShellExecuteW`.
///
/// Returns `true` if an existing window was found and focused.
pub fn try_focus_running_app(target_path: &Path, arguments: Option<&str>) -> bool {
    if arguments.is_some_and(|a| !a.trim().is_empty()) {
        return false;
    }
    let target_str = target_path.to_string_lossy();
    if target_str.starts_with(APPS_FOLDER_PREFIX) {
        return false;
    }
    let is_exe = target_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !is_exe {
        return false;
    }

    #[cfg(target_os = "windows")]
    {
        let exe_name = target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if exe_name.is_empty()
            || MULTI_INSTANCE_OR_WRAPPER_EXES
                .iter()
                .any(|&w| w == exe_name)
        {
            return false;
        }

        let target_raw_norm = normalize_win_path(&target_str);
        let target_canon_norm = std::fs::canonicalize(target_path)
            .ok()
            .map(|p| normalize_win_path(&p.to_string_lossy()));

        if let Some((hwnd, pid)) = find_running_window_for_exe(
            &target_raw_norm,
            target_canon_norm.as_deref(),
        ) {
            focus_existing_window(hwnd, pid);
            return true;
        }
        false
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = target_path;
        false
    }
}

#[cfg(target_os = "windows")]
fn normalize_win_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    stripped.replace('/', "\\").to_ascii_lowercase()
}

#[cfg(target_os = "windows")]
fn find_running_window_for_exe(
    target_raw_norm: &str,
    target_canon_norm: Option<&str>,
) -> Option<(isize, u32)> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow, GetWindowLongPtrW,
        GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
    };
    use windows_core::{BOOL, PWSTR};

    struct SearchCtx<'a> {
        self_pid: u32,
        target_raw_norm: &'a str,
        target_canon_norm: Option<&'a str>,
        // (score, hwnd, pid) — EnumWindows visits top-to-bottom in Z-order
        best: Option<(u8, isize, u32)>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }

            // Skip DWM-cloaked windows (suspended UWP frames / other virtual desktops)
            let mut cloaked: u32 = 0;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                return BOOL(1);
            }

            let mut class_buf = [0u16; 64];
            let class_len = GetClassNameW(hwnd, &mut class_buf);
            if class_len > 0 {
                let class_name = String::from_utf16_lossy(&class_buf[..class_len as usize]);
                if matches!(
                    class_name.as_str(),
                    "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
                ) {
                    return BOOL(1);
                }
            }

            let ctx = &mut *(lparam.0 as *mut SearchCtx);
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == ctx.self_pid {
                return BOOL(1);
            }

            let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return BOOL(1);
            };
            let mut path_buf = [0u16; 512];
            let mut size = path_buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                proc_handle,
                PROCESS_NAME_WIN32,
                PWSTR(path_buf.as_mut_ptr()),
                &mut size,
            )
            .is_ok();
            let _ = CloseHandle(proc_handle);
            if !ok || size == 0 {
                return BOOL(1);
            }

            let proc_path = normalize_win_path(&String::from_utf16_lossy(&path_buf[..size as usize]));
            let matched = proc_path == ctx.target_raw_norm
                || ctx
                    .target_canon_norm
                    .is_some_and(|canon| proc_path == canon);
            if !matched {
                return BOOL(1);
            }

            let is_unowned = GetWindow(hwnd, GW_OWNER).map(|h| h.0.is_null()).unwrap_or(true);
            let has_title = GetWindowTextLengthW(hwnd) > 0;
            let mut score: u8 = 1;
            if is_unowned {
                score += 2;
            }
            if has_title {
                score += 1;
            }

            // Preserve top-most Z-order on ties (`>` instead of `>=`).
            if ctx.best.is_none_or(|(best_score, _, _)| score > best_score) {
                ctx.best = Some((score, hwnd.0 as isize, pid));
                // Unowned + titled window at the top of Z-order is ideal — stop early!
                if score == 4 {
                    return BOOL(0);
                }
            }

            BOOL(1)
        }
    }

    let mut ctx = SearchCtx {
        self_pid: std::process::id(),
        target_raw_norm,
        target_canon_norm,
        best: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.best.map(|(_, hwnd, pid)| (hwnd, pid))
}

#[cfg(target_os = "windows")]
fn focus_existing_window(hwnd_raw: isize, pid: u32) {
    unsafe {
        use std::ffi::c_void;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        use windows::Win32::UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow,
            GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);
        let _ = AllowSetForegroundWindow(pid);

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

/// Launch a target executable, `.lnk` shortcut, or `shell:AppsFolder\<AUMID>` UWP app.
pub fn launch_app(
    target_path: &Path,
    arguments: Option<&str>,
    working_dir: Option<&Path>,
    shortcut_path: Option<&Path>,
) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Com::{
            CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        };
        use windows::Win32::UI::Shell::{
            AO_NONE, ApplicationActivationManager, IApplicationActivationManager, ShellExecuteW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows_core::{HSTRING, PCWSTR, w};

        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    unsafe { CoUninitialize() };
                }
            }
        }
        let _com_guard = ComGuard(unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()
        });

        let target_str = target_path.to_string_lossy();
        if let Some(aumid) = target_str.strip_prefix(APPS_FOLDER_PREFIX) {
            // Fast path: activate UWP/MSIX app directly via IApplicationActivationManager
            // (avoids spawning an extra explorer.exe process).
            let direct_ok = unsafe {
                CoCreateInstance::<_, IApplicationActivationManager>(
                    &ApplicationActivationManager,
                    None,
                    CLSCTX_LOCAL_SERVER,
                )
                .and_then(|mgr| {
                    let aumid_h = HSTRING::from(aumid);
                    mgr.ActivateApplication(&aumid_h, PCWSTR::null(), AO_NONE)
                })
                .is_ok()
            };
            if direct_ok {
                return Ok(());
            }

            // Fallback: explorer.exe shell:AppsFolder\<AUMID>
            let args_h = HSTRING::from(target_str.as_ref());
            let res = unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    w!("explorer.exe"),
                    PCWSTR(args_h.as_ptr()),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            if (res.0 as isize) <= 32 {
                bail!(
                    "ShellExecuteW(explorer.exe) failed for '{}' with code {}",
                    target_str,
                    res.0 as isize
                );
            }
            return Ok(());
        }

        // Prefer launching `.lnk` directly when present so Windows applies shortcut metadata.
        let launch_target = shortcut_path
            .filter(|p| p.exists())
            .unwrap_or(target_path);

        let file_h = HSTRING::from(launch_target.as_os_str());
        let args_h = arguments.map(HSTRING::from);
        let dir_h = working_dir.map(|d| HSTRING::from(d.as_os_str()));

        let res = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &file_h,
                args_h
                    .as_ref()
                    .map(|s| PCWSTR(s.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                dir_h
                    .as_ref()
                    .map(|s| PCWSTR(s.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                SW_SHOWNORMAL,
            )
        };

        if (res.0 as isize) <= 32 {
            bail!(
                "ShellExecuteW failed for '{}' with code {}",
                launch_target.display(),
                res.0 as isize
            );
        }
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target_path, arguments, working_dir, shortcut_path);
        Ok(())
    }
}

/// Open a file or directory with its default Windows association via `ShellExecuteW`.
pub fn open_file(path: &Path) -> Result<()> {
    launch_app(path, None, path.parent(), None)
}

/// Open Windows Explorer and select the specified file or folder (`/select,"<path>"`).
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows_core::{HSTRING, PCWSTR, w};

        let arg = format!("/select,\"{}\"", path.display());
        let args_h = HSTRING::from(arg);
        let res = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("explorer.exe"),
                PCWSTR(args_h.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            bail!(
                "ShellExecuteW(explorer.exe /select) failed for '{}' with code {}",
                path.display(),
                res.0 as isize
            );
        }
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        Ok(())
    }
}

/// Relaunch the current executable with Administrator privileges via UAC (`ShellExecuteW("runas")`).
///
/// Returns `Ok(())` once Windows accepts elevation and spawns the new process,
/// or `Err(...)` if the user cancels the UAC prompt or spawning fails.
pub fn relaunch_as_admin() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows_core::{HSTRING, PCWSTR, w};

        let exe_path = std::env::current_exe()?;
        let file_h = HSTRING::from(exe_path.as_os_str());
        let dir_h = exe_path.parent().map(|d| HSTRING::from(d.as_os_str()));

        let res = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                &file_h,
                PCWSTR::null(),
                dir_h
                    .as_ref()
                    .map(|s| PCWSTR(s.as_ptr()))
                    .unwrap_or(PCWSTR::null()),
                SW_SHOWNORMAL,
            )
        };

        if (res.0 as isize) <= 32 {
            bail!("ShellExecuteW(runas) failed with code {}", res.0 as isize);
        }
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        bail!("Administrator elevation is only supported on Windows")
    }
}
