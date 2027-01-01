//! Windows Job Object with kill-on-close. Children assigned to the job
//! are killed when the job closes, so no Studio or cloudflared process
//! survives a quit, crash, or closed window. No-op on other platforms.
//!
//! The handle is deliberately never closed while this process runs.
//! This process is a member of the job, so closing the last handle
//! would close the job and, with kill-on-close set, terminate this
//! process on the spot. The OS closes the handle when the process
//! exits, and only then does the job close and its children die.

#[cfg(windows)]
pub struct JobGuard {
    handle: isize,
}

#[cfg(not(windows))]
pub struct JobGuard;

impl JobGuard {
    pub fn create() -> Result<Self, String> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS};
            use windows_sys::Win32::System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
                SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            };
            use windows_sys::Win32::System::Threading::GetCurrentProcess;

            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(format!(
                        "could not create job object (error {})",
                        windows_sys::Win32::Foundation::GetLastError()
                    ));
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                // Breakaway is allowed only so the updater can start the
                // new exe outside this job (CREATE_BREAKAWAY_FROM_JOB).
                // Studio and cloudflared are never started with that flag,
                // so they still die with the job.
                info.BasicLimitInformation.LimitFlags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
                let ok = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    let err = windows_sys::Win32::Foundation::GetLastError();
                    CloseHandle(job);
                    return Err(format!("could not set job limits (error {err})"));
                }
                let process = GetCurrentProcess();
                if AssignProcessToJobObject(job, process) == 0 {
                    let err = windows_sys::Win32::Foundation::GetLastError();
                    // Already in a job that does not allow nesting. Children
                    // still get kill-on-drop, but the job guarantee is weaker.
                    // Report it so the TUI can log a warning.
                    let _ = ERROR_ALREADY_EXISTS;
                    CloseHandle(job);
                    return Err(format!(
                        "could not assign process to job (error {err}); \
                         children will use kill-on-drop only"
                    ));
                }
                Ok(Self {
                    handle: job as isize,
                })
            }
        }
        #[cfg(not(windows))]
        {
            Ok(Self)
        }
    }
}

#[cfg(windows)]
impl Drop for JobGuard {
    fn drop(&mut self) {
        // Intentionally do not CloseHandle the job. Dropping this
        // guard must leave the handle open until process exit (see
        // the module notes). Reading the field marks it as used.
        let _ = self.handle;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_guard_keeps_job_open() {
        // On non-Windows this is always Ok and dropping means nothing.
        // On Windows create may fail if the test runner already uses a
        // job; either result is acceptable here. What matters is the
        // drop below: if it closed the job
        // handle, kill-on-close would terminate this test process
        // here and the test run would die with it.
        let guard = JobGuard::create();
        drop(guard);
    }
}
