//! Puts a version-keyed `hyprlayer-server` on a remote host and runs one of
//! those (plan Phase 7), the way VS Code Remote-SSH materializes a pinned
//! server: versions install side by side, nothing upgrades in place, and the
//! client only ever invokes an absolute path under `~/.hyprlayer/server`. A
//! packaged server on the host keeps `PATH` for headless use; the two never
//! collide.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::autostart;
use crate::error::AppError;
use crate::hosts::Host;
use crate::server_version::{self, SERVER_VERSION};
use crate::ssh::Ssh;
use crate::supervisor;
use crate::swap_record::SwapRecord;
use hyprlayer_server::IF_IDLE_BUSY;

const RELEASE_BASE: &str = "https://github.com/BrightBlock/hyprlayer-app/releases/download";
const SUMS_ASSET: &str = "hyprlayer-server-sha256sums.txt";
const CONNECT_TIMEOUT: &str = "20";
const DOWNLOAD_TIMEOUT: &str = "600";

/// Where a local binary for another platform came from. The UI reports one
/// fewer step for `Cache`/`Beside` — there is nothing to download or verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum BinarySource {
    Cache,
    Beside,
    Download,
}

/// Whether the host already holds the binary this client is about to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum HostServerState {
    /// Same path, and the same bytes wherever we could compare them.
    Ready,
    /// Nothing at the version-keyed path.
    Missing,
    /// Present at the version-keyed path, different bytes. An unreleased build
    /// and the release it descends from share a version, so they share a
    /// directory name (plan Phase 7 §3.2).
    Stale,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostProvisioning {
    pub version: String,
    pub triple: String,
    pub state: HostServerState,
    /// Every version directory under `~/.hyprlayer/server`. A non-empty list is
    /// what separates "offer the install" from "a version bump on a host the
    /// user already accepted" (plan Phase 7 §4) — derived from the host's own
    /// state rather than a flag this side would have to keep in step with it.
    pub installed_versions: Vec<String>,
    /// What the relay runs: this client's version when `Ready`, else the newest
    /// installed version at or above the minimum. `None` means install first.
    pub usable_version: Option<String>,
    pub source: BinarySource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum ProvisionStep {
    Probe,
    Download,
    Verify,
    Upload,
    Install,
    Done,
}

pub struct LocalBinary {
    pub path: PathBuf,
    pub source: BinarySource,
}

fn asset_name(triple: &str) -> String {
    if triple.contains("windows") {
        format!("hyprlayer-server-{triple}.exe")
    } else {
        format!("hyprlayer-server-{triple}")
    }
}

/// The staging script's destination and the downloader's are deliberately the
/// same path: pre-staging a binary *is* seeding the download cache, so there
/// is one lookup rather than a dev branch and a real branch.
pub fn cache_path(app_data_dir: &Path, triple: &str) -> PathBuf {
    app_data_dir
        .join("server-cache")
        .join(SERVER_VERSION)
        .join(asset_name(triple))
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// Cache, then beside the app binary, then a download (plan Phase 7 §3.3).
/// Nothing puts an other-platform binary beside the app today — they are
/// deliberately not bundled — so that arm costs one `exists()` and means a
/// later decision to bundle needs no code change.
pub fn resolve_local(
    app_data_dir: &Path,
    exe_dir: Option<&Path>,
    triple: &str,
) -> Option<LocalBinary> {
    let cached = cache_path(app_data_dir, triple);
    if cached.is_file() {
        return Some(LocalBinary {
            path: cached,
            source: BinarySource::Cache,
        });
    }
    let beside = exe_dir?.join(asset_name(triple));
    beside.is_file().then_some(LocalBinary {
        path: beside,
        source: BinarySource::Beside,
    })
}

/// Quoted so a home directory with a space still resolves, and expanded by the
/// remote shell rather than by us — the client never guesses the host's home.
fn remote_binary(version: &str) -> String {
    format!("\"$HOME/.hyprlayer/server/{version}/hyprlayer-server\"")
}

/// What `ssh <host> …` runs: an absolute, version-keyed path under
/// `~/.hyprlayer/server`, never whatever `hyprlayer-server` resolves to on the
/// host's PATH.
pub fn relay_command(version: &str) -> String {
    format!("{} relay", remote_binary(version))
}

/// Prints the tails of the host's server logs; works with no server running.
pub fn logs_command(version: &str) -> String {
    format!("{} logs", remote_binary(version))
}

/// Stops the host's running server, whichever version it is, and waits for it
/// to go, so the next relay starts `version` rather than reattaching to it.
/// Nothing running is success; a server still answering after 10s is not.
/// `when_idle` stops it only if no agent is in progress; otherwise the script prints
/// `IF_IDLE_BUSY` and leaves it running. Before the stop it records `record` as the host's
/// swap record, and puts the previous one back if the server keeps running. An installed
/// autostart launcher moves with the record (`autostart::remote`).
fn stop_script(version: &str, when_idle: bool, record: Option<&SwapRecord>) -> String {
    let bin = remote_binary(version);
    let restore = format!(
        "{{ if [ -f \"$r/swap.prev\" ]; then mv \"$r/swap.prev\" \"$r/swap\"; \
         else rm -f \"$r/swap\"; fi; {}; }}",
        autostart::remote::RESTORE_LAUNCHER
    );
    let stop = if when_idle {
        format!(
            "out=\"$({bin} stop --if-idle)\" || {{ {restore}; exit 1; }}; \
             [ \"$out\" = '{IF_IDLE_BUSY}' ] && {{ {restore}; echo '{IF_IDLE_BUSY}'; exit 0; }}"
        )
    } else {
        format!("{bin} stop >&2 || {{ {restore}; exit 1; }}")
    };
    let write = match record {
        Some(record) => format!(
            "if [ -f \"$r/swap\" ]; then cp \"$r/swap\" \"$r/swap.prev\"; \
             else rm -f \"$r/swap.prev\"; fi; printf '%s' '{}' > \"$r/swap\"; {}",
            record.render(),
            autostart::remote::point_before_stop(&record.target)
        ),
        // Nothing to put back either.
        None => "rm -f \"$r/swap.prev\" \"$r/autostart/target.prev\"; \
                 [ -f \"$r/swap\" ] && cp \"$r/swap\" \"$r/swap.prev\"; "
            .into(),
    };
    format!(
        "r=\"$HOME/.hyprlayer/server\"; {bin} status >/dev/null 2>&1 || exit 0; \
         {write}{stop}; i=0; \
         while {bin} status >/dev/null 2>&1; do \
         [ $i -ge 50 ] && {{ echo 'the server did not stop within 10s' >&2; exit 1; }}; \
         sleep 0.2; i=$((i+1)); done; exit 0"
    )
}

/// Marks the host's swap record failed if `version` is its target, so the next relay starts
/// the version it replaced and the auto-update does not try it again.
fn mark_failed_script(version: &str) -> String {
    format!(
        "r=\"$HOME/.hyprlayer/server\"; grep -qx 'target={version}' \"$r/swap\" 2>/dev/null \
         && ! grep -qx failed \"$r/swap\" && echo failed >> \"$r/swap\" && {{ {}; }}; exit 0",
        autostart::remote::POINT_AT_REPLACED
    )
}

pub(crate) async fn mark_failed(host: &Host, version: &str, ssh: &Ssh) {
    if let Err(e) = supervisor::ssh_capture(host, &mark_failed_script(version), ssh).await {
        log::warn!(
            "could not record on {} that server {version} failed to start: {}",
            host.destination,
            e.message
        );
    }
}

/// A version a host's shell gets inside single quotes.
pub(crate) fn shell_safe(version: &str) -> bool {
    !version.is_empty()
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
}

/// What `stop_script` printed: `AppError::server_busy` when it left the server running.
fn stopped(stdout: &str) -> Result<(), AppError> {
    match stdout.lines().any(|line| line.trim() == IF_IDLE_BUSY) {
        true => Err(AppError::server_busy()),
        false => Ok(()),
    }
}

/// Why `update` stops a host's server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopFor {
    /// Settings' Restart server: the next relay starts what it would anyway.
    Restart,
    /// This client's server replaces `running`, which the host records first. `when_idle`
    /// leaves it running if an agent is in progress there.
    Update {
        when_idle: bool,
        running: Option<String>,
    },
}

/// Installs this client's server if the host lacks it, then stops whatever is
/// running there. Ends every session and terminal on that host, unless an
/// idle-only stop finds an agent in progress there: then `AppError::server_busy`.
pub async fn update(
    host: &Host,
    app_data_dir: &Path,
    on_step: impl Fn(ProvisionStep),
    ssh: &Ssh,
    stop: StopFor,
) -> Result<(), AppError> {
    let ready = readiness(host, app_data_dir, ssh).await?;
    if ready.state != HostServerState::Ready {
        provision_for_triple(host, app_data_dir, Some(&ready.triple), &on_step, ssh).await?;
    }
    log::warn!(
        "stopping the server on {} to start {SERVER_VERSION}; its sessions and terminals end",
        host.destination
    );
    let (when_idle, record) = match stop {
        StopFor::Restart => (false, None),
        StopFor::Update { when_idle, running } => (
            when_idle,
            Some(SwapRecord {
                target: SERVER_VERSION.to_string(),
                replaced: running.filter(|v| shell_safe(v)),
                path: None,
                failed: false,
            }),
        ),
    };
    let script = stop_script(SERVER_VERSION, when_idle, record.as_ref());
    stopped(&supervisor::ssh_capture(host, &script, ssh).await?)?;
    on_step(ProvisionStep::Done);
    Ok(())
}

/// Receives the pushed binary into `<version>.tmp/`. An interrupted transfer
/// leaves a directory no lookup ever consults and the next run wipes.
fn stage_script(version: &str) -> String {
    format!(
        "set -e; d=\"$HOME/.hyprlayer/server/{version}.tmp\"; \
         rm -rf \"$d\"; mkdir -p \"$d\"; cat > \"$d/hyprlayer-server\""
    )
}

/// The only step that makes a version directory exist, and it runs in a second
/// round trip so a truncated push cannot reach it. The size check is what
/// catches a transfer that ended early but exited clean.
fn commit_script(version: &str, bytes: u64) -> String {
    format!(
        "set -e; r=\"$HOME/.hyprlayer/server\"; d=\"$r/{version}.tmp\"; \
         n=\"$(wc -c < \"$d/hyprlayer-server\")\"; \
         [ \"$n\" -eq {bytes} ] || {{ echo \"received $n of {bytes} bytes\" >&2; exit 1; }}; \
         chmod 755 \"$d/hyprlayer-server\"; \
         rm -rf \"$r/{version}\"; mv \"$d\" \"$r/{version}\""
    )
}

/// One round trip answering everything the decision needs: what the host is,
/// what this version's binary hashes to there, and what else this client family
/// has installed. Always exits 0 — an absent directory is an answer, not a
/// failure. `sha256sum` on Linux, `shasum` on macOS; a host with neither emits
/// no `@sha` and is trusted on its version. Versions are listed with `ls`, not a
/// glob: zsh, the macOS login shell, fails an unmatched glob.
fn inspect_script(version: &str) -> String {
    format!(
        "uname -sm; r=\"$HOME/.hyprlayer/server\"; b=\"$r/{version}/hyprlayer-server\"; \
         if [ -x \"$b\" ]; then echo '@installed'; \
         echo \"@sha $({{ sha256sum \"$b\" || shasum -a 256 \"$b\"; }} 2>/dev/null \
         | awk '{{print $1}}')\"; fi; \
         ls \"$r\" 2>/dev/null | while read -r d; do [ -d \"$r/$d\" ] && echo \"@version $d\"; done; \
         [ -f \"$r/swap\" ] && while read -r l; do echo \"@swap $l\"; done < \"$r/swap\"; \
         exit 0"
    )
}

struct Inspected {
    uname: String,
    installed: bool,
    sha: Option<String>,
    versions: Vec<String>,
    swap: Option<SwapRecord>,
}

fn parse_inspect(stdout: &str) -> Inspected {
    let mut uname = String::new();
    let mut installed = false;
    let mut sha = None;
    let mut versions = Vec::new();
    let mut swap = String::new();
    for line in stdout.lines() {
        let line = line.trim();
        if let Some(entry) = line.strip_prefix("@swap ") {
            swap.push_str(entry);
            swap.push('\n');
        } else if line == "@installed" {
            installed = true;
        } else if let Some(hex) = line.strip_prefix("@sha ") {
            sha = Some(hex.trim())
                .filter(|h| !h.is_empty())
                .map(str::to_string);
        } else if let Some(name) = line.strip_prefix("@version ") {
            // A staging directory is not an install; it is what an interrupted
            // push leaves behind.
            if !name.ends_with(".tmp") {
                versions.push(name.to_string());
            }
        } else if uname.is_empty() && !line.is_empty() {
            uname = line.to_string();
        }
    }
    versions.sort();
    Inspected {
        uname,
        installed,
        sha,
        versions,
        swap: SwapRecord::parse(&swap),
    }
}

/// The version alone cannot answer this: `CARGO_PKG_VERSION` is the same string
/// for a release and for every unreleased build after it, so a bare existence
/// test accepts whichever landed first (plan Phase 7 §3.2).
///
/// `local_sha` is `None` when the only way to get local bytes would be a
/// download, and then the version is trusted rather than fetched to compare.
/// The asymmetry is the shape of the problem, not a compromise: a build whose
/// version lies is one that was staged, so its bytes are already in hand, while
/// a released version resolves to an immutable asset at that tag.
fn state_for(installed: bool, host_sha: Option<&str>, local_sha: Option<&str>) -> HostServerState {
    if !installed {
        return HostServerState::Missing;
    }
    match (host_sha, local_sha) {
        (Some(host), Some(local)) if !host.eq_ignore_ascii_case(local) => HostServerState::Stale,
        _ => HostServerState::Ready,
    }
}

/// A stale install of this client's own version is a dev build shadowing the
/// release, so it blocks rather than falling back to an older version.
fn usable_version(state: HostServerState, installed: &[String]) -> Option<String> {
    match state {
        HostServerState::Ready => Some(SERVER_VERSION.to_string()),
        HostServerState::Stale => None,
        HostServerState::Missing => {
            server_version::newest_usable(installed.iter().map(String::as_str)).map(str::to_string)
        }
    }
}

const HASH_CHUNK: usize = 64 * 1024;

pub(crate) fn sha256_file_sync(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) async fn sha256_file(path: PathBuf) -> Option<String> {
    tokio::task::spawn_blocking(move || sha256_file_sync(&path).ok())
        .await
        .ok()
        .flatten()
}

/// What the connect path checks before it relays, and what the install offer
/// reads. Never downloads.
pub async fn readiness(
    host: &Host,
    app_data_dir: &Path,
    ssh: &Ssh,
) -> Result<HostProvisioning, AppError> {
    Ok(inspect(host, app_data_dir, ssh).await?.provisioning)
}

/// What `inspect` read off a host in its one round trip.
pub struct Inspection {
    pub provisioning: HostProvisioning,
    /// The hash of this client's version directory's binary.
    pub host_sha: Option<String>,
    pub swap: Option<SwapRecord>,
}

/// `readiness`, plus the hash of the binary the relay will run — what a
/// server that relay attaches to should report as its build — and the host's swap record.
pub async fn inspect(host: &Host, app_data_dir: &Path, ssh: &Ssh) -> Result<Inspection, AppError> {
    let stdout = supervisor::ssh_capture(host, &inspect_script(SERVER_VERSION), ssh).await?;
    let seen = parse_inspect(&stdout);
    let triple = supervisor::triple_for_uname(host, &seen.uname)?;
    let local = resolve_local(app_data_dir, exe_dir().as_deref(), triple);
    let local_sha = match local.as_ref().filter(|_| seen.installed) {
        Some(found) => sha256_file(found.path.clone()).await,
        None => None,
    };
    let state = state_for(seen.installed, seen.sha.as_deref(), local_sha.as_deref());
    let provisioning = HostProvisioning {
        version: SERVER_VERSION.to_string(),
        triple: triple.to_string(),
        state,
        usable_version: usable_version(state, &seen.versions),
        installed_versions: seen.versions,
        source: local
            .map(|found| found.source)
            .unwrap_or(BinarySource::Download),
    };
    Ok(Inspection {
        provisioning,
        host_sha: seen.sha,
        swap: seen.swap,
    })
}

/// Identify, resolve, push, install (plan Phase 7 §3). Nothing upgrades in
/// place and the server never self-updates: the client drives.
pub async fn provision(
    host: &Host,
    app_data_dir: &Path,
    on_step: impl Fn(ProvisionStep),
    ssh: &Ssh,
) -> Result<(), AppError> {
    provision_for_triple(host, app_data_dir, None, on_step, ssh).await
}

async fn provision_for_triple(
    host: &Host,
    app_data_dir: &Path,
    known_triple: Option<&str>,
    on_step: impl Fn(ProvisionStep),
    ssh: &Ssh,
) -> Result<(), AppError> {
    let started = std::time::Instant::now();
    let current = std::sync::Mutex::new(ProvisionStep::Probe);
    let result = install(host, app_data_dir, known_triple, ssh, |step| {
        log::info!(
            "installing hyprlayer-server {SERVER_VERSION} on {}: {step:?}",
            host.destination
        );
        *current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = step;
        on_step(step);
    })
    .await;
    let step = *current
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match &result {
        Ok(()) => log::info!(
            "installed hyprlayer-server {SERVER_VERSION} on {} in {:?}",
            host.destination,
            started.elapsed()
        ),
        Err(e) => log::error!(
            "installing on {} failed at {step:?}: {}: {}",
            host.destination,
            e.code,
            e.message
        ),
    }
    result
}

async fn install(
    host: &Host,
    app_data_dir: &Path,
    known_triple: Option<&str>,
    ssh: &Ssh,
    on_step: impl Fn(ProvisionStep),
) -> Result<(), AppError> {
    on_step(ProvisionStep::Probe);
    let triple = match known_triple {
        Some(triple) => triple,
        None => {
            let uname = supervisor::ssh_capture(host, "uname -sm", ssh).await?;
            supervisor::triple_for_uname(host, &uname)?
        }
    };

    let local = match resolve_local(app_data_dir, exe_dir().as_deref(), triple) {
        Some(found) => {
            log::info!(
                "using the {triple} binary from {:?}: {}",
                found.source,
                found.path.display()
            );
            found.path
        }
        None => download_into_cache(app_data_dir, triple, &on_step).await?,
    };
    let bytes = tokio::fs::metadata(&local)
        .await
        .map_err(|e| AppError::internal(format!("could not read {}: {e}", local.display())))?
        .len();

    on_step(ProvisionStep::Upload);
    supervisor::ssh_send_file(host, &stage_script(SERVER_VERSION), &local, ssh).await?;
    on_step(ProvisionStep::Install);
    supervisor::ssh_capture(host, &commit_script(SERVER_VERSION, bytes), ssh).await?;
    on_step(ProvisionStep::Done);
    Ok(())
}

fn download_error(triple: &str, detail: impl std::fmt::Display) -> AppError {
    AppError::server_download_failed(SERVER_VERSION, triple, detail.to_string())
}

async fn download_into_cache(
    app_data_dir: &Path,
    triple: &str,
    on_step: &impl Fn(ProvisionStep),
) -> Result<PathBuf, AppError> {
    let asset = asset_name(triple);
    let dest = cache_path(app_data_dir, triple);
    let parent = dest.parent().expect("the cache path has a parent");
    std::fs::create_dir_all(parent).map_err(|e| {
        download_error(
            triple,
            format!("could not create {}: {e}", parent.display()),
        )
    })?;
    let part = dest.with_extension("part");

    on_step(ProvisionStep::Download);
    let base = format!("{RELEASE_BASE}/server-v{SERVER_VERSION}");
    let binary_url = format!("{base}/{asset}");
    curl_to(&binary_url, &part)
        .await
        .map_err(|e| download_error(triple, format!("{binary_url}: {e}")))?;

    on_step(ProvisionStep::Verify);
    let sums_url = format!("{base}/{SUMS_ASSET}");
    let sums = match curl_text(&sums_url).await {
        Ok(sums) => sums,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(download_error(triple, format!("{sums_url}: {e}")));
        }
    };
    let Some(expected) = expected_sha(&sums, &asset) else {
        let _ = std::fs::remove_file(&part);
        return Err(download_error(
            triple,
            format!("{SUMS_ASSET} lists no checksum for {asset}"),
        ));
    };
    let (part_path, dest_path, expected) = (part, dest.clone(), expected.to_string());
    tokio::task::spawn_blocking(move || verify_and_store(&part_path, &dest_path, &expected))
        .await
        .map_err(|e| AppError::internal(format!("checksum verification failed: {e}")))??;
    Ok(dest)
}

