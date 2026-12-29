//! Finds or spawns the profile's `hyprlayer-server` and reconciles a version
//! skew after an app update (ADR-0009, plan Phase 4 §4-§5). The desktop never
//! opens a runtime itself; this is the only place it starts one.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use hyprlayer_core::CoreError;
use hyprlayer_core::models::goal::Goal;
use hyprlayer_core::models::{PtyAgent, PtyAgentState};
use hyprlayer_core::runtime::agent_control::AGENT_ENV;
use hyprlayer_core::{Session, SessionState};
use hyprlayer_proto::{PROTOCOL_VERSION, WireError, check_version};
use hyprlayer_server::logging::{self as server_logging, RepeatGate};
use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
use hyprlayer_server::{APP_IDENTIFIER, socket};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::task::JoinHandle;

use crate::autostart;
use crate::client::{self, ConnectError, RpcClient};
use crate::error::AppError;
use crate::hosts::{self, Host, Target};
use crate::kept_server::{self, SERVER_FILE};
use crate::provision;
use crate::server_version::{self, Fit, MIN_SERVER_VERSION, SERVER_VERSION};
use crate::ssh::{self, Ended, RemoteScript, Ssh, SshCommand};
use crate::swap_record::{self, SwapRecord};

const CONNECT_RETRIES: u32 = 10;
const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(100);
/// A server we just spawned gets far longer than a reconnect does: cold start
/// opens SQLite and runs migrations, which on a debug build or a large profile
/// takes many seconds. At 10 retries this timed out and the app died with a
/// dialog, leaving the started server orphaned and holding the profile lock,
/// so the next launch failed differently.
const SPAWN_LISTEN_RETRIES: u32 = 300;
const SPAWN_RETRIES: u32 = 5;
const SPAWN_RETRY_DELAY: Duration = Duration::from_secs(1);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// For a host that accepts the connection and then stalls; the handshake alone
/// allows 60s. `setup()` blocks on this, so it is how long a launch can hang.
/// Time spent waiting on the user to sign in does not count.
const REMOTE_CONNECT_DEADLINE: Duration = Duration::from_secs(15);

/// The reconnect loop retries every 30s forever; one report per window.
static CONNECT_FAILURES: RepeatGate = RepeatGate::new(Duration::from_secs(600));

const CANNOT_START: &str = "Hyprlayer cannot start";
const ALREADY_RUNNING: &str = "Hyprlayer is already running";

/// The remedy for a server this app cannot stop itself: the profile's service, if one starts
/// it, else the server's own `stop` against this profile's data dir. Task Scheduler's `/End`
/// ends only the launcher, so on Windows the server's `stop` follows it.
fn stop_the_server_remedy(app_data_dir: &Path) -> String {
    let stop = stop_server_command(app_data_dir);
    let steps = match autostart::stop_service_command(app_data_dir) {
        Some(service) if cfg!(windows) => format!("`{service}`, then `{stop}`"),
        Some(service) => format!("`{service}`"),
        None => format!("`{stop}`"),
    };
    format!("Stop the running Hyprlayer server ({steps}) and reopen the app.")
}

/// `hyprlayer-server stop` as this machine's shell runs it: the binary by its path, and the
/// data dir when it is not the server's default.
fn stop_server_command(app_data_dir: &Path) -> String {
    let bin = own_server().path.display().to_string();
    let default_dir = dirs::data_dir().map(|d| d.join(hyprlayer_server::APP_IDENTIFIER));
    let data =
        (default_dir.as_deref() != Some(app_data_dir)).then(|| app_data_dir.display().to_string());
    match (cfg!(windows), data) {
        (true, None) => format!("\"{bin}\" stop"),
        (true, Some(data)) => format!("set \"HYPRLAYER_APP_DATA_DIR={data}\" && \"{bin}\" stop"),
        (false, None) => format!("{} stop", autostart::sh_quote(&bin)),
        (false, Some(data)) => format!(
            "HYPRLAYER_APP_DATA_DIR={} {} stop",
            autostart::sh_quote(&data),
            autostart::sh_quote(&bin)
        ),
    }
}

/// For a server that took the connection and never answered. It still holds the profile's lock,
/// so no spawn gets past it: the person ends it through what started it.
async fn unresponsive_step(app_data_dir: &Path) -> String {
    let pid = client::server_pid(app_data_dir).await;
    let dir = app_data_dir.to_path_buf();
    let restart = tokio::task::spawn_blocking(move || {
        pid.and_then(|pid| autostart::restart_service_command(&dir, pid))
    })
    .await
    .ok()
    .flatten();
    match (restart, pid) {
        (Some(restart), _) => format!("Restart it with `{restart}`."),
        (None, Some(pid)) => format!("End it with `kill -9 {pid}`."),
        (None, None) if cfg!(windows) => "End hyprlayer-server.exe in Task Manager.".into(),
        (None, None) => format!(
            "End the hyprlayer-server process that serves `{}`.",
            app_data_dir.display()
        ),
    }
}

fn unresponsive(error: &ConnectError) -> bool {
    matches!(error, ConnectError::Io(e) if e.kind() == std::io::ErrorKind::TimedOut)
}

fn closed_during_handshake(error: &ConnectError) -> bool {
    match error {
        ConnectError::Protocol(detail) => detail == "closed before hello",
        ConnectError::Io(e) => matches!(
            e.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::ConnectionAborted
        ),
        ConnectError::Refused(_) => false,
    }
}

async fn connect_local(app_data_dir: &Path) -> Result<Arc<RpcClient>, ConnectError> {
    let mut attempt = 0;
    loop {
        match client::connect(app_data_dir).await {
            Err(e) if closed_during_handshake(&e) && attempt < CONNECT_RETRIES => {
                attempt += 1;
                tokio::time::sleep(CONNECT_RETRY_DELAY).await;
            }
            outcome => return outcome,
        }
    }
}

fn step_aside_failed(app_data_dir: &Path) -> Outcome {
    blocked_on_running_server(
        "The running Hyprlayer server wouldn't step aside for this app.",
        app_data_dir,
    )
}

fn server_did_not_stop(app_data_dir: &Path) -> Outcome {
    blocked_on_running_server(
        "The running Hyprlayer server agreed to stop but is still running.",
        app_data_dir,
    )
}

fn blocked_on_running_server(message: &str, app_data_dir: &Path) -> Outcome {
    Outcome::Blocked {
        title: CANNOT_START.to_string(),
        error: AppError::server_unavailable_with(message, stop_the_server_remedy(app_data_dir)),
    }
}

/// For a server that accepted the handshake and then dropped the first
/// request: same protocol version, different build.
pub fn incompatible_server_error(app_data_dir: &Path) -> AppError {
    let remedy = if cfg!(debug_assertions) {
        format!(
            "Rebuild it with `cargo build -p hyprlayer-server`, stop it with `{}`, and reopen the app.",
            stop_server_command(app_data_dir)
        )
    } else {
        stop_the_server_remedy(app_data_dir)
    };
    AppError::server_unavailable_with(
        "The Hyprlayer server on this machine is a build this app can't use.",
        remedy,
    )
}

pub enum Outcome {
    /// `outdated`: the server is not the one this app ships, so a restart
    /// would replace it. Optional while it meets `MIN_SERVER_VERSION`.
    Connected {
        client: Arc<RpcClient>,
        outdated: bool,
    },
    /// Nothing left to retry. `setup()` opens the window anyway (plan Phase 1
    /// §5): `error` is what `AppState::failed` stores and `connection_status` reports.
    Blocked { title: String, error: AppError },
}

impl Outcome {
    fn connected(client: Arc<RpcClient>) -> Self {
        Self::Connected {
            client,
            outdated: false,
        }
    }

    /// The local-server path: every existing call site's message text moves
    /// into `AppError::server_unavailable` unchanged.
    fn blocked(title: &str, detail: impl Into<String>) -> Self {
        Self::Blocked {
            title: title.to_string(),
            error: AppError::server_unavailable(detail),
        }
    }

    /// The one `Blocked` arm that is not a connect failure: another
    /// Hyprlayer already holds this profile's lock. Built from
    /// `CoreError::RuntimeInUse`, not `server_unavailable`, so the recovery
    /// screen gets its code and remedy.
    fn already_running(app_data_dir: &Path) -> Self {
        Self::Blocked {
            title: ALREADY_RUNNING.to_string(),
            error: AppError::from(CoreError::RuntimeInUse {
                path: app_data_dir.to_path_buf(),
            }),
        }
    }
}

pub async fn connect(
    target: &Target,
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
    ssh: &Ssh,
) -> Outcome {
    let started = Instant::now();
    let outcome = match target {
        Target::Own => connect_own(app_config_dir, app_data_dir, app_log_dir).await,
        Target::LocalProfile(dir) => connect_local_profile(dir, &target.name()).await,
        Target::Remote(host) => {
            // Dropping the attempt kills its ssh children (`kill_on_drop`).
            // A dead link's shared connection ends itself (`ServerAliveInterval`);
            // closing it here would also end a healthy one that a slow start timed out.
            ssh.within(
                REMOTE_CONNECT_DEADLINE,
                connect_remote(host, app_data_dir, ssh),
            )
            .await
            .unwrap_or_else(|| Outcome::Blocked {
                title: CANNOT_START.to_string(),
                error: AppError::remote_unreachable(
                    &host.label,
                    format!(
                        "it did not respond within {}s.",
                        REMOTE_CONNECT_DEADLINE.as_secs()
                    ),
                ),
            })
        }
    };
    log_outcome(target, started.elapsed(), &outcome);
    outcome
}

