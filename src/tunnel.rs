//! cloudflared management: find, verify, install, and run the quick
//! tunnel. The public URL is never shown on screen and never logged.
//! It is stored only for clipboard copies.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::RwLock;

use crate::clipboard::Clipboard;

pub const CLOUDFLARED_ASSET: &str = "cloudflared-windows-amd64.exe";
pub const GITHUB_LATEST_URL: &str =
    "https://api.github.com/repos/cloudflare/cloudflared/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelPhase {
    Off,
    Starting,
    Up,
    Down,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelStatus {
    pub phase: TunnelPhase,
    pub url: Option<String>,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub detail: String,
}

impl TunnelStatus {
    pub fn off() -> Self {
        Self {
            phase: TunnelPhase::Off,
            url: None,
            path: None,
            version: None,
            detail: "Tunnel off.".to_owned(),
        }
    }
}

pub type TunnelHandle = Arc<RwLock<TunnelStatus>>;

pub fn new_tunnel_handle() -> TunnelHandle {
    Arc::new(RwLock::new(TunnelStatus::off()))
}

pub fn app_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("STUDIOLEASH_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(root) = std::env::var("LOCALAPPDATA") {
            let mut path = PathBuf::from(root);
            path.push("StudioLeash");
            return path;
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let mut path = PathBuf::from(home);
            path.push(".local");
            path.push("share");
            path.push("studioleash");
            return path;
        }
    }
    std::env::temp_dir().join("studioleash")
}

pub fn saved_path_file(data_dir: &Path) -> PathBuf {
    data_dir.join("cloudflared-path.txt")
}

pub fn load_saved_path(data_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(saved_path_file(data_dir)).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

pub fn save_path(data_dir: &Path, path: &Path) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(saved_path_file(data_dir), path.to_string_lossy().as_bytes());
}

fn path_candidates_in_dir(dir: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        vec![dir.join("cloudflared.exe")]
    }
    #[cfg(not(windows))]
    {
        vec![dir.join("cloudflared")]
    }
}

