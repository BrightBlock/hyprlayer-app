//! `hyprlayer-server`: one `HyprlayerRuntime` behind a local socket (ADR-0009).
//! The library is the server; `main.rs` only parses a subcommand.

mod admission;
mod agent_access;
mod agent_plugin;
pub mod client;
mod ctl;
pub mod dispatch;
pub mod events;
pub mod hook;
mod link;
pub mod logging;
mod mcp;
pub mod outbound;
mod relay;
pub mod rpc;
mod running;
pub mod socket;
mod statusline;
pub mod streams;
pub mod transport;
pub mod watch;
mod watch_hub;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hyprlayer_core::process::binaries::MachinePath;
use hyprlayer_core::{
    AgentControlEndpoint, CoreError, HyprlayerRuntime, RuntimeEnvironment, RuntimeEvent,
    RuntimeOptions, RuntimePaths,
};
use hyprlayer_proto::frame::Frame;
use hyprlayer_proto::{
    Features, Outcome, PROTOCOL_VERSION, STREAM_WINDOW, WireError, check_version,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};

use client::{ConnectError, RpcClient};
use dispatch::{Answer, Server};
use events::Clients;
use hook::HookEngine;
use logging::RepeatGate;
use outbound::Outbound;
use rpc::Response;
use statusline::StatuslineEngine;
use streams::StreamRegistry;
use transport::{
    Control, FrameReader, FrameWriter, encode_answer, encode_control, label, parse_control,
    reject_undecodable, undecodable_id,
};

/// WHY: the desktop derives its app dirs from this bundle identifier; a
/// standalone server must land on the same profile (ADR-0009).
pub const APP_IDENTIFIER: &str = "ai.brightblock.hyprlayer";

const USAGE: &str = "usage: hyprlayer-server [serve|relay|status|watch --json|stop [--when-idle|--if-idle]|logs|--version|hook <claude|codex|antigravity|opencode> [event]|lead-guard <checkout|config> [--codex|--antigravity]|stage-guard <policy>|helper-guard <policy> [--codex]|statusline <claude|antigravity>|ctl <verb>|mcp [--read-only]]";
const STOP_POLLS: u32 = 100;
/// How much of each log file `logs` prints.
const LOGS_TAIL_BYTES: u64 = 64 * 1024;
const SLOW_REQUEST: Duration = Duration::from_secs(5);
const STOP_DRAIN: Duration = Duration::from_millis(250);
const STOP_END: Duration = Duration::from_millis(250);
const DRIVER_BACK: Duration = Duration::from_secs(5);
// WHY: a released desktop gives a stopped server's profile lock five spawns 1 s apart once its socket goes.
const RESTART_WINDOW: Duration = Duration::from_secs(4);

static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
static REQUEST_FAILURES: RepeatGate = RepeatGate::new(Duration::from_secs(60));

tokio::task_local! {
    /// The connection a request arrived on; announce, watch and attribution read it.
    pub(crate) static CONN: u64;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Serve,
    Relay,
    Status,
    Watch,
    Stop {
        when_idle: bool,
    },
    /// Stops the server only if no agent is in progress (`shutdown_when_idle`); prints
    /// `IF_IDLE_BUSY` and leaves it running otherwise. A server without `idle_shutdown` is
    /// stopped as `stop` would.
    StopIfIdle,
    /// Prints the tails of this profile's log files: how a client fetches a
    /// remote host's logs over `ssh`, with or without a running server.
    Logs,
    /// The client provisions a version-keyed server on a remote host and needs
    /// to read back what it installed (plan Phase 7 §3).
    Version,
    /// An engine hook reporting one signal for the agent named by `HYPRLAYER_AGENT_TOKEN`.
    Hook(HookEngine, Option<String>),
    /// A Lead's PreToolUse hook on claude, or on codex with `--codex`.
    LeadGuard {
        checkout: String,
        harness: hyprlayer_models::Harness,
    },
    StageGuard {
        policy: PathBuf,
    },
    HelperGuard {
        policy: PathBuf,
        codex: bool,
    },
    /// claude or antigravity statusLine for a hooked PTY: reports, then runs the user's own.
    Statusline(StatuslineEngine),
    /// An agent's command line into the runtime; the verb and its arguments follow.
    Ctl(Vec<String>),
    /// The `hyprlayer` MCP server over stdio; `--read-only` lists only the read tools.
    Mcp {
        read_only: bool,
    },
}