async fn connect_own(app_config_dir: &Path, app_data_dir: &Path, app_log_dir: &Path) -> Outcome {
    let own = own_server();
    let client = match connect_or_spawn(app_config_dir, app_data_dir, app_log_dir).await {
        Outcome::Connected { client, .. } => client,
        blocked => return blocked,
    };
    let expected = provision::sha256_file(own.path.clone()).await;
    let too_old = server_version::fit(client.server_semver()) == Fit::TooOld;
    let other_build = replaces_own_build(
        client.server_semver(),
        &own.version,
        client.server_build(),
        expected.as_deref(),
    );
    let failed = own_update_failed(&own, SwapRecord::read(app_data_dir).as_ref());
    let why = match replacement(too_old, other_build, failed) {
        Replacement::Keep => {
            keep_own_server(&client, &own, expected.as_deref(), app_data_dir).await;
            let fit = server_version::exact_fit_against(client.server_semver(), &own.version);
            let outdated = is_outdated(fit, &client, expected.as_deref());
            return Outcome::Connected { client, outdated };
        }
        Replacement::Refuse => return own_update_failed_outcome(&own),
        Replacement::Replace if too_old => format!("this app needs {MIN_SERVER_VERSION}"),
        Replacement::Replace => format!("this app starts {}", own.version),
    };
    let running = server_version::describe(client.server_semver());
    log::warn!("replacing the running server {running}: {why}");
    match replace_own_server(client, app_config_dir, app_data_dir, app_log_dir).await {
        Outcome::Connected { client, .. } if client.server_build() == expected.as_deref() => {
            keep_own_server(&client, &own, expected.as_deref(), app_data_dir).await;
            Outcome::connected(client)
        }
        // Rolled back to the server it replaced.
        Outcome::Connected { client, .. }
            if server_version::fit(client.server_semver()) == Fit::TooOld =>
        {
            own_update_failed_outcome(&own)
        }
        Outcome::Connected { client, .. } => Outcome::Connected {
            client,
            outdated: true,
        },
        blocked => blocked,
    }
}

fn log_outcome(target: &Target, elapsed: Duration, outcome: &Outcome) {
    match outcome {
        Outcome::Connected { client, outdated } => log::info!(
            "connected to {} in {elapsed:?}: server {}, protocol {}, build {}{}",
            target.name(),
            server_version::describe(client.server_semver()),
            client.server_version(),
            client
                .server_build()
                .map_or("unknown", |build| &build[..build.len().min(12)]),
            if *outdated {
                ", not the server this app ships"
            } else {
                ""
            }
        ),
        Outcome::Blocked { title, error } => {
            let key = format!("{}:{}", error.code, error.message);
            let Some(held) = CONNECT_FAILURES.admit(&key) else {
                return;
            };
            let repeats = if held > 0 {
                format!(" ({held} more attempts failed the same way)")
            } else {
                String::new()
            };
            log::error!(
                "could not connect to {} ({title}): {}: {}{repeats}",
                target.name(),
                error.code,
                hyprlayer_core::redact::url_credentials(&error.message)
            );
        }
    }
}

/// Decided by version, so an app release that leaves the server alone asks
/// for no restart. Bytes are compared only in debug builds, where `cargo
/// build` changes the server without changing its version.
fn is_outdated(fit: Fit, client: &RpcClient, expected_build: Option<&str>) -> bool {
    match fit {
        Fit::TooOld | Fit::Older | Fit::OtherBuild => true,
        Fit::Current => {
            cfg!(debug_assertions)
                && expected_build.is_some_and(|expected| client.server_build() != Some(expected))
        }
    }
}

/// A dev install's own server from another build is replaced, not merely
/// flagged. `sibling` is the hash of the binary a replacement would start: when
/// that is what already runs, an older app still open would only restart it.
fn replaces_own_build(
    reported: Option<&str>,
    shipped: &str,
    running: Option<&str>,
    sibling: Option<&str>,
) -> bool {
    let dev = reported.is_some_and(|r| r.contains('+')) || shipped.contains('+');
    let other = match server_version::exact_fit_against(reported, shipped) {
        Fit::OtherBuild => true,
        Fit::Older => dev,
        Fit::TooOld | Fit::Current => false,
    };
    other && sibling.is_some_and(|sibling| running != Some(sibling))
}

async fn connect_local_profile(data_dir: &Path, name: &str) -> Outcome {
    let mut error = match connect_local(data_dir).await {
        Ok(client) if server_version::fit(client.server_semver()) == Fit::TooOld => {
            AppError::server_unavailable(format!(
                "The Hyprlayer server for {name} is version {}; this app needs {MIN_SERVER_VERSION} or newer.",
                server_version::describe(client.server_semver())
            ))
        }
        // Not flagged outdated: this app does not restart another profile's server.
        Ok(client) => return Outcome::connected(client),
        Err(ConnectError::Refused(e)) => AppError::from(e),
        Err(e) if unresponsive(&e) => AppError::server_unavailable_with(
            "That profile's Hyprlayer server isn't responding.",
            format!(
                "{} Or choose Use this machine.",
                unresponsive_step(data_dir).await
            ),
        ),
        Err(ConnectError::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            AppError::server_unavailable_with(
                "That profile's Hyprlayer server isn't running.",
                format!(
                    "This app doesn't start another profile's server. Open the Hyprlayer that \
                     uses `{}`, or choose Use this machine.",
                    data_dir.display()
                ),
            )
        }
        Err(e) => AppError::server_unavailable(format!(
            "Could not reach the Hyprlayer server for {name}: {e}"
        )),
    };
    if error.remedy.is_none() {
        error.remedy = Some(
            "This app does not start or replace another profile's server. Start it where it came \
             from, or choose Use this machine."
                .into(),
        );
    }
    Outcome::Blocked {
        title: CANNOT_START.to_string(),
        error,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServer {
    pub data_dir: String,
    pub name: String,
    pub server_version: u32,
    /// Set when this app cannot talk to it.
    pub error: Option<AppError>,
}

/// Other profiles' servers listening on this machine. Only siblings named for
/// `APP_IDENTIFIER` are tried: macOS prompts before a process looks inside
/// some other apps' data directories.
pub async fn list_local_servers(app_data_dir: &Path) -> Vec<LocalServer> {
    let Some(entries) = app_data_dir
        .parent()
        .and_then(|root| std::fs::read_dir(root).ok())
    else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| {
            let in_family = dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| {
                    name == APP_IDENTIFIER
                        || name
                            .strip_prefix(APP_IDENTIFIER)
                            .is_some_and(|rest| rest.starts_with('.'))
                });
            in_family && dir != app_data_dir
        })
        .collect();
    let mut probes = tokio::task::JoinSet::new();
    for dir in dirs {
        probes.spawn(async move {
            let version =
                tokio::time::timeout(PROBE_TIMEOUT, peer_version(&socket::socket_path(&dir)))
                    .await
                    .ok()??;
            Some(LocalServer {
                data_dir: dir.display().to_string(),
                name: hosts::server_name(&dir),
                server_version: version,
                error: check_version(version).err().map(AppError::from),
            })
        });
    }
    let mut found = Vec::new();
    while let Some(res) = probes.join_next().await {
        if let Ok(Some(server)) = res {
            found.push(server);
        }
    }
    found.sort_by(|a, b| a.data_dir.cmp(&b.data_dir));
    found
}

/// Raw frames rather than `RpcClient`, whose reader task keeps the socket open
/// after the client is dropped — a probe would leave an idle connection behind
/// on every server it looked at.
async fn peer_version(socket_path: &Path) -> Option<u32> {
    let (rd, wr) = tokio::io::split(socket::connect(socket_path).await.ok()?);
    FrameWriter::new(wr)
        .write_control(&Control::Hello {
            protocol_version: PROTOCOL_VERSION,
            build: None,
            version: None,
            features: Vec::new(),
            stream_window: None,
            os: None,
        })
        .await
        .ok()?;
    match FrameReader::new(rd).next_control().await {
        Ok(Some(Control::Hello {
            protocol_version, ..
        })) => Some(protocol_version),
        _ => None,
    }
}

