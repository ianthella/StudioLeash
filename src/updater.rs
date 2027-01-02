//! Self-update from GitHub releases.
//!
//! Order of work, and why it is safe to fail at any step:
//! 1. Check: ask the latest release. Pre-releases and drafts are
//!    ignored, so only a real release can be offered.
//! 2. Download the exe and its SHA-256 file into memory.
//! 3. Verify the SHA-256. Nothing on disk has changed yet.
//! 4. Stage the verified bytes next to the running exe.
//! 5. Swap: rename the running exe aside, rename the staged file into
//!    place. A failed rename puts the old exe back.
//! 6. Start the new exe with `--update-wait-pid <old pid>`. It waits
//!    for the old process to exit (which releases the one-instance lock
//!    and ends the kill-on-close job), then starts normally.
//!
//! Windows lets a running exe be renamed but not overwritten, which is
//! why the swap goes through a rename. No signature check is done; the
//! SHA-256 only guards against a broken or swapped download.

use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const LATEST_API_URL: &str =
    "https://api.github.com/repos/ianthella/StudioLeash/releases/latest";
pub const EXE_ASSET: &str = "StudioLeash.exe";
pub const CHECKSUM_ASSET: &str = "StudioLeash.exe.sha256";
const DOWNLOAD_PREFIX: &str = "https://github.com/ianthella/StudioLeash/releases/download/";
const MAX_EXE_BYTES: u64 = 200 * 1024 * 1024;
/// How long the new process waits for the old one to exit.
pub const WAIT_FOR_EXIT: Duration = Duration::from_secs(60);

/// A release that can be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    pub exe_url: String,
    pub checksum_url: String,
}

/// Read the latest-release JSON. `Ok(None)` for a draft or pre-release,
/// which the updater never offers. `Err` for a release that is not
/// usable (no tag, no exe, no checksum, or a URL outside GitHub).
pub fn parse_latest(json: &str) -> Result<Option<Release>, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|err| format!("release data is not JSON: {err}"))?;
    if value.get("draft").and_then(Value::as_bool) == Some(true)
        || value.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return Ok(None);
    }
    let tag = value
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or("release has no tag")?
        .to_owned();
    let version = parse_tag(&tag)?;
    if !version.pre.is_empty() {
        return Ok(None);
    }
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or("release has no asset list")?;
    let exe_url = asset_url(assets, EXE_ASSET)?;
    let checksum_url = asset_url(assets, CHECKSUM_ASSET)?;
    Ok(Some(Release {
        tag,
        version,
        exe_url,
        checksum_url,
    }))
}

fn parse_tag(tag: &str) -> Result<Version, String> {
    let bare = tag.strip_prefix('v').unwrap_or(tag);
    Version::parse(bare).map_err(|err| format!("release tag \"{tag}\" is not a version: {err}"))
}

fn asset_url(assets: &[Value], name: &str) -> Result<String, String> {
    let url = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|asset| asset.get("browser_download_url").and_then(Value::as_str))
        .ok_or_else(|| format!("release has no {name}"))?;
    if !url.starts_with(DOWNLOAD_PREFIX) {
        return Err(format!("release asset {name} is not from this repository"));
    }
    Ok(url.to_owned())
}

/// True when `candidate` is newer than `current` (both plain versions).
pub fn is_newer(current: &str, candidate: &Version) -> bool {
    match Version::parse(current) {
        Ok(current) => candidate > &current,
        Err(_) => false,
    }
}

/// Read a `sha256sum`-style file: `<64 hex>  StudioLeash.exe`, with an
/// optional `*` before the name. A bare hash line is also accepted.
pub fn parse_checksum(text: &str, file_name: &str) -> Result<String, String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let named = parts.next().map(|name| name.trim_start_matches('*'));
        let matches_name = match named {
            Some(name) => name == file_name,
            None => true,
        };
        if matches_name && is_hex_digest(hash) {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    Err(format!("checksum file has no SHA-256 for {file_name}"))
}

fn is_hex_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Compare the downloaded bytes with the published hash.
pub fn verify(bytes: &[u8], expected: &str) -> Result<(), String> {
    let actual = sha256_hex(bytes);
    if actual == expected.to_ascii_lowercase() {
        Ok(())
    } else {
        Err("download does not match the published SHA-256; not installed".to_owned())
    }
}

