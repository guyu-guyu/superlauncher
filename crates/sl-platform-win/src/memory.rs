//! Idle working-set memory trimming and process memory inspection.

/// Ask Windows to trim unused pages from the current process working set.
///
/// Called automatically after the main panel stays hidden for `idle_trim_secs`
/// (default 5s) to keep background resident memory ≤ 15 MB.
pub fn trim_working_set() {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::System::Memory::{
            SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
        };
        use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
        use windows::Win32::System::Threading::GetCurrentProcess;

        let handle = GetCurrentProcess();
        let _ = SetProcessWorkingSetSizeEx(
            handle,
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
        let _ = EmptyWorkingSet(handle);
    }
}

/// Return the current process working set size in MiB.
pub fn current_working_set_mb() -> f64 {
    #[cfg(target_os = "windows")]
    unsafe {
        use std::mem::size_of;
        use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows::Win32::System::Threading::GetCurrentProcess;

        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .is_ok()
        {
            return counters.WorkingSetSize as f64 / (1024.0 * 1024.0);
        }
        0.0
    }

    #[cfg(not(target_os = "windows"))]
    {
        0.0
    }
}
