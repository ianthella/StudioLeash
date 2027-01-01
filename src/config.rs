use std::net::{IpAddr, Ipv4Addr};

use thiserror::Error;

pub const DEFAULT_BIND: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
pub const DEFAULT_PORT: u16 = 8765;
pub const DEFAULT_TOOL_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_REGISTER_TIMEOUT_SECS: u64 = 60;
/// Default Ask Timeout: how long the approval popup waits before it
/// denies. The bridge caps it at `ASK_TIMEOUT_CAP` (60) so the wait and
/// the Studio call fit inside the tunnel request limit.
pub const DEFAULT_ASK_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub bind: IpAddr,
    pub port: u16,
    pub studio_command: Option<String>,
    pub studio_args: Vec<String>,
    pub no_tui: bool,
    pub no_tunnel: bool,
    pub cloudflared_command: Option<String>,
    pub tool_timeout_secs: u64,
    pub register_timeout_secs: u64,
    pub ask_timeout_secs: u64,
    /// Set only by a freshly updated exe: wait for this process to exit
    /// before taking the one-instance lock.
    pub update_wait_pid: Option<u32>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND,
            port: DEFAULT_PORT,
            studio_command: None,
            studio_args: Vec::new(),
            no_tui: false,
            no_tunnel: false,
            cloudflared_command: None,
            tool_timeout_secs: DEFAULT_TOOL_TIMEOUT_SECS,
            register_timeout_secs: DEFAULT_REGISTER_TIMEOUT_SECS,
            ask_timeout_secs: DEFAULT_ASK_TIMEOUT_SECS,
            update_wait_pid: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedArgs {
    Run(Config),
    Help,
    Version,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("unknown argument: {0}")]
    UnknownArgument(String),
    #[error("argument {0} needs a value")]
    MissingValue(&'static str),
    #[error("invalid port: {0}")]
    InvalidPort(String),
    #[error("invalid bind address: {0}")]
    InvalidBind(String),
    #[error("bind address must be loopback: {0}")]
    NonLoopbackBind(IpAddr),
    #[error("positional arguments are not supported: {0}")]
    PositionalArgument(String),
    #[error("invalid tool timeout: {0}")]
    InvalidToolTimeout(String),
    #[error("invalid register timeout: {0}")]
    InvalidRegisterTimeout(String),
    #[error("invalid ask timeout: {0}")]
    InvalidAskTimeout(String),
    #[error("invalid update wait pid: {0}")]
    InvalidWaitPid(String),
}

pub const USAGE: &str = "\
Usage: studioleash [options]

Options:
  --port <n>             HTTP port on the bind address (default 8765, 0 picks a free port)
  --bind <ip>            Loopback IP to bind (default 127.0.0.1)
  --studio-command <path>  Stdio MCP server command to spawn
  --studio-arg <arg>       Extra argument for the Studio command (repeatable)
  --cloudflared-command <path>  cloudflared binary to use for the tunnel
  --no-tunnel            Do not start a tunnel
  --no-tui               Console mode for tests, no TUI
  --tool-timeout-secs <n>  Tool call timeout in seconds (default 90)
  --register-timeout-secs <n>  Registration wait before it denies itself (default 60)
  --ask-timeout-secs <n>  Wait for an approval before it denies (default 60, capped at 60)
  --help                 Show this help
  --version              Show the version";