impl Command {
    /// `serve` is the default; the error is the usage text to print.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut args = args.into_iter();
        let command = match args.next().as_deref() {
            None | Some("serve") => Command::Serve,
            Some("relay") => Command::Relay,
            Some("status") => Command::Status,
            Some("watch") => match args.next().as_deref() {
                Some("--json") => Command::Watch,
                Some(other) => return Err(format!("unexpected argument `{other}`\n{USAGE}")),
                None => return Err(format!("watch needs --json\n{USAGE}")),
            },
            Some("stop") => match args.next().as_deref() {
                None => Command::Stop { when_idle: false },
                Some("--when-idle") => Command::Stop { when_idle: true },
                Some("--if-idle") => Command::StopIfIdle,
                Some(other) => return Err(format!("unexpected argument `{other}`\n{USAGE}")),
            },
            Some("logs") => Command::Logs,
            Some("--version" | "-V") => Command::Version,
            Some("hook") => {
                let engine = args.next();
                let Some(engine) = engine.as_deref().and_then(HookEngine::parse) else {
                    return Err(format!(
                        "hook needs an engine: claude, codex, antigravity or opencode\n{USAGE}"
                    ));
                };
                Command::Hook(engine, args.next())
            }
            Some("lead-guard") => {
                let Some(checkout) = args.next() else {
                    return Err(format!("lead-guard needs the checkout path\n{USAGE}"));
                };
                let harness = match args.next().as_deref() {
                    None => hyprlayer_models::Harness::default(),
                    Some(flag) => match flag
                        .strip_prefix("--")
                        .and_then(hyprlayer_models::Harness::parse_strict)
                        .filter(|h| h.supports_lead())
                    {
                        Some(harness) => harness,
                        None => return Err(format!("unexpected argument `{flag}`\n{USAGE}")),
                    },
                };
                Command::LeadGuard { checkout, harness }
            }
            Some("stage-guard") => {
                let Some(policy) = args.next() else {
                    return Err(format!("stage-guard needs the policy path\n{USAGE}"));
                };
                Command::StageGuard {
                    policy: PathBuf::from(policy),
                }
            }
            Some("helper-guard") => {
                let Some(policy) = args.next() else {
                    return Err(format!("helper-guard needs the policy path\n{USAGE}"));
                };
                let codex = match args.next().as_deref() {
                    None => false,
                    Some("--codex") => true,
                    Some(other) => return Err(format!("unexpected argument `{other}`\n{USAGE}")),
                };
                Command::HelperGuard {
                    policy: PathBuf::from(policy),
                    codex,
                }
            }
            Some("statusline") => {
                let engine = args.next();
                let Some(engine) = engine.as_deref().and_then(StatuslineEngine::parse) else {
                    return Err(format!(
                        "statusline needs an engine: claude or antigravity\n{USAGE}"
                    ));
                };
                Command::Statusline(engine)
            }
            Some("ctl") => return Ok(Command::Ctl(args.collect())),
            Some("mcp") => match args.next().as_deref() {
                None => Command::Mcp { read_only: false },
                Some("--read-only") => Command::Mcp { read_only: true },
                Some(other) => return Err(format!("unexpected argument `{other}`\n{USAGE}")),
            },
            Some(other) => return Err(format!("unknown command `{other}`\n{USAGE}")),
        };
        if let Some(extra) = args.next() {
            return Err(format!("unexpected argument `{extra}`\n{USAGE}"));
        }
        Ok(command)
    }
}

/// Runs one subcommand to completion and returns the process exit code.
pub async fn run(command: Command) -> i32 {
    // A speed bump, not a boundary: refused before any profile dir or socket is touched.
    if matches!(
        command,
        Command::Stop { .. } | Command::StopIfIdle | Command::Relay | Command::Watch
    ) && std::env::var_os("HYPRLAYER_AGENT_TOKEN").is_some_and(|t| !t.is_empty())
    {
        eprintln!("hyprlayer-server: this command is not available inside a hyprlayer agent");
        return 2;
    }
    match command {
        Command::Serve => serve().await,
        Command::Relay => relay().await,
        Command::Status => status().await,
        Command::Watch => watch::run().await,
        Command::Stop { when_idle } => {
            if when_idle {
                wait_until_idle().await;
            }
            stop().await
        }
        Command::StopIfIdle => stop_if_idle().await,
        Command::Logs => {
            let (_, data_dir) = app_dirs();
            print!(
                "{}",
                logging::tail_logs(&logging::log_dir(&data_dir), LOGS_TAIL_BYTES)
            );
            0
        }
        Command::Version => {
            println!("{VERSION}");
            0
        }
        Command::Hook(engine, event) => hook::run_hook(engine, event).await,
        Command::LeadGuard { checkout, harness } => hook::run_lead_guard(&checkout, harness).await,
        Command::StageGuard { policy } => hook::run_stage_guard(&policy),
        Command::HelperGuard { policy, codex } => hook::run_helper_guard(&policy, codex),
        Command::Statusline(engine) => statusline::run_statusline(engine).await,
        Command::Ctl(args) => ctl::run(args).await,
        Command::Mcp { read_only } => mcp::run(read_only).await,
    }
}

/// The profile dirs the desktop resolves for `APP_IDENTIFIER`;
/// `HYPRLAYER_APP_CONFIG_DIR` / `HYPRLAYER_APP_DATA_DIR` override them.
pub fn app_dirs() -> (PathBuf, PathBuf) {
    let from_env = |key: &str| std::env::var_os(key).map(PathBuf::from);
    let config = from_env("HYPRLAYER_APP_CONFIG_DIR").unwrap_or_else(|| {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(APP_IDENTIFIER)
    });
    let data = from_env("HYPRLAYER_APP_DATA_DIR").unwrap_or_else(|| {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(APP_IDENTIFIER)
    });
    (config, data)
}

/// A server not started by the desktop (systemd, launchd, by hand) has no
/// stderr the desktop can read, so a fatal `open` writes its `AppError`-shaped
/// report here instead. Deleted on the next successful `open`, so a stale
/// report from a since-fixed profile can never mislead a later launch.
fn runtime_fatal_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(".runtime-fatal.json")
}

fn write_runtime_fatal(path: &Path, error: WireError) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_vec_pretty(&error) {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(path, bytes) {
                tracing::error!("could not write {}: {e}", path.display());
            }
        }
        Err(e) => tracing::error!("could not encode the fatal-error report: {e}"),
    }
}

/// This server's release version, independent of the desktop's.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Set once by `serve`, before the socket binds, so a binary replaced on disk
/// afterwards cannot change what this process reports.
static BUILD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn executable_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    // Streamed: the binary whole is a buffer the allocator would keep for the server's life.
    let mut hasher = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path).ok()?, &mut hasher).ok()?;
    Some(format!("{:x}", hasher.finalize()))
}