fn fetch_text(url: &str, limit: u64) -> Result<String, String> {
    let mut response = crate::tunnel::http_agent(Duration::from_secs(60), true)
        .get(url)
        .header("User-Agent", "StudioLeash")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| format!("could not reach GitHub: {err}"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(|err| format!("could not read GitHub response: {err}"))
}

fn fetch_bytes(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let mut response = crate::tunnel::http_agent(Duration::from_secs(300), true)
        .get(url)
        .header("User-Agent", "StudioLeash")
        .call()
        .map_err(|err| format!("download failed: {err}"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(|err| format!("download failed: {err}"))
}

/// Ask GitHub for the latest release. `Ok(Some)` only when it is newer
/// than `current`.
pub fn check_latest(current: &str) -> Result<Option<Release>, String> {
    crate::tunnel::ensure_tls_provider();
    let text = fetch_text(LATEST_API_URL, 1024 * 1024)?;
    match parse_latest(&text)? {
        Some(release) if is_newer(current, &release.version) => Ok(Some(release)),
        _ => Ok(None),
    }
}

/// Download the exe and check it. Returns the bytes only when the
/// SHA-256 matches. Nothing is written to disk here.
pub fn download_verified(release: &Release) -> Result<Vec<u8>, String> {
    crate::tunnel::ensure_tls_provider();
    let checksum_text = fetch_text(&release.checksum_url, 64 * 1024)?;
    let expected = parse_checksum(&checksum_text, EXE_ASSET)?;
    let bytes = fetch_bytes(&release.exe_url, MAX_EXE_BYTES)?;
    verify(&bytes, &expected)?;
    Ok(bytes)
}

/// The new exe, written beside the running one.
pub fn staged_path(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("{EXE_ASSET}.new"))
}

/// Where the running exe is moved during the swap.
pub fn old_path(exe: &Path) -> PathBuf {
    exe.with_file_name(format!("{EXE_ASSET}.old"))
}

/// Write verified bytes to the staged path and flush them to disk.
pub fn stage(exe: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let path = staged_path(exe);
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&path)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    match result {
        Ok(()) => Ok(path),
        Err(err) => {
            let _ = std::fs::remove_file(&path);
            Err(format!("could not stage the update: {err}"))
        }
    }
}

/// Put the staged exe in place of `exe`. If the second rename fails,
/// the old exe is renamed back, so `exe` always exists afterwards.
pub fn swap_in(exe: &Path, staged: &Path) -> Result<(), String> {
    let old = old_path(exe);
    let _ = std::fs::remove_file(&old);
    if let Err(err) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(staged);
        return Err(format!("could not move the running exe aside: {err}"));
    }
    if let Err(err) = std::fs::rename(staged, exe) {
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(staged);
        return Err(format!("could not put the new exe in place: {err}"));
    }
    Ok(())
}

/// Delete the `.old` exe left by a swap. It can only be deleted once
/// the process that was running it has exited, so this runs in the new
/// process after it has waited for that exit. Failure is harmless.
pub fn cleanup_old(exe: &Path) {
    let _ = std::fs::remove_file(old_path(exe));
}

/// Start the new exe and tell it to wait for `wait_pid` to exit. On
/// Windows the child is created outside the kill-on-close job, so it
/// is not killed when this process exits, and in its own console, so
/// it does not share (and close with) this process's console. If the
/// job does not allow breakaway, that flag is dropped but the new
/// console is kept.
pub fn launch_new(exe: &Path, wait_pid: u32) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        for flags in [
            CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_CONSOLE,
            CREATE_NEW_CONSOLE,
        ] {
            let mut command = std::process::Command::new(exe);
            command
                .arg("--update-wait-pid")
                .arg(wait_pid.to_string())
                .creation_flags(flags);
            if command.spawn().is_ok() {
                return Ok(());
            }
        }
    }
    std::process::Command::new(exe)
        .arg("--update-wait-pid")
        .arg(wait_pid.to_string())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("could not start the new version: {err}"))
}