pub async fn connect_or_spawn(
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
) -> Outcome {
    match connect_local(app_data_dir).await {
        Ok(client) => return Outcome::connected(client),
        Err(ConnectError::Refused(e)) if e.code == "protocol_version_mismatch" => {
            return if e.remedy.is_some() {
                // We are older than the running server — no self-upgrade path.
                Outcome::blocked(CANNOT_START, detail_for(&AppError::from(e)))
            } else {
                // We are newer: this is the normal path for every release
                // after Phase 4. Evict the old server, then start our own.
                let own = own_server();
                if own_update_failed(&own, SwapRecord::read(app_data_dir).as_ref()) {
                    return own_update_failed_outcome(&own);
                }
                log::warn!("replacing the running server: {}", e.message);
                evict_and_respawn(app_config_dir, app_data_dir, app_log_dir).await
            };
        }
        Err(ConnectError::Refused(e)) => {
            return Outcome::blocked(CANNOT_START, detail_for(&AppError::from(e)));
        }
        Err(e) if unresponsive(&e) => {
            return Outcome::Blocked {
                title: CANNOT_START.to_string(),
                error: AppError::server_unavailable_with(
                    "The Hyprlayer server on this machine isn't responding.",
                    format!(
                        "{} Hyprlayer reconnects on its own.",
                        unresponsive_step(app_data_dir).await
                    ),
                ),
            };
        }
        // ENOENT / ECONNREFUSED — no server listening. Fall through to spawn.
        // Any other IO error (permissions, a non-server listener already on
        // the path) is not something spawning again can fix.
        Err(ConnectError::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            log::info!("no server is listening ({e}); starting one");
        }
        Err(e) => {
            return Outcome::blocked(
                CANNOT_START,
                format!("Could not connect to the Hyprlayer server: {e}"),
            );
        }
    }

    spawn_and_connect(app_config_dir, app_data_dir, app_log_dir).await
}

/// Reaches a remote host through `ssh <destination> <version-keyed path> relay`,
/// joining the child's stdio as the connection (ADR-0009, plan Phase 5 §1,
/// Phase 7 §3). A failure here must never fall back to the local server — that
/// would silently connect the app to the wrong profile's data, "the single
/// most damaging mistake available in this plan" (plan, Migration Notes).
pub async fn connect_remote(host: &Host, app_data_dir: &Path, ssh: &Ssh) -> Outcome {
    match ssh_relay_connect(host, app_data_dir, false, ssh).await {
        Ok((client, relay, expected)) => {
            // The relay attaches to whatever daemon is already running there.
            let fit = server_version::exact_fit(client.server_semver());
            let outdated = is_outdated(fit, &client, expected.as_deref());
            // The relay must live as long as the connection does. It is
            // killed on drop, unlike the local server's deliberate orphan —
            // killing this SSH connection only ends the relay (plan §1), not
            // the persistent daemon on the far end.
            tokio::spawn(relay.watch(host_name(host)));
            Outcome::Connected { client, outdated }
        }
        Err(error) => Outcome::Blocked {
            title: CANNOT_START.to_string(),
            error,
        },
    }
}

/// The `ssh … relay` child and what it has written to stderr, which is where
/// both ssh and the remote relay say why a connection ended.
struct Relay {
    pid: Option<RelayPid>,
    child: Child,
    stderr: Arc<Mutex<String>>,
    drained: JoinHandle<()>,
}

static RELAY_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn relay_pids() -> std::sync::MutexGuard<'static, Vec<u32>> {
    RELAY_PIDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A live relay's pid, listed for `stop_relays` until the child is reaped or dropped.
struct RelayPid(u32);

impl RelayPid {
    fn new(pid: u32) -> Self {
        relay_pids().push(pid);
        Self(pid)
    }
}

impl Drop for RelayPid {
    fn drop(&mut self) {
        relay_pids().retain(|&p| p != self.0);
    }
}

/// Ends the ssh relays this client holds. A caller that exits without running destructors
/// (GPUI's `cx.quit()`) leaves them to `kill_on_drop`, which never fires. The local server is
/// not here: it is a deliberate orphan shared with other clients (ADR-0009).
pub fn stop_relays() {
    for pid in relay_pids().drain(..) {
        #[cfg(unix)]
        let _ = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status();
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status();
    }
}

impl Relay {
    async fn watch(mut self, host: String) {
        let status = self.child.wait().await;
        self.pid = None;
        let _ = tokio::time::timeout(DRAIN_TIMEOUT, self.drained).await;
        let said = self
            .stderr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let status = match status {
            Ok(status) => status.to_string(),
            Err(e) => format!("unknown status: {e}"),
        };
        log::warn!(
            "the ssh relay to {host} exited ({status}): {}",
            hyprlayer_core::redact::tail(said.trim(), 2000)
        );
    }
}

fn host_name(host: &Host) -> String {
    Target::Remote(host.clone()).name()
}

/// Spawns the relay at the version-keyed path this client installed
/// (`provision::relay_command`) and performs the RPC handshake. The caller
/// owns the returned child's lifetime — `connect_remote` detaches it to live
/// as long as the connection; `probe_remote` kills it the moment the probe is
/// done, since nothing here should outlive a test press.
/// `allow_too_old` keeps a server below `MIN_SERVER_VERSION`, for reading what runs on it.
async fn ssh_relay_connect(
    host: &Host,
    app_data_dir: &Path,
    allow_too_old: bool,
    ssh: &Ssh,
) -> Result<(Arc<RpcClient>, Relay, Option<String>), AppError> {
    // Never relay a binary this client has not confirmed is its own: the
    // version in the path cannot tell an unreleased build from the release it
    // descends from, and a stale one is only caught by the handshake, after
    // connecting (plan Phase 7 §3.2).
    let provision::Inspection {
        provisioning,
        host_sha,
        swap,
    } = provision::inspect(host, app_data_dir, ssh).await?;
    let Some(own) = provisioning.usable_version.clone() else {
        let key = format!("{}:{:?}", host.destination, provisioning.state);
        if CONNECT_FAILURES.admit(&key).is_some() {
            log::warn!(
                "{} has no usable hyprlayer-server {}: {:?}; installed: [{}]",
                host_name(host),
                provisioning.version,
                provisioning.state,
                provisioning.installed_versions.join(", ")
            );
        }
        return Err(AppError::remote_cli_missing(&host.label));
    };
    // A relay that finds no server starts its own binary, so this is the update's choice.
    let installed = |v: &str| provisioning.installed_versions.iter().any(|i| i == v);
    let version = swap_record::start(&own, swap.as_ref(), installed);
    let host_sha_for = |v: &str| host_sha.clone().filter(|_| v == SERVER_VERSION);

    let first_error = match relay_once(host, &version, allow_too_old, ssh).await {
        RelayOutcome::Connected { client, relay } => {
            return Ok((client, relay, host_sha_for(&version)));
        }
        RelayOutcome::Answered(error)
        | RelayOutcome::Failed {
            error,
            did_not_start: false,
        } => return Err(error),
        RelayOutcome::Failed {
            error,
            did_not_start: true,
        } => error,
    };

    let Some(fallback) = plan_remote_fallback(
        host,
        &own,
        &version,
        swap.as_ref(),
        &provisioning.installed_versions,
        ssh,
    )
    .await
    else {
        return Err(first_error);
    };
    log::warn!(
        "server {version} on {} did not serve; trying {} in its place",
        host_name(host),
        fallback.version
    );
    match relay_once(host, &fallback.version, allow_too_old, ssh).await {
        RelayOutcome::Connected { client, relay } => {
            Ok((client, relay, host_sha_for(&fallback.version)))
        }
        RelayOutcome::Answered(error) => Err(error),
        RelayOutcome::Failed { error, .. } => {
            if let Some((written, revert_to)) = fallback.synthesized {
                provision::revert_failed_fallback(host, &written, revert_to.as_ref(), ssh).await;
            }
            Err(error)
        }
    }
}

struct RemoteFallback {
    version: String,
    synthesized: Option<(SwapRecord, Option<SwapRecord>)>,
}

fn remote_fallback_candidate(version: &str, installed: &[String]) -> Option<String> {
    provision::shell_safe(version)
        .then(|| {
            server_version::newest_older_usable(
                version,
                installed
                    .iter()
                    .map(String::as_str)
                    .filter(|v| provision::shell_safe(v)),
            )
        })
        .flatten()
        .map(str::to_string)
}

async fn synthesize_remote_fallback(
    host: &Host,
    version: &str,
    installed: &[String],
    expected: Option<&SwapRecord>,
    revert_to: Option<SwapRecord>,
    ssh: &Ssh,
) -> Option<RemoteFallback> {
    let next = remote_fallback_candidate(version, installed)?;
    let written = SwapRecord {
        target: version.to_string(),
        replaced: Some(next.clone()),
        path: None,
        failed: true,
    };
    provision::record_failed_fallback(host, &written, expected, ssh)
        .await
        .then_some(RemoteFallback {
            version: next,
            synthesized: Some((written, revert_to)),
        })
}

async fn mark_remote_record_failed(
    host: &Host,
    own: &str,
    version: &str,
    record: &SwapRecord,
    installed: &[String],
    ssh: &Ssh,
) -> Option<RemoteFallback> {
    let marked = SwapRecord {
        failed: true,
        ..record.clone()
    };
    let next = swap_record::start(own, Some(&marked), |v| installed.iter().any(|i| i == v));
    if next != version {
        provision::mark_failed(host, version, ssh).await;
        return Some(RemoteFallback {
            version: next,
            synthesized: None,
        });
    }
    let synthesized = match version == own {
        true => {
            synthesize_remote_fallback(host, version, installed, Some(record), Some(marked), ssh)
                .await
        }
        false => None,
    };
    if synthesized.is_none() && !record.failed {
        provision::mark_failed(host, version, ssh).await;
    }
    synthesized
}

