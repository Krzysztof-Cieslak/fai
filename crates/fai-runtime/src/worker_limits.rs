//! Resource limits for either isolated JIT host. Only enabled for workers.

fn limit(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// Apply the supervisor's CPU-seconds and optional address-space limits.
#[cfg(unix)]
pub fn apply_run_limits() {
    use nix::sys::resource::{Resource, setrlimit};
    if let Some(secs) = limit("FAI_RUN_CPU_SECS") {
        let _ = setrlimit(Resource::RLIMIT_CPU, secs, secs);
    }
    if let Some(bytes) = limit("FAI_RUN_AS_BYTES") {
        let _ = setrlimit(Resource::RLIMIT_AS, bytes, bytes);
    }
}

/// Assign the worker to a job with the requested per-process limits. As on
/// Unix this is best effort; an outer job can forbid nesting.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn apply_run_limits() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        JOB_OBJECT_LIMIT_PROCESS_TIME, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let cpu_secs = limit("FAI_RUN_CPU_SECS");
    let mem_bytes = limit("FAI_RUN_AS_BYTES");
    if cpu_secs.is_none() && mem_bytes.is_none() {
        return;
    }
    // SAFETY: Null attributes and name request an unnamed job.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return;
    }
    // SAFETY: The entire structure consists of plain integer fields and pointers
    // whose zero values represent no limits.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    if let Some(secs) = cpu_secs {
        // PerProcessUserTimeLimit uses 100-nanosecond ticks.
        info.BasicLimitInformation.PerProcessUserTimeLimit =
            i64::try_from(secs.saturating_mul(10_000_000)).unwrap_or(i64::MAX);
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_TIME;
    }
    if let Some(bytes) = mem_bytes {
        info.ProcessMemoryLimit = bytes as usize;
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    }
    // SAFETY: The initialized structure and its length match the information
    // class, and the new job handle is valid until the final CloseHandle.
    unsafe {
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0
        {
            // No KILL_ON_JOB_CLOSE flag: the assigned process retains the
            // limits after the last user-mode handle is released.
            AssignProcessToJobObject(job, GetCurrentProcess());
        }
        CloseHandle(job);
    }
}

/// Hosts without native resource-limit support rely on the supervisor timeout.
#[cfg(not(any(unix, windows)))]
pub fn apply_run_limits() {}
