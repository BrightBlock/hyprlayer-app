use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyprlayer_models::RuntimeEvent;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OwnedRwLockWriteGuard, watch};

use crate::env::RuntimeEnvironment;
use crate::hyprcli::{HyprCli, parse_self_update_check};
use crate::process::binaries::{BinaryKind, BinaryResolver, BinaryState};
use crate::process::{Exec, RunHold, try_lock_exclusive};
use crate::runtime::HyprlayerRuntime;

const MIN_AUTO_UPDATE_CLI: [u64; 3] = crate::process::binaries::RECOMMENDED_CLI.1;
const MIN_AUTO_UPDATE_CLI_STR: &str = crate::process::binaries::RECOMMENDED_CLI.0;
const RECORD_FILE: &str = "cli-auto-update.json";
const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_UPGRADE_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_BUSY_RETRY_WINDOW: Duration = Duration::from_secs(120);
const DEFAULT_BUSY_RETRY_INTERVAL: Duration = Duration::from_secs(3);
const BELOW_FLOOR_RETRY_SECS: u64 = 24 * 60 * 60;
const TIMEOUT_ENV: &str = "HYPRLAYER_CLI_AUTO_UPDATE_TIMEOUT_SECS";
const INSTALL_METHOD_ENV: &str = "HYPRLAYER_INSTALL_METHOD";
const INSTALL_METHOD_MARKER: &str = "hyprlayer.install-method";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CliInstallOrigin {
    Homebrew,
    Winget,
    WindowsInstaller,
    Scoop,
    Cargo,
    Aur,
    Unknown,
}

