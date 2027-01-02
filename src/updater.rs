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

/// The result of a latest-release check. `NoReleases` is its own
/// outcome, not an error and not "up to date": GitHub answers 404
/// for `releases/latest` until the first release exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    Available(Release),
    UpToDate,
    NoReleases,
}

/// Read the latest-release JSON. `Ok(None)` for a draft or pre-release,
/// which the updater never offers. `Err` for a release that is not
/// usable (no tag, no exe, no checksum, or a URL outside GitHub).
pub fn parse_latest(json: &str) -> Result<Option<Release>, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|err| format!("release data is not JSON: {err}"))?;
    // Both fields must be present booleans (RT-13). A release object
    // with them missing or null is not a shape this build accepts.
    let draft = value
        .get("draft")
        .and_then(Value::as_bool)
        .ok_or("release has no draft field")?;
    let prerelease = value
        .get("prerelease")
        .and_then(Value::as_bool)
        .ok_or("release has no prerelease field")?;
    if draft || prerelease {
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
    let exe_url = asset_url(assets, &tag, EXE_ASSET)?;
    let checksum_url = asset_url(assets, &tag, CHECKSUM_ASSET)?;
    Ok(Some(Release {
        tag,
        version,
        exe_url,
        checksum_url,
    }))
}

fn parse_tag(tag: &str) -> Result<Version, String> {
    let bare = tag.strip_prefix('v').unwrap_or(tag);
    // Build metadata (`v0.2.0+999`) parses as a version but does not
    // change ordering, so the tag this build would install from
    // would not be the version it thinks it installed (RT-13).
    if bare.contains('+') {
        return Err(format!(
            "release tag \"{tag}\" has build metadata, which is not accepted"
        ));
    }
    Version::parse(bare).map_err(|err| format!("release tag \"{tag}\" is not a version: {err}"))
}