fn usual_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(root) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(&root);
            dirs.push(base.join("StudioLeash"));
            dirs.push(base.join("Programs").join("cloudflared"));
            dirs.push(base.join("cloudflared"));
        }
        if let Ok(root) = std::env::var("ProgramFiles") {
            dirs.push(PathBuf::from(root).join("cloudflared"));
        }
        if let Ok(root) = std::env::var("ProgramFiles(x86)") {
            dirs.push(PathBuf::from(root).join("cloudflared"));
        }
        dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
        if let Ok(home) = std::env::var("USERPROFILE") {
            dirs.push(
                PathBuf::from(home)
                    .join("scoop")
                    .join("apps")
                    .join("cloudflared")
                    .join("current"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
        if let Ok(home) = std::env::var("HOME") {
            dirs.push(PathBuf::from(home).join(".local").join("bin"));
        }
    }
    dirs
}

/// A PATH directory is searched only when it is absolute and is not
/// the current folder. Either case would otherwise resolve against
/// the current folder, which is never searched.
fn path_dir_allowed(dir: &Path, current: &Path) -> bool {
    dir.is_absolute() && dir != current
}

/// Every cloudflared candidate in search order: an explicit command,
/// the saved path, PATH, then usual install folders. Only existing
/// files are returned, without duplicates. The current folder is
/// never included through PATH.
pub fn cloudflared_candidates(explicit: Option<PathBuf>, saved: Option<PathBuf>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let push = |path: PathBuf, candidates: &mut Vec<PathBuf>| {
        if path.is_file() && !candidates.contains(&path) {
            candidates.push(path);
        }
    };
    if let Some(path) = explicit {
        push(path, &mut candidates);
    }
    if let Some(path) = saved {
        push(path, &mut candidates);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        let separator = if cfg!(windows) { ';' } else { ':' };
        let current = std::env::current_dir().unwrap_or_default();
        for entry in path_var.split(separator) {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let dir = PathBuf::from(entry);
            if !path_dir_allowed(&dir, &current) {
                continue;
            }
            for candidate in path_candidates_in_dir(&dir) {
                push(candidate, &mut candidates);
            }
        }
    }
    for dir in usual_install_dirs() {
        for candidate in path_candidates_in_dir(&dir) {
            push(candidate, &mut candidates);
        }
    }
    candidates
}

/// Find cloudflared: saved path, then PATH, then usual install folders.
/// Never the current folder.
pub fn find_cloudflared(saved: Option<PathBuf>) -> Option<PathBuf> {
    cloudflared_candidates(None, saved).into_iter().next()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCloudflared {
    pub path: PathBuf,
    pub version: String,
}

/// Resolve the first candidate that passes `--version`. The error
/// text is shown to the user when no candidate works.
pub fn resolve_cloudflared(
    explicit: Option<&Path>,
    data_dir: &Path,
) -> Result<ResolvedCloudflared, String> {
    let candidates =
        cloudflared_candidates(explicit.map(Path::to_path_buf), load_saved_path(data_dir));
    if candidates.is_empty() {
        return Err("cloudflared not found.".to_owned());
    }
    let mut last_error = String::new();
    for path in candidates {
        match verify_cloudflared(&path) {
            Ok(version) => return Ok(ResolvedCloudflared { path, version }),
            Err(err) => last_error = err,
        }
    }
    Err(format!(
        "cloudflared was found but did not pass --version: {last_error}"
    ))
}

/// True when the public URL answers HTTP at all. Our own server
/// answers 401 or 404 at the root, so any HTTP status means the
/// tunnel path works. Only a transport failure means it does not.
pub fn probe_public_url(url: &str) -> bool {
    ensure_tls_provider();
    match ureq::get(url).header("User-Agent", "StudioLeash").call() {
        Ok(_) => true,
        Err(ureq::Error::StatusCode(_)) => true,
        Err(_) => false,
    }
}

/// Run `path --version` with a timeout. Returns the version text.
pub fn verify_cloudflared(path: &Path) -> Result<String, String> {
    let path_owned = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = std::process::Command::new(&path_owned)
            .arg("--version")
            .output();
        let _ = tx.send(result);
    });
    let output = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "cloudflared --version timed out".to_owned())?
        .map_err(|err| format!("could not run cloudflared: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "cloudflared --version failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let first = text.lines().next().unwrap_or("").trim().to_owned();
    if first.is_empty() {
        Err("cloudflared --version gave no output".to_owned())
    } else {
        Ok(first)
    }
}

/// Extract a quick tunnel URL from a cloudflared output line.
pub fn parse_tunnel_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == ')' || c == '|' || c == '"' || c == '\'')
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    let host = candidate.strip_prefix("https://")?;
    if host.ends_with(".trycloudflare.com") && !host.contains('/') {
        Some(candidate.to_owned())
    } else {
        None
    }
}

/// Replace any tunnel URL in a line so it never reaches the screen or log.
pub fn sanitize_tunnel_line(line: &str) -> String {
    if let Some(url) = parse_tunnel_url(line) {
        line.replace(&url, "[tunnel URL hidden]")
    } else {
        line.to_owned()
    }
}

/// Pick the Windows amd64 asset URL from a GitHub release JSON body.
pub fn select_windows_asset(release_json: &serde_json::Value) -> Option<String> {
    let assets = release_json.get("assets")?.as_array()?;
    for asset in assets {
        if asset.get("name").and_then(|v| v.as_str()) == Some(CLOUDFLARED_ASSET) {
            if let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) {
                return Some(url.to_owned());
            }
        }
    }
    None
}

/// ureq is built without a bundled rustls crypto provider, so the
/// ring provider is installed once here. The aws-lc provider pulls
/// in a native build that the Windows CI image may not satisfy;
/// ring builds with the plain C compiler.
#[allow(deprecated)] // ring has no post-quantum groups; fine for a download
fn ensure_tls_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

