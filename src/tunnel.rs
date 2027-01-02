//! cloudflared management: find, verify, install, and run the quick
//! tunnel. The public URL is never shown on screen and never logged.
//! It is stored only for clipboard copies.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::RwLock;

use crate::admission::{endpoint_url, invite_text, Admission, AgentSeat};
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
            detail: String::new(),
        }
    }
}

pub type TunnelHandle = Arc<RwLock<TunnelStatus>>;

pub fn new_tunnel_handle() -> TunnelHandle {
    Arc::new(RwLock::new(TunnelStatus::off()))
}

/// The test data-directory override. Read only in debug builds, so a
/// release build always uses the real data folder and cannot be
/// pointed at a folder of a launcher's choosing (RT-01).
fn env_data_dir() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        match std::env::var("STUDIOLEASH_DATA_DIR") {
            Ok(dir) if !dir.trim().is_empty() => Some(PathBuf::from(dir)),
            _ => None,
        }
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

pub fn app_data_dir() -> PathBuf {
    if let Some(dir) = env_data_dir() {
        return dir;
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
/// the current folder, which is never searched. The comparison is
/// canonicalized where possible (RT-08), so a symlink or a different
/// spelling of the current folder ("./", "C:\\work\\..\\work") cannot
/// sneak the current folder back into the search. A directory that
/// cannot be canonicalized (it does not exist) falls back to the
/// lexical comparison.
fn path_dir_allowed(dir: &Path, current: &Path) -> bool {
    if !dir.is_absolute() {
        return false;
    }
    let canonical =
        |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical(dir) != canonical(current)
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

/// Consecutive failed probes needed before the tunnel restarts. One
/// slow or lost answer must not restart the tunnel and change the
/// public URL.
pub const PROBE_FAILURES_TO_RESTART: u32 = 3;

/// Budget for one probe request, well inside the 30 second probe
/// interval, so a hung connection cannot stall the supervisor.
pub const PROBE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Tracks consecutive failed public URL probes. Any success resets
/// the count. `record` returns true only when the failure threshold
/// is reached.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProbeTracker {
    consecutive_failures: u32,
}

impl ProbeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn failures(&self) -> u32 {
        self.consecutive_failures
    }

    pub fn reset(&mut self) {
        self.consecutive_failures = 0;
    }

    pub fn record(&mut self, reachable: bool) -> bool {
        if reachable {
            self.reset();
            return false;
        }
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.consecutive_failures >= PROBE_FAILURES_TO_RESTART
    }
}

/// Move a status to a not-up phase and clear the stored URL, so a
/// dead URL can never be handed out (for example by Copy Invite).
fn mark_tunnel_not_up(status: &mut TunnelStatus, phase: TunnelPhase, detail: String) {
    status.phase = phase;
    status.url = None;
    status.detail = detail;
}

/// A real URL change needs a previous URL. The first URL a tunnel
/// gets is not a change and must not copy a "URL changed" message.
fn is_real_url_change(previous: Option<&str>, current: &str) -> bool {
    matches!(previous, Some(prev) if prev != current)
}

/// Build an agent with a global timeout, so no HTTP request in this
/// module can hang forever. The download passes a long budget; the
/// probe passes a short one.
pub fn http_agent(global_timeout: Duration, status_as_error: bool) -> ureq::Agent {
    ensure_tls_provider();
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(global_timeout))
            .http_status_as_error(status_as_error)
            .build(),
    )
}

/// True only for our own server's unauthenticated response: 401,
/// a Bearer challenge, and the exact "Unauthorized" body from
/// `admission::unauthorized_response`. Cloudflare error pages for a
/// dead tunnel (502, 530, and friends) never match, nor does any
/// other HTTP answer.
fn response_is_ours(status: u16, www_authenticate: Option<&str>, body: &str) -> bool {
    status == 401
        && www_authenticate
            .map(|value| value.trim().eq_ignore_ascii_case("Bearer"))
            .unwrap_or(false)
        && body.trim() == "Unauthorized"
}

