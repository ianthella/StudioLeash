use std::process::ExitCode;
use std::sync::Arc;

use studioleash::auth::BearerToken;
use studioleash::config::{Config, ParsedArgs, USAGE};
use studioleash::server;
use studioleash::studio::{default_studio_command, spawn, StudioCommand};

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let config = match Config::parse(&args) {
        Ok(ParsedArgs::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(ParsedArgs::Version) => {
            println!("studioleash {}", studioleash::VERSION);
            return ExitCode::SUCCESS;
        }
        Ok(ParsedArgs::Run(config)) => config,
        Err(err) => {
            eprintln!("error: {err}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    init_tracing();

    if let Err(err) = run(config).await {
        eprintln!("error: {err:#}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn init_tracing() {
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::Layer;

    // Our own events at info, library internals only at warn. rmcp logs a
    // startup line per HTTP request at info, which buries the console.
    let targets = Targets::new()
        .with_target("studioleash", tracing::Level::INFO)
        .with_default(tracing::Level::WARN);
    let _ = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_target(false)
                .with_filter(targets),
        )
        .try_init();
}

async fn run(config: Config) -> anyhow::Result<()> {
    let token = Arc::new(BearerToken::generate()?);

    let command = match &config.studio_command {
        Some(program) => StudioCommand {
            program: program.clone(),
            args: config.studio_args.clone(),
        },
        None => default_studio_command().ok_or_else(|| {
            anyhow::anyhow!(
                "no default Studio MCP command on this platform; \
                 pass --studio-command <path>"
            )
        })?,
    };
    tracing::info!(program = %command.program, "starting Studio MCP");
    let upstream = Arc::new(spawn(command).await?);
    if let Some(info) = upstream.peer_info() {
        tracing::info!(
            server = %info.server_info.as_ref().map_or("unknown", |s| s.name.as_ref()),
            protocol = %info.protocol_version.as_str(),
            "connected to Studio MCP"
        );
    }

    let (listener, addr) = server::bind(&config).await?;
    println!("StudioLeash {}", studioleash::VERSION);
    println!("Listening on http://{addr}/mcp");
    println!("Bearer token: {}", token.as_str());

    let result = server::serve(listener, upstream.clone(), token).await;
    upstream.cancellation_token().cancel();
    result
}