pub fn install_cloudflared(data_dir: &Path) -> Result<PathBuf, String> {
    ensure_tls_provider();
    std::fs::create_dir_all(data_dir)
        .map_err(|err| format!("could not create data folder: {err}"))?;
    let release_text = ureq::get(GITHUB_LATEST_URL)
        .header("User-Agent", "StudioLeash")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| format!("could not check GitHub for cloudflared: {err}"))?
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("could not read GitHub release: {err}"))?;
    let release: serde_json::Value = serde_json::from_str(&release_text)
        .map_err(|err| format!("could not read GitHub release: {err}"))?;
    let asset_url = select_windows_asset(&release)
        .ok_or_else(|| "cloudflared release has no Windows asset".to_owned())?;
    let dest = if cfg!(windows) {
        data_dir.join("cloudflared.exe")
    } else {
        data_dir.join("cloudflared")
    };
    let mut response = ureq::get(&asset_url)
        .header("User-Agent", "StudioLeash")
        .call()
        .map_err(|err| format!("could not download cloudflared: {err}"))?;
    let mut file = std::fs::File::create(&dest)
        .map_err(|err| format!("could not write cloudflared: {err}"))?;
    std::io::copy(&mut response.body_mut().as_reader(), &mut file)
        .map_err(|err| format!("could not save cloudflared: {err}"))?;
    verify_cloudflared(&dest)?;
    save_path(data_dir, &dest);
    Ok(dest)
}

pub fn new_url_message(url: &str) -> String {
    format!("StudioLeash tunnel URL changed. Use this URL: {url}")
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tunnel_supervisor(
    binary: PathBuf,
    version: String,
    local_url: String,
    handle: TunnelHandle,
    clipboard: Arc<dyn Clipboard>,
    log: tokio::sync::mpsc::Sender<String>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut previous_url: Option<String> = None;
    loop {
        {
            let mut status = handle.write().await;
            status.phase = TunnelPhase::Starting;
            status.path = Some(binary.clone());
            status.version = Some(version.clone());
            status.detail = "Tunnel starting.".to_owned();
        }
        let _ = log.send("Tunnel starting.".to_owned()).await;
        let mut command = tokio::process::Command::new(&binary);
        command
            .arg("tunnel")
            .arg("--url")
            .arg(&local_url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            #[allow(unused_imports)] // creation_flags is inherent on new rustc
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let spawn_result = command.spawn();
        let mut child = match spawn_result {
            Ok(child) => child,
            Err(err) => {
                let missing = err.kind() == std::io::ErrorKind::NotFound;
                let detail = if missing {
                    "cloudflared not found. Install or locate it, then retry.".to_owned()
                } else {
                    format!("Tunnel could not start: {err}")
                };
                {
                    let mut status = handle.write().await;
                    status.phase = if missing {
                        TunnelPhase::Missing
                    } else {
                        TunnelPhase::Down
                    };
                    status.detail = detail.clone();
                }
                let _ = log.send(detail).await;
                if missing {
                    return;
                }
                if wait_shutdown_or_delay(&mut shutdown, Duration::from_secs(5)).await {
                    return;
                }
                continue;
            }
        };
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (line_tx, mut line_rx) = tokio::sync::mpsc::channel::<String>(64);
        if let Some(out) = stdout {
            let tx = line_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(line).await.is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(err_out) = stderr {
            let tx = line_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err_out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx.send(line).await.is_err() {
                        break;
                    }
                }
            });
        }
        drop(line_tx);
        // Periodic public URL check. The first tick fires at once, so
        // consume it and only check once a URL exists.
        let mut url_check = tokio::time::interval(Duration::from_secs(30));
        url_check.tick().await;
        loop {
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_ok() && *shutdown.borrow() {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return;
                    }
                }
                line = line_rx.recv() => {
                    match line {
                        Some(line) => {
                            if let Some(url) = parse_tunnel_url(&line) {
                                let changed = previous_url.as_deref() != Some(url.as_str());
                                previous_url = Some(url.clone());
                                {
                                    let mut status = handle.write().await;
                                    status.phase = TunnelPhase::Up;
                                    status.url = Some(url.clone());
                                    status.detail = "Tunnel up.".to_owned();
                                }
                                if changed {
                                    let message = new_url_message(&url);
                                    if let Err(err) = clipboard.copy(&message) {
                                        let _ = log.send(format!("Tunnel up. Clipboard copy failed: {err}")).await;
                                    } else {
                                        let _ = log.send("Tunnel up. New URL copied to clipboard.".to_owned()).await;
                                    }
                                }
                            } else {
                                let clean = sanitize_tunnel_line(&line);
                                let trimmed = clean.trim().to_owned();
                                if !trimmed.is_empty() {
                                    let _ = log.send(format!("Tunnel: {trimmed}")).await;
                                }
                            }
                        }
                        None => {
                            // Both output pipes closed, so the child is
                            // gone or going. Stop it and restart below.
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            break;
                        }
                    }
                }
                result = child.wait() => {
                    let _ = result;
                    break;
                }
                _ = url_check.tick() => {
                    let current_url = handle.read().await.url.clone();
                    if let Some(current_url) = current_url {
                        let reachable =
                            tokio::task::spawn_blocking(move || probe_public_url(&current_url))
                                .await
                                .unwrap_or(false);
                        if !reachable {
                            {
                                let mut status = handle.write().await;
                                status.phase = TunnelPhase::Down;
                                status.detail =
                                    "Tunnel URL check failed. Restarting tunnel.".to_owned();
                            }
                            let _ = log
                                .send("Tunnel URL check failed. Restarting tunnel.".to_owned())
                                .await;
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            break;
                        }
                    }
                }
            }
        }
        {
            let mut status = handle.write().await;
            status.phase = TunnelPhase::Down;
            status.detail = "Tunnel died. Restarting.".to_owned();
        }
        let _ = log.send("Tunnel died. Restarting.".to_owned()).await;
        if wait_shutdown_or_delay(&mut shutdown, Duration::from_secs(5)).await {
            return;
        }
    }
}

