use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{DisableMouseCapture, EnableMouseCapture, KeyCode, KeyModifiers};
use studioleash::admission::{invite_text, Admission, AgentSeat, DecisionOutcome};
use studioleash::app::{
    on_key, on_mouse, render, sanitize_for_terminal, App, AppAction, Popup, SettingRow,
    UpdateStatus,
};
use studioleash::approval::{self, ApprovalDecision, ApprovalQueue};
use studioleash::bridge::{new_studio_handle, CallActivity, RulesHandle, StudioHandle};
use studioleash::clipboard::{Clipboard, SystemClipboard};
use studioleash::config::{Config, ParsedArgs, DEFAULT_ASK_TIMEOUT_SECS, USAGE};
use studioleash::job::JobGuard;
use studioleash::log_view::{log_timestamp, CallRecord};
use studioleash::permissions::RuleStore;
use studioleash::saved_log::SavedLog;
use studioleash::server;
use studioleash::settings::{Settings, SettingsStore};
use studioleash::single_instance::SingleInstanceGuard;
use studioleash::studio::{default_studio_command, StudioCommand};
use studioleash::studio_supervisor::{
    new_status_handle, run_studio_supervisor, StudioStatusHandle,
};
use studioleash::tunnel::{
    app_data_dir, install_cloudflared, new_tunnel_handle, resolve_cloudflared,
    run_tunnel_supervisor, save_path, verify_cloudflared, ResolvedCloudflared, TunnelHandle,
    TunnelPhase, TunnelStatus,
};
use studioleash::updater::{self, Release};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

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

fn studio_command_for(config: &Config) -> anyhow::Result<StudioCommand> {
    match &config.studio_command {
        Some(program) => Ok(StudioCommand {
            program: program.clone(),
            args: config.studio_args.clone(),
        }),
        None => default_studio_command().ok_or_else(|| {
            anyhow::anyhow!(
                "no default Studio MCP command on this platform; \
                 pass --studio-command <path>"
            )
        }),
    }
}

fn spawn_studio(
    command: StudioCommand,
    handle: StudioHandle,
    status: StudioStatusHandle,
    log: mpsc::Sender<String>,
    shutdown: watch::Receiver<bool>,
) -> (mpsc::Sender<()>, JoinHandle<()>) {
    let (retry_tx, retry_rx) = mpsc::channel::<()>(1);
    let task = tokio::spawn(run_studio_supervisor(
        command, handle, status, log, retry_rx, shutdown,
    ));
    (retry_tx, task)
}

#[allow(clippy::too_many_arguments)]
fn spawn_tunnel(
    resolved: &ResolvedCloudflared,
    local_url: &str,
    handle: TunnelHandle,
    admission: Arc<Admission>,
    clipboard: Arc<dyn Clipboard>,
    log: mpsc::Sender<String>,
    shutdown: watch::Receiver<bool>,
    copy_on_start: bool,
) -> JoinHandle<()> {
    tokio::spawn(run_tunnel_supervisor(
        resolved.path.clone(),
        resolved.version.clone(),
        local_url.to_owned(),
        handle,
        admission,
        clipboard,
        log,
        shutdown,
        copy_on_start,
    ))
}

/// Build the invite text for a manual Copy Invite or a kick. The
/// tunnel URL wins when the tunnel is up. With no tunnel at all
/// (--no-tunnel) the local URL is the invite URL. A tunnel that is
/// starting, down, or missing has no invite to hand out. Returns a
/// short reason when no invite can be built.
fn invite_for_copy(
    admission: &Admission,
    tunnel: &TunnelStatus,
    local_url: &str,
) -> Result<String, String> {
    match admission.snapshot().seat {
        AgentSeat::Admitted(_) => {
            return Err("an agent is already admitted. Kick to admit a new agent".to_owned());
        }
        AgentSeat::Pending(_) => {
            return Err("a registration is already waiting for accept or deny".to_owned());
        }
        AgentSeat::Waiting => {}
    }
    let base = if let Some(url) = &tunnel.url {
        url.clone()
    } else if tunnel.phase == TunnelPhase::Off {
        local_url.to_owned()
    } else {
        return Err("the tunnel is not up yet, so there is no invite".to_owned());
    };
    let Some(join_key) = admission.join_key_str() else {
        return Err("no join key is available".to_owned());
    };
    Ok(invite_text(&base, &join_key))
}

fn decision_log_line(outcome: Option<DecisionOutcome>) -> String {
    match outcome {
        Some(DecisionOutcome::Accepted(name)) => {
            format!("Agent \"{}\" admitted.", sanitize_for_terminal(&name))
        }
        Some(DecisionOutcome::Denied(name)) => {
            format!(
                "Agent \"{}\" denied. The seat is free.",
                sanitize_for_terminal(&name)
            )
        }
        None => "No registration is waiting.".to_owned(),
    }
}

/// Console mode has no popup, so it watches the seat and prints when
/// a registration arrives. Accept and deny themselves are typed
/// commands (see spawn_console_commands): nothing is ever accepted
/// automatically.
fn spawn_console_watcher(
    admission: Arc<Admission>,
    log: mpsc::Sender<String>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        // Start from an empty seat, not from a snapshot. A registration
        // that arrives before this task is first polled must still be
        // announced, and taking a snapshot here would swallow it.
        let mut previous = AgentSeat::Waiting;
        loop {
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            let seat = admission.snapshot().seat;

            if seat != previous {
                tracing::info!(?seat, "console watcher saw a seat change");
                match &seat {
                    AgentSeat::Pending(name) => {
                        let _ = log
                            .send(format!(
                                "Agent \"{}\" wants to join. Type accept or deny.",
                                sanitize_for_terminal(name)
                            ))
                            .await;
                    }
                    AgentSeat::Waiting => {
                        if matches!(previous, AgentSeat::Pending(_)) {
                            let _ = log
                                .send("Registration ended. No agent was admitted.".to_owned())
                                .await;
                        }
                    }
                    AgentSeat::Admitted(_) => {}
                }
                previous = seat;
            }
        }
    })
}