fn machine_path_reader() -> Option<MachinePath> {
    #[cfg(debug_assertions)]
    if let Some(file) = std::env::var_os("HYPRLAYER_USER_PATH_FILE") {
        return Some(Arc::new(move || {
            let path = std::fs::read_to_string(&file).ok()?;
            Some(path.trim_end().into())
        }));
    }
    #[cfg(windows)]
    return Some(Arc::new(registry_path));
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
fn registry_path() -> Option<std::ffi::OsString> {
    use std::ffi::{OsStr, OsString};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const MACHINE: &str = "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
    let paths: Vec<OsString> = [
        (HKEY_LOCAL_MACHINE, MACHINE),
        (HKEY_CURRENT_USER, "Environment"),
    ]
    .into_iter()
    .filter_map(|(root, key)| registry_string(root, key, "Path"))
    .collect();
    (!paths.is_empty()).then(|| paths.join(OsStr::new(";")))
}

#[cfg(windows)]
fn registry_string(
    root: windows_sys::Win32::System::Registry::HKEY,
    key: &str,
    value: &str,
) -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    const LONGEST_VARIABLE: usize = 32_768;
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let (key, value) = (wide(key), wide(value));
    let mut text = vec![0u16; LONGEST_VARIABLE];
    let mut bytes = (text.len() * size_of::<u16>()) as u32;
    // SAFETY: both names end in a NUL, and `bytes` is the size of the buffer `text` owns.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let read = text.iter().position(|unit| *unit == 0)?;
    (status == 0).then(|| std::ffi::OsString::from_wide(&text[..read]))
}

fn resolve_agent_control_endpoint(app_data_dir: &Path) -> Option<AgentControlEndpoint> {
    match std::env::current_exe() {
        Ok(ctl) => Some(AgentControlEndpoint {
            ctl,
            socket: socket::bind_path(app_data_dir),
            plugin_dir: agent_plugin::install(app_data_dir),
            #[cfg(unix)]
            runtime_dir: socket::runtime_dir(app_data_dir),
            #[cfg(not(unix))]
            runtime_dir: None,
            stage_shell_check: hook::denied_shell,
            lead_ask_check: hook::check_lead_ask,
        }),
        Err(e) => {
            tracing::warn!("agents get no control endpoint: cannot resolve this binary: {e}");
            None
        }
    }
}