async fn plan_remote_fallback(
    host: &Host,
    own: &str,
    version: &str,
    swap: Option<&SwapRecord>,
    installed: &[String],
    ssh: &Ssh,
) -> Option<RemoteFallback> {
    match swap {
        Some(record) if record.target == version => {
            mark_remote_record_failed(host, own, version, record, installed, ssh).await
        }
        previous if version == own && !previous.is_some_and(|r| r.failed) => {
            synthesize_remote_fallback(host, version, installed, previous, previous.cloned(), ssh)
                .await
        }
        _ => None,
    }
}

enum RelayOutcome {
    Connected {
        client: Arc<RpcClient>,
        relay: Relay,
    },
    Answered(AppError),
    Failed {
        error: AppError,
        did_not_start: bool,
    },
}

async fn relay_once(host: &Host, version: &str, allow_too_old: bool, ssh: &Ssh) -> RelayOutcome {
    let SshCommand {
        mut cmd,
        mut sign_in,
        batch,
    } = ssh
        .command(host, &RemoteScript::sh(&provision::relay_command(version)))
        .await;
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return RelayOutcome::Failed {
                error: AppError::remote_unreachable(
                    &host.label,
                    format!("Could not run ssh to reach {}: {e}", host.label),
                ),
                did_not_start: false,
            };
        }
    };
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let (tail, drained) = drain_stderr(stderr);

    let joined = tokio::io::join(stdout, stdin);
    let handshake = match ssh::unless_cancelled(&mut sign_in, RpcClient::connect(joined)).await {
        Ok(handshake) => handshake,
        Err(ended) => {
            let _ = child.start_kill();
            return RelayOutcome::Failed {
                error: sign_in_ended(host, ended),
                did_not_start: false,
            };
        }
    };
    match handshake {
        Ok(client)
            if !allow_too_old && server_version::fit(client.server_semver()) == Fit::TooOld =>
        {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, drained).await;
            RelayOutcome::Answered(AppError::remote_server_outdated(
                &host.label,
                &server_version::describe(client.server_semver()),
                MIN_SERVER_VERSION,
            ))
        }
        Ok(client) => RelayOutcome::Connected {
            client,
            relay: Relay {
                pid: child.id().map(RelayPid::new),
                child,
                stderr: tail,
                drained,
            },
        },
        Err(ConnectError::Refused(e)) => {
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, drained).await;
            let _ = child.kill().await;
            let mut error = AppError::from(e);
            if error.code == "protocol_version_mismatch" && error.remedy.is_none() {
                error.remedy = Some(format!("Update hyprlayer-server on {}.", host.label));
            }
            RelayOutcome::Answered(error)
        }
        Err(ConnectError::Protocol(detail)) if detail != "closed before hello" => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, drained).await;
            let seen = tail.lock().unwrap_or_else(PoisonError::into_inner).clone();
            log::warn!(
                "the handshake with {} over ssh failed: {detail}; ssh said: {}",
                host_name(host),
                seen.trim()
            );
            RelayOutcome::Failed {
                error: AppError::remote_command_failed(
                    &host.label,
                    format!(
                        "{detail}. Anything the host's shell startup files print to stdout \
                         breaks the connection."
                    ),
                ),
                did_not_start: false,
            }
        }
        Err(e) => {
            let _ = tokio::time::timeout(DRAIN_TIMEOUT, drained).await;
            let seen = tail.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let _ = child.start_kill();
            let exit_code = child.wait().await.ok().and_then(|status| status.code());
            log::warn!(
                "the handshake with {} over ssh failed ({e}), ssh exit {exit_code:?}: {}",
                host_name(host),
                seen.trim()
            );
            let did_not_start = remote_did_not_start(exit_code, &seen);
            RelayOutcome::Failed {
                error: classify(host, RemoteCall::Server, exit_code, &seen, batch),
                did_not_start,
            }
        }
    }
}

fn remote_did_not_start(exit_code: Option<i32>, seen: &str) -> bool {
    matches!(exit_code, Some(126 | 127))
        || (seen.contains(hyprlayer_server::RELAY_FAILED)
            && !seen.contains("runtime_in_use")
            && (seen.contains(hyprlayer_server::RELAY_EXITED)
                || seen.contains(hyprlayer_server::RELAY_SPAWN_FAILED)))
}

fn sign_in_ended(host: &Host, ended: Ended) -> AppError {
    AppError::remote_sign_in_cancelled(&host.label, ended == Ended::TimedOut)
}

/// A run that could not ask turns a login it could not finish into a request
/// to sign in; "too many authentication failures" is not one a prompt fixes.
fn classify(
    host: &Host,
    call: RemoteCall,
    exit_code: Option<i32>,
    stderr: &str,
    batch: bool,
) -> AppError {
    let error = classify_ssh_failure(host, call, exit_code, stderr);
    if batch
        && error.code == "remote_auth_failed"
        && !stderr.contains("Too many authentication failures")
    {
        return AppError::remote_sign_in_required(&host.label);
    }
    error
}

/// What was on the far end of the pipe. ssh reports its own failures as 255 and
/// otherwise hands back the remote command's status, so the same stderr means
/// opposite things either side of that line: `Permission denied` from ssh is a
/// credential, from a script we wrote it is a file mode.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoteCall {
    /// The server binary. A shell that cannot find it is the one failure
    /// provisioning can answer.
    Server,
    /// A script this client wrote; its stderr is that script's, never ssh's.
    Script,
}

/// A parse of another program's prose: `ssh`'s own stderr, in English, is the
/// only signal available for *why* it failed. The fallback arm keeps the raw
/// stderr, never a silent `internal` (plan Phase 1 §1).
fn classify_ssh_failure(
    host: &Host,
    call: RemoteCall,
    exit_code: Option<i32>,
    stderr: &str,
) -> AppError {
    let seen = stderr.trim();
    // 255, or no status at all, is ssh failing to deliver the command; only
    // then is the stderr ssh's own to read.
    if exit_code == Some(255) || exit_code.is_none() {
        // Never offered for trust: ssh refuses it outright, and so does this app.
        if let Some((key_host, known_hosts)) = changed_host_key(seen) {
            return AppError::remote_host_key_changed(
                &host.label,
                &key_host,
                known_hosts.as_deref(),
            );
        }
        // "Too many authentication failures" is what an agent holding several
        // keys hits before it ever reaches "Permission denied".
        if seen.contains("Permission denied")
            || seen.contains("Host key verification failed")
            || seen.contains("Too many authentication failures")
        {
            return AppError::remote_auth_failed(&host.label, seen);
        }
        let detail = if seen.is_empty() {
            "ssh closed the connection with no output.".to_string()
        } else {
            seen.to_string()
        };
        return AppError::remote_unreachable(&host.label, detail);
    }
    // The command ran. Only when it *was* the server does a missing path mean
    // the server is missing — a script hitting one is just a broken script,
    // and reporting that as `remote_cli_missing` would offer to install a
    // server that is already there.
    if call == RemoteCall::Server
        && !seen.contains(hyprlayer_server::RELAY_FAILED)
        && (exit_code == Some(127)
            || seen.contains("command not found")
            || seen.contains("No such file or directory"))
    {
        return AppError::remote_cli_missing(&host.label);
    }
    let detail = if seen.is_empty() {
        match exit_code {
            Some(code) => format!("it exited {code} with no output."),
            None => "it exited with no output.".to_string(),
        }
    } else {
        seen.to_string()
    };
    AppError::remote_command_failed(&host.label, detail)
}

/// `ssh` names the host the way `known_hosts` does: `[127.0.0.1]:2222`, or
/// `buildbox.local` once an alias resolves. OpenSSH 10 drops the key type that
/// older releases put first.
fn changed_host_key(stderr: &str) -> Option<(String, Option<String>)> {
    let line = stderr
        .lines()
        .find(|l| l.contains("has changed and you have requested strict checking"))?;
    let key_host = line
        .split_once("key for ")
        .and_then(|(_, rest)| rest.split_once(" has changed"))
        .map(|(host, _)| host.trim().to_string())?;
    // "Offending ED25519 key in /home/me/.ssh/known_hosts:12"
    let known_hosts = stderr.lines().find_map(|l| {
        let (_, file) = l.strip_prefix("Offending ")?.split_once(" key in ")?;
        file.trim()
            .rsplit_once(':')
            .map(|(path, _)| path.to_string())
    });
    Some((key_host, known_hosts))
}