async fn wait_shutdown_or_delay(
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
    delay: Duration,
) -> bool {
    tokio::select! {
        changed = shutdown.changed() => changed.is_ok() && *shutdown.borrow(),
        _ = tokio::time::sleep(delay) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trycloudflare_url() {
        assert_eq!(
            parse_tunnel_url("https://abc123.trycloudflare.com"),
            Some("https://abc123.trycloudflare.com".to_owned())
        );
        assert_eq!(
            parse_tunnel_url("Visit it at https://xyz.trycloudflare.com now"),
            Some("https://xyz.trycloudflare.com".to_owned())
        );
        assert_eq!(parse_tunnel_url("https://example.com"), None);
        assert_eq!(parse_tunnel_url("no url here"), None);
        assert_eq!(parse_tunnel_url("https://a.trycloudflare.com/path"), None);
    }

    #[test]
    fn sanitize_hides_url() {
        let line = "created https://abc.trycloudflare.com done";
        let clean = sanitize_tunnel_line(line);
        assert!(!clean.contains("trycloudflare.com"), "{clean}");
        assert!(clean.contains("[tunnel URL hidden]"), "{clean}");
        assert_eq!(sanitize_tunnel_line("plain line"), "plain line");
    }

    #[test]
    fn selects_windows_asset() {
        let value = serde_json::json!({
            "assets": [
                {"name": "other", "browser_download_url": "https://example.com/other"},
                {"name": "cloudflared-windows-amd64.exe", "browser_download_url": "https://example.com/cf.exe"}
            ]
        });
        assert_eq!(
            select_windows_asset(&value).as_deref(),
            Some("https://example.com/cf.exe")
        );
        assert_eq!(
            select_windows_asset(&serde_json::json!({"assets": []})),
            None
        );
    }

    #[test]
    fn new_url_message_has_url_for_clipboard_only() {
        let message = new_url_message("https://abc.trycloudflare.com");
        assert!(message.contains("https://abc.trycloudflare.com"));
    }

    #[test]
    fn path_dir_must_be_absolute_and_not_current() {
        let current = PathBuf::from(if cfg!(windows) { r"C:\work" } else { "/work" });
        let other = if cfg!(windows) {
            PathBuf::from(r"C:\tools")
        } else {
            PathBuf::from("/opt/tools")
        };
        assert!(path_dir_allowed(&other, &current));
        assert!(!path_dir_allowed(&current, &current));
        assert!(!path_dir_allowed(Path::new("relative"), &current));
        assert!(!path_dir_allowed(Path::new("."), &current));
    }

    #[test]
    fn saved_path_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("studioleash-tunnel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_saved_path(&dir), None);
        let binary = dir.join("cloudflared.exe");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(&binary, b"fake").expect("write fake");
        save_path(&dir, &binary);
        assert_eq!(load_saved_path(&dir), Some(binary));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