async fn serve() -> i32 {
    let (config_dir, data_dir) = app_dirs();
    let log_dir = logging::log_dir(&data_dir);
    let _log = logging::init(logging::Process::Serve, &log_dir);
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("HYPRLAYER_SERVER_START_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
    {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    if let Some(build) = std::env::current_exe()
        .ok()
        .and_then(|exe| executable_sha256(&exe))
    {
        let _ = BUILD.set(build);
    }
    tracing::info!(
        "hyprlayer-server {} starting: pid {}, protocol {PROTOCOL_VERSION}, build {}, {}/{}, \
         config {}, data {}, logs {}",
        VERSION,
        std::process::id(),
        BUILD
            .get()
            .map_or("unknown", |build| &build[..build.len().min(12)]),
        std::env::consts::OS,
        std::env::consts::ARCH,
        config_dir.display(),
        data_dir.display(),
        log_dir.display(),
    );
    let environment = RuntimeEnvironment::detect();
    let paths = RuntimePaths::detect(&environment, config_dir, data_dir);
    let app_data_dir = paths.app_data_dir.clone();
    let fatal_path = runtime_fatal_path(&app_data_dir);

    let mut options = RuntimeOptions::new(environment, paths);
    if let Some(read) = machine_path_reader() {
        options = options.with_machine_path(read);
    }
    if let Some(endpoint) = resolve_agent_control_endpoint(&app_data_dir) {
        options = options.with_agent_control(endpoint);
    }

    let runtime = match HyprlayerRuntime::open(options).await {
        Ok(runtime) => runtime,
        Err(e) => {
            // Only the two the desktop's migration-ledger dialog already
            // handles are "fatal" here — `RuntimeInUse` is the supervisor's
            // spawn-retry case (§4), not a persisted, dialog-worthy failure.
            let fatal = matches!(
                e,
                CoreError::RuntimeMigrationLedgerInvalid { .. }
                    | CoreError::RuntimeMigrationLedgerTooNew { .. }
            );
            tracing::error!("runtime failed to open: {}: {e}", e.code());
            // The supervisor reads this line back to recognise `runtime_in_use`.
            eprintln!("{}: {e}", e.code());
            if fatal {
                write_runtime_fatal(&fatal_path, dispatch::wire_error(e));
            }
            return 1;
        }
    };
    let _ = std::fs::remove_file(&fatal_path);
    // WHY: a server stopping on this profile can remove the dir until this one holds the lock.
    #[cfg(unix)]
    let _ = socket::runtime_dir(&app_data_dir);
    agent_plugin::prune(&app_data_dir);
    if let Err(e) = runtime.start().await {
        tracing::error!("runtime failed to start: {e}");
    }

    let server = match SocketServer::bind(runtime.clone(), &app_data_dir).await {
        Ok(server) => server,
        Err(e) => {
            let socket = socket::bind_path(&app_data_dir);
            tracing::error!("cannot bind {}: {e}", socket.display());
            eprintln!("cannot bind {}: {e}", socket.display());
            runtime.shutdown().await;
            return 1;
        }
    };
    tracing::info!("listening on {}", server.socket_path().display());

    let started = Instant::now();
    let stop = server.stop_handle();
    tokio::spawn(async move {
        let signal = wait_for_signal().await;
        tracing::info!("received {signal}; stopping");
        stop.stop();
    });
    let restart_watch = tokio::spawn(stop_when_unattended_and_missing_binaries(
        runtime.clone(),
        server.clients(),
        server.stop_handle(),
    ));
    let unbound = server.run().await;
    restart_watch.abort();
    let report = runtime.shutdown().await;
    #[cfg(unix)]
    socket::remove_runtime_dir(&app_data_dir);
    runtime.release_profile();
    match unbound.elapsed() {
        took if took > RESTART_WINDOW => tracing::warn!(
            "released the profile {took:?} after unbinding, past the {RESTART_WINDOW:?} a released \
             desktop's restart waits for it"
        ),
        took => tracing::info!("released the profile {took:?} after unbinding"),
    }
    let finishing = Instant::now();
    let runs = hyprlayer_core::process::finish_runs();
    tokio::pin!(runs);
    let left = tokio::select! {
        left = &mut runs => left,
        signal = wait_for_signal() => {
            tracing::info!("received {signal} while finishing runs; ending them");
            hyprlayer_core::process::end_runs();
            runs.await
        }
    };
    match left {
        0 => {}
        runs => tracing::info!(
            "released the profile; {runs} run(s) its stop let go on ended within {:?}",
            finishing.elapsed()
        ),
    }
    let failures = if report.task_failures.is_empty() {
        String::new()
    } else {
        format!("; task failures: {}", report.task_failures.join("; "))
    };
    tracing::info!(
        "stopped after {:?} up, {:?} after unbinding; shutdown took {:?} and forced {} task(s){failures}",
        started.elapsed(),
        unbound.elapsed(),
        report.elapsed,
        report.forced_process_count,
    );
    0
}

/// The desktop leaves its server running when it quits, so one started before
/// a required tool was installed would never find it. Once the last client
/// leaves with nothing running here and a required binary still missing, stop:
/// the next launch spawns a server that looks again with a fresh environment.
async fn stop_when_unattended_and_missing_binaries(
    runtime: Arc<HyprlayerRuntime>,
    clients: Clients,
    stop: StopHandle,
) {
    loop {
        clients.wait_unattended().await;
        let missing = runtime.missing_required_binaries_when_idle().await;
        // The probe can take seconds; a client that announced meanwhile keeps us.
        if missing.is_empty() || !clients.is_unattended() {
            tracing::debug!("the last client left; staying up");
            continue;
        }
        let names: Vec<&str> = missing.iter().map(|kind| kind.command_name()).collect();
        tracing::info!(
            "stopping: the last client left and {} is still missing; the next launch \
             starts a server that looks again",
            names.join(", ")
        );
        stop.stop();
        return;
    }
}

/// How a relay's stderr starts when it could not reach or start a server: a client reads it as
/// the version it relayed failing to start.
pub const RELAY_FAILED: &str = "relay failed";
pub const RELAY_EXITED: &str = "the server exited during startup";
pub const RELAY_SPAWN_FAILED: &str = "could not start the server";

/// The desktop's remote transport: `ssh <host> hyprlayer-server relay`, with
/// this process's stdin/stdout as the connection (ADR-0009, plan Phase 5 §1).
async fn relay() -> i32 {
    let (config_dir, data_dir) = app_dirs();
    let log_dir = logging::log_dir(&data_dir);
    let _log = logging::init(logging::Process::Relay, &log_dir);
    tracing::info!("relay {} starting: pid {}", VERSION, std::process::id());
    let io = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
    match relay::run(config_dir, data_dir, &log_dir, io).await {
        Ok(()) => 0,
        Err(e) => {
            tracing::error!("relay failed: {e}");
            // Reaches the desktop as ssh's stderr.
            eprintln!("{RELAY_FAILED}: {e}");
            1
        }
    }
}

async fn wait_for_signal() -> &'static str {
    #[cfg(unix)]
    {
        let mut term =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(term) => term,
                Err(e) => {
                    tracing::warn!("cannot listen for SIGTERM: {e}");
                    let _ = tokio::signal::ctrl_c().await;
                    return "ctrl-c";
                }
            };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => "ctrl-c",
            _ = term.recv() => "SIGTERM",
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "ctrl-c"
    }
}

async fn status() -> i32 {
    let (_, data_dir) = app_dirs();
    let path = socket::socket_path(&data_dir);
    match RpcClient::connect_socket(&path).await {
        Ok(client) => {
            println!(
                "listening on {} (protocol version {})",
                path.display(),
                client.server_version()
            );
            if let Some(version) = client.server_semver() {
                println!("version {version}");
            }
            println!("logs in {}", logging::log_dir(&data_dir).display());
            0
        }
        Err(ConnectError::Refused(e)) => {
            println!("{} refused the handshake: {}", path.display(), e.message);
            1
        }
        Err(e) => {
            println!("no server at {} ({e})", path.display());
            1
        }
    }
}

const IDLE_POLL: Duration = Duration::from_secs(15);
const IDLE_SETTLE: Duration = Duration::from_secs(120);