/// Probe the public URL for our own server. Asks for `/mcp`
/// without credentials: reaching our server answers with the
/// fingerprint in `response_is_ours`. Anything else, including
/// Cloudflare 5xx pages and transport failures, is a failed probe.
pub fn probe_public_url(url: &str) -> bool {
    let probe_url = format!("{}/mcp", url.trim_end_matches('/'));
    let agent = http_agent(PROBE_REQUEST_TIMEOUT, false);
    let Ok(mut response) = agent
        .get(&probe_url)
        .header("User-Agent", "StudioLeash")
        .call()
    else {
        return false;
    };
    let status = response.status().as_u16();
    let www_authenticate = response
        .headers()
        .get("www-authenticate")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let body = response.body_mut().read_to_string().unwrap_or_default();
    response_is_ours(status, www_authenticate.as_deref(), &body)
}

/// How long `cloudflared --version` may run before it is killed.
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// Run `path --version` with a timeout. Returns the version text.
pub fn verify_cloudflared(path: &Path) -> Result<String, String> {
    verify_cloudflared_with_timeout(path, VERIFY_TIMEOUT)
}

/// Run `path --version`, killing the child when the timeout passes
/// (RT-16). A hung candidate must not outlive its probe: the child
/// is killed and reaped, never left running behind a timed-out recv.
fn verify_cloudflared_with_timeout(path: &Path, timeout: Duration) -> Result<String, String> {
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not run cloudflared: {err}"))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("cloudflared --version timed out".to_owned());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                return Err(format!("could not run cloudflared: {err}"));
            }
        }
    }
    let output = child
        .wait_with_output()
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

/// End of a URL token inside a log line: whitespace or a delimiter
/// that can never be part of the URL cloudflared prints.
fn url_token_end(token: &str) -> usize {
    token
        .find(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ')' | '|' | '"' | '\'' | '<' | '>' | '[' | ']' | '{' | '}'
                )
        })
        .unwrap_or(token.len())
}

/// The host part of a URL token, without path, query, or fragment.
fn url_host(token: &str) -> Option<&str> {
    let after_scheme = token
        .strip_prefix("https://")
        .or_else(|| token.strip_prefix("http://"))?;
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    Some(&after_scheme[..end])
}

/// True when the host is a quick tunnel host: a non-empty label in
/// front of `.trycloudflare.com`, with hostname characters only.
fn is_trycloudflare_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    let Some(label) = lower.strip_suffix(".trycloudflare.com") else {
        return false;
    };
    !label.is_empty()
        && !label.starts_with('.')
        && !label.ends_with('.')
        && !label.contains("..")
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
}

/// Extract a quick tunnel URL from a cloudflared output line. A
/// trailing path, query, or fragment still counts (RT-09): the
/// tunnel URL is the origin. Sentence punctuation after the URL is
/// not part of it.
pub fn parse_tunnel_url(line: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(start) = line[search_from..].find("https://") {
        let start = search_from + start;
        let token = &line[start..];
        let token = &token[..url_token_end(token)];
        let host = url_host(token).unwrap_or_default();
        // One trailing dot is sentence punctuation (or a root FQDN
        // dot), not part of the tunnel host.
        let host = host.strip_suffix('.').unwrap_or(host);
        if is_trycloudflare_host(host) {
            return Some(format!("https://{host}"));
        }
        search_from = start + "https://".len();
    }
    None
}

/// Replace every URL in a line so no URL ever reaches the screen or
/// the saved log (RT-09). A tunnel URL is named as such; any other
/// URL is hidden generically.
pub fn sanitize_tunnel_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let https_at = rest.find("https://");
        let http_at = rest.find("http://");
        let start = match (https_at, http_at) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        let token = &rest[start..];
        let token = &token[..url_token_end(token)];
        // Sentence punctuation a token can end with is not part of
        // the URL. Keep it outside the hidden span.
        let trimmed_len = token.trim_end_matches(['.', ',', ';', ':']).len();
        let (url_token, tail) = token.split_at(trimmed_len);
        out.push_str(&rest[..start]);
        let hidden = match url_host(url_token) {
            Some(host) if is_trycloudflare_host(host) => "[tunnel URL hidden]",
            _ => "[URL hidden]",
        };
        out.push_str(hidden);
        out.push_str(tail);
        rest = &rest[start + token.len()..];
    }
    out.push_str(rest);
    out
}

/// Pick the Windows amd64 asset URL from a GitHub release JSON body.
pub fn select_windows_asset(release_json: &serde_json::Value) -> Option<String> {
    select_windows_asset_with_digest(release_json).map(|(url, _)| url)
}