impl CliInstallOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Homebrew => "homebrew",
            Self::Winget => "winget",
            Self::WindowsInstaller => "windows-installer",
            Self::Scoop => "scoop",
            Self::Cargo => "cargo",
            Self::Aur => "aur",
            Self::Unknown => "unknown",
        }
    }

    fn supports_auto_update(self) -> bool {
        matches!(self, Self::Homebrew | Self::Winget)
    }

    fn parse_marker(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "homebrew" => Some(Self::Homebrew),
            "winget" => Some(Self::Winget),
            "windows-installer" => Some(Self::WindowsInstaller),
            "scoop" => Some(Self::Scoop),
            "cargo" => Some(Self::Cargo),
            "aur" => Some(Self::Aur),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "reason",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CliAutoUpdateSkip {
    InvalidAppVersion,
    AlreadyChecked,
    CliMissing,
    CliBusy,
    UserOverride,
    DisabledInConfig,
    UnsupportedOrigin {
        origin: CliInstallOrigin,
    },
    TargetBelowFloor {
        current: Option<String>,
        target: String,
        min: String,
    },
    BelowFloorBackoff,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CliAutoUpdateOutcome {
    Updated {
        from: Option<String>,
        to: String,
        origin: CliInstallOrigin,
    },
    UpToDate {
        version: String,
    },
    Skipped {
        #[serde(flatten)]
        skip: CliAutoUpdateSkip,
    },
    Failed {
        detail: String,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct AutoUpdateRecord {
    last_checked_app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    below_floor_app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    below_floor_checked_at: Option<u64>,
}

#[derive(Clone)]
struct ActiveRun {
    app_version: String,
    done: watch::Receiver<Option<CliAutoUpdateOutcome>>,
}

#[derive(Default)]
pub(crate) struct CliAutoUpdateSlot {
    active: AsyncMutex<Option<ActiveRun>>,
}

impl CliAutoUpdateSlot {
    pub(crate) async fn is_running(&self) -> bool {
        self.active.lock().await.is_some()
    }
}

struct UpgradeHold {
    _install_lock: std::fs::File,
    _cli_write: OwnedRwLockWriteGuard<()>,
}

impl RunHold for UpgradeHold {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreId {
    Num(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => Ordering::Greater,
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Semver {
    core: [u64; 3],
    pre: Option<Vec<PreId>>,
}

impl Semver {
    fn stable(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            core: [major, minor, patch],
            pre: None,
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let without_build = trimmed.split('+').next()?;
        let (core_str, pre_str) = match without_build.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p)),
            Some(_) => return None,
            None => (without_build, None),
        };
        let parts: Vec<u64> = core_str
            .split('.')
            .map(|p| p.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()?;
        if !(2..=3).contains(&parts.len()) {
            return None;
        }
        let core = [parts[0], parts[1], parts.get(2).copied().unwrap_or(0)];
        let pre = pre_str.map(|s| {
            s.split('.')
                .map(|id| match id.parse::<u64>() {
                    Ok(n) => PreId::Num(n),
                    Err(_) => PreId::Alpha(id.to_string()),
                })
                .collect()
        });
        Some(Self { core, pre })
    }
}

impl Ord for Semver {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Semver {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn should_check_for_app_version(recorded: Option<&str>, app_version: &str) -> bool {
    let Some(prev) = recorded else {
        return true;
    };
    match (Semver::parse(prev), Semver::parse(app_version)) {
        (Some(p), Some(a)) => a > p,
        _ => app_version != prev,
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn below_floor_backed_off(record: &AutoUpdateRecord, app_version: &str, now: u64) -> bool {
    let Some(checked_at) = record.below_floor_checked_at else {
        return false;
    };
    if record.below_floor_app_version.as_deref() != Some(app_version) || checked_at > now {
        return false;
    }
    now.saturating_sub(checked_at) < BELOW_FLOOR_RETRY_SECS
}

fn read_record(app_data_dir: &Path) -> AutoUpdateRecord {
    std::fs::read_to_string(app_data_dir.join(RECORD_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_record_file(app_data_dir: &Path, record: &AutoUpdateRecord) {
    let path = app_data_dir.join(RECORD_FILE);
    let tmp = app_data_dir.join(format!("{RECORD_FILE}.{}.tmp", std::process::id()));
    let Ok(bytes) = serde_json::to_vec_pretty(record) else {
        return;
    };
    if let Err(e) = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        tracing::warn!(
            "could not persist CLI auto-update record at {}: {e}",
            path.display()
        );
    }
}

fn write_record(app_data_dir: &Path, app_version: &str) {
    let record = AutoUpdateRecord {
        last_checked_app_version: Some(app_version.to_string()),
        below_floor_app_version: None,
        below_floor_checked_at: None,
    };
    write_record_file(app_data_dir, &record);
}

fn write_below_floor_backoff(app_data_dir: &Path, app_version: &str) {
    let mut record = read_record(app_data_dir);
    record.below_floor_app_version = Some(app_version.to_string());
    record.below_floor_checked_at = Some(unix_now_secs());
    write_record_file(app_data_dir, &record);
}

async fn cli_config_disables_update_check(config_path: &Path) -> bool {
    let Ok(raw) = tokio::fs::read_to_string(config_path).await else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|v| v.get("disableUpdateCheck").and_then(|b| b.as_bool()))
        .unwrap_or(false)
}

fn detect_install_origin(exe_path: &Path, env: &RuntimeEnvironment) -> CliInstallOrigin {
    if let Some(raw) = env.var(INSTALL_METHOD_ENV)
        && let Some(origin) = CliInstallOrigin::parse_marker(&raw.to_string_lossy())
    {
        return origin;
    }

    let canonical = std::fs::canonicalize(exe_path).ok();
    let paths: Vec<&Path> = canonical
        .as_deref()
        .into_iter()
        .chain(std::iter::once(exe_path))
        .collect();

    if let Some(origin) = paths.iter().find_map(|p| detect_from_marker(p)) {
        return origin;
    }

    paths
        .iter()
        .find_map(|p| classify_path(&p.to_string_lossy()))
        .unwrap_or(CliInstallOrigin::Unknown)
}

fn detect_from_marker(exe_path: &Path) -> Option<CliInstallOrigin> {
    let bin_dir = exe_path.parent()?;
    [Some(bin_dir), bin_dir.parent()]
        .into_iter()
        .flatten()
        .filter_map(|dir| std::fs::read_to_string(dir.join(INSTALL_METHOD_MARKER)).ok())
        .find_map(|raw| CliInstallOrigin::parse_marker(&raw))
}

const PATH_RULES: &[(CliInstallOrigin, &[&str])] = &[
    (CliInstallOrigin::Homebrew, &["/homebrew/", "/Cellar/"]),
    (CliInstallOrigin::Cargo, &[".cargo/bin", ".cargo\\bin"]),
    (
        CliInstallOrigin::Winget,
        &["WinGet\\Packages", "WinGet/Packages"],
    ),
    (
        CliInstallOrigin::Scoop,
        &[
            "\\scoop\\apps\\",
            "\\scoop\\shims\\",
            "/scoop/apps/",
            "/scoop/shims/",
        ],
    ),
    (
        CliInstallOrigin::WindowsInstaller,
        &[".hyprlayer\\bin", ".hyprlayer/bin"],
    ),
];

fn classify_path(path: &str) -> Option<CliInstallOrigin> {
    if let Some((origin, _)) = PATH_RULES
        .iter()
        .find(|(_, needles)| needles.iter().any(|needle| path.contains(needle)))
    {
        return Some(*origin);
    }
    if cfg!(target_os = "linux") && path.starts_with("/usr/bin/") && pacman_has_hyprlayer_bin() {
        return Some(CliInstallOrigin::Aur);
    }
    None
}

#[cfg(target_os = "linux")]
fn pacman_has_hyprlayer_bin() -> bool {
    let Ok(entries) = std::fs::read_dir("/var/lib/pacman/local") else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("hyprlayer-bin-")
    })
}

#[cfg(not(target_os = "linux"))]
fn pacman_has_hyprlayer_bin() -> bool {
    false
}

struct Timeouts {
    check: Duration,
    upgrade: Duration,
    busy_window: Duration,
    busy_poll: Duration,
}

fn timeouts(env: &RuntimeEnvironment) -> Timeouts {
    let cap = env
        .var(TIMEOUT_ENV)
        .and_then(|v| v.to_string_lossy().trim().parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs);
    match cap {
        Some(limit) => {
            let busy_window = DEFAULT_BUSY_RETRY_WINDOW.min(limit);
            let busy_poll = DEFAULT_BUSY_RETRY_INTERVAL
                .min(busy_window / 4)
                .max(Duration::from_millis(100));
            Timeouts {
                check: DEFAULT_CHECK_TIMEOUT.min(limit),
                upgrade: DEFAULT_UPGRADE_TIMEOUT.min(limit),
                busy_window,
                busy_poll,
            }
        }
        None => Timeouts {
            check: DEFAULT_CHECK_TIMEOUT,
            upgrade: DEFAULT_UPGRADE_TIMEOUT,
            busy_window: DEFAULT_BUSY_RETRY_WINDOW,
            busy_poll: DEFAULT_BUSY_RETRY_INTERVAL,
        },
    }
}

enum TargetCheck {
    Available {
        current: Option<String>,
        target: String,
    },
    UpToDate {
        current: String,
    },
    Failed(String),
}

// WHY: Homebrew's `hyprlayer self-update --check` runs `brew outdated` with
// `HOMEBREW_NO_AUTO_UPDATE=1`, so the tap must be refreshed before checking.
async fn refresh_package_index(
    origin: CliInstallOrigin,
    binaries: &BinaryResolver,
    home_dir: &Path,
    timeout: Duration,
) -> std::result::Result<(), String> {
    if origin != CliInstallOrigin::Homebrew {
        return Ok(());
    }
    let Some(brew) = binaries.resolve_command("brew").await else {
        return Err("brew not found on PATH".into());
    };
    let path = binaries.augmented_path().await;
    let output = Exec::new(brew)
        .arg("update")
        .cwd(home_dir)
        .env("PATH", path)
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .timeout(timeout)
        .run_unchecked()
        .await
        .map_err(|e| format!("brew update failed: {e}"))?;
    if output.exit_code != Some(0) {
        return Err(format!(
            "brew update exited {:?}: {}",
            output.exit_code,
            first_error_line(&output.stderr, &output.stdout)
        ));
    }
    Ok(())
}

// WHY: downloading the Homebrew bottle before taking `cli_gate` keeps the
// exclusive hold limited to unpack and relink rather than the network fetch.
async fn prefetch_package(
    origin: CliInstallOrigin,
    binaries: &BinaryResolver,
    home_dir: &Path,
    timeout: Duration,
) -> std::result::Result<(), String> {
    if origin != CliInstallOrigin::Homebrew {
        return Ok(());
    }
    let Some(brew) = binaries.resolve_command("brew").await else {
        return Err("brew not found on PATH".into());
    };
    let path = binaries.augmented_path().await;
    let output = Exec::new(brew)
        .args(["fetch", "hyprlayer"])
        .cwd(home_dir)
        .env("PATH", path)
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .timeout(timeout)
        .run_unchecked()
        .await
        .map_err(|e| format!("brew fetch failed: {e}"))?;
    if output.exit_code != Some(0) {
        return Err(format!(
            "brew fetch exited {:?}: {}",
            output.exit_code,
            first_error_line(&output.stderr, &output.stdout)
        ));
    }
    Ok(())
}

async fn check_target_version(
    origin: CliInstallOrigin,
    binaries: &BinaryResolver,
    home_dir: &Path,
    timeout: Duration,
) -> TargetCheck {
    if let Err(detail) = refresh_package_index(origin, binaries, home_dir, timeout).await {
        return TargetCheck::Failed(detail);
    }
    let output = match HyprCli::new(binaries)
        .self_update_check_output(home_dir, timeout)
        .await
    {
        Ok(out) => out,
        Err(e) => return TargetCheck::Failed(format!("self-update --check failed: {e}")),
    };
    if output.exit_code != Some(0) {
        return TargetCheck::Failed(format!(
            "self-update --check exited {:?}: {}",
            output.exit_code,
            first_error_line(&output.stderr, &output.stdout)
        ));
    }
    let parsed = parse_self_update_check(&output.stdout);
    match (parsed.latest, parsed.current) {
        (Some(target), current) => TargetCheck::Available { current, target },
        (None, Some(current)) => TargetCheck::UpToDate { current },
        (None, None) => {
            TargetCheck::Failed("could not determine target CLI version from check output".into())
        }
    }
}

// WHY: single switch point for unattended CLI upgrades; replace the per-origin
// commands here once `hyprlayer self-update` gains an unattended flag.
async fn build_unattended_upgrade(
    origin: CliInstallOrigin,
    target_version: &str,
    binaries: &BinaryResolver,
    home_dir: &Path,
    timeout: Duration,
) -> std::result::Result<Exec, String> {
    let path = binaries.augmented_path().await;
    let exec = match origin {
        CliInstallOrigin::Homebrew => {
            let brew = binaries
                .resolve_command("brew")
                .await
                .ok_or_else(|| "brew not found on PATH".to_string())?;
            Exec::new(brew)
                .args(["upgrade", "hyprlayer"])
                .env("HOMEBREW_NO_AUTO_UPDATE", "1")
                .env("HOMEBREW_NO_ENV_HINTS", "1")
                .env("HOMEBREW_NO_INSTALL_CLEANUP", "1")
                .env("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1")
        }
        CliInstallOrigin::Winget => {
            let winget = binaries
                .resolve_command("winget")
                .await
                .ok_or_else(|| "winget not found on PATH".to_string())?;
            Exec::new(winget).args([
                "upgrade",
                "--id",
                "BrightBlock.Hyprlayer",
                "--exact",
                "--version",
                target_version,
                "--source",
                "winget",
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
                "--disable-interactivity",
            ])
        }
        CliInstallOrigin::WindowsInstaller
        | CliInstallOrigin::Scoop
        | CliInstallOrigin::Cargo
        | CliInstallOrigin::Aur
        | CliInstallOrigin::Unknown => {
            return Err(format!(
                "install origin {} does not support unattended updates",
                origin.as_str()
            ));
        }
    };
    Ok(exec
        .cwd(home_dir)
        .env("PATH", path)
        .timeout(timeout)
        .finishes_on_stop())
}

fn first_error_line(stderr: &str, stdout: &str) -> String {
    stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output")
        .chars()
        .take(240)
        .collect()
}

pub(crate) async fn run(runtime: &HyprlayerRuntime, app_version: String) -> CliAutoUpdateOutcome {
    let app_version = app_version.trim().to_string();
    if app_version.is_empty() {
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::InvalidAppVersion,
        };
    }

    loop {
        let mut active = runtime.cli_auto_update.active.lock().await;
        if let Some(running) = active.clone() {
            drop(active);
            let mut rx = running.done;
            let outcome = await_run(&mut rx).await;
            if should_check_for_app_version(Some(&running.app_version), &app_version) {
                continue;
            }
            return outcome;
        }

        let record = read_record(&runtime.paths.app_data_dir);
        if !should_check_for_app_version(record.last_checked_app_version.as_deref(), &app_version) {
            return CliAutoUpdateOutcome::Skipped {
                skip: CliAutoUpdateSkip::AlreadyChecked,
            };
        }
        if below_floor_backed_off(&record, &app_version, unix_now_secs()) {
            return CliAutoUpdateOutcome::Skipped {
                skip: CliAutoUpdateSkip::BelowFloorBackoff,
            };
        }

        let Some(rt) = runtime.handle.upgrade() else {
            return CliAutoUpdateOutcome::Failed {
                detail: "runtime is shutting down".into(),
            };
        };

        let (tx, mut rx) = watch::channel(None);
        *active = Some(ActiveRun {
            app_version: app_version.clone(),
            done: rx.clone(),
        });
        drop(active);

        let version_for_task = app_version.clone();
        // WHY: detached from the RPC caller so quitting the desktop mid-upgrade
        // never cancels the package manager or leaves a half-replaced CLI.
        tokio::spawn(async move {
            let outcome = execute(&rt, &version_for_task).await;
            *rt.cli_auto_update.active.lock().await = None;
            let _ = rt.events.send(RuntimeEvent::BinariesChanged);
            let _ = tx.send(Some(outcome));
        });

        return await_run(&mut rx).await;
    }
}

async fn await_run(rx: &mut watch::Receiver<Option<CliAutoUpdateOutcome>>) -> CliAutoUpdateOutcome {
    match rx.wait_for(|value| value.is_some()).await {
        Ok(guard) => guard
            .clone()
            .unwrap_or_else(|| CliAutoUpdateOutcome::Failed {
                detail: "CLI auto-update finished without an outcome".into(),
            }),
        Err(_) => CliAutoUpdateOutcome::Failed {
            detail: "CLI auto-update task ended unexpectedly".into(),
        },
    }
}

async fn try_acquire_upgrade_hold(
    runtime: &HyprlayerRuntime,
    busy_window: Duration,
    poll_interval: Duration,
) -> std::result::Result<Option<Arc<dyn RunHold>>, String> {
    let lock_path = runtime.paths.app_data_dir.join("install.lock");
    let deadline = tokio::time::Instant::now() + busy_window;
    let mut stop = crate::process::stop_watch();
    loop {
        if stop.borrow().is_some() || runtime.coordinator.is_stopped() {
            return Ok(None);
        }
        let install_lock = try_lock_exclusive(&lock_path)
            .map_err(|e| format!("could not acquire install lock: {e}"))?;
        // WHY: non-queuing try_lock so tokio's write-preferring RwLock never stalls
        // user CLI commands behind a waiting auto-update.
        if let Some(lock) = install_lock
            && let Some(cli_write) = runtime.binaries.try_lock_cli_update()
        {
            return Ok(Some(Arc::new(UpgradeHold {
                _install_lock: lock,
                _cli_write: cli_write,
            })));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        let sleep_for = poll_interval.min(deadline.saturating_duration_since(now));
        tokio::select! {
            () = tokio::time::sleep(sleep_for) => {}
            _ = stop.changed() => {
                if stop.borrow().is_some() {
                    return Ok(None);
                }
            }
        }
    }
}

async fn execute(runtime: &HyprlayerRuntime, app_version: &str) -> CliAutoUpdateOutcome {
    let app_data_dir = &runtime.paths.app_data_dir;
    let home_dir = &runtime.environment.home_dir;
    let t = timeouts(&runtime.environment);
    let floor = Semver::stable(
        MIN_AUTO_UPDATE_CLI[0],
        MIN_AUTO_UPDATE_CLI[1],
        MIN_AUTO_UPDATE_CLI[2],
    );

    let status = runtime.binaries.status(BinaryKind::Hyprlayer).await;
    if status.overridden {
        write_record(app_data_dir, app_version);
        tracing::info!("skipping automatic hyprlayer CLI update: custom path set in Settings");
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::UserOverride,
        };
    }
    let Some(exe_path) = status
        .path
        .as_deref()
        .filter(|_| status.state == BinaryState::Ok)
        .map(PathBuf::from)
    else {
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::CliMissing,
        };
    };

    if cli_config_disables_update_check(&runtime.paths.hyprlayer_config_file).await {
        write_record(app_data_dir, app_version);
        tracing::info!("skipping automatic hyprlayer CLI update: disableUpdateCheck is enabled");
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::DisabledInConfig,
        };
    }

    let origin = detect_install_origin(&exe_path, &runtime.environment);
    if !origin.supports_auto_update() {
        write_record(app_data_dir, app_version);
        tracing::info!(
            "skipping automatic hyprlayer CLI update: install origin {} is left to Settings",
            origin.as_str()
        );
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::UnsupportedOrigin { origin },
        };
    }

    let _ = runtime.events.send(RuntimeEvent::BinariesChanged);

    let (current_str, target_str) = match check_target_version(
        origin,
        &runtime.binaries,
        home_dir,
        t.check,
    )
    .await
    {
        TargetCheck::Available { current, target } => (current.or(status.version), target),
        TargetCheck::UpToDate { current } => match Semver::parse(&current) {
            Some(parsed) if parsed < floor => {
                write_below_floor_backoff(app_data_dir, app_version);
                tracing::info!(
                    "skipping automatic hyprlayer CLI update: newest version {current} is below {MIN_AUTO_UPDATE_CLI_STR}"
                );
                return CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::TargetBelowFloor {
                        current: Some(current.clone()),
                        target: current,
                        min: MIN_AUTO_UPDATE_CLI_STR.into(),
                    },
                };
            }
            Some(_) => {
                write_record(app_data_dir, app_version);
                tracing::info!("hyprlayer CLI is already up to date ({current})");
                return CliAutoUpdateOutcome::UpToDate { version: current };
            }
            None => {
                let detail = format!("could not parse reported CLI version {current:?}");
                tracing::warn!("automatic hyprlayer CLI update skipped: {detail}");
                return CliAutoUpdateOutcome::Failed { detail };
            }
        },
        TargetCheck::Failed(detail) => {
            tracing::warn!("automatic hyprlayer CLI update check failed: {detail}");
            return CliAutoUpdateOutcome::Failed { detail };
        }
    };

    let Some(target) = Semver::parse(&target_str) else {
        let detail = format!("could not parse target CLI version {target_str:?}");
        tracing::warn!("automatic hyprlayer CLI update skipped: {detail}");
        return CliAutoUpdateOutcome::Failed { detail };
    };
    if target < floor {
        write_below_floor_backoff(app_data_dir, app_version);
        tracing::info!(
            "skipping automatic hyprlayer CLI update: available version {target_str} is below {MIN_AUTO_UPDATE_CLI_STR}"
        );
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::TargetBelowFloor {
                current: current_str,
                target: target_str,
                min: MIN_AUTO_UPDATE_CLI_STR.into(),
            },
        };
    }
    if current_str
        .as_deref()
        .and_then(Semver::parse)
        .is_some_and(|current| target <= current)
    {
        let version = current_str.unwrap_or(target_str);
        write_record(app_data_dir, app_version);
        tracing::info!("hyprlayer CLI is already up to date ({version})");
        return CliAutoUpdateOutcome::UpToDate { version };
    }

    if let Err(detail) = prefetch_package(origin, &runtime.binaries, home_dir, t.upgrade).await {
        tracing::warn!("automatic hyprlayer CLI prefetch failed: {detail}");
        return CliAutoUpdateOutcome::Failed { detail };
    }

    let hold = match try_acquire_upgrade_hold(runtime, t.busy_window, t.busy_poll).await {
        Ok(Some(hold)) => hold,
        Ok(None) => {
            tracing::info!("deferring automatic hyprlayer CLI update: CLI remained busy");
            return CliAutoUpdateOutcome::Skipped {
                skip: CliAutoUpdateSkip::CliBusy,
            };
        }
        Err(detail) => {
            tracing::warn!("automatic hyprlayer CLI update failed: {detail}");
            return CliAutoUpdateOutcome::Failed { detail };
        }
    };

    let fresh = runtime.binaries.status(BinaryKind::Hyprlayer).await;
    if fresh.overridden {
        write_record(app_data_dir, app_version);
        drop(hold);
        return CliAutoUpdateOutcome::Skipped {
            skip: CliAutoUpdateSkip::UserOverride,
        };
    }
    if let Some(version) = fresh.version.as_deref()
        && Semver::parse(version).is_some_and(|now| now >= target)
    {
        write_record(app_data_dir, app_version);
        drop(hold);
        tracing::info!("hyprlayer CLI was already updated ({version})");
        return CliAutoUpdateOutcome::UpToDate {
            version: version.to_string(),
        };
    }

    let upgrade_exec =
        match build_unattended_upgrade(origin, &target_str, &runtime.binaries, home_dir, t.upgrade)
            .await
        {
            Ok(exec) => exec.holding(hold.clone()),
            Err(detail) => {
                drop(hold);
                tracing::warn!("automatic hyprlayer CLI update failed: {detail}");
                return CliAutoUpdateOutcome::Failed { detail };
            }
        };

    let ran = upgrade_exec.run_unchecked().await;
    runtime.binaries.invalidate(BinaryKind::Hyprlayer).await;
    drop(hold);
    runtime.binaries.redetect().await;
    let after = runtime.binaries.status(BinaryKind::Hyprlayer).await;

    match ran {
        Ok(out) if out.exit_code == Some(0) => {
            let landed = after.version.as_deref().and_then(Semver::parse);
            if landed.is_some_and(|v| v >= target) {
                let to = after.version.unwrap_or(target_str);
                write_record(app_data_dir, app_version);
                tracing::info!(
                    "hyprlayer CLI updated automatically ({} -> {}, {})",
                    current_str.as_deref().unwrap_or("unknown"),
                    to,
                    origin.as_str()
                );
                CliAutoUpdateOutcome::Updated {
                    from: current_str,
                    to,
                    origin,
                }
            } else {
                let detail = format!(
                    "upgrade exited 0 but hyprlayer is at {} (expected {target_str})",
                    after.version.as_deref().unwrap_or("unknown")
                );
                tracing::warn!("automatic hyprlayer CLI update failed: {detail}");
                CliAutoUpdateOutcome::Failed { detail }
            }
        }
        Ok(out) => {
            let detail = format!(
                "{} upgrade exited {:?}: {}",
                origin.as_str(),
                out.exit_code,
                first_error_line(&out.stderr, &out.stdout)
            );
            tracing::warn!("automatic hyprlayer CLI update failed: {detail}");
            CliAutoUpdateOutcome::Failed { detail }
        }
        Err(e) => {
            let detail = format!("{} upgrade failed: {e}", origin.as_str());
            tracing::warn!("automatic hyprlayer CLI update failed: {detail}");
            CliAutoUpdateOutcome::Failed { detail }
        }
    }
}