// ponytail: the app's serverAutoUpdate signals minus keystrokes, which only the app
// sees; a command running in a plain terminal with no agent in it reads as idle.
async fn wait_until_idle() {
    use hyprlayer_models::{PtyAgentState, SessionState};
    let (_, data_dir) = app_dirs();
    let path = socket::socket_path(&data_dir);
    let mut idle_since: Option<Instant> = None;
    loop {
        let idle = match RpcClient::connect_socket(&path).await {
            Ok(client) => {
                let sessions = client.list_active_sessions().await;
                let ptys = client.list_pty_agents(None).await;
                let scripts = client.list_running_scripts().await;
                match (sessions, ptys, scripts) {
                    (Ok(sessions), Ok(ptys), Ok(scripts)) => {
                        scripts.is_empty()
                            && !sessions.iter().any(|a| {
                                a.session.working
                                    || matches!(
                                        a.session.state,
                                        SessionState::Starting
                                            | SessionState::AwaitingPermission
                                            | SessionState::AwaitingQuestion
                                    )
                            })
                            && !ptys.iter().any(|p| {
                                matches!(
                                    p.state,
                                    PtyAgentState::Starting
                                        | PtyAgentState::Working
                                        | PtyAgentState::AwaitingPermission
                                        | PtyAgentState::AwaitingQuestion
                                )
                            })
                    }
                    _ => false,
                }
            }
            Err(_) => return,
        };
        if !idle {
            idle_since = None;
        } else if idle_since.get_or_insert_with(Instant::now).elapsed() >= IDLE_SETTLE {
            return;
        }
        tokio::time::sleep(IDLE_POLL).await;
    }
}

/// What `stop --if-idle` prints when an agent is in progress and the server keeps running.
pub const IF_IDLE_BUSY: &str = "@busy";

async fn stop() -> i32 {
    let (_, data_dir) = app_dirs();
    let path = socket::socket_path(&data_dir);
    let client = match RpcClient::connect_socket(&path).await {
        Ok(client) => client,
        Err(e) => {
            eprintln!("no server at {} ({e})", path.display());
            return 1;
        }
    };
    if let Err(e) = client.request_shutdown().await {
        eprintln!("{}", e.message);
        return 1;
    }
    wait_for_stop(&path).await
}

async fn stop_if_idle() -> i32 {
    let (_, data_dir) = app_dirs();
    let path = socket::socket_path(&data_dir);
    let client = match RpcClient::connect_socket(&path).await {
        Ok(client) => client,
        Err(e) => {
            eprintln!("no server at {} ({e})", path.display());
            return 1;
        }
    };
    if !client.server_features().idle_shutdown {
        eprintln!("this server cannot check for agents as it stops; stopping it");
        return stop().await;
    }
    // server-compat: gated on idle_shutdown
    match client.shutdown_when_idle().await {
        Ok(true) => wait_for_stop(&path).await,
        Ok(false) => {
            println!("{IF_IDLE_BUSY}");
            0
        }
        Err(e) => {
            eprintln!("{}", e.message);
            1
        }
    }
}