fn expected_sha<'a>(sums: &'a str, asset: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (sha, name) = line.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == asset).then_some(sha.trim())
    })
}

/// A binary about to run on someone else's machine is not installed
/// unverified: a mismatch deletes the partial download and writes nothing, so
/// the cache can never hold bytes that failed their checksum.
fn verify_and_store(part: &Path, dest: &Path, expected: &str) -> Result<(), AppError> {
    let actual = sha256_file_sync(part)
        .map_err(|e| AppError::internal(format!("could not read {}: {e}", part.display())))?;
    if !actual.eq_ignore_ascii_case(expected.trim()) {
        let _ = std::fs::remove_file(part);
        return Err(AppError::internal(format!(
            "The downloaded hyprlayer-server {SERVER_VERSION} did not match its published checksum \
             (expected {expected}, got {actual}); it was discarded."
        )));
    }
    std::fs::rename(part, dest)
        .map_err(|e| AppError::internal(format!("could not write {}: {e}", dest.display())))
}

/// ADR-0008 keeps an HTTP client out of the desktop's manifest, and this call
/// belongs to no core service, so it shells out the way ADR-0005 does for the
/// network half of git. The timeouts are why a cold cache offline reports
/// rather than hangs.
fn curl(url: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("curl");
    crate::supervisor::hide_console(&mut cmd);
    cmd.arg("-fsSL")
        .arg("--proto")
        .arg("=https")
        .arg("--connect-timeout")
        .arg(CONNECT_TIMEOUT)
        .arg("--max-time")
        .arg(DOWNLOAD_TIMEOUT)
        .arg(url)
        .kill_on_drop(true)
        .stdin(Stdio::null());
    cmd
}

