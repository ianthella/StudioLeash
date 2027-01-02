//! One app instance. On Windows this is a named mutex, which the OS
//! releases on crash. On other platforms it is a lock file. The guard
//! must be held for the life of the process. Tests that run several
//! app processes in parallel set `STUDIOLEASH_INSTANCE_NAME` to give
//! each process its own guard; only debug builds read it, so it
//! cannot name a second instance in a release build (RT-01).

#[cfg(not(windows))]
use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
#[error("StudioLeash is already running.")]
pub struct AlreadyRunning;

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: isize,
    #[cfg(not(windows))]
    file: Option<std::fs::File>,
    #[cfg(not(windows))]
    path: Option<PathBuf>,
}

/// The suffix for one named instance. The environment variable is
/// read only in debug builds, where the parallel tests set it for
/// each spawned process (RT-01). A release build ignores it entirely,
/// so no local process can start a second instance beside the one
/// the operator is looking at.
fn instance_suffix() -> String {
    #[cfg(debug_assertions)]
    {
        match std::env::var("STUDIOLEASH_INSTANCE_NAME") {
            Ok(name) => clean_suffix(&name),
            Err(_) => String::new(),
        }
    }
    #[cfg(not(debug_assertions))]
    {
        String::new()
    }
}

#[cfg(any(debug_assertions, test))]
fn clean_suffix(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    if cleaned.is_empty() {
        String::new()
    } else {
        format!("-{cleaned}")
    }
}

impl SingleInstanceGuard {
    pub fn acquire() -> Result<Self, AlreadyRunning> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS};
            use windows_sys::Win32::System::Threading::CreateMutexW;

            unsafe {
                let name: Vec<u16> = format!("StudioLeash{}\0", instance_suffix())
                    .encode_utf16()
                    .collect();
                let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
                if handle.is_null() {
                    return Err(AlreadyRunning);
                }
                if windows_sys::Win32::Foundation::GetLastError() == ERROR_ALREADY_EXISTS {
                    CloseHandle(handle);
                    return Err(AlreadyRunning);
                }
                Ok(Self {
                    handle: handle as isize,
                })
            }
        }
        #[cfg(not(windows))]
        {
            let path = default_lock_path();
            Self::acquire_at(&path)
        }
    }

    #[cfg(not(windows))]
    pub fn acquire_at(path: &Path) -> Result<Self, AlreadyRunning> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Two attempts: the second only happens when a stale lock
        // file from a dead process was reclaimed below.
        for attempt in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut file) => {
                    use std::io::Write;
                    let _ = writeln!(file, "{}", std::process::id());
                    let _ = file.flush();
                    return Ok(Self {
                        file: Some(file),
                        path: Some(path.to_path_buf()),
                    });
                }
                Err(_) if attempt == 0 && reclaim_stale(path) => continue,
                Err(_) => return Err(AlreadyRunning),
            }
        }
        Err(AlreadyRunning)
    }
}

/// Remove the lock file when it names a dead process. Only Linux
/// can tell cheaply (via /proc); elsewhere a lock file always
/// counts as held. Windows uses a mutex and never reaches this.
#[cfg(not(windows))]
fn reclaim_stale(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(_) => return false,
        };
        let Ok(pid) = text.trim().parse::<u32>() else {
            return false;
        };
        if pid == std::process::id() {
            return false;
        }
        if std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return false;
        }
        std::fs::remove_file(path).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

#[cfg(not(windows))]
fn default_lock_path() -> PathBuf {
    std::env::temp_dir().join(format!("studioleash{}.lock", instance_suffix()))
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle as _);
            }
        }
    }
}

#[cfg(not(windows))]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.file = None;
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_is_cleaned() {
        assert_eq!(clean_suffix("second"), "-second");
        assert_eq!(clean_suffix("a/b"), "-ab");
        assert_eq!(clean_suffix("!!!"), String::new());
        assert_eq!(clean_suffix(""), String::new());
    }

    #[test]
    fn the_test_env_var_is_read_only_in_debug_builds() {
        // RT-01. Tests in this module read the same variable, so they
        // hold one lock while touching it.
        use std::sync::Mutex;
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _held = ENV_LOCK.lock().expect("env lock");
        std::env::set_var("STUDIOLEASH_INSTANCE_NAME", "second");
        let suffix = instance_suffix();
        std::env::remove_var("STUDIOLEASH_INSTANCE_NAME");
        if cfg!(debug_assertions) {
            assert_eq!(suffix, "-second");
        } else {
            assert_eq!(suffix, String::new(), "release builds must ignore it");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn second_guard_fails_while_first_is_held() {
        let dir = std::env::temp_dir().join(format!("studioleash-test-{}", std::process::id()));
        let path = dir.join("test.lock");
        let _ = std::fs::remove_file(&path);
        let first = SingleInstanceGuard::acquire_at(&path).expect("first guard");
        assert!(SingleInstanceGuard::acquire_at(&path).is_err());
        drop(first);
        let _ = SingleInstanceGuard::acquire_at(&path).expect("guard after drop");
    }
}
