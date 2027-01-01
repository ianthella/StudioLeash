//! Windows Job Object with kill-on-close. Children assigned to the job
//! are killed when the job closes, so no Studio or cloudflared process
//! survives a quit, crash, or closed window. No-op on other platforms.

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
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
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
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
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
        if self.handle != 0 {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle as _);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_succeeds_or_reports() {
        // On non-Windows this is always Ok. On Windows it may fail if the
        // test runner already uses a job; either result is acceptable here,
        // the caller logs a warning and continues.
        let _ = JobGuard::create();
    }
}
