//! Windows Administrator auto-start management via Task Scheduler (`schtasks.exe`).
//!
//! Regular `HKCU\...\Run` registry entries cannot silently start an elevated process
//! at logon without UAC prompts. Using a Task Scheduler logon task with
//! `RunLevel=HighestAvailable` starts SuperLauncher with Administrator privileges
//! automatically upon Windows logon, without battery restrictions or 72h timeouts.

use anyhow::{Result, bail};

pub const AUTOSTART_TASK_NAME: &str = "SuperLauncherAutoStart";

/// Check whether the elevated logon scheduled task is currently registered.
pub fn is_admin_autostart_enabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        Command::new("schtasks.exe")
            .args(["/Query", "/TN", AUTOSTART_TASK_NAME])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Enable or disable Administrator auto-start at Windows logon.
///
/// - When already elevated: executes `schtasks.exe` silently with no UAC prompt.
/// - When not elevated: invokes `schtasks.exe` via UAC (`ShellExecuteExW("runas")`)
///   and waits for completion before verifying the exit code.
pub fn set_admin_autostart(enable: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        if enable {
            create_admin_autostart_task()
        } else {
            delete_admin_autostart_task()
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = enable;
        bail!("Administrator auto-start is only supported on Windows")
    }
}

#[cfg(target_os = "windows")]
fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn current_windows_user_id() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    if !domain.is_empty() && !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user
    }
}

#[cfg(target_os = "windows")]
fn build_task_xml(exe_path: &std::path::Path) -> String {
    let exe_escaped = escape_xml(&exe_path.to_string_lossy());
    let workdir_escaped = exe_path
        .parent()
        .map(|p| escape_xml(&p.to_string_lossy()))
        .unwrap_or_default();
    let user_id = current_windows_user_id();
    let user_xml = if user_id.is_empty() {
        String::new()
    } else {
        format!("<UserId>{}</UserId>", escape_xml(&user_id))
    };
    let workdir_xml = if workdir_escaped.is_empty() {
        String::new()
    } else {
        format!("\n      <WorkingDirectory>{workdir_escaped}</WorkingDirectory>")
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>SuperLauncher - Launch with Administrator privileges at logon</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      {user_xml}
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      {user_xml}
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_escaped}</Command>{workdir_xml}
    </Exec>
  </Actions>
</Task>
"#
    )
}

#[cfg(target_os = "windows")]
fn write_utf16le_with_bom(path: &std::path::Path, content: &str) -> Result<()> {
    let mut bytes = Vec::with_capacity(2 + content.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in content.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn run_schtasks_direct(args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    Command::new("schtasks.exe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn run_schtasks_elevated(params: &str) -> Result<()> {
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows_core::{HSTRING, PCWSTR, w};

    let params_h = HSTRING::from(params);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: w!("schtasks.exe"),
        lpParameters: PCWSTR(params_h.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        if ShellExecuteExW(&mut sei).is_err() {
            bail!("未获得管理员权限授权（UAC 已取消或被拒绝）");
        }
        let proc_handle = sei.hProcess;
        if proc_handle.is_invalid() {
            bail!("无法获取 schtasks.exe 进程句柄");
        }
        let wait_res = WaitForSingleObject(proc_handle, 15_000);
        let mut exit_code: u32 = 1;
        let _ = GetExitCodeProcess(proc_handle, &mut exit_code);
        let _ = CloseHandle(proc_handle);

        if wait_res != WAIT_OBJECT_0 {
            bail!("等待任务计划程序操作超时");
        }
        if exit_code != 0 {
            bail!("schtasks.exe 返回错误码 {exit_code}");
        }
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn create_admin_autostart_task() -> Result<()> {
    let exe_path = std::env::current_exe()?;
    let xml = build_task_xml(&exe_path);
    let xml_path = std::env::temp_dir().join(format!(
        "superlauncher_autostart_{}.xml",
        std::process::id()
    ));
    write_utf16le_with_bom(&xml_path, &xml)?;

    let xml_str = xml_path.to_string_lossy().into_owned();
    let direct_ok = run_schtasks_direct(&["/Create", "/F", "/TN", AUTOSTART_TASK_NAME, "/XML", &xml_str]);
    let res = if direct_ok {
        Ok(())
    } else {
        let params = format!("/Create /F /TN \"{AUTOSTART_TASK_NAME}\" /XML \"{xml_str}\"");
        run_schtasks_elevated(&params)
    };

    let _ = std::fs::remove_file(&xml_path);
    res
}

#[cfg(target_os = "windows")]
fn delete_admin_autostart_task() -> Result<()> {
    if !is_admin_autostart_enabled() {
        return Ok(());
    }
    if run_schtasks_direct(&["/Delete", "/F", "/TN", AUTOSTART_TASK_NAME]) {
        return Ok(());
    }
    let params = format!("/Delete /F /TN \"{AUTOSTART_TASK_NAME}\"");
    run_schtasks_elevated(&params)
}
