use rmcp::service::RunningService;
use rmcp::transport::child_process::TokioChildProcess;
use rmcp::{transport::ConfigureCommandExt, ClientHandler, RoleClient, ServiceExt};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

pub const ENABLE_HINT: &str = "In Roblox Studio, open Assistant, choose the ... menu, \
choose Manage MCP Servers, and turn on Enable Studio as MCP server. \
Then press Reconnect Studio in StudioLeash.";

/// Longest Studio stderr line kept for the log, in characters.
const MAX_STDERR_LINE_CHARS: usize = 512;

/// Turn one Studio stderr line into a safe log line (RT-06): unsafe
/// terminal characters become `?`, and the line is cut so a chatty
/// child cannot flood the log with one huge line.
fn stderr_log_line(raw: &str) -> String {
    let cleaned = crate::markup::sanitize(raw.trim_end_matches(['\r', '\n']));
    let cut: String = cleaned.chars().take(MAX_STDERR_LINE_CHARS).collect();
    format!("Studio stderr: {cut}")
}

/// Drain a child's stderr into the log, one sanitized line at a
/// time, so Studio output never reaches the operator's console raw
/// and a full pipe can never stall Studio (RT-06).
fn drain_stderr(stderr: tokio::process::ChildStderr, log: mpsc::Sender<String>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if log.send(stderr_log_line(&line)).await.is_err() {
                break;
            }
        }
    });
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// The default Studio MCP command. On Windows this is the launcher the
/// Roblox docs give: cmd.exe /c %LOCALAPPDATA%\Roblox\mcp.bat.
/// Returns None on other platforms, where there is no default.
pub fn default_studio_command() -> Option<StudioCommand> {
    #[cfg(windows)]
    {
        let bat = match std::env::var_os("LOCALAPPDATA") {
            Some(root) => {
                let mut path = std::path::PathBuf::from(root);
                path.push("Roblox");
                path.push("mcp.bat");
                path.to_string_lossy().into_owned()
            }
            None => r"%LOCALAPPDATA%\Roblox\mcp.bat".to_owned(),
        };
        Some(StudioCommand {
            program: "cmd.exe".to_owned(),
            args: vec!["/c".to_owned(), bat],
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Handler for requests and notifications from Studio MCP itself.
/// Phase 1 replies with rmcp defaults and answers nothing custom.
#[derive(Clone, Debug, Default)]
pub struct StudioClientHandler;

impl ClientHandler for StudioClientHandler {}

pub type UpstreamClient = RunningService<RoleClient, StudioClientHandler>;

#[derive(Debug, Error)]
pub enum StudioError {
    #[error("could not start Studio MCP ({program}): {detail}. {hint}")]
    Spawn {
        program: String,
        detail: String,
        hint: &'static str,
    },
    #[error("Studio MCP did not connect ({program}): {detail}. {hint}")]
    Connect {
        program: String,
        detail: String,
        hint: &'static str,
    },
}

pub async fn spawn(
    command: StudioCommand,
    stderr_log: mpsc::Sender<String>,
) -> Result<UpstreamClient, StudioError> {
    let program_for_errors = command.program.clone();
    // Studio stderr is piped and drained into the log (RT-06) instead
    // of being inherited by our console raw.
    let command = Command::new(&command.program).configure(|cmd| {
        cmd.args(&command.args);
        cmd.kill_on_drop(true);
        #[cfg(windows)]
        {
            #[allow(unused_imports)] // creation_flags is inherent on new rustc
            use std::os::windows::process::CommandExt;
            // Hidden child: no console window for the Studio MCP process.
            cmd.creation_flags(0x0800_0000);
        }
    });
    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| StudioError::Spawn {
            program: program_for_errors.clone(),
            detail: err.to_string(),
            hint: ENABLE_HINT,
        })?;
    if let Some(stderr) = stderr {
        drain_stderr(stderr, stderr_log);
    }
    StudioClientHandler
        .serve(transport)
        .await
        .map_err(|err| StudioError::Connect {
            program: program_for_errors,
            detail: err.to_string(),
            hint: ENABLE_HINT,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_says_retry_not_restart() {
        assert!(ENABLE_HINT.contains("Enable Studio as MCP server"));
        assert!(ENABLE_HINT.contains("Reconnect Studio"));
        assert!(!ENABLE_HINT.to_lowercase().contains("restart"));
        assert!(!ENABLE_HINT.contains("start StudioLeash again"));
    }

    #[test]
    fn stderr_lines_are_sanitized_and_cut() {
        // RT-06.
        assert_eq!(
            stderr_log_line("hello\u{7}world\n"),
            "Studio stderr: hello?world"
        );
        let long = "x".repeat(600);
        assert_eq!(stderr_log_line(&long).chars().count(), 15 + 512);
    }

    #[test]
    fn default_command_matches_platform() {
        #[cfg(windows)]
        {
            let command = default_studio_command().expect("windows default");
            assert_eq!(command.program, "cmd.exe");
            assert_eq!(command.args.first().map(String::as_str), Some("/c"));
            assert!(command.args[1].ends_with(r"Roblox\mcp.bat"));
        }
        #[cfg(not(windows))]
        {
            assert!(default_studio_command().is_none());
        }
    }
}