/// Runs a short script on the host and returns its stdout. Separate from
/// `ssh_relay_connect`, which goes straight into relay mode and so cannot
/// carry a second command (plan Phase 7 §2).
pub(crate) async fn ssh_capture(
    host: &Host,
    script: &RemoteScript,
    ssh: &Ssh,
) -> Result<String, AppError> {
    let output = ssh_run(host, script, Stdio::null(), ssh).await?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Streams a local file into a script's stdin on the host — the push half of
/// an install. `ssh` rather than `scp` so the transfer and the rename stay two
/// round trips: an interrupted push cannot reach the rename (plan Phase 7 §3).
pub(crate) async fn ssh_send_file(
    host: &Host,
    script: &RemoteScript,
    file: &Path,
    ssh: &Ssh,
) -> Result<(), AppError> {
    let handle = std::fs::File::open(file)
        .map_err(|e| AppError::internal(format!("could not read {}: {e}", file.display())))?;
    ssh_run(host, script, Stdio::from(handle), ssh)
        .await
        .map(|_| ())
}

async fn ssh_run(
    host: &Host,
    script: &RemoteScript,
    stdin: Stdio,
    ssh: &Ssh,
) -> Result<Vec<u8>, AppError> {
    let SshCommand {
        mut cmd,
        mut sign_in,
        batch,
    } = ssh.command(host, script).await;
    let child = cmd
        .kill_on_drop(true)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            AppError::remote_unreachable(
                &host.label,
                format!("Could not run ssh to reach {}: {e}", host.label),
            )
        })?;
    let output = ssh::unless_cancelled(&mut sign_in, child.wait_with_output())
        .await
        .map_err(|ended| sign_in_ended(host, ended))?
        .map_err(|e| {
            AppError::remote_unreachable(
                &host.label,
                format!("Could not run ssh to reach {}: {e}", host.label),
            )
        })?;
    if !output.status.success() {
        return Err(classify(
            host,
            RemoteCall::Script,
            output.status.code(),
            &String::from_utf8_lossy(&output.stderr),
            batch,
        ));
    }
    Ok(output.stdout)
}

/// `uname -sm` onto one of ADR-0008's supported triples (plan Phase 7 §2).
/// `Darwin x86_64` is deliberately unsupported — no build target covers it.
pub(crate) fn triple_for_uname(host: &Host, uname: &str) -> Result<&'static str, AppError> {
    match uname.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["Linux", "x86_64"] => Ok("x86_64-unknown-linux-gnu"),
        ["Darwin", "arm64"] => Ok("aarch64-apple-darwin"),
        _ => Err(AppError::remote_platform_unsupported(
            &host.label,
            uname.trim(),
        )),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostProbe {
    pub ok: bool,
    pub server_version: Option<u32>,
    /// The server's release version; `None` from a server up to 0.8.2.
    pub server_release: Option<String>,
    pub error: Option<AppError>,
}

/// A one-shot connection test (plan Phase 1 §3, `test_host_connection`). It
/// cannot reuse `connect_remote`: that function deliberately detaches the ssh
/// child to live as long as the connection, which would leak one relay per
/// test press. This shares the same handshake through `ssh_relay_connect` but
/// keeps the child, so it can drop the client and kill the child
/// unconditionally on both the success and the failure path — the failure
/// path already kills it inside `ssh_relay_connect`.
pub async fn probe_remote(host: &Host, app_data_dir: &Path, ssh: &Ssh) -> HostProbe {
    match ssh_relay_connect(host, app_data_dir, false, ssh).await {
        Ok((client, mut relay, _)) => {
            let server_version = client.server_version();
            let server_release = client.server_semver().map(str::to_string);
            drop(client);
            let _ = relay.child.kill().await;
            HostProbe {
                ok: true,
                server_version: Some(server_version),
                server_release,
                error: None,
            }
        }
        Err(error) => HostProbe {
            ok: false,
            server_version: None,
            server_release: None,
            error: Some(error),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostActivity {
    pub server_release: Option<String>,
    pub sessions: Vec<Session>,
    pub running_scripts: Vec<String>,
    pub pty_agents: Vec<PtyAgent>,
    pub goals: Vec<Goal>,
}

/// What runs on a host whose server this app refuses, so the frontend can
/// update it unattended once it is idle. Closes the relay like `probe_remote`.
pub async fn outdated_host_activity(
    host: &Host,
    app_data_dir: &Path,
    ssh: &Ssh,
) -> Result<HostActivity, AppError> {
    let read = async {
        let (client, mut relay, _) = ssh_relay_connect(host, app_data_dir, true, ssh).await?;
        let server_release = client.server_semver().map(str::to_string);
        // A server too old to list any of these fails the whole read, so it is never updated unasked.
        let read = tokio::try_join!(
            client.list_active_sessions(),
            client.list_running_scripts(),
            client.list_pty_agents(None),
            client.list_goals(None, true),
        );
        drop(client);
        let _ = relay.child.kill().await;
        let (active, running_scripts, pty_agents, goals) = read.map_err(AppError::from)?;
        let guess_working = !reports_working(server_release.as_deref());
        let sessions = active
            .into_iter()
            .map(|mut active| {
                if guess_working {
                    active.session.working = active.session.state == SessionState::Running;
                }
                active.session.working |= active.background_pending;
                active.session
            })
            .collect();
        Ok(HostActivity {
            server_release,
            sessions,
            running_scripts,
            pty_agents,
            goals,
        })
    };
    tokio::time::timeout(REMOTE_CONNECT_DEADLINE, read)
        .await
        .unwrap_or_else(|_| {
            Err(AppError::remote_unreachable(
                &host.label,
                format!(
                    "it did not respond within {}s.",
                    REMOTE_CONNECT_DEADLINE.as_secs()
                ),
            ))
        })
}

/// Restarts, on the server that replaced theirs, the agents that were idle in `before`, and
/// returns their terminal ids. Mid-turn ones the new server resumes itself. One a person closed
/// or that exited kept no conversation row, so the server refuses it and it stays stopped.
pub async fn resume_swapped_agents(
    client: &RpcClient,
    before: &[PtyAgent],
) -> Result<Vec<String>, AppError> {
    if !client.server_features().pty_restart {
        return Ok(Vec::new());
    }
    // A restart ends a running agent first, so one that is already back is left alone.
    let live = client.list_pty_agents(None).await.map_err(AppError::from)?;
    let ended = before.iter().filter(|a| {
        a.hooked
            && a.state == PtyAgentState::Idle
            && live.iter().all(|now| now.terminal_id != a.terminal_id)
    });
    let mut resumed = Vec::new();
    for agent in ended {
        let id = agent.terminal_id.clone();
        // server-compat: gated on pty_restart
        match client.restart_pty_agent(id.clone()).await {
            Ok(()) => resumed.push(id),
            Err(e) => log::warn!("terminal {id}: not resumed after the server swap: {e:?}"),
        }
    }
    Ok(resumed)
}

/// Servers before 0.8.5 send no `working`, so their idle live harness is
/// indistinguishable from one mid-turn.
fn reports_working(semver: Option<&str>) -> bool {
    semver
        .and_then(server_version::parse)
        .is_some_and(|v| v >= semver::Version::new(0, 8, 5))
}

/// Message and remedy as one string, for a `server_unavailable` detail (which
/// carries no remedy of its own) and the launch log.
pub fn detail_for(err: &AppError) -> String {
    match &err.remedy {
        Some(remedy) => format!("{}\n\n{remedy}", err.message),
        None => err.message.clone(),
    }
}

/// The report a fatal `open` leaves behind (`hyprlayer_server::serve` writes
/// it, and only a successful open deletes it). Read after this launch's own
/// spawn failed, and only if written since that spawn: reading it *before*
/// spawning wedged every later launch on a stale report, because the server
/// that would have cleared it was never started.
fn read_runtime_fatal(app_data_dir: &Path, since: SystemTime) -> Option<AppError> {
    let path = app_data_dir.join(".runtime-fatal.json");
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    if modified < since {
        return None;
    }
    let wire: WireError = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(AppError::from(wire))
}

/// Resolves the sibling `hyprlayer-server` binary next to this executable.
fn server_binary() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Some(bin) = std::env::var_os("HYPRLAYER_SERVER_BIN") {
        return PathBuf::from(bin);
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(SERVER_FILE)))
        .unwrap_or_else(|| PathBuf::from(SERVER_FILE))
}

/// The server this app starts for its own profile, and the version it reports.
#[derive(Clone, Debug, PartialEq)]
struct OwnServer {
    path: PathBuf,
    version: String,
}

/// A remote dev install puts its server in this host's version slots and stops the
/// profile's server, so whichever client restarts it must start that build, not an
/// older one it bundles.
fn own_server() -> OwnServer {
    let bundled = OwnServer {
        path: server_binary(),
        version: SERVER_VERSION.to_string(),
    };
    match std::env::home_dir() {
        Some(home) => newest_own_server(bundled, &home.join(".hyprlayer/server")),
        None => bundled,
    }
}

fn newest_own_server(bundled: OwnServer, slots: &Path) -> OwnServer {
    let installed: Vec<OwnServer> = std::fs::read_dir(slots)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path().join(SERVER_FILE);
            let version = entry.file_name().into_string().ok()?;
            path.is_file().then_some(OwnServer { path, version })
        })
        .collect();
    let newer = server_version::newer_dev_build(
        &bundled.version,
        installed.iter().map(|slot| slot.version.as_str()),
    )
    .map(str::to_string);
    installed
        .into_iter()
        .find(|slot| Some(&slot.version) == newer.as_ref())
        .unwrap_or(bundled)
}