/// Console commands on stdin: accept, deny, kick, allow, denycall,
/// reconnect. This is the console counterpart of the TUI popups and
/// buttons. Each pending registration and each waiting approval needs
/// its own typed decision. EOF (stdin closed, as in tests that never
/// type) just ends this task; the server keeps running.
#[allow(clippy::too_many_arguments)]
fn spawn_console_commands(
    admission: Arc<Admission>,
    approvals: Arc<ApprovalQueue>,
    tunnel_handle: TunnelHandle,
    local_url: String,
    clipboard: Arc<dyn Clipboard>,
    log: mpsc::Sender<String>,
    mut shutdown: watch::Receiver<bool>,
    retry_tx: mpsc::Sender<()>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        loop {
            let line = tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                    continue;
                }
                next = lines.next_line() => match next {
                    Ok(Some(line)) => line,
                    Ok(None) | Err(_) => break,
                },
            };
            let command = line.trim().to_ascii_lowercase();
            match command.as_str() {
                "" => {}
                "accept" => {
                    let _ = log.send(decision_log_line(admission.decide(true))).await;
                }
                "deny" => {
                    let _ = log.send(decision_log_line(admission.decide(false))).await;
                }
                "allow" => {
                    let line = match approvals.decide(ApprovalDecision::Allow) {
                        Some((request, _)) => format!(
                            "Allowed \"{}\". It runs now.",
                            studioleash::markup::escape_display_name(&request.tool)
                        ),
                        None if approvals.is_waiting() => {
                            "Too soon. The approval popup ignores input for its first half second."
                                .to_owned()
                        }
                        None => "No tool call is waiting for approval.".to_owned(),
                    };
                    let _ = log.send(line).await;
                }
                "denycall" => {
                    let line = match approvals.decide(ApprovalDecision::Deny) {
                        Some((request, _)) => format!(
                            "Denied \"{}\". It was not sent to Studio.",
                            studioleash::markup::escape_display_name(&request.tool)
                        ),
                        None if approvals.is_waiting() => {
                            "Too soon. The approval popup ignores input for its first half second."
                                .to_owned()
                        }
                        None => "No tool call is waiting for approval.".to_owned(),
                    };
                    let _ = log.send(line).await;
                }
                "kick" => {
                    // A waiting approval is cancelled before anything
                    // else, so a kick never leaves a call able to run.
                    if let Some(request) = approvals.cancel() {
                        let _ = log
                            .send(format!(
                                "Waiting approval for \"{}\" cancelled. It will not run.",
                                studioleash::markup::escape_display_name(&request.tool)
                            ))
                            .await;
                    }
                    let outcome = admission.kick();
                    let line = match &outcome.previous_agent {
                        Some(name) if outcome.had_session => format!(
                            "Kicked \"{}\". Both keys voided.",
                            sanitize_for_terminal(name)
                        ),
                        _ if outcome.was_pending => {
                            "Pending registration cancelled. Both keys voided.".to_owned()
                        }
                        _ => "Kick done. Both keys voided.".to_owned(),
                    };
                    let _ = log.send(line).await;
                    let tunnel = tunnel_handle.read().await.clone();
                    match invite_for_copy(&admission, &tunnel, &local_url) {
                        Ok(invite) => match clipboard.copy(&invite) {
                            Ok(()) => {
                                let _ =
                                    log.send("New invite copied to clipboard.".to_owned()).await;
                            }
                            Err(err) => {
                                let _ = log.send(format!("New invite copy failed: {err}")).await;
                            }
                        },
                        Err(reason) => {
                            let _ = log.send(format!("New invite not copied: {reason}.")).await;
                        }
                    }
                    if let Some(join_key) = admission.join_key_str() {
                        let _ = log.send(format!("Join key: {join_key}")).await;
                    }
                }
                "reconnect" => {
                    // Reconnect Studio from scratch. This also releases
                    // the one-call gate of a call Studio is still
                    // running after a timeout (RT-04).
                    if retry_tx.try_send(()).is_ok() {
                        let _ = log.send("Reconnecting Studio.".to_owned()).await;
                    } else {
                        let _ = log.send("A reconnect is already queued.".to_owned()).await;
                    }
                }
                _ => {
                    let _ = log
                        .send(
                            "Unknown console command. Type accept, deny, kick, allow, denycall, or reconnect."
                                .to_owned(),
                        )
                        .await;
                }
            }
        }
    })
}

async fn finish_task(task: JoinHandle<()>) {
    let mut task = task;
    if tokio::time::timeout(Duration::from_secs(5), &mut task)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
}

