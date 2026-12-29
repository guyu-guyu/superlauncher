//! Win32 Job Object wrapper ensuring every spawned ConPTY shell and its entire
//! child process tree are terminated cleanly when the session ends or is killed.

use anyhow::Result;

/// RAII wrapper around a Win32 Job Object configured with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub struct ProcessJob {
    #[cfg(target_os = "windows")]
    handle: isize,
}

impl ProcessJob {
    /// Create a new Job Object that automatically kills all assigned processes
    /// when the job handle is closed.
    pub fn new() -> Result<Self> {
        #[cfg(target_os = "windows")]
        unsafe {
            use std::ffi::c_void;
            use std::mem::size_of;
            use windows::Win32::System::JobObjects::{
                CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            };

            let handle = CreateJobObjectW(None, None)?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;

            Ok(Self {
                handle: handle.0 as isize,
            })
        }

        #[cfg(not(target_os = "windows"))]
        {
            Ok(Self {})
        }
    }

    /// Assign a running child process (by PID) to this Job Object.
    pub fn assign_pid(&self, pid: u32) -> Result<()> {
        #[cfg(target_os = "windows")]
        unsafe {
            use std::ffi::c_void;
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::JobObjects::AssignProcessToJobObject;
            use windows::Win32::System::Threading::{
                OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
            };

            let job = HANDLE(self.handle as *mut c_void);
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)?;
            let assign_res = AssignProcessToJobObject(job, proc_handle);
            let _ = CloseHandle(proc_handle);
            assign_res?;
            Ok(())
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = pid;
            Ok(())
        }
    }

    /// Immediately terminate all processes currently in this Job Object.
    pub fn terminate(&self) {
        #[cfg(target_os = "windows")]
        unsafe {
            use std::ffi::c_void;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::JobObjects::TerminateJobObject;

            if self.handle != 0 {
                let job = HANDLE(self.handle as *mut c_void);
                let _ = TerminateJobObject(job, 1);
            }
        }
    }
}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            use std::ffi::c_void;
            use windows::Win32::Foundation::{CloseHandle, HANDLE};

            if self.handle != 0 {
                let job = HANDLE(self.handle as *mut c_void);
                let _ = CloseHandle(job);
                self.handle = 0;
            }
        }
    }
}