async fn wait_for_stop(path: &Path) -> i32 {
    for _ in 0..STOP_POLLS {
        if socket::connect(path).await.is_err() {
            return 0;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("server did not stop within {}s", STOP_POLLS / 10);
    1
}

/// Signals a running `SocketServer` to stop accepting and drop its connections.
#[derive(Clone)]
pub struct StopHandle(Arc<Notify>);

impl StopHandle {
    pub fn stop(&self) {
        self.0.notify_one();
    }
}

/// A bound socket serving one runtime. Bind, then `run` until stopped; the
/// runtime's own shutdown is the caller's, so the desktop can host a server
/// against a runtime it also uses directly.
pub struct SocketServer {
    listener: socket::Listener,
    server: Arc<Server>,
    clients: Clients,
    forwarder: JoinHandle<()>,
    stop: Arc<Notify>,
}

impl SocketServer {
    /// Binds the profile's socket and starts forwarding runtime events. Call
    /// from inside a Tokio runtime.
    pub async fn bind(runtime: Arc<HyprlayerRuntime>, app_data_dir: &Path) -> io::Result<Self> {
        let listener = socket::Listener::bind(app_data_dir)?;
        let clients = Clients::default();
        let forwarder = events::spawn_forwarder(&runtime, clients.clone());
        Ok(Self {
            listener,
            server: Arc::new(Server::new(runtime, clients.clone())),
            clients,
            forwarder,
            stop: Arc::new(Notify::new()),
        })
    }

    pub fn socket_path(&self) -> &Path {
        self.listener.path()
    }

    pub fn stop_handle(&self) -> StopHandle {
        StopHandle(self.stop.clone())
    }

    pub fn clients(&self) -> Clients {
        self.clients.clone()
    }

    /// Accepts until stopped, then aborts every connection. Each connection
    /// gets a reader and a writer task; each request its own task.
    pub async fn run(mut self) -> Instant {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok(stream) => {
                        let peer = socket::peer(&stream);
                        connections.spawn(handle_connection(
                            stream,
                            peer,
                            self.server.clone(),
                            self.clients.clone(),
                            self.stop.clone(),
                        ));
                        while connections.try_join_next().is_some() {}
                    }
                    Err(e) => {
                        tracing::warn!("accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                },
                _ = self.stop.notified() => break,
            }
        }
        // WHY: `main` ends in `process::exit`, which drops no task, so a request still running would
        // leave what it started (a sync's `git push`) running past the server. Ended while still
        // bound: a released desktop gives the socket 1 s to go, then the profile lock 5 spawns 1 s
        // apart, and a relay never respawns, so the lock must free as soon as the socket goes.
        hyprlayer_core::process::begin_stop();
        if let Some(closed) = self.server.admission().close(STOP_DRAIN).await {
            closed.keep();
        }
        self.server.running().end(STOP_END).await;
        drop(self.listener);
        let unbound = Instant::now();
        tracing::info!("closing {} connection(s)", connections.len());
        connections.shutdown().await;
        self.forwarder.abort();
        unbound
    }
}

async fn handle_connection<S>(
    stream: S,
    peer: String,
    server: Arc<Server>,
    clients: Clients,
    stop: Arc<Notify>,
) where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let conn = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let started = Instant::now();
    match serve_connection(conn, stream, &peer, server, clients, stop).await {
        Ok(Some((requests, true))) => tracing::info!(
            "conn {conn}: closed after {:?}, {requests} request(s)",
            started.elapsed()
        ),
        Ok(Some((requests, false))) => tracing::debug!(
            "conn {conn}: closed after {:?}, {requests} request(s)",
            started.elapsed()
        ),
        Ok(None) => {}
        Err(e) => tracing::info!("conn {conn}: dropped after {:?}: {e}", started.elapsed()),
    }
}

/// `Ok(None)` when the peer never got past the handshake; else the request count, and whether it was logged at info.
async fn serve_connection<S>(
    conn: u64,
    stream: S,
    peer: &str,
    server: Arc<Server>,
    clients: Clients,
    stop: Arc<Notify>,
) -> io::Result<Option<(u64, bool)>>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (rd, wr) = tokio::io::split(stream);
    let mut reader = FrameReader::new(rd);
    let mut writer = FrameWriter::new(wr);

    let features = match handshake(conn, &mut reader, &mut writer, &stop).await {
        Ok(Some(features)) => features,
        Ok(None) => return Ok(None),
        Err(e) => {
            tracing::debug!("conn {conn}: closed during the handshake: {e}");
            return Ok(None);
        }
    };
    tracing::debug!("conn {conn}: client connected ({peer})");

    let out = Outbound::new(features, features.link_credit);
    clients.register(conn, out.clone());
    streams::open_connection(&server, conn);
    let writer_task = tokio::spawn({
        let out = out.clone();
        async move {
            if let Err(e) = outbound::write(out, writer).await {
                tracing::debug!("conn {conn}: write failed: {e}");
            }
        }
    });
    let streams = StreamRegistry::default();
    let _ending = ConnectionGuard {
        out: out.clone(),
        writer: writer_task.abort_handle(),
        streams: streams.clone(),
    };

    let result = read_requests(conn, peer, &mut reader, &server, &out, &stop, &streams).await;
    streams::fail_abandoned_launches(&server, conn).await;
    let left = clients.unregister(conn);
    clients.send_viewers(&left);
    tell_unheard_asks(&server, &clients);
    server.runtime().terminals().forget_viewer(conn);
    // Read from who is left, not from `unregister`: a send may already have pruned this one.
    let _ = server.sync_worktree_watch().await;
    result.map(Some)
}

fn tell_unheard_asks(server: &Arc<Server>, clients: &Clients) {
    let gone = clients.gone_drivers();
    if gone.is_empty() {
        return;
    }
    let (server, clients) = (Arc::downgrade(server), clients.clone());
    tokio::spawn(async move {
        tokio::time::sleep(DRIVER_BACK).await;
        let Some(server) = server.upgrade() else {
            return;
        };
        for request in clients.take_unheard(&gone) {
            if server.runtime().agent_control().ask_open(&request).await {
                clients.send_event(RuntimeEvent::UiRequested { request });
            }
        }
    });
}

/// Ends a connection's writer and streams however its task ends, an abort at
/// shutdown included, so the socket closes and the client sees the disconnect.
struct ConnectionGuard {
    out: Outbound,
    writer: tokio::task::AbortHandle,
    streams: StreamRegistry,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.streams.abort_all();
        self.out.close();
        self.writer.abort();
    }
}

/// Once the peer's hello is accepted, the features it announced.
async fn handshake<R, W>(
    conn: u64,
    reader: &mut FrameReader<R>,
    writer: &mut FrameWriter<W>,
    stop: &Notify,
) -> io::Result<Option<Features>>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    writer
        .write_control(&Control::Hello {
            protocol_version: PROTOCOL_VERSION,
            build: BUILD.get().cloned(),
            version: Some(VERSION.to_string()),
            features: Features::ALL.names(),
            stream_window: Some(STREAM_WINDOW),
            os: Some(std::env::consts::OS.to_string()),
        })
        .await?;
    match reader.next_control().await? {
        Some(Control::Hello {
            protocol_version,
            features,
            ..
        }) => {
            let Err(error) = check_version(protocol_version) else {
                return Ok(Some(Features::parse(&features)));
            };
            tracing::warn!(
                "conn {conn}: refused a client speaking protocol {protocol_version}; \
                 this server speaks {PROTOCOL_VERSION}"
            );
            let refused = writer.write_control(&Control::Refused { error }).await;
            // A version mismatch normally ends the connection here. The one
            // exception (Phase 4 §5): a client strictly newer than us is
            // mid-upgrade and gets one more read, to ask us to step aside —
            // an equal-or-older client's `Shutdown` here is ignored, or two
            // mismatched clients could evict each other in a loop.
            if protocol_version > PROTOCOL_VERSION
                && let Ok(Some(Control::Shutdown)) = reader.next_control().await
            {
                tracing::warn!(
                    "conn {conn}: stepping aside for a newer client; every session and \
                         terminal on this server ends"
                );
                stop.notify_one();
            }
            refused.map(|()| None)
        }
        Some(other) => {
            tracing::warn!("conn {conn}: expected hello, got {}", label(&other));
            let error = WireError::protocol(format!("expected hello, got {}", label(&other)));
            writer.write_control(&Control::Refused { error }).await?;
            Ok(None)
        }
        None => Ok(None),
    }
}