/// The expected SHA-256 hex digest for the Windows asset, parsed
/// from the asset's GitHub `digest` field ("sha256:<hex>"). Anything
/// else (missing, wrong algorithm, wrong length, non-hex) is None,
/// and the install refuses to proceed without a match (RT-08).
fn asset_digest_hex(asset: &serde_json::Value) -> Option<String> {
    let digest = asset.get("digest")?.as_str()?;
    let hex = digest.strip_prefix("sha256:")?.to_ascii_lowercase();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

/// Pick the Windows amd64 asset URL and its published SHA-256 digest
/// from a GitHub release JSON body.
pub fn select_windows_asset_with_digest(
    release_json: &serde_json::Value,
) -> Option<(String, Option<String>)> {
    let assets = release_json.get("assets")?.as_array()?;
    for asset in assets {
        if asset.get("name").and_then(|v| v.as_str()) == Some(CLOUDFLARED_ASSET) {
            if let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) {
                return Some((url.to_owned(), asset_digest_hex(asset)));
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
pub fn ensure_tls_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Stream a download to `dest` while hashing it, then compare the
/// SHA-256 with the digest GitHub published for the asset. A
/// mismatch is an error and the caller deletes the file (RT-08).
fn download_and_verify(
    reader: &mut dyn std::io::Read,
    dest: &Path,
    expected_hex: &str,
) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let mut file =
        std::fs::File::create(dest).map_err(|err| format!("could not write cloudflared: {err}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|err| format!("could not save cloudflared: {err}"))?;
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read];
        hasher.update(chunk);
        file.write_all(chunk)
            .map_err(|err| format!("could not save cloudflared: {err}"))?;
    }
    drop(file);
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if actual.eq_ignore_ascii_case(expected_hex) {
        Ok(())
    } else {
        Err(format!(
            "cloudflared download SHA-256 mismatch (expected {expected_hex}, got {actual}). \
             Refusing to install."
        ))
    }
}

pub fn install_cloudflared(data_dir: &Path) -> Result<PathBuf, String> {
    ensure_tls_provider();
    std::fs::create_dir_all(data_dir)
        .map_err(|err| format!("could not create data folder: {err}"))?;
    let release_text = http_agent(Duration::from_secs(30), true)
        .get(GITHUB_LATEST_URL)
        .header("User-Agent", "StudioLeash")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| format!("could not check GitHub for cloudflared: {err}"))?
        .body_mut()
        .read_to_string()
        .map_err(|err| format!("could not read GitHub release: {err}"))?;
    let release: serde_json::Value = serde_json::from_str(&release_text)
        .map_err(|err| format!("could not read GitHub release: {err}"))?;
    let (asset_url, expected_digest) = select_windows_asset_with_digest(&release)
        .ok_or_else(|| "cloudflared release has no Windows asset".to_owned())?;
    // The download is verified against the SHA-256 digest GitHub
    // publishes for the asset. No digest or no match means no
    // install (RT-08): a downloaded tunnel binary is code we run.
    let expected_digest = expected_digest.ok_or_else(|| {
        "cloudflared release asset has no SHA-256 digest. Refusing to install.".to_owned()
    })?;
    let dest = if cfg!(windows) {
        data_dir.join("cloudflared.exe")
    } else {
        data_dir.join("cloudflared")
    };
    let mut response = http_agent(Duration::from_secs(300), true)
        .get(&asset_url)
        .header("User-Agent", "StudioLeash")
        .call()
        .map_err(|err| format!("could not download cloudflared: {err}"))?;
    let download = {
        let mut reader = response.body_mut().as_reader();
        download_and_verify(&mut reader, &dest, &expected_digest)
    };
    match download {
        Ok(()) => {}
        Err(err) => {
            let _ = std::fs::remove_file(&dest);
            return Err(err);
        }
    }
    verify_cloudflared(&dest)?;
    save_path(data_dir, &dest);
    Ok(dest)
}

pub fn new_url_message(url: &str) -> String {
    format!(
        "StudioLeash tunnel URL changed. Use this URL: {} and keep your session key.",
        endpoint_url(url)
    )
}

/// The same message for a first tunnel URL, which is not a change.
pub fn tunnel_url_message(url: &str) -> String {
    format!(
        "StudioLeash tunnel URL. Use this URL: {} and keep your session key.",
        endpoint_url(url)
    )
}

/// Clipboard text for a tunnel URL that is new to the agent.
/// Nobody admitted yet: the full invite for that URL. An agent is
/// pending or admitted: the new URL only, because a pending or
/// admitted agent keeps its session and does not register again.
fn tunnel_url_clipboard_text(admission: &Admission, url: &str, changed: bool) -> String {
    match admission.snapshot().seat {
        AgentSeat::Waiting => match admission.join_key_str() {
            Some(join_key) => invite_text(url, &join_key),
            None => new_url_message(url),
        },
        AgentSeat::Pending(_) | AgentSeat::Admitted(_) => {
            if changed {
                new_url_message(url)
            } else {
                tunnel_url_message(url)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tunnel_supervisor(
    binary: PathBuf,
    version: String,
    local_url: String,
    handle: TunnelHandle,
    admission: Arc<Admission>,
    clipboard: Arc<dyn Clipboard>,
    log: tokio::sync::mpsc::Sender<String>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    copy_on_start: bool,
) {
    let mut previous_url: Option<String> = None;
    let mut probe_tracker = ProbeTracker::new();
    loop {
        probe_tracker.reset();
        {
            let mut status = handle.write().await;
            mark_tunnel_not_up(&mut status, TunnelPhase::Starting, String::new());
            status.path = Some(binary.clone());
            status.version = Some(version.clone());
        }
        let mut command = tokio::process::Command::new(&binary);
        command
            .arg("tunnel")
            .arg("--url")
            .arg(&local_url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        {
            // Own process group, so kill_child can signal the whole
            // group (RT-16).
            command.process_group(0);
        }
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
                    let phase = if missing {
                        TunnelPhase::Missing
                    } else {
                        TunnelPhase::Down
                    };
                    mark_tunnel_not_up(&mut status, phase, detail.clone());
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
                                                kill_child(&mut child).await;
                        return;
                    }
                }
                line = line_rx.recv() => {
                    match line {
                        Some(line) => {
                            if let Some(url) = parse_tunnel_url(&line) {
                                let changed =
                                    is_real_url_change(previous_url.as_deref(), &url);
                                let first_url = previous_url.is_none();
                                previous_url = Some(url.clone());
                                probe_tracker.reset();
                                {
                                    let mut status = handle.write().await;
                                    status.phase = TunnelPhase::Up;
                                    status.url = Some(url.clone());
                                    status.detail = String::new();
                                }
                                if changed || (first_url && copy_on_start) {
                                    // First URL: copy the invite
                                    // automatically when the setting
                                    // allows it. A real change:
                                    // copy the new URL for an agent
                                    // that stays admitted, or a fresh
                                    // invite if nobody has joined yet.
                                    // A successful copy is routine and
                                    // not logged; a failed one is an
                                    // error and is.
                                    let message =
                                        tunnel_url_clipboard_text(&admission, &url, changed);
                                    if let Err(err) = clipboard.copy(&message) {
                                        let _ = log
                                            .send(format!("Clipboard copy failed: {err}"))
                                            .await;
                                    }
                                }
                            }
                            // A line with no tunnel URL is routine
                            // cloudflared output. It is read only to
                            // find the URL and never reaches the log.
                        }
                        None => {
                            // Both output pipes closed, so the child is
                            // gone or going. Stop it and restart below.
                                                        kill_child(&mut child).await;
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
                        if probe_tracker.record(reachable) {
                            probe_tracker.reset();
                            let detail = format!(
                                "Tunnel URL check failed {} times in a row. \
                                 Restarting tunnel.",
                                PROBE_FAILURES_TO_RESTART
                            );
                            {
                                let mut status = handle.write().await;
                                mark_tunnel_not_up(
                                    &mut status,
                                    TunnelPhase::Down,
                                    detail.clone(),
                                );
                            }
                            let _ = log.send(detail).await;
                            kill_child(&mut child).await;
                            break;
                        }
                        // A failed probe below the restart threshold
                        // is routine monitoring, not an error yet:
                        // nothing is logged until the restart.
                    }
                }
            }
        }
        {
            let mut status = handle.write().await;
            mark_tunnel_not_up(
                &mut status,
                TunnelPhase::Down,
                "Tunnel died. Restarting.".to_owned(),
            );
        }
        let _ = log.send("Tunnel died. Restarting.".to_owned()).await;
        if wait_shutdown_or_delay(&mut shutdown, Duration::from_secs(5)).await {
            return;
        }
    }
}

/// Kill the tunnel child and wait for it. On Unix the child runs in
/// its own process group (see the spawn site), so the whole group is
/// signalled and no helper the child started is left behind (RT-16).
/// On Windows the app job closes over the process tree at exit.
async fn kill_child(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .status();
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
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
        // RT-09: a trailing path, query, or sentence dot still gives
        // the tunnel origin. Before the fix these returned None and
        // the line was logged with the URL visible.
        assert_eq!(
            parse_tunnel_url("https://a.trycloudflare.com/path"),
            Some("https://a.trycloudflare.com".to_owned())
        );
        assert_eq!(
            parse_tunnel_url("go to https://a.trycloudflare.com/?x=1 now"),
            Some("https://a.trycloudflare.com".to_owned())
        );
        assert_eq!(
            parse_tunnel_url("Tunnel at https://a.trycloudflare.com."),
            Some("https://a.trycloudflare.com".to_owned())
        );
        assert_eq!(
            parse_tunnel_url("see https://example.com then https://b.trycloudflare.com"),
            Some("https://b.trycloudflare.com".to_owned())
        );
        assert_eq!(parse_tunnel_url("https://trycloudflare.com"), None);
        assert_eq!(parse_tunnel_url("https://.trycloudflare.com"), None);
    }

    #[test]
    fn sanitize_hides_url() {
        let line = "created https://abc.trycloudflare.com done";
        let clean = sanitize_tunnel_line(line);
        assert!(!clean.contains("trycloudflare.com"), "{clean}");
        assert!(clean.contains("[tunnel URL hidden]"), "{clean}");
        assert_eq!(sanitize_tunnel_line("plain line"), "plain line");
        // RT-09: every URL form is hidden, tunnel or not, with or
        // without a path.
        let clean = sanitize_tunnel_line("open https://a.trycloudflare.com/path?x=1 please");
        assert!(!clean.contains("trycloudflare"), "{clean}");
        let clean = sanitize_tunnel_line(
            "docs at https://example.com/page, tunnel https://a.trycloudflare.com",
        );
        assert!(!clean.contains("example.com"), "{clean}");
        assert!(!clean.contains("trycloudflare"), "{clean}");
        assert!(clean.contains("[URL hidden]"), "{clean}");
        assert!(clean.contains("[tunnel URL hidden]"), "{clean}");
        let clean = sanitize_tunnel_line("local http://127.0.0.1:8080/mcp here");
        assert!(!clean.contains("127.0.0.1"), "{clean}");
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
    fn asset_digest_must_be_a_sha256_hex_digest() {
        // RT-08. The digest GitHub publishes for the current
        // cloudflared Windows asset, as fetched for phase 7.
        let asset = |digest: &str| {
            serde_json::json!({
                "name": CLOUDFLARED_ASSET,
                "browser_download_url": "https://example.com/cf.exe",
                "digest": digest,
            })
        };
        assert_eq!(
            asset_digest_hex(&asset(
                "sha256:6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264"
            )),
            Some("6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264".to_owned())
        );
        // Uppercase hex is the same digest.
        assert!(asset_digest_hex(&asset(
            "sha256:6957105ACAF646BD45A85F651057BDE93738A7124DC41D6324F8ABFE530A7264"
        ))
        .is_some());
        // Anything else must not be trusted as a digest.
        for bad in [
            "",
            "6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264",
            "sha256:abc",
            "sha256:zzzz105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264",
            "md5:6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264",
        ] {
            assert_eq!(asset_digest_hex(&asset(bad)), None, "{bad}");
        }
        let no_digest = serde_json::json!({
            "name": CLOUDFLARED_ASSET,
            "browser_download_url": "https://example.com/cf.exe",
        });
        assert_eq!(asset_digest_hex(&no_digest), None);
        // The selector hands back url plus digest together; a
        // url-only asset yields None for the digest, which install
        // treats as refuse.
        let release = serde_json::json!({"assets": [no_digest]});
        assert_eq!(
            select_windows_asset_with_digest(&release),
            Some(("https://example.com/cf.exe".to_owned(), None))
        );
    }

    #[test]
    fn a_download_whose_hash_mismatches_is_refused() {
        // RT-08, without the network: feed download_and_verify a
        // canned body. sha256("abc") is a known vector.
        let dir =
            std::env::temp_dir().join(format!("studioleash-tunnel-digest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let dest = dir.join("cloudflared");
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let mut source: &[u8] = b"abc";
        assert!(download_and_verify(&mut source, &dest, good).is_ok());
        assert_eq!(std::fs::read(&dest).expect("dest"), b"abc");

        let mut source: &[u8] = b"abc";
        let err = download_and_verify(&mut source, &dest, &"0".repeat(64))
            .expect_err("mismatch must fail");
        assert!(err.contains("mismatch"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_version_child_is_killed_on_timeout() {
        // RT-16: the probe returns at its deadline and the child is
        // gone, not left running behind the timeout.
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("studioleash-tunnel-hung-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let pid_file = dir.join("pid");
        let script = dir.join("fake-cloudflared");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho $$ > {}\nsleep 30\n", pid_file.display()),
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let started = std::time::Instant::now();
        let err = verify_cloudflared_with_timeout(&script, Duration::from_millis(300))
            .expect_err("hung child must time out");
        assert!(err.contains("timed out"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "probe must return at its deadline, took {:?}",
            started.elapsed()
        );
        let pid = std::fs::read_to_string(&pid_file).expect("pid file");
        let alive = std::process::Command::new("kill")
            .args(["-0", pid.trim()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        assert!(!alive, "hung child {pid} must be dead after the timeout");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn routine_tunnel_output_never_reaches_the_log() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;

        use crate::admission::Admission;
        use crate::clipboard::FakeClipboard;

        let dir =
            std::env::temp_dir().join(format!("studioleash-tunnel-routine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let script = dir.join("fake-cloudflared");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             echo 2026-01-01T00:00:00Z INF Starting tunnel tunnelID=test\n\
             echo https://abc.trycloudflare.com\n\
             echo 2026-01-01T00:00:01Z INF Registered tunnel connection\n\
             sleep 30\n",
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let handle = new_tunnel_handle();
        let admission = Arc::new(Admission::new(Duration::from_secs(60)).expect("admission"));
        let clipboard: Arc<dyn crate::clipboard::Clipboard> = Arc::new(FakeClipboard::new());
        let (log_tx, mut log_rx) = tokio::sync::mpsc::channel::<String>(64);
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_tunnel_supervisor(
            script,
            "fake".to_owned(),
            "http://127.0.0.1:8765".to_owned(),
            handle.clone(),
            admission,
            clipboard,
            log_tx,
            shutdown_rx,
            false,
        ));

        let deadline = Instant::now() + Duration::from_secs(10);
        while handle.read().await.phase != TunnelPhase::Up {
            assert!(Instant::now() < deadline, "tunnel never came up");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Let the routine line after the URL be read too.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;

        let mut logged = Vec::new();
        while let Ok(line) = log_rx.try_recv() {
            logged.push(line);
        }
        assert!(
            logged.is_empty(),
            "routine tunnel output logged: {logged:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_the_current_dir_is_not_an_allowed_path_dir() {
        // RT-08: canonicalization sees through the symlink.
        let dir =
            std::env::temp_dir().join(format!("studioleash-tunnel-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let current = dir.join("real");
        std::fs::create_dir_all(&current).expect("mkdir");
        let link = dir.join("link");
        std::os::unix::fs::symlink(&current, &link).expect("symlink");
        assert!(!path_dir_allowed(&link, &current));
        assert!(path_dir_allowed(&dir, &current));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_url_message_has_url_for_clipboard_only() {
        let message = new_url_message("https://abc.trycloudflare.com");
        assert!(
            message.contains("https://abc.trycloudflare.com/mcp"),
            "{message}"
        );
        assert!(message.contains("keep your session key"), "{message}");
    }

    #[test]
    fn first_url_clipboard_text_is_invite_only_while_waiting() {
        use crate::admission::{Admission, BeginOutcome};
        let adm = Arc::new(Admission::new(Duration::from_secs(60)).expect("admission"));
        let join = adm.join_key_str().expect("join key");
        let text = tunnel_url_clipboard_text(&adm, "https://abc.trycloudflare.com", false);
        assert!(text.contains(&format!("Join key: {join}")), "{text}");
        assert!(text.contains("https://abc.trycloudflare.com/mcp"), "{text}");
        // Once a registration is pending, the clipboard text is the
        // new URL only: no join key is handed out a second time.
        assert!(matches!(
            adm.begin_register("agent-one", Some(&join)),
            BeginOutcome::Pending { .. }
        ));
        let text = tunnel_url_clipboard_text(&adm, "https://abc.trycloudflare.com", false);
        assert!(text.contains("keep your session key"), "{text}");
        assert!(
            !text.contains("changed"),
            "first URL is not a change: {text}"
        );
        assert!(!text.contains(&join), "join key leaked: {text}");
        let text = tunnel_url_clipboard_text(&adm, "https://abc.trycloudflare.com", true);
        assert!(text.contains("changed"), "{text}");
    }

    #[test]
    fn only_our_own_response_counts_as_up() {
        // Our server, reached through the tunnel without credentials.
        assert!(response_is_ours(401, Some("Bearer"), "Unauthorized\n"));
        assert!(response_is_ours(401, Some("bearer"), "Unauthorized"));
        // Cloudflare error pages for a dead tunnel are not our server.
        assert!(!response_is_ours(
            502,
            None,
            "<html>cloudflare error</html>"
        ));
        assert!(!response_is_ours(530, None, "error 530"));
        assert!(!response_is_ours(503, None, "Service Unavailable"));
        // Other answers from anyone are not our fingerprint either.
        assert!(!response_is_ours(200, None, "Unauthorized"));
        assert!(!response_is_ours(404, None, "Unauthorized"));
        assert!(!response_is_ours(401, None, "Unauthorized"));
        assert!(!response_is_ours(401, Some("Basic"), "Unauthorized"));
        assert!(!response_is_ours(401, Some("Bearer"), "someone else"));
    }

    #[test]
    fn restart_needs_three_failed_probes_in_a_row() {
        let mut tracker = ProbeTracker::new();
        assert!(!tracker.record(false));
        assert_eq!(tracker.failures(), 1);
        assert!(!tracker.record(false));
        assert_eq!(tracker.failures(), 2);
        // A success in between resets the count.
        assert!(!tracker.record(true));
        assert_eq!(tracker.failures(), 0);
        assert!(!tracker.record(false));
        assert!(!tracker.record(false));
        assert!(tracker.record(false), "third failure in a row restarts");
        tracker.reset();
        assert_eq!(tracker.failures(), 0);
        assert_eq!(PROBE_FAILURES_TO_RESTART, 3);
    }

    #[test]
    fn not_up_status_clears_stored_url() {
        let mut status = TunnelStatus {
            phase: TunnelPhase::Up,
            url: Some("https://abc.trycloudflare.com".to_owned()),
            path: None,
            version: None,
            detail: String::new(),
        };
        mark_tunnel_not_up(&mut status, TunnelPhase::Down, "Tunnel died.".to_owned());
        assert_eq!(status.phase, TunnelPhase::Down);
        assert_eq!(status.url, None);
    }

    #[test]
    fn first_url_is_not_a_change() {
        assert!(!is_real_url_change(None, "https://a.trycloudflare.com"));
        assert!(!is_real_url_change(
            Some("https://a.trycloudflare.com"),
            "https://a.trycloudflare.com"
        ));
        assert!(is_real_url_change(
            Some("https://a.trycloudflare.com"),
            "https://b.trycloudflare.com"
        ));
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
    fn the_data_dir_env_var_is_read_only_in_debug_builds() {
        // RT-01, the sibling of STUDIOLEASH_INSTANCE_NAME.
        std::env::set_var("STUDIOLEASH_DATA_DIR", "some-test-dir");
        let got = env_data_dir();
        std::env::remove_var("STUDIOLEASH_DATA_DIR");
        if cfg!(debug_assertions) {
            assert_eq!(got, Some(PathBuf::from("some-test-dir")));
        } else {
            assert_eq!(got, None, "release builds must ignore it");
        }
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
