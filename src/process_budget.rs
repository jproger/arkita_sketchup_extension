use std::{io, mem::size_of_val, ptr::null};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const DEFAULT_MEMORY_LIMIT: usize = 512 * 1024 * 1024;
const LARGE_LEGACY_IMPORT_MEMORY_LIMIT: usize = 1024 * 1024 * 1024;

pub struct ProcessBudget(HANDLE);

impl ProcessBudget {
    pub fn apply() -> io::Result<Self> {
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let budget = Self(job);
        budget.set_memory_limit(DEFAULT_MEMORY_LIMIT)?;
        if unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(budget)
    }

    pub fn allow_large_legacy_import(&self) -> io::Result<()> {
        self.set_memory_limit(LARGE_LEGACY_IMPORT_MEMORY_LIMIT)
    }

    fn set_memory_limit(&self, memory_limit: usize) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_PROCESS_TIME;
        limits.BasicLimitInformation.PerProcessUserTimeLimit = 60 * 10_000_000;
        limits.ProcessMemoryLimit = memory_limit;

        let applied = unsafe {
            SetInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            ) != 0
        };
        applied.then_some(()).ok_or_else(io::Error::last_os_error)
    }
}

impl Drop for ProcessBudget {
    fn drop(&mut self) {
        // The limits stay in force while the process is assigned to the job.
        unsafe { CloseHandle(self.0) };
    }
}