/// Take the one-instance lock. After an update the old process may
/// still be releasing it, so that case retries for a few seconds.
fn acquire_instance(after_update: bool) -> anyhow::Result<SingleInstanceGuard> {
    let attempts = if after_update { 100 } else { 1 };
    let mut last = None;
    for attempt in 0..attempts {
        match SingleInstanceGuard::acquire() {
            Ok(guard) => return Ok(guard),
            Err(err) => last = Some(err),
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Err(anyhow::anyhow!(
        "{}",
        last.map(|err| err.to_string()).unwrap_or_default()
    ))
}

async fn run(config: Config) -> anyhow::Result<()> {
    // A freshly updated exe waits for the exe it replaces to exit. That
    // releases the one-instance lock, and the old process's job closes
    // with it. Then the old `.old` file can be deleted.
    // A wait pid is honoured only beside the `.old` a swap leaves
    // (RT-17), and the `.old` is deleted only once this launch holds
    // the one-instance lock, so a rejected duplicate launch deletes
    // nothing.
    let current_exe = std::env::current_exe().ok();
    let wait_pid = current_exe
        .as_deref()
        .and_then(|exe| updater::update_wait_pid_for(exe, config.update_wait_pid));
    if let Some(pid) = wait_pid {
        updater::wait_for_exit(pid, updater::WAIT_FOR_EXIT);
    }
    // Held for the whole run. Dropping either guard below ends the
    // one-instance lock and, on Windows, the job that kills children.
    let _instance = acquire_instance(wait_pid.is_some())?;
    if let Some(exe) = &current_exe {
        updater::cleanup_old(exe);
    }
    // Held until run returns. On Windows, dropping it closes the job
    // and kills every child still assigned to it.
    let (job_warning, _job_guard) = match JobGuard::create() {
        Ok(guard) => (None, Some(guard)),
        Err(message) => (Some(message), None),
    };

    let admission = Arc::new(Admission::new(Duration::from_secs(
        config.register_timeout_secs,
    ))?);
    let command = studio_command_for(&config)?;
    let (listener, addr) = server::bind(&config).await?;
    let local_url = format!("http://{addr}");

    let data_dir = app_data_dir();
    // The ask timeout comes from Settings. A timeout given on the command
    // line (anything but the default) wins for that run.
    let settings_store = SettingsStore::load(&data_dir);
    let mut config = config;
    if config.ask_timeout_secs == DEFAULT_ASK_TIMEOUT_SECS {
        config.ask_timeout_secs = settings_store.settings().ask_timeout_secs;
    }
    // Shared with the bridge: the running-call status for the
    // Session tab (RT-04, RT-05) and the live Ask Timeout, so a
    // Settings change applies to the next call at once.
    let activity = Arc::new(CallActivity::new());
    let ask_timeout_handle = Arc::new(AtomicU64::new(config.ask_timeout_secs));
    // Permission rules live in the data folder. A missing or corrupt
    // file leaves every rule at Ask, never Allow.
    let rules = Arc::new(std::sync::Mutex::new(RuleStore::load(
        data_dir.join("permissions.json"),
    )));
    let approvals = Arc::new(ApprovalQueue::new());
    let tunnel_resolution: Option<Result<ResolvedCloudflared, String>> = if config.no_tunnel {
        None
    } else {
        Some(resolve_cloudflared(
            config.cloudflared_command.as_deref().map(Path::new),
            &data_dir,
        ))
    };

    let use_tui =
        !config.no_tui && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

    if use_tui {
        run_tui(
            &config,
            listener,
            &local_url,
            admission,
            rules,
            approvals,
            command,
            tunnel_resolution,
            &data_dir,
            job_warning,
            settings_store,
            activity,
            ask_timeout_handle,
        )
        .await
    } else {
        run_console(
            &config,
            listener,
            &addr.to_string(),
            admission,
            rules,
            approvals,
            command,
            tunnel_resolution,
            job_warning,
            activity,
            ask_timeout_handle,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
/// One plain console line per tool call. Images and other binary
/// content are placeholders in the record already, so no base64 can
/// reach the console.
fn console_call_line(record: &CallRecord) -> String {
    let mut line = format!(
        "{} {} [{}]",
        log_timestamp(),
        sanitize_for_terminal(&record.summary),
        sanitize_for_terminal(&record.outcome)
    );
    for result in &record.result {
        line.push_str(" | ");
        line.push_str(&sanitize_for_terminal(result));
    }
    line
}

/// Console mode has no popup, so it prints when a tool call is waiting
/// for an approval. The decision itself is the typed allow or denycall
/// command; nothing is ever approved automatically.
fn spawn_console_approval_echo(
    approvals: Arc<ApprovalQueue>,
    log: mpsc::Sender<String>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut shown: Option<u64> = None;
        loop {
            if *shutdown.borrow() {
                break;
            }
            let waiting = approvals.snapshot();
            let current = waiting.as_ref().map(|(request, _)| request.id);
            if current != shown {
                if let Some((request, remaining)) = &waiting {
                    let arguments = if request.arguments.is_empty() {
                        "(none)".to_owned()
                    } else {
                        request.arguments.join(" ")
                    };
                    let _ = log
                        .send(format!(
                            "Tool \"{}\" asks for permission. Denies itself in {}. Arguments: {}. Type allow or denycall.",
                            studioleash::markup::escape_display_name(&request.tool),
                            approval::countdown_text(*remaining),
                            sanitize_for_terminal(&arguments)
                        ))
                        .await;
                }
                shown = current;
            }
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_console(
    config: &Config,
    listener: tokio::net::TcpListener,
    addr: &str,
    admission: Arc<Admission>,
    rules: RulesHandle,
    approvals: Arc<ApprovalQueue>,
    command: StudioCommand,
    tunnel_resolution: Option<Result<ResolvedCloudflared, String>>,
    job_warning: Option<String>,
    activity: Arc<CallActivity>,
    ask_timeout_handle: Arc<AtomicU64>,
) -> anyhow::Result<()> {
    init_tracing();
    if let Some(message) = &job_warning {
        eprintln!("warning: {message}");
    }
    let studio_handle = new_studio_handle();
    let studio_status = new_status_handle();
    let tunnel_handle = new_tunnel_handle();
    let (log_tx, mut log_rx) = mpsc::channel::<String>(256);
    let (record_tx, mut record_rx) = mpsc::unbounded_channel::<CallRecord>();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // The retry sender is held for the whole run. Dropping it would
    // end the supervisor after its first failed connection.
    let (retry_tx, studio_task) = spawn_studio(
        command,
        studio_handle.clone(),
        studio_status,
        log_tx.clone(),
        shutdown_rx.clone(),
    );
    // Ctrl-C in console mode flips the shared shutdown flag at once,
    // beside the server's own graceful shutdown, so every console
    // task ends together instead of one waiting on another (RT-15).
    {
        let ctrl_c_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = ctrl_c_tx.send(true);
        });
    }
    let clipboard: Arc<dyn Clipboard> = Arc::new(SystemClipboard);
    let mut tunnel_task = None;
    match &tunnel_resolution {
        Some(Ok(resolved)) => {
            tunnel_task = Some(spawn_tunnel(
                resolved,
                &format!("http://{addr}"),
                tunnel_handle.clone(),
                admission.clone(),
                clipboard.clone(),
                log_tx.clone(),
                shutdown_rx.clone(),
                true,
            ));
        }
        Some(Err(detail)) => {
            eprintln!("warning: tunnel off. {detail}");
        }
        None => {}
    }
    // Call records print as plain console lines: the console has no
    // detail view, and images are placeholders there too because the
    // record lines never carry base64.
    let record_task = tokio::spawn(async move {
        while let Some(record) = record_rx.recv().await {
            println!("{}", console_call_line(&record));
        }
    });
    let log_task = tokio::spawn(async move {
        while let Some(line) = log_rx.recv().await {
            println!("{line}");
        }
    });

    // Console commands and the admission watcher run for the whole
    // session. See spawn_console_commands for why there is no
    // automatic acceptance here.
    let watcher_task =
        spawn_console_watcher(admission.clone(), log_tx.clone(), shutdown_rx.clone());
    let approval_echo_task =
        spawn_console_approval_echo(approvals.clone(), log_tx.clone(), shutdown_rx.clone());
    let commands_task = spawn_console_commands(
        admission.clone(),
        approvals.clone(),
        tunnel_handle,
        format!("http://{addr}"),
        clipboard,
        log_tx.clone(),
        shutdown_rx.clone(),
        retry_tx,
    );

    println!("StudioLeash {}", studioleash::VERSION);
    println!("Listening on http://{addr}/mcp");
    if let Some(join_key) = admission.join_key_str() {
        println!("Join key: {join_key}");
        println!(
            "Local invite:\n{}",
            invite_text(&format!("http://{addr}"), &join_key)
        );
    }
    println!("Console commands: accept, deny, kick, allow, denycall, reconnect");
    println!("Registration waits for accept or deny here. There is no automatic acceptance.");
    println!("A tool call with an Ask rule waits for allow or denycall here.");

    let result = server::serve(
        listener,
        server::ServeOptions {
            upstream: studio_handle.clone(),
            admission,
            rules,
            approvals: approvals.clone(),
            records: Some(record_tx),
            tool_timeout: Duration::from_secs(config.tool_timeout_secs),
            ask_timeout: Duration::from_secs(config.ask_timeout_secs),
            activity,
            ask_timeout_handle,
        },
        shutdown_rx.clone(),
    )
    .await;

    let _ = shutdown_tx.send(true);
    finish_task(studio_task).await;
    if let Some(task) = tunnel_task {
        finish_task(task).await;
    }
    finish_task(watcher_task).await;
    finish_task(approval_echo_task).await;
    finish_task(commands_task).await;
    finish_task(record_task).await;
    finish_task(log_task).await;
    result
}

fn spawn_event_thread() -> std::sync::mpsc::Receiver<crossterm::event::Event> {
    use crossterm::event::Event;
    let (tx, rx) = std::sync::mpsc::channel::<crossterm::event::Event>();
    std::thread::spawn(move || loop {
        match crossterm::event::poll(Duration::from_millis(100)) {
            Ok(true) => match crossterm::event::read() {
                Ok(event) => {
                    let keep = match &event {
                        Event::Key(key) => key.is_press(),
                        Event::Mouse(_) | Event::Resize(..) => true,
                        _ => false,
                    };
                    if keep && tx.send(event).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            },
            Ok(false) => {}
            Err(_) => break,
        }
    });
    rx
}

/// A release check running on a worker thread, and whether it was a
/// manual check (Check For Updates).
type UpdateCheckTask = JoinHandle<Result<Option<Release>, String>>;
type UpdateInstallTask = JoinHandle<Result<String, String>>;

/// Start a release check on a worker thread. `manual` is true for the
/// Check For Updates button, so a result of "up to date" is logged.
fn begin_check(app: &mut App, slot: &mut Option<(UpdateCheckTask, bool)>, manual: bool) {
    *slot = Some((
        tokio::task::spawn_blocking(|| updater::check_latest(studioleash::VERSION)),
        manual,
    ));
    app.update_status = UpdateStatus::Checking;
    app.dirty = true;
}

/// Install now, or ask first when a live agent session would end.
fn ask_install(
    app: &mut App,
    available: &Option<Release>,
    install_task: &mut Option<UpdateInstallTask>,
) {
    let Some(release) = available else { return };
    let version = release.version.to_string();
    if app.live_session() {
        app.popup = Some(Popup::ConfirmInstall { version });
        app.dirty = true;
    } else if install_task.is_none() {
        // Only the release taken here is installed; the slot keeps the
        // same Release value for a later confirm.
        *install_task = Some(spawn_update_install(release.clone()));
        app.update_status = UpdateStatus::Installing;
        app.dirty = true;
    }
}

fn spawn_update_install(release: Release) -> UpdateInstallTask {
    tokio::task::spawn_blocking(move || install_release(&release))
}

/// Download, verify, stage, and swap. Nothing on disk changes until the
/// SHA-256 matches. The caller starts the new exe after this returns.
fn install_release(release: &Release) -> Result<String, String> {
    let exe =
        std::env::current_exe().map_err(|err| format!("could not find the running exe: {err}"))?;
    let bytes = updater::download_verified(release)?;
    let staged = updater::stage(&exe, &bytes)?;
    updater::swap_in(&exe, &staged)?;
    Ok(release.version.to_string())
}

/// Exact secrets to hide from the saved log: the join key and, when
/// an agent is admitted, the session key (RT-02). Key-shaped text is
/// hidden by the redactor too, which covers a key after a kick has
/// rotated it.
fn join_key_secrets(admission: &Admission) -> Vec<String> {
    let mut secrets = admission.join_key_str().into_iter().collect::<Vec<_>>();
    if let Some(session) = admission.session_key_str() {
        secrets.push(session);
    }
    secrets
}

#[allow(clippy::too_many_arguments)]
async fn run_tui(
    config: &Config,
    listener: tokio::net::TcpListener,
    local_url: &str,
    admission: Arc<Admission>,
    rules: RulesHandle,
    approvals: Arc<ApprovalQueue>,
    command: StudioCommand,
    tunnel_resolution: Option<Result<ResolvedCloudflared, String>>,
    data_dir: &Path,
    job_warning: Option<String>,
    mut settings_store: SettingsStore,
    activity: Arc<CallActivity>,
    ask_timeout_handle: Arc<AtomicU64>,
) -> anyhow::Result<()> {
    // Tracing stays off in TUI mode: its stderr writer would corrupt
    // the alternate screen. Status and log lines go through the log
    // channel instead.
    let studio_handle = new_studio_handle();
    let studio_status = new_status_handle();
    let tunnel_handle = new_tunnel_handle();
    let clipboard: Arc<dyn Clipboard> = Arc::new(SystemClipboard);
    let (log_tx, mut log_rx) = mpsc::channel::<String>(256);
    let (record_tx, mut record_rx) = mpsc::unbounded_channel::<CallRecord>();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let (retry_tx, studio_task) = spawn_studio(
        command,
        studio_handle.clone(),
        studio_status.clone(),
        log_tx.clone(),
        shutdown_rx.clone(),
    );

    let mut server_task = tokio::spawn(server::serve(
        listener,
        server::ServeOptions {
            upstream: studio_handle.clone(),
            admission: admission.clone(),
            rules: rules.clone(),
            approvals: approvals.clone(),
            records: Some(record_tx),
            tool_timeout: Duration::from_secs(config.tool_timeout_secs),
            ask_timeout: Duration::from_secs(config.ask_timeout_secs),
            activity: activity.clone(),
            ask_timeout_handle: ask_timeout_handle.clone(),
        },
        shutdown_rx.clone(),
    ));

    let mut app = App::new(studioleash::VERSION.to_owned());
    app.set_settings(settings_store.settings(), settings_store.note());
    if let Some(message) = &job_warning {
        app.push_log(format!("Warning: {message}"));
    }
    app.push_log("StudioLeash started. Server listening on loopback.".to_owned());
    if let Ok(store) = rules.lock() {
        app.set_rules(&store);
        if let Some(error) = store.error() {
            app.push_log(format!("Warning: {error}"));
        }
    }

    let mut tunnel_task: Option<JoinHandle<()>> = None;
    match &tunnel_resolution {
        Some(Ok(resolved)) => {
            app.cloudflared_path = resolved.path.to_string_lossy().into_owned();
            app.cloudflared_version = resolved.version.clone();
            tunnel_task = Some(spawn_tunnel(
                resolved,
                local_url,
                tunnel_handle.clone(),
                admission.clone(),
                clipboard.clone(),
                log_tx.clone(),
                shutdown_rx.clone(),
                settings_store.settings().copy_invite_on_start,
            ));
        }
        Some(Err(detail)) => {
            let detail = detail.clone();
            {
                let mut status = tunnel_handle.write().await;
                status.phase = TunnelPhase::Missing;
                status.detail = detail.clone();
            }
            app.popup = Some(Popup::CloudflaredMissing { detail });
        }
        None => {
            app.cloudflared_path = "not used (--no-tunnel)".to_owned();
            app.cloudflared_version = "-".to_owned();
        }
    }

    crossterm::execute!(std::io::stdout(), EnableMouseCapture)?;
    let mut terminal = ratatui::init();
    let event_rx = spawn_event_thread();
    let mut install_task: Option<JoinHandle<Result<(PathBuf, String), String>>> = None;
    let mut last_tunnel_url: Option<String> = None;
    // Updates: a check runs only at startup or from Check For Updates.
    let mut first_launch_pending = !settings_store.settings().first_launch_done;
    let mut update_popup_pending = false;
    let mut update_check_task: Option<(UpdateCheckTask, bool)> = None;
    let mut update_install_task: Option<UpdateInstallTask> = None;
    let mut available_release: Option<Release> = None;
    let saved_log = SavedLog::new(data_dir);
    if settings_store.settings().first_launch_done && settings_store.settings().auto_update {
        begin_check(&mut app, &mut update_check_task, false);
    }

    'main_loop: loop {
        if app.should_quit || server_task.is_finished() {
            break;
        }

        while let Ok(line) = log_rx.try_recv() {
            app.push_log(line);
        }
        while let Ok(record) = record_rx.try_recv() {
            app.push_call(record);
        }
        if first_launch_pending && app.popup.is_none() {
            first_launch_pending = false;
            app.popup = Some(Popup::FirstLaunch);
            app.dirty = true;
        }
        if update_popup_pending && app.popup.is_none() {
            update_popup_pending = false;
            if let Some(release) = &available_release {
                app.popup = Some(Popup::UpdateAvailable {
                    version: release.version.to_string(),
                });
                app.dirty = true;
            }
        }
        let saved_lines = app.take_saved_lines();
        if !saved_lines.is_empty() {
            let secrets = join_key_secrets(&admission);
            for line in saved_lines {
                if let Err(err) = saved_log.write_line(&line, &secrets) {
                    app.set_settings(settings_store.settings(), Some(&err));
                    break;
                }
            }
        }
        if update_check_task
            .as_ref()
            .is_some_and(|(task, _)| task.is_finished())
        {
            let (task, manual) = update_check_task.take().expect("check task present");
            let outcome = task
                .await
                .unwrap_or_else(|err| Err(format!("update check stopped: {err}")));
            match outcome {
                Ok(Some(release)) => {
                    let version = release.version.to_string();
                    app.push_log(format!("StudioLeash {version} is available."));
                    app.update_status = UpdateStatus::Available(version.clone());
                    if app.popup.is_none() {
                        app.popup = Some(Popup::UpdateAvailable { version });
                    } else {
                        update_popup_pending = true;
                    }
                    available_release = Some(release);
                }
                Ok(None) => {
                    app.update_status = UpdateStatus::UpToDate;
                    if manual {
                        app.push_log("StudioLeash is up to date.".to_owned());
                    }
                }
                Err(reason) => {
                    app.push_log(format!("Update check failed: {reason}"));
                    app.update_status = UpdateStatus::Failed(reason);
                }
            }
            app.dirty = true;
        }
        if update_install_task
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            let task = update_install_task.take().expect("install task present");
            let outcome = task
                .await
                .unwrap_or_else(|err| Err(format!("update stopped: {err}")));
            match outcome {
                Ok(version) => {
                    let launched = std::env::current_exe()
                        .map_err(|err| err.to_string())
                        .and_then(|exe| updater::launch_new(&exe, std::process::id()));
                    match launched {
                        Ok(()) => {
                            app.push_log(format!(
                                "StudioLeash {version} is installed. It opens after this window closes."
                            ));
                            app.should_quit = true;
                        }
                        Err(reason) => {
                            app.push_log(format!(
                                "Update {version} is installed but did not start: {reason}. Start StudioLeash again."
                            ));
                            app.update_status = UpdateStatus::Failed(reason);
                        }
                    }
                }
                Err(reason) => {
                    app.push_log(format!(
                        "Update failed: {reason}. The current version keeps running."
                    ));
                    app.update_status = UpdateStatus::Failed(reason);
                }
            }
            app.dirty = true;
        }
        // Sync the rules file and the waiting approval. A change comes
        // from elsewhere (the bridge or the approvals queue), so it is
        // picked up here rather than pushed.
        if let Ok(store) = rules.lock() {
            app.set_rules(&store);
        }
        app.set_approval(approvals.snapshot());
        app.set_studio(studio_status.read().await.clone());
        app.set_agent(admission.snapshot().seat);
        let running_now = activity.snapshot_text();
        if app.running_call != running_now {
            app.running_call = running_now;
            app.dirty = true;
        }
        let tunnel_now = tunnel_handle.read().await.clone();
        if let Some(url) = &tunnel_now.url {
            if last_tunnel_url.as_deref() != Some(url.as_str()) {
                if last_tunnel_url.is_some() && app.popup.is_none() {
                    app.popup = Some(Popup::TunnelAlert {
                        message: "Tunnel URL changed. The new URL was copied to the clipboard. \
                                  Paste it into your agent and keep your session."
                            .to_owned(),
                    });
                    app.dirty = true;
                }
                last_tunnel_url = Some(url.clone());
            }
        }
        if let Some(path) = &tunnel_now.path {
            app.cloudflared_path = path.to_string_lossy().into_owned();
        }
        if let Some(version) = &tunnel_now.version {
            app.cloudflared_version = version.clone();
        }
        app.set_tunnel(tunnel_now);

        if let Some(task) = &install_task {
            if task.is_finished() {
                let task = install_task.take().expect("install task present");
                match task.await {
                    Ok(Ok((path, version))) => {
                        app.popup = None;
                        app.cloudflared_path = path.to_string_lossy().into_owned();
                        app.cloudflared_version = version.clone();
                        app.push_log("cloudflared installed. Tunnel starting.".to_owned());
                        if tunnel_task.is_none() {
                            let resolved = ResolvedCloudflared { path, version };
                            tunnel_task = Some(spawn_tunnel(
                                &resolved,
                                local_url,
                                tunnel_handle.clone(),
                                admission.clone(),
                                clipboard.clone(),
                                log_tx.clone(),
                                shutdown_rx.clone(),
                                settings_store.settings().copy_invite_on_start,
                            ));
                        }
                    }
                    Ok(Err(err)) => {
                        app.popup = Some(Popup::CloudflaredMissing { detail: err });
                    }
                    Err(err) => {
                        app.popup = Some(Popup::CloudflaredMissing {
                            detail: format!("install task failed: {err}"),
                        });
                    }
                }
            }
        }

        while let Ok(event) = event_rx.try_recv() {
            let action = match event {
                crossterm::event::Event::Key(key) => {
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && matches!(key.code, KeyCode::Char('c' | 'C'))
                    {
                        Some(AppAction::Quit)
                    } else {
                        on_key(&mut app, key.code)
                    }
                }
                crossterm::event::Event::Mouse(mouse) => on_mouse(&mut app, mouse),
                crossterm::event::Event::Resize(..) => {
                    app.dirty = true;
                    None
                }
                _ => None,
            };
            let Some(action) = action else {
                continue;
            };
            match action {
                AppAction::Quit => {
                    app.should_quit = true;
                }
                AppAction::ReconnectStudio => {
                    // Close the current Studio connection and start a
                    // fresh one. That is the force release for the
                    // one-call gate a timed-out call still holds
                    // (RT-04): the call fails with its connection, so
                    // the gate frees. The supervisor respawns Studio
                    // at once; if the MCP server is still off it
                    // lands in the down state as before.
                    if retry_tx.try_send(()).is_ok() {
                        app.push_log("Reconnecting Studio.".to_owned());
                    } else {
                        app.push_log("A reconnect is already queued.".to_owned());
                    }
                }
                AppAction::Kick => {
                    // Cancel a waiting approval first: what was shown
                    // will not run, and no later Allow can reach it.
                    if let Some(request) = approvals.cancel() {
                        app.push_log(format!(
                            "Waiting approval for \"{}\" cancelled. It will not run.",
                            studioleash::markup::escape_display_name(&request.tool)
                        ));
                    }
                    let outcome = admission.kick();
                    match &outcome.previous_agent {
                        Some(name) if outcome.had_session => {
                            app.push_log(format!(
                                "Kicked \"{}\". Both keys voided.",
                                sanitize_for_terminal(name)
                            ));
                        }
                        _ if outcome.was_pending => {
                            app.push_log(
                                "Pending registration cancelled. Both keys voided.".to_owned(),
                            );
                        }
                        _ => {
                            app.push_log("Kick done. Both keys voided.".to_owned());
                        }
                    }
                    let tunnel_now = tunnel_handle.read().await.clone();
                    match invite_for_copy(&admission, &tunnel_now, local_url) {
                        Ok(invite) => match clipboard.copy(&invite) {
                            Ok(()) => app.push_log("New invite copied to clipboard.".to_owned()),
                            Err(err) => app.push_log(format!("New invite copy failed: {err}")),
                        },
                        Err(reason) => {
                            app.push_log(format!("New invite not copied: {reason}."));
                        }
                    }
                }
                AppAction::AcceptAgent => {
                    app.push_log(decision_log_line(admission.decide(true)));
                }
                AppAction::DenyAgent => {
                    app.push_log(decision_log_line(admission.decide(false)));
                }
                AppAction::ApproveCall => match approvals.decide(ApprovalDecision::Allow) {
                    Some((request, _)) => app.push_log(format!(
                        "Approved \"{}\". It runs now.",
                        studioleash::markup::escape_display_name(&request.tool)
                    )),
                    None => app.push_log("No tool call is waiting for approval.".to_owned()),
                },
                AppAction::DenyCall => match approvals.decide(ApprovalDecision::Deny) {
                    Some((request, _)) => app.push_log(format!(
                        "Denied \"{}\". It was not sent to Studio.",
                        studioleash::markup::escape_display_name(&request.tool)
                    )),
                    None => app.push_log("No tool call is waiting for approval.".to_owned()),
                },
                AppAction::CopyDetail => {
                    let text = match &app.popup {
                        Some(Popup::Approval(popup)) => Some(popup.view.copy_text.clone()),
                        Some(Popup::LogDetail(view)) => Some(view.copy_text.clone()),
                        _ => None,
                    };
                    match text {
                        Some(text) => match clipboard.copy(&text) {
                            Ok(()) => app.push_log("Details copied to clipboard.".to_owned()),
                            Err(err) => app.push_log(format!("Copy failed: {err}")),
                        },
                        None => app.push_log("Nothing to copy.".to_owned()),
                    }
                }
                AppAction::BackFromDetail | AppAction::OpenLogEntry(_) => {}
                AppAction::CycleRule(tool) => {
                    let result = match rules.lock() {
                        Ok(mut store) => store.cycle_rule(&tool),
                        Err(_) => Err("the rules lock is unavailable".to_owned()),
                    };
                    match result {
                        Ok(rule) => {
                            app.push_log(format!(
                                "Rule for \"{}\" is now {}.",
                                studioleash::markup::escape_display_name(&tool),
                                rule.label()
                            ));
                        }
                        Err(error) => {
                            app.push_log(format!(
                                "Rule not saved. {}",
                                sanitize_for_terminal(&error)
                            ));
                        }
                    }
                    if let Ok(store) = rules.lock() {
                        app.set_rules(&store);
                    }
                }
                AppAction::SetAllRules(rule) => {
                    let result = match rules.lock() {
                        Ok(mut store) => store.set_all(rule),
                        Err(_) => Err("the rules lock is unavailable".to_owned()),
                    };
                    match result {
                        Ok(()) => app.push_log(format!("All known tools set to {}.", rule.label())),
                        Err(error) => app.push_log(format!(
                            "Rules not saved. {}",
                            sanitize_for_terminal(&error)
                        )),
                    }
                    if let Ok(store) = rules.lock() {
                        app.set_rules(&store);
                    }
                }
                AppAction::CopyInvite => {
                    let tunnel_now = tunnel_handle.read().await.clone();
                    match invite_for_copy(&admission, &tunnel_now, local_url) {
                        Ok(invite) => match clipboard.copy(&invite) {
                            Ok(()) => app.push_log("Invite copied to clipboard.".to_owned()),
                            Err(err) => app.push_log(format!("Copy Invite failed: {err}")),
                        },
                        Err(reason) => {
                            app.push_log(format!("Copy Invite: {reason}."));
                        }
                    }
                }
                AppAction::InstallCloudflared => {
                    if install_task.is_none() {
                        app.push_log(
                            "Installing cloudflared from the official GitHub release.".to_owned(),
                        );
                        let dir = data_dir.to_path_buf();
                        install_task = Some(tokio::spawn(async move {
                            match tokio::task::spawn_blocking(
                                move || -> Result<(PathBuf, String), String> {
                                    let path = install_cloudflared(&dir)?;
                                    let version = verify_cloudflared(&path)?;
                                    Ok((path, version))
                                },
                            )
                            .await
                            {
                                Ok(result) => result,
                                Err(err) => Err(format!("install task failed: {err}")),
                            }
                        }));
                    }
                }
                AppAction::LocateSubmit(input) => {
                    let trimmed = input.trim().trim_matches('"').to_owned();
                    let path = PathBuf::from(&trimmed);
                    let verify_result =
                        tokio::task::spawn_blocking(move || verify_cloudflared(&path)).await;
                    match verify_result {
                        Ok(Ok(version)) => {
                            let path = PathBuf::from(&trimmed);
                            save_path(data_dir, &path);
                            app.popup = None;
                            app.cloudflared_path = path.to_string_lossy().into_owned();
                            app.cloudflared_version = version.clone();
                            app.push_log("cloudflared located. Tunnel starting.".to_owned());
                            if tunnel_task.is_none() {
                                let resolved = ResolvedCloudflared { path, version };
                                tunnel_task = Some(spawn_tunnel(
                                    &resolved,
                                    local_url,
                                    tunnel_handle.clone(),
                                    admission.clone(),
                                    clipboard.clone(),
                                    log_tx.clone(),
                                    shutdown_rx.clone(),
                                    settings_store.settings().copy_invite_on_start,
                                ));
                            }
                        }
                        Ok(Err(err)) => {
                            app.popup = Some(Popup::LocateCloudflared {
                                input,
                                error: format!("Could not verify that file: {err}"),
                            });
                            app.dirty = true;
                        }
                        Err(err) => {
                            app.popup = Some(Popup::LocateCloudflared {
                                input,
                                error: format!("verify task failed: {err}"),
                            });
                            app.dirty = true;
                        }
                    }
                }
                AppAction::FirstLaunchAnswer(on) => {
                    settings_store.update(|settings| {
                        settings.first_launch_done = true;
                        settings.auto_update = on;
                    });
                    app.set_settings(settings_store.settings(), settings_store.note());
                    if on {
                        begin_check(&mut app, &mut update_check_task, false);
                    }
                }
                AppAction::CheckForUpdates
                | AppAction::SettingActivate(SettingRow::CheckForUpdates) => {
                    if update_check_task.is_some() || update_install_task.is_some() {
                        app.push_log("An update step is already running.".to_owned());
                    } else if available_release.is_some() {
                        ask_install(&mut app, &available_release, &mut update_install_task);
                    } else {
                        begin_check(&mut app, &mut update_check_task, true);
                    }
                }
                AppAction::InstallUpdate => {
                    if available_release.is_some() {
                        ask_install(&mut app, &available_release, &mut update_install_task);
                    } else {
                        app.push_log(
                            "No update is waiting to install. Press Check For Updates first."
                                .to_owned(),
                        );
                    }
                }
                AppAction::ConfirmInstall => {
                    if let Some(release) = available_release.take() {
                        update_install_task = Some(spawn_update_install(release));
                        app.update_status = UpdateStatus::Installing;
                    }
                }
                AppAction::SettingActivate(row) => {
                    match row {
                        SettingRow::AutoUpdate => {
                            settings_store.update(|s| s.auto_update = !s.auto_update);
                        }
                        SettingRow::AskTimeout => {
                            settings_store.update(|s| {
                                s.ask_timeout_secs = Settings::next_ask_timeout(s.ask_timeout_secs);
                            });
                            // Applies to the next call at once, no
                            // restart needed.
                            ask_timeout_handle.store(
                                settings_store.settings().ask_timeout_secs,
                                Ordering::SeqCst,
                            );
                        }
                        SettingRow::SaveLogs => {
                            settings_store.update(|s| s.save_logs_to_file = !s.save_logs_to_file);
                        }
                        SettingRow::CopyInvite => {
                            settings_store
                                .update(|s| s.copy_invite_on_start = !s.copy_invite_on_start);
                        }
                        SettingRow::CheckForUpdates => {}
                    }
                    app.set_settings(settings_store.settings(), settings_store.note());
                }
                AppAction::LocateCloudflared | AppAction::DismissPopup => {}
            }
            if app.should_quit {
                break;
            }
        }

        if app.dirty {
            terminal.draw(|frame| render(&mut app, frame))?;
            app.dirty = false;
        }
        if app.should_quit {
            break 'main_loop;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();

    let _ = shutdown_tx.send(true);
    finish_task(studio_task).await;
    if let Some(task) = tunnel_task {
        finish_task(task).await;
    }
    if let Some(mut task) = install_task {
        if tokio::time::timeout(Duration::from_secs(5), &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
    match tokio::time::timeout(Duration::from_secs(5), &mut server_task).await {
        Ok(Ok(result)) => result,
        Ok(Err(err)) => Err(anyhow::anyhow!("server task failed: {err}")),
        Err(_) => {
            server_task.abort();
            Ok(())
        }
    }
}