/// What this profile starts when no server runs: its own build, unless an update recorded a
/// newer one it can reach, or a target that failed and the build it replaced is this one or
/// kept here (`kept_server`).
fn server_to_start(own: OwnServer, record: Option<&SwapRecord>, app_data_dir: &Path) -> OwnServer {
    let target = record.and_then(|r| {
        let path = r.path.clone().filter(|p| p.is_file())?;
        Some(OwnServer {
            path,
            version: r.target.clone(),
        })
    });
    let find = |v: &str| {
        Some(own.clone())
            .filter(|own| own.version == v)
            .or_else(|| target.clone().filter(|t| t.version == v))
            .or_else(|| {
                kept_server::find(app_data_dir, v).map(|path| OwnServer {
                    path,
                    version: v.to_string(),
                })
            })
    };
    let version = swap_record::start(&own.version, record, |v| find(v).is_some());
    find(&version).unwrap_or(own)
}

/// The binary an installed autostart launcher runs: `server_to_start`'s choice, from its kept
/// copy when there is one, since the app's own binary moves with the app (an AppImage mount, a
/// new macOS bundle or scoop directory).
fn autostart_target(own: OwnServer, app_data_dir: &Path) -> PathBuf {
    let chosen = server_to_start(own, SwapRecord::read(app_data_dir).as_ref(), app_data_dir);
    kept_server::find(app_data_dir, &chosen.version).unwrap_or(chosen.path)
}

/// Re-points this profile's autostart launcher, if one is installed, after the swap record or
/// the kept server changed, so the service never starts a server the desktop wouldn't.
fn point_autostart(own: &OwnServer, app_data_dir: &Path) {
    if autostart::installed(app_data_dir) {
        point_autostart_at(app_data_dir, &autostart_target(own.clone(), app_data_dir));
    }
}

fn point_autostart_at(app_data_dir: &Path, bin: &Path) {
    match autostart::point(app_data_dir, bin) {
        Ok(true) => log::info!("autostart now starts {}", bin.display()),
        Ok(false) => {}
        Err(e) => log::warn!("could not point autostart at {}: {e}", bin.display()),
    }
}

/// Points a launcher `autostart` just installed at the server running, `running`, when a copy
/// of it is kept here, or else at the server this profile would start.
pub fn point_local_autostart(app_data_dir: &Path, running: Option<&str>) {
    match running.and_then(|v| kept_server::find(app_data_dir, v)) {
        Some(kept) => point_autostart_at(app_data_dir, &kept),
        None => point_autostart(&own_server(), app_data_dir),
    }
}

/// Records, before an update stops this profile's server, that it puts this app's server in
/// place of `running`. Returns the record it replaced, for `restore_local_swap`.
pub fn record_local_swap(app_data_dir: &Path, running: Option<&str>) -> Option<SwapRecord> {
    record_swap(app_data_dir, own_server(), running)
}

fn local_replaced(own: &OwnServer, running: Option<&str>, app_data_dir: &Path) -> Option<String> {
    running
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != own.version)
        .map(str::to_string)
        .or_else(|| kept_fallback(&own.version, app_data_dir))
}

/// A `running` version nobody read is taken to be the one kept here: it is the last server
/// of this app's own build the desktop attached to.
fn record_swap(app_data_dir: &Path, own: OwnServer, running: Option<&str>) -> Option<SwapRecord> {
    let previous = SwapRecord::read(app_data_dir);
    let replaced = local_replaced(&own, running, app_data_dir);
    let record = SwapRecord {
        target: own.version.clone(),
        replaced,
        path: Some(own.path.clone()),
        failed: false,
    };
    if let Err(e) = record.write(app_data_dir) {
        log::warn!("could not record the server update: {e}");
    }
    point_autostart(&own, app_data_dir);
    previous
}

/// Keeps a copy of this app's server while the server attached to is that very build, so a
/// later update has it to roll back to after the app update replaces the binary.
async fn keep_own_server(
    client: &RpcClient,
    own: &OwnServer,
    build: Option<&str>,
    app_data_dir: &Path,
) {
    let Some(build) = build.filter(|b| client.server_build() == Some(*b)) else {
        return;
    };
    let (data, own, build) = (app_data_dir.to_path_buf(), own.clone(), build.to_string());
    let kept = tokio::task::spawn_blocking(move || {
        let kept = kept_server::keep(&data, &own.version, &own.path, &build);
        point_autostart(&own, &data);
        kept
    })
    .await;
    if let Ok(Err(e)) = kept {
        log::warn!("could not keep a copy of this machine's server: {e}");
    }
}

#[derive(Debug, PartialEq)]
enum Replacement {
    /// Use the running server; it is flagged outdated when it is not this app's build.
    Keep,
    Replace,
    /// It is too old to use, and replacing it already failed here.
    Refuse,
}

/// What the connect path does with this profile's running server. A server that still fits
/// is never replaced again once this app's server failed in its place: it was rolled back to.
fn replacement(too_old: bool, other_build: bool, own_update_failed: bool) -> Replacement {
    match (too_old, other_build, own_update_failed) {
        (true, _, true) => Replacement::Refuse,
        (true, _, false) | (false, true, false) => Replacement::Replace,
        (false, _, _) => Replacement::Keep,
    }
}

/// An update to this app's server already failed to serve here, so the connect path does not
/// stop the server running in its place again.
fn own_update_failed(own: &OwnServer, record: Option<&SwapRecord>) -> bool {
    record.is_some_and(|r| r.failed && r.target == own.version)
}

fn own_update_failed_outcome(own: &OwnServer) -> Outcome {
    Outcome::Blocked {
        title: CANNOT_START.to_string(),
        error: AppError::server_unavailable_with(
            format!(
                "This app's server {} failed to start here, so the server it replaced runs \
                 instead, and this app can't use that one.",
                own.version
            ),
            "Install the next Hyprlayer update, or reinstall the version this server came from.",
        ),
    }
}

/// The stop did not happen, so the record goes back to what it was.
pub fn restore_local_swap(app_data_dir: &Path, previous: Option<SwapRecord>) {
    // The server the record said it replaced keeps running, so autostart goes back to it.
    let running = SwapRecord::read(app_data_dir).and_then(|r| r.replaced);
    match previous {
        Some(record) => {
            if let Err(e) = record.write(app_data_dir) {
                log::warn!("could not restore the server update record: {e}");
            }
        }
        None => SwapRecord::remove(app_data_dir),
    }
    point_local_autostart(app_data_dir, running.as_deref());
}

/// How long the update waits on the new server's `--version` before it stops the old one.
const PREFLIGHT: Duration = Duration::from_secs(10);

/// Runs this app's server with `--version` before an update stops the one running, so a
/// build that cannot run at all stops nothing. One that runs and then fails to serve is
/// rolled back to the kept copy of the replaced server (`spawn_and_connect`). One that
/// fails here is recorded as failed, which the auto-update doesn't try again.
pub async fn preflight_local_swap(
    app_data_dir: &Path,
    running: Option<&str>,
) -> Result<(), AppError> {
    let own = own_server();
    preflight(&own).await.inspect_err(|_| {
        let record = SwapRecord {
            target: own.version.clone(),
            replaced: local_replaced(&own, running, app_data_dir),
            path: Some(own.path.clone()),
            failed: true,
        };
        if let Err(e) = record.write(app_data_dir) {
            log::warn!("could not record the failed server update: {e}");
        }
        point_autostart(&own, app_data_dir);
    })
}

async fn preflight(own: &OwnServer) -> Result<(), AppError> {
    let mut cmd = tokio::process::Command::new(&own.path);
    cmd.arg("--version").kill_on_drop(true);
    hide_console(&mut cmd);
    let ran = tokio::time::timeout(PREFLIGHT, cmd.output()).await;
    let reported = match ran {
        Ok(Ok(out)) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        Ok(Ok(out)) => format!("exited with {}", out.status),
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".into(),
    };
    match reported == own.version {
        true => Ok(()),
        false => Err(AppError::server_unavailable(format!(
            "This app's server {} can't run ({reported}), so the one running was left alone.",
            own.version
        ))),
    }
}

/// `swap_record::may_update` for this profile's server.
pub fn may_update_local(app_data_dir: &Path, running: &str) -> bool {
    swap_record::may_update(
        &own_server().version,
        running,
        SwapRecord::read(app_data_dir).as_ref(),
    )
}

/// Where a spawned server's stderr file is, and where this spawn starts in it.
struct StderrFile {
    dir: PathBuf,
    start: u64,
}

impl StderrFile {
    fn written(&self) -> String {
        server_logging::stderr_since(&self.dir, self.start)
    }
}

static WEBVIEW_ONLY_ENV: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();

/// Variables the shell set for its own webview; the server and its agents must not inherit them.
pub fn set_webview_only_env(vars: Vec<&'static str>) {
    let _ = WEBVIEW_ONLY_ENV.set(vars);
}

fn webview_only_env() -> &'static [&'static str] {
    WEBVIEW_ONLY_ENV.get().map_or(&[], Vec::as_slice)
}