/// Wait until `pid` exits or `timeout` passes. Returns true when the
/// process is gone. A pid that cannot be opened is treated as gone.
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        let millis = timeout.as_millis().min(u32::MAX as u128) as u32;
        // SAFETY: the handle is checked for null and closed on every path.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return true;
            }
            let result = WaitForSingleObject(handle, millis);
            CloseHandle(handle);
            result == WAIT_OBJECT_0
        }
    }
    #[cfg(not(windows))]
    {
        let deadline = std::time::Instant::now() + timeout;
        let gone = || !Path::new(&format!("/proc/{pid}")).exists();
        while !gone() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
        "tag_name": "v0.2.0",
        "draft": false,
        "prerelease": false,
        "assets": [
            {"name": "StudioLeash.exe", "browser_download_url": "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe"},
            {"name": "StudioLeash.exe.sha256", "browser_download_url": "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe.sha256"}
        ]
    }"#;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("studioleash-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn a_stable_release_is_offered_with_both_assets() {
        let release = parse_latest(RELEASE).expect("parse").expect("release");
        assert_eq!(release.version, Version::new(0, 2, 0));
        assert!(release.exe_url.ends_with("/StudioLeash.exe"));
        assert!(release.checksum_url.ends_with("/StudioLeash.exe.sha256"));
    }

    #[test]
    fn a_pre_release_is_never_offered() {
        let json = RELEASE.replace("\"prerelease\": false", "\"prerelease\": true");
        assert_eq!(parse_latest(&json), Ok(None));
        let tagged = RELEASE.replace("v0.2.0", "v0.3.0-test.1");
        assert_eq!(parse_latest(&tagged), Ok(None));
    }

    #[test]
    fn a_draft_is_never_offered() {
        let json = RELEASE.replace("\"draft\": false", "\"draft\": true");
        assert_eq!(parse_latest(&json), Ok(None));
    }

    #[test]
    fn a_release_without_the_checksum_is_an_error() {
        let json = RELEASE.replace("StudioLeash.exe.sha256\"", "Other.txt\"");
        assert!(parse_latest(&json).is_err());
    }

    #[test]
    fn an_asset_from_another_host_is_refused() {
        let json = RELEASE.replace(
            "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe\"",
            "https://example.com/StudioLeash.exe\"",
        );
        assert!(parse_latest(&json).is_err());
    }

    #[test]
    fn only_a_newer_version_counts() {
        let newer = Version::new(0, 2, 0);
        assert!(is_newer("0.1.0", &newer));
        assert!(!is_newer("0.2.0", &newer));
        assert!(!is_newer("0.3.0", &newer));
    }

    #[test]
    fn checksum_file_formats_are_read() {
        let hash = "A".repeat(64);
        let text = format!("{hash}  StudioLeash.exe\n");
        assert_eq!(parse_checksum(&text, EXE_ASSET), Ok("a".repeat(64)));
        let star = format!("{}  *StudioLeash.exe", "b".repeat(64));
        assert_eq!(parse_checksum(&star, EXE_ASSET), Ok("b".repeat(64)));
        let bare = "c".repeat(64);
        assert_eq!(parse_checksum(&bare, EXE_ASSET), Ok("c".repeat(64)));
        assert!(parse_checksum("not a hash", EXE_ASSET).is_err());
        let other = format!("{}  Other.exe", "d".repeat(64));
        assert!(parse_checksum(&other, EXE_ASSET).is_err());
    }

    #[test]
    fn sha256_of_known_input_matches() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_mismatched_download_is_refused() {
        assert!(verify(b"abc", &"0".repeat(64)).is_err());
        let good = sha256_hex(b"abc");
        assert!(verify(b"abc", &good).is_ok());
    }

    #[test]
    fn a_failed_check_leaves_the_current_exe_untouched() {
        // A checksum mismatch stops before stage, so the exe on disk
        // keeps its bytes. Model that order here.
        let dir = temp_dir("mismatch");
        let exe = dir.join(EXE_ASSET);
        std::fs::write(&exe, b"current").expect("exe");
        let downloaded = b"tampered";
        if verify(downloaded, &"f".repeat(64)).is_ok() {
            let staged = stage(&exe, downloaded).expect("stage");
            swap_in(&exe, &staged).expect("swap");
        }
        assert_eq!(std::fs::read(&exe).expect("read"), b"current");
        assert!(!staged_path(&exe).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_replaces_the_exe_and_keeps_a_copy_until_cleanup() {
        let dir = temp_dir("swap");
        let exe = dir.join(EXE_ASSET);
        std::fs::write(&exe, b"old bytes").expect("exe");
        let staged = stage(&exe, b"new bytes").expect("stage");
        swap_in(&exe, &staged).expect("swap");
        assert_eq!(std::fs::read(&exe).expect("read"), b"new bytes");
        assert_eq!(std::fs::read(old_path(&exe)).expect("old"), b"old bytes");
        assert!(!staged.exists());
        cleanup_old(&exe);
        assert!(!old_path(&exe).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_staged_file_puts_the_old_exe_back() {
        let dir = temp_dir("rollback");
        let exe = dir.join(EXE_ASSET);
        std::fs::write(&exe, b"current").expect("exe");
        let missing = dir.join("missing.new");
        assert!(swap_in(&exe, &missing).is_err());
        assert_eq!(std::fs::read(&exe).expect("read"), b"current");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn waiting_for_a_process_that_is_gone_returns_at_once() {
        // A pid far above any live one.
        assert!(wait_for_exit(u32::MAX - 7, Duration::from_millis(500)));
    }
}