impl Config {
    pub fn parse(args: &[String]) -> Result<ParsedArgs, ConfigError> {
        let mut config = Config::default();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            let (name, inline_value) = match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => {
                    (name.to_owned(), Some(value.to_owned()))
                }
                _ => (arg.clone(), None),
            };
            let mut take_value = |flag: &'static str| -> Result<String, ConfigError> {
                if let Some(value) = &inline_value {
                    return Ok(value.clone());
                }
                index += 1;
                args.get(index)
                    .cloned()
                    .ok_or(ConfigError::MissingValue(flag))
            };
            match name.as_str() {
                "--help" | "-h" => return Ok(ParsedArgs::Help),
                "--version" | "-V" => return Ok(ParsedArgs::Version),
                "--port" => {
                    let value = take_value("--port")?;
                    config.port = value
                        .parse::<u16>()
                        .map_err(|_| ConfigError::InvalidPort(value.clone()))?;
                }
                "--bind" => {
                    let value = take_value("--bind")?;
                    let bind: IpAddr = value
                        .parse()
                        .map_err(|_| ConfigError::InvalidBind(value.clone()))?;
                    if !bind.is_loopback() {
                        return Err(ConfigError::NonLoopbackBind(bind));
                    }
                    config.bind = bind;
                }
                "--studio-command" => {
                    config.studio_command = Some(take_value("--studio-command")?);
                }
                "--studio-arg" => {
                    let value = take_value("--studio-arg")?;
                    config.studio_args.push(value);
                }
                "--cloudflared-command" => {
                    config.cloudflared_command = Some(take_value("--cloudflared-command")?);
                }
                "--no-tunnel" => {
                    config.no_tunnel = true;
                }
                "--no-tui" => {
                    config.no_tui = true;
                }
                "--tool-timeout-secs" => {
                    let value = take_value("--tool-timeout-secs")?;
                    config.tool_timeout_secs = value
                        .parse::<u64>()
                        .map_err(|_| ConfigError::InvalidToolTimeout(value.clone()))?;
                }
                "--register-timeout-secs" => {
                    let value = take_value("--register-timeout-secs")?;
                    config.register_timeout_secs = value
                        .parse::<u64>()
                        .map_err(|_| ConfigError::InvalidRegisterTimeout(value.clone()))?;
                }
                "--ask-timeout-secs" => {
                    let value = take_value("--ask-timeout-secs")?;
                    config.ask_timeout_secs = value
                        .parse::<u64>()
                        .map_err(|_| ConfigError::InvalidAskTimeout(value.clone()))?;
                }
                "--update-wait-pid" => {
                    let value = take_value("--update-wait-pid")?;
                    config.update_wait_pid = Some(
                        value
                            .parse::<u32>()
                            .map_err(|_| ConfigError::InvalidWaitPid(value.clone()))?,
                    );
                }
                other if other.starts_with('-') => {
                    return Err(ConfigError::UnknownArgument(other.to_owned()));
                }
                other => {
                    return Err(ConfigError::PositionalArgument(other.to_owned()));
                }
            }
            index += 1;
        }
        Ok(ParsedArgs::Run(config))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Config {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        match Config::parse(&owned) {
            Ok(ParsedArgs::Run(config)) => config,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn defaults() {
        let config = run(&[]);
        assert_eq!(config.bind, DEFAULT_BIND);
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(config.studio_command, None);
        assert!(config.studio_args.is_empty());
        assert!(!config.no_tui);
        assert!(!config.no_tunnel);
        assert_eq!(config.cloudflared_command, None);
        assert_eq!(config.tool_timeout_secs, DEFAULT_TOOL_TIMEOUT_SECS);
        assert_eq!(config.register_timeout_secs, DEFAULT_REGISTER_TIMEOUT_SECS);
        assert_eq!(DEFAULT_REGISTER_TIMEOUT_SECS, 60);
        assert_eq!(config.ask_timeout_secs, DEFAULT_ASK_TIMEOUT_SECS);
        assert_eq!(DEFAULT_ASK_TIMEOUT_SECS, 60);
    }

    #[test]
    fn values_and_equals_form() {
        let config = run(&[
            "--port=0",
            "--bind",
            "127.0.0.2",
            "--studio-command",
            "fake",
            "--studio-arg",
            "a",
            "--studio-arg=b",
            "--cloudflared-command",
            "cf",
            "--no-tunnel",
            "--no-tui",
            "--tool-timeout-secs=1",
            "--register-timeout-secs=2",
            "--ask-timeout-secs=3",
        ]);
        assert_eq!(config.port, 0);
        assert_eq!(config.bind, IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)));
        assert_eq!(config.studio_command.as_deref(), Some("fake"));
        assert_eq!(config.studio_args, ["a", "b"]);
        assert_eq!(config.cloudflared_command.as_deref(), Some("cf"));
        assert!(config.no_tunnel);
        assert!(config.no_tui);
        assert_eq!(config.tool_timeout_secs, 1);
        assert_eq!(config.register_timeout_secs, 2);
        assert_eq!(config.ask_timeout_secs, 3);
    }

    #[test]
    fn rejects_non_loopback_bind() {
        let err =
            Config::parse(&["--bind".to_owned(), "0.0.0.0".to_owned()]).expect_err("must reject");
        assert!(matches!(err, ConfigError::NonLoopbackBind(_)));
    }

    #[test]
    fn rejects_bad_port_and_missing_value() {
        assert!(matches!(
            Config::parse(&["--port".to_owned(), "nope".to_owned()]),
            Err(ConfigError::InvalidPort(_))
        ));
        assert_eq!(
            Config::parse(&["--port".to_owned()]),
            Err(ConfigError::MissingValue("--port"))
        );
    }

    #[test]
    fn rejects_bad_tool_timeout() {
        assert!(matches!(
            Config::parse(&["--tool-timeout-secs".to_owned(), "nope".to_owned()]),
            Err(ConfigError::InvalidToolTimeout(_))
        ));
        assert!(matches!(
            Config::parse(&["--register-timeout-secs".to_owned(), "nope".to_owned()]),
            Err(ConfigError::InvalidRegisterTimeout(_))
        ));
        assert!(matches!(
            Config::parse(&["--ask-timeout-secs".to_owned(), "nope".to_owned()]),
            Err(ConfigError::InvalidAskTimeout(_))
        ));
    }

    #[test]
    fn ask_timeout_is_capped_at_sixty_seconds_where_it_is_used() {
        // The flag can say a longer number, and the bridge caps it.
        let config = run(&["--ask-timeout-secs", "600"]);
        assert_eq!(config.ask_timeout_secs, 600);
        let planned =
            crate::approval::planned_ask(std::time::Duration::from_secs(config.ask_timeout_secs));
        assert_eq!(planned, std::time::Duration::from_secs(60));
    }

    #[test]
    fn no_auto_accept_shortcut_flag() {
        // There is no flag that skips the user decision, in any
        // build. Acceptance happens in the TUI popup or, in console
        // mode, only when a person types the command for that request.
        for flag in [
            "--auto-accept",
            "--auto-accept-register",
            "--accept-register",
        ] {
            assert!(
                matches!(
                    Config::parse(&[flag.to_owned()]),
                    Err(ConfigError::UnknownArgument(_))
                ),
                "{flag} must stay unknown"
            );
        }
    }

    #[test]
    fn update_wait_pid_is_parsed_and_checked() {
        let config = run(&["--update-wait-pid", "4242"]);
        assert_eq!(config.update_wait_pid, Some(4242));
        assert!(matches!(
            Config::parse(&["--update-wait-pid".to_owned(), "soon".to_owned()]),
            Err(ConfigError::InvalidWaitPid(_))
        ));
    }
}