fn server_command(
    bin: &Path,
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
    webview_only_env: &[&str],
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.env("HYPRLAYER_APP_CONFIG_DIR", app_config_dir)
        .env("HYPRLAYER_APP_DATA_DIR", app_data_dir)
        .env(server_logging::LOG_DIR_ENV, app_log_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // A dev app started from an agent's shell must not hand that agent's identity to the server.
    for var in AGENT_ENV.iter().chain(webview_only_env) {
        cmd.env_remove(var);
    }
    cmd
}

/// Spawns the server as a deliberate orphan — the opposite of every other
/// child this codebase spawns (`process/mod.rs`'s `Exec`/`spawn_supervised`
/// both set `kill_on_drop(true)` on purpose; this one must outlive us).
/// Its stderr goes to a file, not a pipe: a pipe's reader dies with this app,
/// and the server outlives it.
fn spawn_detached(
    bin: &Path,
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
) -> std::io::Result<(Child, Option<StderrFile>)> {
    let stderr = [app_log_dir, app_data_dir].into_iter().find_map(|dir| {
        match server_logging::stderr_file(dir) {
            Ok((file, start)) => Some((file, dir.to_path_buf(), start)),
            Err(e) => {
                log::warn!("cannot keep the server's stderr in {}: {e}", dir.display());
                None
            }
        }
    });
    let mut cmd = server_command(
        bin,
        app_config_dir,
        app_data_dir,
        app_log_dir,
        webview_only_env(),
    );
    let written = match stderr {
        Some((file, dir, start)) => {
            cmd.stderr(Stdio::from(file));
            Some(StderrFile { dir, start })
        }
        None => {
            cmd.stderr(Stdio::null());
            None
        }
    };
    let child = hyprlayer_core::process::spawn_orphan(&mut cmd)?;
    Ok((child, written))
}

/// Every other spawn in the tree sets this (`core::process`, `claude::probe`,
/// `claude::driver`); the shell's own `ssh`/`curl` calls did not, and on Windows
/// a GUI process spawning a console program without it flashes a console window
/// each time — several times per connect, since provisioning probes, uploads
/// and installs.
pub(crate) fn hide_console(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Maximum bytes kept from a relay's stderr tail; far larger than the 2000-byte excerpt logged
/// on exit while preventing long-lived SSH relays from growing memory without bound.
const STDERR_TAIL_BYTES: usize = 16 * 1024;

async fn read_bounded_tail(mut reader: impl tokio::io::AsyncRead + Unpin) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > STDERR_TAIL_BYTES * 2 {
                    let drop_bytes = buf.len() - STDERR_TAIL_BYTES;
                    buf.drain(..drop_bytes);
                }
            }
        }
    }
    if buf.len() > STDERR_TAIL_BYTES {
        let drop_bytes = buf.len() - STDERR_TAIL_BYTES;
        buf.drain(..drop_bytes);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Drains a spawned child's stderr into a shared bounded tail buffer, both to recognise a
/// `runtime_in_use` exit and so a *surviving* server never blocks writing to
/// a full, unread pipe once this task is its only reader. The buffer is only
/// filled at EOF, so a caller that saw the child exit must await the handle
/// before reading it.
fn drain_stderr(stderr: tokio::process::ChildStderr) -> (Arc<Mutex<String>>, JoinHandle<()>) {
    let tail = Arc::new(Mutex::new(String::new()));
    let sink = tail.clone();
    let drained = tokio::spawn(async move {
        let text = read_bounded_tail(stderr).await;
        *sink.lock().unwrap_or_else(PoisonError::into_inner) = text;
    });
    (tail, drained)
}

enum SpawnWait {
    Connected(Arc<RpcClient>),
    /// The binary we just started speaks another protocol version.
    Refused(WireError),
    ExitedEarly(std::process::ExitStatus),
    /// Carries the last connect error.
    TimedOut(String),
}

fn spawn_listen_retries() -> u32 {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("HYPRLAYER_SPAWN_WAIT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
    {
        return ((ms as u128).div_ceil(CONNECT_RETRY_DELAY.as_millis()) as u32).max(1);
    }
    SPAWN_LISTEN_RETRIES
}

async fn wait_for_spawn(child: &mut Child, app_data_dir: &Path) -> SpawnWait {
    let mut last_error = String::new();
    for _ in 0..spawn_listen_retries() {
        if let Ok(Some(status)) = child.try_wait() {
            return SpawnWait::ExitedEarly(status);
        }
        match client::connect(app_data_dir).await {
            Ok(client) => return SpawnWait::Connected(client),
            Err(ConnectError::Refused(e)) => return SpawnWait::Refused(e),
            Err(e) if unresponsive(&e) => return SpawnWait::TimedOut(e.to_string()),
            Err(e) => last_error = e.to_string(),
        }
        tokio::time::sleep(CONNECT_RETRY_DELAY).await;
    }
    if let Ok(Some(status)) = child.try_wait() {
        return SpawnWait::ExitedEarly(status);
    }
    SpawnWait::TimedOut(last_error)
}

/// Starts this profile's server: `server_to_start`'s choice, and when that is an update's target
/// and it does not serve, the server it replaced, kept by `kept_server`. The target is marked
/// failed in the swap record first, so neither this nor the auto-update tries it again.
async fn spawn_and_connect(
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
) -> Outcome {
    start_own(own_server(), app_config_dir, app_data_dir, app_log_dir).await
}

struct LocalFallbackRecord {
    written: SwapRecord,
    previous: Option<SwapRecord>,
    previous_autostart: Option<PathBuf>,
}

fn kept_fallback(own: &str, app_data_dir: &Path) -> Option<String> {
    kept_server::versions(app_data_dir)
        .into_iter()
        .filter(|v| {
            v.trim() != own.trim()
                && server_version::exact_fit_against(Some(v), own) != Fit::Current
        })
        .max_by(|a, b| server_version::parse(a).cmp(&server_version::parse(b)))
}

fn record_local_fallback(
    own: &OwnServer,
    previous: Option<SwapRecord>,
    app_data_dir: &Path,
) -> Option<LocalFallbackRecord> {
    let replaced = kept_fallback(&own.version, app_data_dir)?;
    let previous_autostart = autostart::target(app_data_dir);
    let written = SwapRecord {
        target: own.version.clone(),
        replaced: Some(replaced),
        path: Some(own.path.clone()),
        failed: true,
    };
    if let Err(e) = written.write(app_data_dir) {
        log::warn!(
            "could not record that server {} failed to start: {e}",
            own.version
        );
        return None;
    }
    point_autostart(own, app_data_dir);
    Some(LocalFallbackRecord {
        written,
        previous,
        previous_autostart,
    })
}

fn revert_local_fallback(own: &OwnServer, record: LocalFallbackRecord, app_data_dir: &Path) {
    if SwapRecord::read(app_data_dir).as_ref() != Some(&record.written) {
        return;
    }
    match record.previous {
        Some(previous) => {
            if let Err(e) = previous.write(app_data_dir) {
                log::warn!("could not restore the server update record: {e}");
            }
        }
        None => SwapRecord::remove(app_data_dir),
    }
    match record.previous_autostart {
        Some(bin) => point_autostart_at(app_data_dir, &bin),
        None => point_autostart(own, app_data_dir),
    }
}

struct LocalFallback {
    server: OwnServer,
    synthesized: Option<LocalFallbackRecord>,
}

fn plan_local_fallback(
    own: &OwnServer,
    chosen: &OwnServer,
    exited: bool,
    app_data_dir: &Path,
) -> Option<LocalFallback> {
    let synthesized = match SwapRecord::read(app_data_dir) {
        Some(record) if record.target == chosen.version => {
            SwapRecord::mark_failed(app_data_dir, &chosen.version);
            point_autostart(own, app_data_dir);
            None
        }
        previous
            if exited
                && chosen.version == own.version
                && !previous.as_ref().is_some_and(|r| r.failed) =>
        {
            record_local_fallback(own, previous, app_data_dir)
        }
        _ => None,
    };
    let server = server_to_start(
        own.clone(),
        SwapRecord::read(app_data_dir).as_ref(),
        app_data_dir,
    );
    if server.version == chosen.version {
        if let Some(record) = synthesized {
            revert_local_fallback(own, record, app_data_dir);
        }
        return None;
    }
    Some(LocalFallback {
        server,
        synthesized,
    })
}

async fn start_own(
    own: OwnServer,
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
) -> Outcome {
    let dirs = (app_config_dir, app_data_dir, app_log_dir);
    let chosen = server_to_start(
        own.clone(),
        SwapRecord::read(app_data_dir).as_ref(),
        app_data_dir,
    );
    let (outcome, child, exited) = match spawn_server(&chosen.path, dirs).await {
        Spawned::Served(client) => return Outcome::connected(client),
        Spawned::Busy(outcome) => return outcome,
        Spawned::Refused { outcome, child } | Spawned::TimedOut { outcome, child } => {
            (outcome, Some(child), false)
        }
        Spawned::Failed { outcome } => (outcome, None, true),
    };
    let Some(fallback) = plan_local_fallback(&own, &chosen, exited, app_data_dir) else {
        return outcome;
    };
    log::warn!(
        "server {} did not serve; starting {} ({}) in its place",
        chosen.version,
        fallback.server.version,
        fallback.server.path.display()
    );
    // It still holds the profile lock: a server that refused us, or never listened.
    if let Some(mut child) = child {
        let _ = child.kill().await;
    }
    match spawn_server(&fallback.server.path, dirs).await {
        Spawned::Served(client) => Outcome::connected(client),
        Spawned::Refused { outcome, .. } if fallback.server.version == own.version => outcome,
        Spawned::Refused { .. } => own_update_failed_outcome(&own),
        Spawned::Busy(outcome)
        | Spawned::Failed { outcome }
        | Spawned::TimedOut { outcome, .. } => {
            if let Some(record) = fallback.synthesized {
                revert_local_fallback(&own, record, app_data_dir);
            }
            outcome
        }
    }
}

enum Spawned {
    Served(Arc<RpcClient>),
    /// Another server holds the profile lock.
    Busy(Outcome),
    Refused {
        outcome: Outcome,
        child: Box<Child>,
    },
    TimedOut {
        outcome: Outcome,
        child: Box<Child>,
    },
    /// The binary could not be run or exited during startup.
    Failed {
        outcome: Outcome,
    },
}

/// Spawns `bin` and waits for it to accept a connection and answer the handshake, retrying
/// the *spawn* — not the connect — on a `runtime_in_use` exit: a pre-Phase-4 desktop may
/// still hold the lock in-process with no socket yet to reach.
async fn spawn_server(
    bin: &Path,
    (app_config_dir, app_data_dir, app_log_dir): (&Path, &Path, &Path),
) -> Spawned {
    #[cfg(debug_assertions)]
    warn_if_server_predates_sources(bin);
    // Two seconds of slack for coarse filesystem timestamps.
    let spawned_at = SystemTime::now() - Duration::from_secs(2);
    for attempt in 0..SPAWN_RETRIES {
        let (mut child, stderr) =
            match spawn_detached(bin, app_config_dir, app_data_dir, app_log_dir) {
                Ok(spawned) => spawned,
                Err(e) => {
                    return Spawned::Failed {
                        outcome: Outcome::blocked(
                            CANNOT_START,
                            format!(
                                "Could not start the Hyprlayer server ({}): {e}",
                                bin.display()
                            ),
                        ),
                    };
                }
            };
        log::info!("started {} as pid {:?}", bin.display(), child.id());

        match wait_for_spawn(&mut child, app_data_dir).await {
            SpawnWait::Connected(client) => return Spawned::Served(client),
            SpawnWait::Refused(e) => {
                log::warn!(
                    "{} is not the build this app expects: {}",
                    bin.display(),
                    e.message
                );
                let remedy = if cfg!(debug_assertions) {
                    "Rebuild it with `cargo build -p hyprlayer-server` and reopen the app."
                } else {
                    "Reinstall Hyprlayer and reopen the app."
                };
                return Spawned::Refused {
                    outcome: Outcome::Blocked {
                        title: CANNOT_START.to_string(),
                        error: AppError::server_unavailable_with(
                            "The server this app started isn't the build it expects.",
                            remedy,
                        ),
                    },
                    child: Box::new(child),
                };
            }
            SpawnWait::ExitedEarly(status) => {
                let seen = stderr.as_ref().map(StderrFile::written).unwrap_or_default();
                log::warn!(
                    "the server exited during startup ({status}): {}",
                    seen.trim()
                );
                if seen.contains("runtime_in_use") {
                    if attempt + 1 < SPAWN_RETRIES {
                        tokio::time::sleep(SPAWN_RETRY_DELAY).await;
                        continue;
                    }
                    return Spawned::Busy(Outcome::already_running(app_data_dir));
                }
                let outcome = match read_runtime_fatal(app_data_dir, spawned_at) {
                    Some(fatal) => Outcome::blocked(CANNOT_START, detail_for(&fatal)),
                    None => Outcome::blocked(
                        CANNOT_START,
                        format!("The Hyprlayer server exited unexpectedly.\n\n{seen}"),
                    ),
                };
                return Spawned::Failed { outcome };
            }
            SpawnWait::TimedOut(last_error) => {
                log::error!(
                    "the server (pid {:?}) did not start listening in time; last connect \
                     error: {last_error}",
                    child.id()
                );
                return Spawned::TimedOut {
                    outcome: Outcome::blocked(
                        CANNOT_START,
                        "The Hyprlayer server did not start listening in time.",
                    ),
                    child: Box::new(child),
                };
            }
        }
    }
    Spawned::Busy(Outcome::already_running(app_data_dir))
}

#[cfg(debug_assertions)]
fn warn_if_server_predates_sources(bin: &Path) {
    let Some(built) = std::fs::metadata(bin).and_then(|m| m.modified()).ok() else {
        return;
    };
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates");
    let newest = [
        "hyprlayer-server",
        "hyprlayer-core",
        "hyprlayer-proto",
        "hyprlayer-models",
    ]
    .iter()
    .filter_map(|name| newest_mtime(&crates.join(name).join("src")))
    .max();
    if matches!(newest, Some(source) if source > built) {
        log::warn!(
            "{} is older than its sources; run `cargo build -p hyprlayer-server` and \
             `hyprlayer-server stop`, then relaunch",
            bin.display()
        );
    }
}

#[cfg(debug_assertions)]
fn newest_mtime(dir: &Path) -> Option<SystemTime> {
    let mut newest = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let candidate = if path.is_dir() {
            newest_mtime(&path)
        } else {
            entry.metadata().and_then(|m| m.modified()).ok()
        };
        if candidate > newest {
            newest = candidate;
        }
    }
    newest
}

/// Sends our hello, then `Shutdown` once the peer has refused it — the one
/// frame a refused connection still accepts, and only from a strictly newer
/// peer (`serve_connection`'s post-`Refused` read). Hanging up before the
/// `Refused` is written fails that write, and a released server then never
/// reads the `Shutdown`; so this waits for the refusal, then for the close.
async fn request_shutdown_of_refusing_server(socket_path: &Path) -> std::io::Result<()> {
    let stream = socket::connect(socket_path).await?;
    let (rd, wr) = tokio::io::split(stream);
    let mut reader = FrameReader::new(rd);
    let mut writer = FrameWriter::new(wr);
    writer
        .write_control(&Control::Hello {
            protocol_version: PROTOCOL_VERSION,
            build: None,
            version: None,
            features: Vec::new(),
            stream_window: None,
            os: None,
        })
        .await?;
    let refused = async {
        while let Some(frame) = reader.next_control().await? {
            if matches!(frame, Control::Refused { .. }) {
                break;
            }
        }
        std::io::Result::Ok(())
    };
    tokio::time::timeout(DRAIN_TIMEOUT, refused)
        .await
        .unwrap_or(Ok(()))?;
    writer.write_control(&Control::Shutdown).await?;
    let _ = tokio::time::timeout(DRAIN_TIMEOUT, reader.next_control()).await;
    Ok(())
}

async fn wait_for_socket_gone(socket_path: &Path, attempts: u32, delay: Duration) -> bool {
    for _ in 0..attempts {
        if socket::connect(socket_path).await.is_err() {
            return true;
        }
        tokio::time::sleep(delay).await;
    }
    false
}

/// Same protocol, below `MIN_SERVER_VERSION`: this app cannot use it, so it
/// is replaced the way a protocol mismatch is, ending its sessions.
async fn replace_own_server(
    client: Arc<RpcClient>,
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
) -> Outcome {
    let socket_path = socket::socket_path(app_data_dir);
    let previous = record_local_swap(app_data_dir, client.server_semver());
    if let Err(e) = client.request_shutdown().await {
        log::warn!("the running server would not step aside: {}", e.message);
        restore_local_swap(app_data_dir, previous);
        return step_aside_failed(app_data_dir);
    }
    drop(client);
    if !wait_for_socket_gone(&socket_path, CONNECT_RETRIES, CONNECT_RETRY_DELAY).await {
        log::error!("the old server did not stop");
        restore_local_swap(app_data_dir, previous);
        return server_did_not_stop(app_data_dir);
    }
    spawn_and_connect(app_config_dir, app_data_dir, app_log_dir).await
}

/// The normal path for every release from here on: shut down the older
/// server, wait for its lock to free, spawn our own matching binary. Ends
/// every live session on the profile — quitting is free, updating is not.
async fn evict_and_respawn(
    app_config_dir: &Path,
    app_data_dir: &Path,
    app_log_dir: &Path,
) -> Outcome {
    let socket_path = socket::socket_path(app_data_dir);
    log::warn!("asking the running server to stop; its sessions and terminals end");
    // A refusing server names no version, so the record takes it to be the kept one.
    let previous = record_swap(app_data_dir, own_server(), None);
    if let Err(e) = request_shutdown_of_refusing_server(&socket_path).await {
        log::warn!("the running server would not step aside: {e}");
        restore_local_swap(app_data_dir, previous);
        return step_aside_failed(app_data_dir);
    }

    if !wait_for_socket_gone(&socket_path, CONNECT_RETRIES, CONNECT_RETRY_DELAY).await {
        log::error!("the old server did not stop");
        restore_local_swap(app_data_dir, previous);
        return server_did_not_stop(app_data_dir);
    }

    spawn_and_connect(app_config_dir, app_data_dir, app_log_dir).await
}