/// True only for the exact download URL shape this repository
/// publishes: this scheme and host, this repository, the release's
/// own tag as one path segment, and the asset name as the last
/// segment. No traversal, query, fragment, userinfo, or extra
/// segment gets through (RT-13).
fn is_expected_asset_url(url: &str, tag: &str, name: &str) -> bool {
    let Some(rest) = url.strip_prefix(DOWNLOAD_PREFIX) else {
        return false;
    };
    let mut segments = rest.split('/');
    let url_tag = segments.next().unwrap_or_default();
    let url_name = segments.next().unwrap_or_default();
    if segments.next().is_some() || url_tag != tag || url_name != name {
        return false;
    }
    !tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn asset_url(assets: &[Value], tag: &str, name: &str) -> Result<String, String> {
    let url = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(name))
        .and_then(|asset| asset.get("browser_download_url").and_then(Value::as_str))
        .ok_or_else(|| format!("release has no {name}"))?;
    if !is_expected_asset_url(url, tag, name) {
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
/// optional `*` before the name. Only a line that names the file
/// counts (RT-13): a bare hash line never wins over the named line,
/// and a file with no named line is an error.
pub fn parse_checksum(text: &str, file_name: &str) -> Result<String, String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let named = parts.next().map(|name| name.trim_start_matches('*'));
        if named == Some(file_name) && is_hex_digest(hash) {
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

/// Like `fetch_text`, but an HTTP error status is returned with its
/// body instead of failing. The latest-release check needs the
/// status itself: 404 there means no release exists yet, which is
/// a result to report, not a failed check.
fn fetch_text_with_status(url: &str, limit: u64) -> Result<(u16, String), String> {
    let mut response = crate::tunnel::http_agent(Duration::from_secs(60), false)
        .get(url)
        .header("User-Agent", "StudioLeash")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| format!("could not reach GitHub: {err}"))?;
    let status = response.status().as_u16();
    let text = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(|err| format!("could not read GitHub response: {err}"))?;
    Ok((status, text))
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

/// Turn a latest-release response into a check outcome. A 404 is
/// `NoReleases` (no release has been published yet), a 2xx with a
/// newer stable release is `Available`, and any other status is an
/// error naming the status.
pub fn check_result(status: u16, text: &str, current: &str) -> Result<UpdateCheck, String> {
    if status == 404 {
        return Ok(UpdateCheck::NoReleases);
    }
    if !(200..300).contains(&status) {
        return Err(format!("GitHub returned HTTP {status}"));
    }
    match parse_latest(text)? {
        Some(release) if is_newer(current, &release.version) => Ok(UpdateCheck::Available(release)),
        _ => Ok(UpdateCheck::UpToDate),
    }
}

/// Ask GitHub for the latest release. `Available` only when a
/// stable release is newer than `current`.
pub fn check_latest(current: &str) -> Result<UpdateCheck, String> {
    crate::tunnel::ensure_tls_provider();
    let (status, text) = fetch_text_with_status(LATEST_API_URL, 1024 * 1024)?;
    check_result(status, &text, current)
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

/// Write verified bytes to a fresh staging file beside the exe and
/// flush them to disk. The staging name is unguessable and created
/// with `create_new`, so a planted symlink at the old fixed `.new`
/// name is never written through (RT-14). The returned path is what
/// `swap_in` moves into place.
pub fn stage(exe: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let (path, mut file) =
        crate::permissions::create_staging_file(exe, &format!("{EXE_ASSET}.new"))
            .map_err(|err| format!("could not stage the update: {err}"))?;
    let result = (|| -> std::io::Result<()> {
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

/// The pid a launch should wait for, if any (RT-17). Only a freshly
/// updated exe is told to wait, and it can tell it is one: a swap
/// leaves the old exe beside it as `.old`. A launch that merely
/// passes `--update-wait-pid` with no `.old` beside it waits for
/// nobody, so no launch can park itself on an arbitrary process.
pub fn update_wait_pid_for(exe: &Path, pid: Option<u32>) -> Option<u32> {
    match pid {
        Some(pid) if old_path(exe).exists() => Some(pid),
        _ => None,
    }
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
    fn a_404_from_the_latest_endpoint_means_no_releases_yet() {
        // With no published release, releases/latest answers 404.
        // That is its own outcome, not a failed check and not
        // "up to date".
        let body = r#"{"message":"Not Found","status":"404"}"#;
        assert_eq!(
            check_result(404, body, "0.1.0"),
            Ok(UpdateCheck::NoReleases)
        );
    }

    #[test]
    fn check_result_distinguishes_available_up_to_date_and_errors() {
        assert!(matches!(
            check_result(200, RELEASE, "0.1.0"),
            Ok(UpdateCheck::Available(_))
        ));
        assert_eq!(
            check_result(200, RELEASE, "0.2.0"),
            Ok(UpdateCheck::UpToDate)
        );
        let err = check_result(500, "boom", "0.1.0").expect_err("500 must fail");
        assert!(err.contains("500"), "{err}");
        assert!(!err.contains("404"), "{err}");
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
        assert!(parse_checksum("not a hash", EXE_ASSET).is_err());
        let other = format!("{}  Other.exe", "d".repeat(64));
        assert!(parse_checksum(&other, EXE_ASSET).is_err());
    }

    #[test]
    fn a_bare_hash_line_never_wins_over_the_named_line() {
        // RT-13: the first bare hash used to be accepted as the exe
        // hash even when a named line followed it.
        let named = "a".repeat(64);
        let text = format!("{}\n{named}  StudioLeash.exe\n", "c".repeat(64));
        assert_eq!(parse_checksum(&text, EXE_ASSET), Ok(named));
        assert!(parse_checksum(&"c".repeat(64), EXE_ASSET).is_err());
    }

    #[test]
    fn asset_urls_must_match_the_exact_published_shape() {
        // RT-13: traversal, query suffixes, extra segments, and a
        // tag that is not this release's tag are all refused.
        let good =
            "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe";
        assert!(is_expected_asset_url(good, "v0.2.0", EXE_ASSET));
        for url in [
            "https://github.com/ianthella/StudioLeash/releases/download/../../evil/StudioLeash.exe",
            "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe?dl=1",
            "https://github.com/ianthella/StudioLeash/releases/download/v@evil.example/StudioLeash.exe",
            "https://github.com/ianthella/StudioLeash/releases/download/v9.9.9/StudioLeash.exe",
            "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/extra/StudioLeash.exe",
            "https://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe.sha256",
            "http://github.com/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe",
            "https://github.com@evil.example/ianthella/StudioLeash/releases/download/v0.2.0/StudioLeash.exe",
        ] {
            assert!(!is_expected_asset_url(url, "v0.2.0", EXE_ASSET), "{url}");
        }
    }

    #[test]
    fn a_release_missing_draft_or_prerelease_fields_is_refused() {
        // RT-13: only exact true excluded a release before.
        let no_draft = RELEASE.replace("        \"draft\": false,\n", "");
        assert!(!no_draft.contains("\"draft\""));
        assert!(parse_latest(&no_draft).is_err());
        let null_prerelease = RELEASE.replace("\"prerelease\": false", "\"prerelease\": null");
        assert!(parse_latest(&null_prerelease).is_err());
    }

    #[test]
    fn a_tag_with_build_metadata_is_refused() {
        let json = RELEASE.replace("v0.2.0", "v0.2.0+999");
        assert!(parse_latest(&json).is_err());
    }

    #[test]
    fn a_wait_pid_is_honoured_only_beside_a_swapped_old_exe() {
        // RT-17.
        let dir = temp_dir("wait-pid");
        let exe = dir.join(EXE_ASSET);
        std::fs::write(&exe, b"new").expect("exe");
        assert_eq!(update_wait_pid_for(&exe, Some(4242)), None);
        std::fs::write(old_path(&exe), b"old").expect("old");
        assert_eq!(update_wait_pid_for(&exe, Some(4242)), Some(4242));
        assert_eq!(update_wait_pid_for(&exe, None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn staging_does_not_write_through_a_planted_symlink() {
        // RT-14: the fixed staged name is never opened for writing.
        let dir = temp_dir("stage-symlink");
        let exe = dir.join(EXE_ASSET);
        std::fs::write(&exe, b"current").expect("exe");
        let victim = dir.join("victim.bin");
        std::fs::write(&victim, b"keep me").expect("victim");
        std::os::unix::fs::symlink(&victim, staged_path(&exe)).expect("plant symlink");
        let staged = stage(&exe, b"new bytes").expect("stage");
        assert_eq!(std::fs::read(&victim).expect("victim read"), b"keep me");
        assert_eq!(std::fs::read(&staged).expect("staged read"), b"new bytes");
        let _ = std::fs::remove_dir_all(&dir);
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