/// A hook or statusLine face: one short connection per agent event, too many to log at info.
fn is_face_report(command: &str) -> bool {
    matches!(
        command,
        "report_agent_signal" | "report_agent_status" | "model_switch_pending"
    )
}

/// Returns how many requests the connection made, and whether it announced itself at info.
async fn read_requests<R: AsyncRead + Unpin>(
    conn: u64,
    peer: &str,
    reader: &mut FrameReader<R>,
    server: &Arc<Server>,
    tx: &Outbound,
    stop: &Arc<Notify>,
    streams: &StreamRegistry,
) -> io::Result<(u64, bool)> {
    let mut requests = 0u64;
    let mut loud = false;
    let mut announce = |command: &str| {
        if !loud && !is_face_report(command) {
            loud = true;
            tracing::info!("conn {conn}: client connected ({peer})");
        }
    };
    // Reports what it read to a client that windows its own writes, uploads included.
    let mut reports = tx
        .link_credit()
        .then(|| outbound::ReadReports::new(tx.clone(), reader.consumed()));
    let mut heartbeat = tx.heartbeat().then(|| outbound::Heartbeat::new(tx.clone()));
    // Never waits on the writer, so credit, cancels and `received` always land.
    loop {
        let Some(frame) = outbound::next_frame(reader, &mut reports, &mut heartbeat).await? else {
            break;
        };
        let line = match frame {
            Frame::Control(line) => line,
            Frame::Data(_) => {
                tracing::debug!(
                    "conn {conn}: data frame ignored: the data plane only carries stream events"
                );
                continue;
            }
        };
        let control = match parse_control(&line) {
            Ok(control) => control,
            // Answered rather than dropped: a client newer than this server
            // would otherwise lose every in-flight call and reconnect.
            // Never fatal: one unreadable frame must not end the sessions this
            // connection carries.
            Err(e) => {
                let reply = match reject_undecodable(&line, &e) {
                    Some((command, reply)) => {
                        tracing::warn!(
                            "conn {conn}: refused {command}: this build cannot decode it"
                        );
                        Some(reply)
                    }
                    None => {
                        tracing::warn!("conn {conn}: skipped an unreadable control frame: {e}");
                        match undecodable_id(&line) {
                            Some((kind, id)) if kind == "request" => Some(Control::Response {
                                id,
                                outcome: Outcome::Err(WireError::unreadable_request()),
                            }),
                            Some((kind, id)) if kind == "stream_request" => {
                                Some(Control::StreamResponse {
                                    id,
                                    outcome: Outcome::Err(WireError::unreadable_request()),
                                })
                            }
                            _ => None,
                        }
                    }
                };
                if let Some(reply) = reply {
                    let bytes = encode_control(&reply).expect("an error outcome always serializes");
                    tx.push_frame(bytes);
                }
                continue;
            }
        };
        match control {
            Control::Request { id, body } => {
                requests += 1;
                announce(body.command());
                // Before the read loop can see this connection close and fail the start.
                if let crate::rpc::Request::LaunchAndConverse { session_id } = &body {
                    streams::claim_pending_launch(server, session_id);
                }
                let server = server.clone();
                let tx = tx.clone();
                let stop = stop.clone();
                let knock = server.is_agent(conn) || is_face_report(body.command());
                tokio::spawn(async move {
                    let _slot = if body.takes_no_slot() {
                        None
                    } else {
                        tx.request_slot(body.answers_in_bulk()).await
                    };
                    let command = body.command();
                    let started = Instant::now();
                    // Its own task, so a panicking handler still gets an answer
                    // back to the caller instead of leaving it waiting.
                    let answering = server.clone();
                    let outcome: Outcome<_> =
                        // A task-local scope does not survive a further spawn, so it wraps the inner one.
                        match server.running().spawn(CONN.scope(conn, async move {
                            let _ticket = match body.passes_admission() {
                                true => None,
                                false => Some(answering.admission().enter(knock).await),
                            };
                            answering.answer(body).await
                        }))
                        .await
                        {
                            Ok(result) => result.into(),
                            Err(e) if e.is_panic() => {
                                tracing::error!("conn {conn}: {command} panicked: {e}");
                                Outcome::Err(crashed(command))
                            }
                            Err(_) => return,
                        };
                    log_outcome(conn, command, started.elapsed(), &outcome);
                    let stopping = matches!(
                        &outcome,
                        Outcome::Ok(Answer::Response(Response::ShutdownWhenIdle(true)))
                    );
                    let body = encode_answer(id, outcome).unwrap_or_else(|e| {
                        tracing::error!("{command}: result is not serializable: {e}");
                        let outcome = Outcome::Err(WireError::internal(format!(
                            "{command}: result is not serializable: {e}"
                        )));
                        encode_control(&Control::Response { id, outcome })
                            .expect("an error outcome always serializes")
                            .into()
                    });
                    if !tx.push_frame_written(body).await {
                        tracing::debug!("conn {conn}: {command} finished after the client left");
                    }
                    // After the answer is on the wire, so the client learns it before the hang-up.
                    if stopping {
                        tracing::info!("conn {conn}: no agent is in progress; stopping");
                        stop.notify_one();
                    }
                });
            }
            Control::StreamRequest { id, body } => {
                requests += 1;
                announce(body.command());
                let server = server.clone();
                let tx = tx.clone();
                let streams = streams.clone();
                let knock = server.is_agent(conn);
                tokio::spawn(async move {
                    // Held until the response is written; the stream runs on without it.
                    let _slot = tx.request_slot(false).await;
                    let command = body.command();
                    let started = Instant::now();
                    let preparing = server.clone();
                    let prepared = match server
                        .running()
                        .spawn(CONN.scope(conn, async move {
                            let _ticket = preparing.admission().enter(knock).await;
                            streams::prepare_stream(&preparing, body).await
                        }))
                        .await
                    {
                        Ok(prepared) => prepared,
                        Err(e) if e.is_panic() => {
                            tracing::error!("conn {conn}: {command} panicked: {e}");
                            Err(crashed(command))
                        }
                        Err(_) => return,
                    };
                    match prepared {
                        Ok((response, source)) => {
                            let stream_id = response.stream_id();
                            let spawned_terminal = match &response {
                                streams::StreamResponse::Terminal { terminal_id, .. }
                                    if matches!(
                                        command,
                                        "spawn_cli_terminal" | "spawn_shell_terminal"
                                    ) =>
                                {
                                    Some(terminal_id.clone())
                                }
                                _ => None,
                            };
                            tracing::debug!(
                                "conn {conn}: {command} opened stream {stream_id:?} in {:?}",
                                started.elapsed()
                            );
                            let bytes = encode_control(&Control::StreamResponse {
                                id,
                                outcome: Outcome::Ok(response),
                            })
                            .unwrap_or_else(|e| {
                                tracing::error!("stream response is not serializable: {e}");
                                encode_control(&Control::StreamResponse {
                                    id,
                                    outcome: Outcome::Err(WireError::internal(format!(
                                        "stream response is not serializable: {e}"
                                    ))),
                                })
                                .expect("an error outcome always serializes")
                            });
                            // Held before the client can see the id, so its cancel can't arrive first.
                            if let Some(stream_id) = stream_id {
                                streams.reserve(stream_id);
                            }
                            // The response must reach the wire before a byte of
                            // the stream it names does, or a fast source could
                            // race a data frame ahead of the id that explains it.
                            if !tx.push_frame_written(bytes).await {
                                if let Some(stream_id) = stream_id {
                                    streams.remove(stream_id);
                                }
                                // Nothing lists a workstream-less terminal, so no one else could close it.
                                if let Some(terminal_id) = spawned_terminal {
                                    let close =
                                        hyprlayer_core::runtime::terminals::CloseTerminalRequest {
                                            terminal_id,
                                        };
                                    if let Err(e) = server.runtime().terminals().close(close).await
                                    {
                                        tracing::warn!(
                                            "conn {conn}: closing an unclaimed {command}: {e}"
                                        );
                                    }
                                }
                                return;
                            }
                            if let (Some(stream_id), Some(source)) = (stream_id, source) {
                                let rows = source
                                    .rows_of()
                                    .map(|session| server.clients().stream_rows(conn, session));
                                streams::spawn_stream(
                                    server.runtime(),
                                    stream_id,
                                    source,
                                    tx,
                                    streams,
                                    rows,
                                );
                            }
                        }
                        Err(error) => {
                            log_failure(conn, command, &error, started.elapsed());
                            let bytes = encode_control(&Control::StreamResponse {
                                id,
                                outcome: Outcome::Err(error),
                            })
                            .expect("a WireError outcome always serializes");
                            tx.push_frame(bytes);
                        }
                    }
                });
            }
            Control::Cancel { stream_id } => {
                tracing::debug!("conn {conn}: cancelled stream {stream_id}");
                streams.abort(stream_id)
            }
            Control::Credit { stream_id, bytes } => streams.grant(stream_id, bytes),
            Control::Received { bytes, read_us } => {
                tx.received(bytes, read_us.map(Duration::from_micros))
            }
            Control::Shutdown if server.is_agent(conn) => {
                tracing::warn!("conn {conn}: refused an agent connection's shutdown");
            }
            Control::Shutdown => {
                tracing::info!("conn {conn}: asked the server to stop");
                stop.notify_one();
                return Ok((requests, loud));
            }
            other => tracing::warn!(
                "conn {conn}: unexpected {} frame from client",
                label(&other)
            ),
        }
    }
    Ok((requests, loud))
}

fn crashed(command: &str) -> WireError {
    WireError::internal(format!(
        "the server hit an internal error handling {command}; its log has the details"
    ))
}

fn log_outcome<T>(conn: u64, command: &str, elapsed: Duration, outcome: &Outcome<T>) {
    match outcome {
        Outcome::Err(error) => log_failure(conn, command, error, elapsed),
        Outcome::Ok(_) if elapsed >= SLOW_REQUEST => {
            tracing::info!("conn {conn}: {command} took {elapsed:?}")
        }
        Outcome::Ok(_) => tracing::trace!("conn {conn}: {command} in {elapsed:?}"),
    }
}

/// Command name, code and message only: arguments carry keys, keystrokes and
/// prompts.
fn log_failure(conn: u64, command: &str, error: &WireError, elapsed: Duration) {
    let Some(held) = REQUEST_FAILURES.admit(&format!("{command}:{}", error.code)) else {
        return;
    };
    let repeats = if held > 0 {
        format!(" ({held} more since the last report)")
    } else {
        String::new()
    };
    tracing::warn!(
        "conn {conn}: {command} failed after {elapsed:?}: {}: {}{repeats}",
        error.code,
        hyprlayer_core::redact::url_credentials(&error.message)
    );
}