async fn curl_output(mut cmd: tokio::process::Command) -> Result<Vec<u8>, String> {
    let output = cmd
        .output()
        .await
        .map_err(|e| format!("could not run curl: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(if stderr.is_empty() {
            format!("curl exited {}", output.status)
        } else {
            stderr.to_string()
        });
    }
    Ok(output.stdout)
}

async fn curl_to(url: &str, dest: &Path) -> Result<(), String> {
    let mut cmd = curl(url);
    cmd.arg("-o").arg(dest);
    curl_output(cmd).await.map(|_| ())
}

async fn curl_text(url: &str) -> Result<String, String> {
    let bytes = curl_output(curl(url)).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triple() -> &'static str {
        "x86_64-unknown-linux-gnu"
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn a_staged_cache_file_wins_over_a_download() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        write(&cache_path(&data, triple()), "staged");

        let found = resolve_local(&data, None, triple()).expect("the cache is a hit");
        assert_eq!(found.source, BinarySource::Cache);
        assert_eq!(found.path, cache_path(&data, triple()));
    }

    #[test]
    fn a_binary_beside_the_app_is_used_when_the_cache_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let beside = dir.path().join("bin");
        write(&beside.join(asset_name(triple())), "bundled");

        let found = resolve_local(&data, Some(&beside), triple()).expect("the sibling is a hit");
        assert_eq!(found.source, BinarySource::Beside);
    }

    #[test]
    fn the_cache_wins_over_a_binary_beside_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let beside = dir.path().join("bin");
        write(&cache_path(&data, triple()), "staged");
        write(&beside.join(asset_name(triple())), "bundled");

        let found = resolve_local(&data, Some(&beside), triple()).unwrap();
        assert_eq!(found.source, BinarySource::Cache);
    }

    #[test]
    fn a_download_is_attempted_only_when_neither_exists() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let beside = dir.path().join("bin");
        std::fs::create_dir_all(&beside).unwrap();

        assert!(resolve_local(&data, Some(&beside), triple()).is_none());
    }

    #[test]
    fn an_interrupted_download_is_not_mistaken_for_a_cached_binary() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        write(&cache_path(&data, triple()).with_extension("part"), "half");

        assert!(resolve_local(&data, None, triple()).is_none());
    }

    #[test]
    fn a_checksum_mismatch_refuses_the_install_rather_than_writing() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("hyprlayer-server.part");
        let dest = dir.path().join("hyprlayer-server");
        std::fs::write(&part, b"tampered").unwrap();

        let err = verify_and_store(&part, &dest, &"0".repeat(64)).expect_err("the sha differs");
        assert!(err.message.contains("checksum"));
        assert!(!dest.exists(), "nothing is written on a mismatch");
        assert!(!part.exists(), "the partial download is discarded");
    }

    #[test]
    fn a_matching_checksum_stores_the_download() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("hyprlayer-server.part");
        let dest = dir.path().join("hyprlayer-server");
        std::fs::write(&part, b"bytes").unwrap();
        let sha = format!("{:x}", Sha256::digest(b"bytes"));

        verify_and_store(&part, &dest, &sha).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"bytes");
    }

    #[test]
    fn the_checksum_file_is_read_by_asset_name() {
        let sums = "aaa  hyprlayer-server-aarch64-apple-darwin\nbbb  hyprlayer-server-x86_64-unknown-linux-gnu\n";
        assert_eq!(expected_sha(sums, &asset_name(triple())), Some("bbb"));
        assert_eq!(expected_sha(sums, "hyprlayer-server-nope"), None);
    }

    #[test]
    fn an_interrupted_push_leaves_no_directory_a_later_run_reads_as_installed() {
        let staged = stage_script("0.7.5");
        let committed = commit_script("0.7.5", 42);

        // The push only ever writes under `<version>.tmp`; the version
        // directory is created by the rename in the second round trip.
        assert!(staged.contains("0.7.5.tmp"));
        assert!(!staged.contains("mv "));
        assert!(committed.contains("mv \"$d\" \"$r/0.7.5\""));
        assert!(committed.contains("-eq 42"));
        // And a staging directory is never reported as an installed version.
        let seen = parse_inspect("Linux x86_64\n@version 0.7.4\n@version 0.7.5.tmp\n");
        assert_eq!(seen.versions, vec!["0.7.4".to_string()]);
    }

    #[test]
    fn the_relay_runs_the_version_keyed_path_not_whatever_path_resolves() {
        let command = relay_command("0.8.2");
        assert!(command.starts_with("\"$HOME/.hyprlayer/server/"));
        assert!(command.ends_with("/0.8.2/hyprlayer-server\" relay"));
    }

    #[test]
    fn a_missing_current_version_falls_back_to_an_older_usable_install() {
        let installed = vec![
            "0.0.1".to_string(),
            server_version::MIN_SERVER_VERSION.to_string(),
        ];
        assert_eq!(
            usable_version(HostServerState::Missing, &installed).as_deref(),
            Some(server_version::MIN_SERVER_VERSION)
        );
        assert_eq!(
            usable_version(HostServerState::Missing, &["0.0.1".to_string()]),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_server_that_keeps_answering_fails_the_stop() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        let server = home.path().join(".hyprlayer/server/0.8.3/hyprlayer-server");
        // `status` always succeeds; a no-op `sleep` keeps the 10s wait instant.
        for (path, body) in [(&server, "exit 0"), (&bin.join("sleep"), "exit 0")] {
            write(path, &format!("#!/bin/sh\n{body}\n"));
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(stop_script("0.8.3", false, None))
            .env("HOME", home.path())
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("did not stop within 10s"));
    }

    /// The host's own server answers whether an agent is in progress, so the read and the stop
    /// are one step there; a busy answer must leave it running and reach the desktop.
    #[cfg(unix)]
    #[test]
    fn a_conditional_stop_the_server_refuses_leaves_it_running() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let server = home.path().join(".hyprlayer/server/0.8.3/hyprlayer-server");
        let log = home.path().join("calls");
        write(
            &server,
            &format!(
                "#!/bin/sh\necho \"$*\" >> {}\n[ \"$*\" = 'stop --if-idle' ] && echo '{IF_IDLE_BUSY}'\nexit 0\n",
                log.display()
            ),
        );
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let previous = "target=0.8.2\nreplaced=0.8.1\n";
        let swap = home.path().join(".hyprlayer/server/swap");
        std::fs::write(&swap, previous).unwrap();
        let record = SwapRecord {
            target: "0.8.3".into(),
            ..Default::default()
        };
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(stop_script("0.8.3", true, Some(&record)))
            .env("HOME", home.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(
            std::fs::read_to_string(&swap).unwrap(),
            previous,
            "a refused stop leaves the host's swap record as it was"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            stopped(&stdout).unwrap_err().code,
            crate::error::SERVER_BUSY
        );
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            ["status", "stop --if-idle"]
        );
        assert!(stopped("").is_ok());
    }

    /// Whoever finds the server gone must already be able to read what replaces it.
    #[cfg(unix)]
    #[test]
    fn an_update_records_its_target_before_it_stops_the_server() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".hyprlayer/server");
        let server = root.join("0.8.3/hyprlayer-server");
        let gone = home.path().join("gone");
        let seen = home.path().join("seen");
        write(
            &server,
            &format!(
                "#!/bin/sh\ncase \"$1\" in\n status) [ -f {gone} ] && exit 1; exit 0;;\n \
                 stop) cat {swap} > {seen}; touch {gone};;\nesac\nexit 0\n",
                gone = gone.display(),
                swap = root.join("swap").display(),
                seen = seen.display(),
            ),
        );
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let record = SwapRecord {
            target: "0.8.3".into(),
            replaced: Some("0.8.2".into()),
            ..Default::default()
        };
        for when_idle in [false, true] {
            let _ = std::fs::remove_file(&gone);
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(stop_script("0.8.3", when_idle, Some(&record)))
                .env("HOME", home.path())
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            assert_eq!(std::fs::read_to_string(&seen).unwrap(), record.render());
        }
        let inspected = parse_inspect(&format!(
            "Linux x86_64\n@version 0.8.3\n{}",
            record
                .render()
                .lines()
                .map(|l| format!("@swap {l}\n"))
                .collect::<String>()
        ));
        assert_eq!(inspected.swap, Some(record));
    }

    /// The host's service starts what the next relay would: the target from before the stop,
    /// the old version again when the stop is refused, the replaced one once the target fails.
    #[cfg(unix)]
    #[test]
    fn a_hosts_autostart_launcher_moves_with_its_swap_record() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".hyprlayer/server");
        let target = || std::fs::read_to_string(root.join("autostart/target")).unwrap();
        let busy = home.path().join("busy");
        for version in ["0.8.2", "0.8.3"] {
            let server = root.join(format!("{version}/hyprlayer-server"));
            write(
                &server,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n status) exit 0;;\n \
                     'stop --if-idle') [ -f {busy} ] && echo '{IF_IDLE_BUSY}';;\nesac\nexit 0\n",
                    busy = busy.display()
                ),
            );
            std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        write(&root.join("autostart/start"), "");
        write(&root.join("autostart/target"), "0.8.2");
        let bin = home.path().join("bin");
        write(&bin.join("sleep"), "#!/bin/sh\nexit 0\n");
        std::fs::set_permissions(bin.join("sleep"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let record = SwapRecord {
            target: "0.8.3".into(),
            replaced: Some("0.8.2".into()),
            ..Default::default()
        };
        let sh = |script: String| {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env("HOME", home.path())
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap()
        };

        std::fs::write(&busy, "").unwrap();
        sh(stop_script("0.8.3", true, Some(&record)));
        assert_eq!(
            target(),
            "0.8.2",
            "a refused stop leaves it on the server that runs"
        );

        std::fs::remove_file(&busy).unwrap();
        // The stand-in keeps answering `status`, so the wait gives up; the record stays.
        sh(stop_script("0.8.3", true, Some(&record)));
        assert_eq!(target(), "0.8.3", "the target, from before the stop");

        sh(mark_failed_script("0.8.3"));
        assert_eq!(
            target(),
            "0.8.2",
            "the target failed: the version it replaced"
        );
    }

    #[test]
    fn a_stale_current_version_does_not_fall_back() {
        let installed = vec![server_version::MIN_SERVER_VERSION.to_string()];
        assert_eq!(usable_version(HostServerState::Stale, &installed), None);
        assert_eq!(
            usable_version(HostServerState::Ready, &installed).as_deref(),
            Some(SERVER_VERSION)
        );
    }

    #[test]
    fn inspect_output_separates_the_uname_from_the_markers() {
        let seen = parse_inspect("Darwin arm64\n@installed\n@sha abc123\n@version 0.7.5\n");
        assert_eq!(seen.uname, "Darwin arm64");
        assert!(seen.installed);
        assert_eq!(seen.sha.as_deref(), Some("abc123"));
        assert_eq!(seen.versions, vec!["0.7.5".to_string()]);

        let bare = parse_inspect("Linux x86_64\n");
        assert!(!bare.installed);
        assert!(bare.sha.is_none());
        assert!(bare.versions.is_empty());

        // A host with no sha tool emits the marker with nothing after it.
        let unhashable = parse_inspect("Linux x86_64\n@installed\n@sha \n");
        assert!(unhashable.installed);
        assert!(unhashable.sha.is_none());
    }

    #[test]
    fn a_host_binary_with_different_bytes_is_stale_though_the_version_matches() {
        assert_eq!(
            state_for(true, Some("aaa"), Some("bbb")),
            HostServerState::Stale
        );
    }

    #[test]
    fn an_equal_sha_installs_nothing() {
        assert_eq!(
            state_for(true, Some("aaa"), Some("AAA")),
            HostServerState::Ready
        );
    }

    #[test]
    fn a_local_binary_that_would_need_a_download_trusts_the_version() {
        // `None` is exactly the "we would have to fetch 16 MB to compare" case;
        // it must not be treated as a mismatch, and nothing fetches it.
        assert_eq!(state_for(true, Some("aaa"), None), HostServerState::Ready);
        assert_eq!(state_for(false, None, None), HostServerState::Missing);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sha256_file_streams_large_file_without_blocking_the_runtime() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.bin");
        let chunk = vec![0xA5u8; 1024 * 1024];
        let mut expected_hasher = Sha256::new();
        {
            use std::io::Write as _;
            let mut file = std::fs::File::create(&path).unwrap();
            for _ in 0..16 {
                file.write_all(&chunk).unwrap();
                expected_hasher.update(&chunk);
            }
        }
        let expected = format!("{:x}", expected_hasher.finalize());

        let ticks = Arc::new(AtomicUsize::new(0));
        let ticks_bg = ticks.clone();
        let hash_task = tokio::spawn(sha256_file(path));
        let ticker = tokio::spawn(async move {
            for _ in 0..10 {
                ticks_bg.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        });
        let (actual, _) = tokio::join!(hash_task, ticker);
        assert_eq!(actual.unwrap().as_deref(), Some(expected.as_str()));
        assert_eq!(
            ticks.load(Ordering::Relaxed),
            10,
            "current_thread runtime kept polling tasks while sha256_file ran on spawn_blocking"
        );
    }
}
