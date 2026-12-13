//! `hyprlayer-server relay`: the server-side half of the SSH transport
//! (ADR-0009, plan Phase 5 §1). Connects to the local socket, spawning `serve`
//! detached first if nothing is listening, then splices the connection to its
//! caller's I/O byte for byte — framing-blind, so the SSH child on the far
//! end needs no protocol knowledge of its own.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use hyprlayer_core::runtime::agent_control::AGENT_ENV;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{logging, socket};

/// As long as the desktop's own spawn waits (`supervisor.rs`): a cold start
/// runs migrations, and a debug build hashes its own binary first.
const SPAWN_LISTEN_RETRIES: u32 = 300;
const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Connects to the profile's socket and splices `io` to it until either side
/// closes. `io` is the process's own stdin/stdout in production; a test
/// substitutes an in-memory pipe.
pub async fn run<S>(
    app_config_dir: PathBuf,
    app_data_dir: PathBuf,
    log_dir: &Path,
    io: S,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let path = socket::socket_path(&app_data_dir);
    let stream = match socket::connect(&path).await {
        Ok(stream) => {
            tracing::info!("relaying to the server at {}", path.display());
            stream
        }
        Err(e) => {
            tracing::info!("no server at {} ({e}); starting one", path.display());
            let (mut child, stderr_start) =
                spawn_detached(&app_config_dir, &app_data_dir, log_dir)?;
            let said = || {
                stderr_start
                    .map(|start| logging::stderr_since(log_dir, start))
                    .unwrap_or_default()
            };
            match wait_for_spawn(&mut child, &app_data_dir, said).await {
                Ok(stream) => stream,
                // What the server said on its way out is the reason; the
                // wait only says it never listened.
                Err(failure) => {
                    return Err(io::Error::other(match said().trim() {
                        "" => failure,
                        said => format!("{failure}; the server said: {said}"),
                    }));
                }
            }
        }
    };
    let started = Instant::now();
    let (mut from_server, mut to_server) = tokio::io::split(stream);
    let (mut from_client, mut to_client) = tokio::io::split(io);
    // Either side hanging up ends the relay. Waiting for both, as
    // `copy_bidirectional` does, leaves a client connected to a dead server
    // until it next writes.
    let (closer, copied) = tokio::select! {
        bytes = tokio::io::copy(&mut from_server, &mut to_client) => ("the server", bytes),
        bytes = tokio::io::copy(&mut from_client, &mut to_server) => ("the client", bytes),
    };
    match &copied {
        Ok(bytes) => tracing::info!(
            "relay ended after {:?}: {closer} closed, having sent {bytes} bytes",
            started.elapsed()
        ),
        Err(e) => tracing::warn!("relay ended after {:?}: {e}", started.elapsed()),
    }
    copied.map(|_| ())
}

/// A deliberate orphan, exactly like the desktop's own local spawn
/// (`hyprlayer_client::supervisor::spawn_detached`): the server must outlive
/// this relay, which itself dies with the SSH connection that started it.
/// Returns the child, for its exit status, and where this spawn's stderr
/// starts in the shared stderr file.
fn spawn_detached(
    app_config_dir: &Path,
    app_data_dir: &Path,
    log_dir: &Path,
) -> io::Result<(tokio::process::Child, Option<u64>)> {
    let bin = std::env::current_exe()?;
    let (stderr, start) = match logging::stderr_file(log_dir) {
        Ok((file, start)) => (Stdio::from(file), Some(start)),
        Err(e) => {
            tracing::warn!("the server's stderr will be discarded: {e}");
            (Stdio::null(), None)
        }
    };
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("serve")
        .env("HYPRLAYER_APP_CONFIG_DIR", app_config_dir)
        .env("HYPRLAYER_APP_DATA_DIR", app_data_dir)
        .env(logging::LOG_DIR_ENV, log_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    // A server must never re-export an outer agent's identity to the agents it spawns.
    for var in AGENT_ENV {
        cmd.env_remove(var);
    }
    let child = hyprlayer_core::process::spawn_orphan(&mut cmd)?;
    tracing::info!("started {} serve as pid {:?}", bin.display(), child.id());
    Ok((child, start))
}

/// Waits for the spawned server to listen. An exit fails at once, unless it
/// lost the profile lock to a server another relay started at the same
/// moment, which will be listening shortly. The path is resolved on every try:
/// a crashed server's pointer can name a dead socket while the new one binds
/// elsewhere.
async fn wait_for_spawn(
    child: &mut tokio::process::Child,
    app_data_dir: &Path,
    said: impl Fn() -> String,
) -> Result<socket::ClientStream, String> {
    let mut lost_the_race = false;
    let mut last_err = None;
    for _ in 0..SPAWN_LISTEN_RETRIES {
        match socket::connect(&socket::socket_path(app_data_dir)).await {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = Some(e),
        }
        if !lost_the_race {
            if let Ok(Some(status)) = child.try_wait() {
                if !said().contains("runtime_in_use") {
                    return Err(format!("the server exited during startup ({status})"));
                }
                lost_the_race = true;
            }
        }
        tokio::time::sleep(CONNECT_RETRY_DELAY).await;
    }
    let waited = CONNECT_RETRY_DELAY * SPAWN_LISTEN_RETRIES;
    Err(format!(
        "the server did not listen at {} within {}s{}",
        socket::socket_path(app_data_dir).display(),
        waited.as_secs(),
        last_err.map(|e| format!(" ({e})")).unwrap_or_default()
    ))
}
