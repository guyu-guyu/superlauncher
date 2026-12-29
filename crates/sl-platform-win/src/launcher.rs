//! Native Windows application launcher via `ShellExecuteW` (supports `.lnk`, `.exe`,
//! and `shell:AppsFolder\<AUMID>` UWP/MSIX apps).

use std::path::Path;

use anyhow::{Result, bail};

use crate::apps::APPS_FOLDER_PREFIX;

/// Launch a target executable, `.lnk` shortcut, or `shell:AppsFolder\<AUMID>` UWP app.
pub fn launch_app(
    target_path: &Path,
    arguments: Option<&str>,
    working_dir: Option<&Path>,
    shortcut_path: Option<&Path>,
) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows_core::{HSTRING, PCWSTR, w};

        let target_str = target_path.to_string_lossy();
        if target_str.starts_with(APPS_FOLDER_PREFIX) {
            // Launch UWP/MSIX app reliably via explorer.exe shell:AppsFolder\<AUMID>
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
