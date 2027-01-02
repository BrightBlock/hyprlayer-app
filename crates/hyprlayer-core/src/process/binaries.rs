use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use hyprlayer_models::RuntimeEvent;
use serde::{Deserialize, Serialize};
use tokio::sync::{
    Mutex as AsyncMutex, OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock,
    broadcast, watch,
};

use crate::error::{CoreError, Result};
use crate::process::{Exec, RunHold, stop_watch, try_lock_exclusive};

const CLI_UPDATE_WAIT: Duration = Duration::from_secs(2);
const DEFAULT_CLI_CONFIG_WAIT: Duration = Duration::from_secs(30);
const CLI_CONFIG_WAIT_ENV: &str = "HYPRLAYER_CLI_CONFIG_WAIT_SECS";
const DEFAULT_CLI_SYNC_LOCK: Duration = Duration::from_secs(15);
const CLI_SYNC_LOCK_ENV: &str = "HYPRLAYER_CLI_SYNC_LOCK_SECS";
const CLI_CONFIG_LOCK_POLL: Duration = Duration::from_millis(100);
pub const RECOMMENDED_CLI: (&str, [u64; 3]) = ("1.6.6", [1, 6, 6]);

pub type MachinePath = Arc<dyn Fn() -> Option<OsString> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BinaryKind {
    Hyprlayer,
    Claude,
    OpenCode,
    Codex,
    Antigravity,
    Gh,
    Git,
    Ollama,
}

impl BinaryKind {
    pub const ALL: [BinaryKind; 8] = [
        BinaryKind::Hyprlayer,
        BinaryKind::Claude,
        BinaryKind::OpenCode,
        BinaryKind::Codex,
        BinaryKind::Antigravity,
        BinaryKind::Gh,
        BinaryKind::Git,
        BinaryKind::Ollama,
    ];

    pub const INSTALLABLE: [BinaryKind; 6] = [
        BinaryKind::Hyprlayer,
        BinaryKind::Git,
        BinaryKind::Claude,
        BinaryKind::Codex,
        BinaryKind::Antigravity,
        BinaryKind::OpenCode,
    ];

    pub fn command_name(self) -> &'static str {
        match self {
            BinaryKind::Hyprlayer => "hyprlayer",
            BinaryKind::Claude => "claude",
            BinaryKind::OpenCode => "opencode",
            BinaryKind::Codex => "codex",
            BinaryKind::Antigravity => "agy",
            BinaryKind::Gh => "gh",
            BinaryKind::Git => "git",
            BinaryKind::Ollama => "ollama",
        }
    }

    pub fn winget_id(self) -> Option<&'static str> {
        match self {
            BinaryKind::Hyprlayer => Some("BrightBlock.Hyprlayer"),
            BinaryKind::Git => Some("Git.Git"),
            BinaryKind::Claude => Some("Anthropic.ClaudeCode"),
            BinaryKind::Codex => Some("OpenAI.Codex"),
            BinaryKind::Antigravity => Some("Google.AntigravityCLI"),
            BinaryKind::OpenCode => Some("Anomaly.OpenCode"),
            BinaryKind::Gh | BinaryKind::Ollama => None,
        }
    }

    // WHY: winget's `codex` name is a link, which Windows refuses without Developer Mode; what is left
    // is the file under the name OpenAI released it as.
    fn released_files(self) -> &'static [&'static str] {
        match self {
            BinaryKind::Codex if cfg!(windows) => &CODEX_RELEASES,
            _ => &[],
        }
    }

    fn min_version(self) -> Option<(&'static str, [u64; 3])> {
        match self {
            BinaryKind::Claude => Some(("2.1.0", [2, 1, 0])),
            // OpenCode 2's server API; 1.x (`opencode-ai`) speaks the retired v1 API.
            BinaryKind::OpenCode => Some(("2.4.0", [2, 4, 0])),
            BinaryKind::Codex => Some(("0.155.1", [0, 155, 1])),
            BinaryKind::Antigravity => Some(("1.6.4", [1, 6, 4])),
            _ => None,
        }
    }

    pub fn recommended_version(self) -> Option<(&'static str, [u64; 3])> {
        match self {
            BinaryKind::Hyprlayer => Some(RECOMMENDED_CLI),
            _ => None,
        }
    }

    fn requires_version(self) -> bool {
        matches!(self, BinaryKind::Hyprlayer)
    }

    /// A version that doesn't parse can't be told from an unsupported one, so it is refused.
    fn refuses_unknown_version(self) -> bool {
        matches!(self, BinaryKind::OpenCode)
    }

    pub fn optional(self) -> bool {
        matches!(
            self,
            BinaryKind::Gh
                | BinaryKind::Claude
                | BinaryKind::OpenCode
                | BinaryKind::Codex
                | BinaryKind::Antigravity
                | BinaryKind::Ollama
        )
    }
}

const CODEX_RELEASES: [&str; 2] = [
    "codex-x86_64-pc-windows-msvc.exe",
    "codex-aarch64-pc-windows-msvc.exe",
];

// WHY: cmd and PowerShell run `codex.cmd`; Git Bash skips `.cmd` files, so it needs the script beside it. Both
// name the file winget replaces on an upgrade, where a hard link would keep the old version.
fn codex_commands(released: &str) -> [(&'static str, String); 2] {
    [
        (
            "codex.cmd",
            format!(
                "@if not exist \"%~dp0{released}\" (echo Codex is not installed. Install it again with: winget install OpenAI.Codex 1>&2 & exit /b 1)\r\n@\"%~dp0{released}\" %*\r\n"
            ),
        ),
        (
            "codex",
            format!("#!/bin/sh\nexec \"${{0%/*}}/{released}\" \"$@\"\n"),
        ),
    ]
}

fn is_our_codex_command(path: &Path) -> bool {
    const LONGEST: u64 = 1024;
    let small = std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() < LONGEST);
    let text = small.then(|| std::fs::read_to_string(path).ok()).flatten();
    text.is_some_and(|text| {
        CODEX_RELEASES
            .into_iter()
            .flat_map(codex_commands)
            .any(|(name, ours)| path.file_name() == Some(name.as_ref()) && text == ours)
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum BinaryState {
    Ok,
    Missing,
    TooOld { min: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BinaryStatus {
    pub kind: BinaryKind,
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
    pub state: BinaryState,
    pub optional: bool,
    pub overridden: bool,
}

impl BinaryStatus {
    pub fn is_at_least(&self, min: [u64; 3]) -> bool {
        let version = self.version.as_deref().and_then(parse_semver);
        self.state == BinaryState::Ok && version.is_some_and(|version| version >= min)
    }

    pub fn recommended_update(&self) -> Option<&'static str> {
        let (version, min) = self.kind.recommended_version()?;
        (self.state == BinaryState::Ok && !self.is_at_least(min)).then_some(version)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryFingerprint {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
}

/// A probe's answer and the file it was asked of.
#[derive(Clone)]
struct Probed {
    status: BinaryStatus,
    file: Option<BinaryFingerprint>,
}

struct CliReadHold(#[allow(dead_code)] OwnedRwLockReadGuard<()>);

impl RunHold for CliReadHold {}

struct CliConfigWriteHold {
    activity: Arc<std::sync::Mutex<Option<String>>>,
    activity_file: Option<PathBuf>,
    _file_lock: Option<std::fs::File>,
    _in_process: OwnedMutexGuard<()>,
}

impl Drop for CliConfigWriteHold {
    fn drop(&mut self) {
        *self
            .activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if let Some(path) = &self.activity_file {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl RunHold for CliConfigWriteHold {}

pub struct BinaryResolver {
    augmented_path: RwLock<OsString>,
    overrides: RwLock<HashMap<BinaryKind, PathBuf>>,
    cache: RwLock<HashMap<BinaryKind, Probed>>,
    generation: AtomicU64,
    cwd: PathBuf,
    #[cfg_attr(not(unix), allow(dead_code))]
    shell: Option<OsString>,
    machine_path: Option<MachinePath>,
    winget_packages: Option<PathBuf>,
    // WHY: only try_write_owned may take the write side; callers such as project
    // removal re-enter read_owned while already holding a read guard.
    cli_gate: Arc<RwLock<()>>,
    cli_config_lock: Arc<AsyncMutex<()>>,
    cli_config_activity: Arc<std::sync::Mutex<Option<String>>>,
    cli_config_lock_path: Option<PathBuf>,
    cli_config_wait: Duration,
    cli_sync_lock: Duration,
    pub(crate) first_agent_install: RwLock<()>,
    changed: OnceLock<broadcast::Sender<RuntimeEvent>>,
}

impl BinaryResolver {
    pub fn initialize(
        environment: &crate::env::RuntimeEnvironment,
        overrides: HashMap<BinaryKind, PathBuf>,
        machine_path: Option<MachinePath>,
    ) -> Self {
        let mut segments: Vec<PathBuf> = Vec::new();
        if let Some(process_path) = environment.var("PATH") {
            segments.extend(
                env::split_paths(process_path).filter(|p| !super::appimage::is_appdir_path(p)),
            );
        }
        segments.extend(well_known_dirs(environment));

        Self {
            augmented_path: RwLock::new(join_deduped(segments)),
            overrides: RwLock::new(overrides),
            cache: RwLock::new(HashMap::new()),
            generation: AtomicU64::new(0),
            cwd: environment.process_cwd.clone(),
            shell: environment.var("SHELL").map(OsString::from),
            machine_path,
            winget_packages: environment
                .var("LOCALAPPDATA")
                .map(|local| Path::new(local).join("Microsoft/WinGet/Packages")),
            cli_gate: Arc::new(RwLock::new(())),
            cli_config_lock: Arc::new(AsyncMutex::new(())),
            cli_config_activity: Arc::new(std::sync::Mutex::new(None)),
            cli_config_lock_path: None,
            cli_config_wait: environment
                .var(CLI_CONFIG_WAIT_ENV)
                .and_then(|v| v.to_string_lossy().trim().parse::<u64>().ok())
                .filter(|&secs| secs > 0)
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_CLI_CONFIG_WAIT),
            cli_sync_lock: environment
                .var(CLI_SYNC_LOCK_ENV)
                .and_then(|v| v.to_string_lossy().trim().parse::<u64>().ok())
                .filter(|&secs| secs > 0)
                .map(Duration::from_secs)
                .unwrap_or(DEFAULT_CLI_SYNC_LOCK),
            first_agent_install: RwLock::new(()),
            changed: OnceLock::new(),
        }
    }

    pub fn with_cli_config_lock(mut self, path: PathBuf) -> Self {
        self.cli_config_lock_path = Some(path);
        self
    }

    pub fn cli_config_wait(&self) -> Duration {
        self.cli_config_wait
    }

    pub fn cli_sync_lock(&self) -> Duration {
        self.cli_sync_lock
    }

    pub fn try_enter_cli_config_write(
        &self,
        activity: Option<&str>,
    ) -> Result<Option<Arc<dyn RunHold>>> {
        let Ok(in_process) = self.cli_config_lock.clone().try_lock_owned() else {
            return Ok(None);
        };
        let file_lock = match &self.cli_config_lock_path {
            Some(path) => match try_lock_exclusive(path)? {
                Some(file) => Some(file),
                None => return Ok(None),
            },
            None => None,
        };
        Ok(Some(
            self.finish_cli_config_hold(in_process, file_lock, activity),
        ))
    }

    pub fn current_cli_config_activity(&self) -> Option<String> {
        let in_proc = self
            .cli_config_activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        in_proc.or_else(|| {
            let path = self
                .cli_config_lock_path
                .as_ref()?
                .with_extension("activity");
            std::fs::read_to_string(path)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
    }

    fn finish_cli_config_hold(
        &self,
        in_process: OwnedMutexGuard<()>,
        file_lock: Option<std::fs::File>,
        activity: Option<&str>,
    ) -> Arc<dyn RunHold> {
        *self
            .cli_config_activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = activity.map(str::to_string);
        let activity_file = self
            .cli_config_lock_path
            .as_ref()
            .map(|p| p.with_extension("activity"));
        if let Some(path) = &activity_file {
            match activity {
                Some(text) => {
                    let _ = std::fs::write(path, text);
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        Arc::new(CliConfigWriteHold {
            activity: self.cli_config_activity.clone(),
            activity_file,
            _file_lock: file_lock,
            _in_process: in_process,
        })
    }

    pub async fn enter_cli_config_write(
        &self,
        activity: Option<&str>,
        wait: Duration,
    ) -> Result<Arc<dyn RunHold>> {
        let mut stop = stop_watch();
        if stop.borrow().is_some() {
            return Err(CoreError::RuntimeStopped);
        }
        let deadline = tokio::time::Instant::now() + wait;
        let in_process = {
            let lock_fut = self.cli_config_lock.clone().lock_owned();
            tokio::pin!(lock_fut);
            loop {
                tokio::select! {
                    guard = &mut lock_fut => break guard,
                    () = tokio::time::sleep_until(deadline) => {
                        return Err(CoreError::CliBusy {
                            activity: self.current_cli_config_activity(),
                        });
                    }
                    _ = stop.changed() => {
                        if stop.borrow().is_some() {
                            return Err(CoreError::RuntimeStopped);
                        }
                    }
                }
            }
        };
        let file_lock = match &self.cli_config_lock_path {
            Some(path) => loop {
                if stop.borrow().is_some() {
                    return Err(CoreError::RuntimeStopped);
                }
                if let Some(file) = try_lock_exclusive(path)? {
                    break Some(file);
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(CoreError::CliBusy {
                        activity: self.current_cli_config_activity(),
                    });
                }
                let step = CLI_CONFIG_LOCK_POLL.min(deadline.saturating_duration_since(now));
                tokio::select! {
                    () = tokio::time::sleep(step) => {}
                    _ = stop.changed() => {}
                }
            },
            None => None,
        };
        Ok(self.finish_cli_config_hold(in_process, file_lock, activity))
    }

    pub async fn enter_cli_config_write_default(
        &self,
        activity: Option<&str>,
    ) -> Result<Arc<dyn RunHold>> {
        self.enter_cli_config_write(activity, self.cli_config_wait)
            .await
    }

    pub async fn wait_cli_config_write_unbounded(
        &self,
        activity: Option<&str>,
    ) -> Result<Arc<dyn RunHold>> {
        let (_tx, mut cancel) = watch::channel(false);
        self.wait_cli_config_write(activity, &mut cancel, |_| {})
            .await
    }

    pub async fn wait_cli_config_write(
        &self,
        activity: Option<&str>,
        cancel: &mut watch::Receiver<bool>,
        mut on_wait: impl FnMut(Option<&str>),
    ) -> Result<Arc<dyn RunHold>> {
        let mut stop = stop_watch();
        if *cancel.borrow() {
            return Err(CoreError::ProjectAddCancelled);
        }
        if stop.borrow().is_some() {
            return Err(CoreError::RuntimeStopped);
        }
        let in_process = match self.cli_config_lock.clone().try_lock_owned() {
            Ok(guard) => guard,
            Err(_) => {
                on_wait(self.current_cli_config_activity().as_deref());
                let lock_fut = self.cli_config_lock.clone().lock_owned();
                tokio::pin!(lock_fut);
                loop {
                    tokio::select! {
                        guard = &mut lock_fut => break guard,
                        _ = cancel.changed() => {
                            if *cancel.borrow() {
                                return Err(CoreError::ProjectAddCancelled);
                            }
                        }
                        _ = stop.changed() => {
                            if stop.borrow().is_some() {
                                return Err(CoreError::RuntimeStopped);
                            }
                        }
                    }
                }
            }
        };
        let file_lock = match &self.cli_config_lock_path {
            Some(path) => {
                let mut announced: Option<Option<String>> = None;
                loop {
                    if *cancel.borrow() {
                        return Err(CoreError::ProjectAddCancelled);
                    }
                    if stop.borrow().is_some() {
                        return Err(CoreError::RuntimeStopped);
                    }
                    if let Some(file) = try_lock_exclusive(path)? {
                        break Some(file);
                    }
                    let current = self.current_cli_config_activity();
                    if announced.as_ref() != Some(&current) {
                        on_wait(current.as_deref());
                        announced = Some(current);
                    }
                    tokio::select! {
                        () = tokio::time::sleep(CLI_CONFIG_LOCK_POLL) => {}
                        _ = cancel.changed() => {}
                        _ = stop.changed() => {}
                    }
                }
            }
            None => None,
        };
        Ok(self.finish_cli_config_hold(in_process, file_lock, activity))
    }

    pub fn announce_to(&self, events: broadcast::Sender<RuntimeEvent>) {
        let _ = self.changed.set(events);
    }

    pub async fn refresh_cli(&self) {
        self.invalidate(BinaryKind::Hyprlayer).await;
        self.redetect().await;
        if let Some(events) = self.changed.get() {
            let _ = events.send(RuntimeEvent::BinariesChanged);
        }
    }

    pub async fn refresh_path(&self) -> bool {
        #[cfg(unix)]
        let from_shell = match capture_login_shell_path(self.shell.as_deref()).await {
            Some(path) => {
                self.add_to_path("login shell", env::split_paths(&path))
                    .await
            }
            None => false,
        };
        #[cfg(not(unix))]
        let from_shell = false;
        let from_machine = self.read_machine_path().await;
        let added = from_shell || from_machine;
        if added {
            self.generation.fetch_add(1, Ordering::SeqCst);
            self.cache.write().await.clear();
        }
        added
    }

    pub async fn read_machine_path(&self) -> bool {
        let machine = self.machine_path.as_ref().and_then(|read| read());
        let dirs = machine
            .iter()
            .flat_map(env::split_paths)
            .chain(self.winget_package_dirs())
            .filter(|dir| dir.is_absolute());
        self.add_to_path("this machine", dirs).await
    }

    fn winget_package_dirs(&self) -> Vec<PathBuf> {
        let ids = BinaryKind::INSTALLABLE.map(BinaryKind::winget_id);
        let installed = |dir: &std::fs::DirEntry| {
            let name = dir.file_name();
            name.to_string_lossy()
                .split_once('_')
                .is_some_and(|(id, _)| ids.contains(&Some(id)))
        };
        self.winget_packages
            .as_ref()
            .and_then(|packages| std::fs::read_dir(packages).ok())
            .into_iter()
            .flat_map(|entries| entries.flatten().filter(installed))
            .map(|dir| dir.path())
            .collect()
    }

    async fn add_to_path(&self, source: &str, dirs: impl Iterator<Item = PathBuf>) -> bool {
        let mut current = self.augmented_path.write().await;
        let known: Vec<PathBuf> = env::split_paths(&*current).collect();
        let mut seen: std::collections::HashSet<PathBuf> = known.iter().cloned().collect();
        let added: Vec<PathBuf> = dirs
            .filter(|dir| !dir.as_os_str().is_empty() && seen.insert(dir.clone()))
            .collect();
        let Some(merged) = env::join_paths(known.iter().chain(&added))
            .ok()
            .filter(|_| !added.is_empty())
        else {
            return false;
        };
        *current = merged;
        let added: Vec<String> = added.iter().map(|dir| dir.display().to_string()).collect();
        tracing::info!("{source} added to PATH: {}", added.join(", "));
        true
    }

    pub async fn augmented_path(&self) -> OsString {
        self.augmented_path.read().await.clone()
    }

    /// What a child merges over the inherited env: the augmented `PATH`, then
    /// `overlay`. git needs it too: its filters, hooks and helpers resolve on it.
    pub async fn child_env(&self, overlay: Vec<(String, String)>) -> Vec<(String, String)> {
        let path = self.augmented_path().await.to_string_lossy().into_owned();
        std::iter::once(("PATH".to_string(), path))
            .chain(overlay)
            .collect()
    }

    pub async fn resolve_command(&self, name: &str) -> Option<PathBuf> {
        let path = self.augmented_path.read().await.clone();
        which_in_augmented(name, &[], &path, &self.cwd)
    }

    pub async fn enter_cli_command(&self, command_timeout: Duration) -> Result<Arc<dyn RunHold>> {
        self.enter_cli_command_for(command_timeout.min(CLI_UPDATE_WAIT))
            .await
    }

    pub async fn enter_cli_command_for(&self, wait: Duration) -> Result<Arc<dyn RunHold>> {
        tokio::time::timeout(wait, self.cli_gate.clone().read_owned())
            .await
            .map(|guard| Arc::new(CliReadHold(guard)) as Arc<dyn RunHold>)
            .map_err(|_| CoreError::CliUpdating)
    }

    pub fn try_lock_cli_update(&self) -> Option<OwnedRwLockWriteGuard<()>> {
        self.cli_gate.clone().try_write_owned().ok()
    }

    pub async fn invalidate(&self, kind: BinaryKind) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.write().await.remove(&kind);
    }

    pub async fn resolve(&self, kind: BinaryKind) -> Option<PathBuf> {
        if let Some(p) = self.overrides.read().await.get(&kind) {
            return Some(p.clone());
        }
        let path = self.augmented_path.read().await.clone();
        let released = kind.released_files();
        which_in_augmented(kind.command_name(), released, &path, &self.cwd)
    }

    pub async fn path_instead_of(&self, command: &str) -> Option<String> {
        let kind = BinaryKind::ALL
            .into_iter()
            .find(|kind| kind.command_name() == command)?;
        let released = self.released_path(kind).await?;
        Some(released.display().to_string())
    }

    async fn released_path(&self, kind: BinaryKind) -> Option<PathBuf> {
        let released = kind.released_files();
        self.resolve(kind).await.filter(|path| {
            released
                .iter()
                .any(|name| path.file_name() == Some(name.as_ref()))
        })
    }

    pub async fn needs_command(&self, kind: BinaryKind) -> bool {
        self.released_path(kind).await.is_some() && self.misses_in_a_new_terminal(kind)
    }

    fn misses_in_a_new_terminal(&self, kind: BinaryKind) -> bool {
        let Some(path) = self.machine_path.as_ref().and_then(|read| read()) else {
            return false;
        };
        let first = which::which_in_all(kind.command_name(), Some(path), &self.cwd)
            .ok()
            .and_then(|mut hits| hits.next());
        first.is_none_or(|hit| {
            let beside = |name: &str| hit.with_file_name(name).is_file();
            is_our_codex_command(&hit)
                && !(beside("codex") && kind.released_files().iter().any(|name| beside(name)))
        })
    }

    pub async fn add_command(&self, kind: BinaryKind) -> Result<()> {
        let released = match self.released_path(kind).await {
            Some(path) if self.misses_in_a_new_terminal(kind) => path,
            _ => return Ok(()),
        };
        let name = released.file_name().unwrap_or_default().to_string_lossy();
        for (command, text) in codex_commands(&name) {
            let file = released.with_file_name(command);
            if !file.exists() || is_our_codex_command(&file) {
                std::fs::write(file, text)?;
            }
        }
        if !self.misses_in_a_new_terminal(kind) {
            return Ok(());
        }
        Err(crate::CoreError::ToolHasNoCommand {
            name: kind.command_name().into(),
            path: released.display().to_string(),
        })
    }

    /// Where `kind` resolves to a runnable file, and when that file last
    /// changed: enough to notice an install without running anything.
    pub async fn fingerprint(&self, kind: BinaryKind) -> Option<BinaryFingerprint> {
        let path = self.resolve(kind).await.filter(|p| is_runnable(p))?;
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        Some(BinaryFingerprint { path, modified })
    }

    pub async fn require(&self, kind: BinaryKind) -> Result<PathBuf> {
        let status = self.status(kind).await;
        match (&status.state, &status.path) {
            (BinaryState::Ok, Some(path)) => Ok(PathBuf::from(path)),
            (BinaryState::TooOld { .. }, _) if kind == BinaryKind::OpenCode => {
                Err(crate::CoreError::OpencodeUnsupported {
                    found: status
                        .version
                        .unwrap_or_else(|| "of an unknown version".into()),
                })
            }
            (BinaryState::TooOld { min }, _) => Err(crate::CoreError::BinaryTooOld {
                name: kind.command_name().into(),
                found: status.version.unwrap_or_else(|| "unknown".into()),
                min: min.clone(),
            }),
            _ => Err(crate::CoreError::BinaryMissing {
                name: kind.command_name().into(),
            }),
        }
    }

    pub(crate) async fn last_answer(
        &self,
        kind: BinaryKind,
    ) -> Option<(Option<BinaryFingerprint>, BinaryState)> {
        let cache = self.cache.read().await;
        cache
            .get(&kind)
            .map(|hit| (hit.file.clone(), hit.status.state.clone()))
    }

    pub async fn status(&self, kind: BinaryKind) -> BinaryStatus {
        let cached = self.cache.read().await.get(&kind).cloned();
        if let Some(hit) = cached
            && hit.file == self.fingerprint(kind).await
        {
            return hit.status;
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let file = self.fingerprint(kind).await;
        let status = self.probe(kind).await;
        // A runnable file that printed no version is a failed probe (a timeout, a shim with no
        // version set), not an answer: caching it would refuse a version floor until redetect.
        let answered = status.path.is_none() || status.version.is_some();
        if answered && generation == self.generation.load(Ordering::SeqCst) {
            let probed = Probed {
                status: status.clone(),
                file,
            };
            self.cache.write().await.insert(kind, probed);
        }
        status
    }

    // WHY: probed each time, since a tool can be updated while the server runs and `status` keeps its answer.
    pub(crate) async fn found(&self, kind: BinaryKind) -> Option<(PathBuf, Option<[u64; 3]>)> {
        let status = self.probe(kind).await;
        let version = status.version.as_deref().and_then(parse_semver);
        status.path.map(|path| (PathBuf::from(path), version))
    }

    pub async fn status_all(&self) -> Vec<BinaryStatus> {
        let [a, b, c, d, e, f, g, h] = BinaryKind::ALL;
        let (a, b, c, d, e, f, g, h) = tokio::join!(
            self.status(a),
            self.status(b),
            self.status(c),
            self.status(d),
            self.status(e),
            self.status(f),
            self.status(g),
            self.status(h)
        );
        vec![a, b, c, d, e, f, g, h]
    }

    pub async fn set_override(&self, kind: BinaryKind, path: Option<PathBuf>) {
        let mut overrides = self.overrides.write().await;
        match path {
            Some(p) => {
                overrides.insert(kind, p);
            }
            None => {
                overrides.remove(&kind);
            }
        }
        drop(overrides);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.write().await.remove(&kind);
    }

    pub async fn redetect(&self) {
        // A tool installed since startup may sit in a directory only the
        // shell's rc files add, which the `PATH` captured at startup lacks.
        self.refresh_path().await;
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.write().await.clear();
    }

    async fn probe(&self, kind: BinaryKind) -> BinaryStatus {
        let overridden = self.overrides.read().await.contains_key(&kind);
        let Some(path) = self.resolve(kind).await else {
            return missing_status(kind, overridden);
        };
        // `resolve` takes an override on trust, so a directory, a deleted file, or a
        // non-executable can reach here. Only `hyprlayer` requires a version, so for
        // every other kind an unrunnable path would otherwise probe to `None` and
        // fall through `state_for` to `Ok` — reported as "Found" with no version.
        if !is_runnable(&path) {
            return missing_status(kind, overridden);
        }

        let version = probe_version(&path).await;
        let state = state_for(kind, version.as_deref());
        if state == BinaryState::Missing {
            return missing_status(kind, overridden);
        }

        BinaryStatus {
            kind,
            name: kind.command_name().into(),
            path: Some(path.display().to_string()),
            version,
            state,
            optional: kind.optional(),
            overridden,
        }
    }
}

#[cfg(unix)]
fn is_runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_runnable(path: &Path) -> bool {
    path.is_file()
}

fn missing_status(kind: BinaryKind, overridden: bool) -> BinaryStatus {
    BinaryStatus {
        kind,
        name: kind.command_name().into(),
        path: None,
        version: None,
        state: BinaryState::Missing,
        optional: kind.optional(),
        overridden,
    }
}

fn state_for(kind: BinaryKind, version: Option<&str>) -> BinaryState {
    match (version, kind.min_version()) {
        (Some(v), Some((min_str, min))) => {
            let parsed = parse_semver(v);
            if parsed.is_some_and(|found| found < min)
                || (parsed.is_none() && kind.refuses_unknown_version())
            {
                BinaryState::TooOld {
                    min: min_str.to_string(),
                }
            } else {
                BinaryState::Ok
            }
        }
        (None, _) if kind.requires_version() => BinaryState::Missing,
        (None, Some((min_str, _))) if kind.refuses_unknown_version() => BinaryState::TooOld {
            min: min_str.to_string(),
        },
        _ => BinaryState::Ok,
    }
}

fn join_deduped(mut segments: Vec<PathBuf>) -> OsString {
    let mut seen = std::collections::HashSet::new();
    segments.retain(|p| !p.as_os_str().is_empty() && seen.insert(p.clone()));
    env::join_paths(segments).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

fn is_cargo_build_dir(dir: &Path) -> bool {
    dir.join(".fingerprint").is_dir() || dir.join(".cargo-lock").is_file()
}

// Exclude Cargo output without blacklisting install dirs such as /usr/bin.
fn build_artifact_dirs(exe: Option<&Path>) -> Vec<PathBuf> {
    let Some(dir) = exe.and_then(Path::parent) else {
        return Vec::new();
    };
    let root = match dir.file_name() {
        Some(name) if name == "deps" => dir.parent().unwrap_or(dir),
        _ => dir,
    };
    if !is_cargo_build_dir(root) {
        return Vec::new();
    }
    [root.to_path_buf(), root.join("deps")]
        .into_iter()
        .filter_map(|d| d.canonicalize().ok())
        .collect()
}

fn which_in_augmented(
    name: &str,
    released: &[&str],
    augmented_path: &OsString,
    cwd: &Path,
) -> Option<PathBuf> {
    let forbidden = build_artifact_dirs(env::current_exe().ok().as_deref());
    let is_build_artifact = |p: &PathBuf| {
        if forbidden.is_empty() {
            return false;
        }
        p.canonicalize()
            .ok()
            .and_then(|c| c.parent().map(PathBuf::from))
            .is_some_and(|parent| forbidden.contains(&parent))
    };

    let exe = cfg!(windows).then(|| format!("{name}.exe"));
    exe.into_iter()
        .chain([name.to_string()])
        .chain(released.iter().map(|file| file.to_string()))
        .find_map(|file| {
            which::which_in_all(file, Some(augmented_path), cwd)
                .ok()?
                .find(|p| {
                    !is_build_artifact(p)
                        && !only_opens_apples_installer(p)
                        && !(cfg!(windows) && is_our_codex_command(p))
                })
        })
}

// WHY: every Mac has a `/usr/bin/git`. Without Apple's developer tools, running it opens Apple's install
// window instead of git. Their folder is the one `xcode-select` picks, and an emptied one can stay behind.
fn only_opens_apples_installer(path: &Path) -> bool {
    const DEFAULTS: [&str; 2] = [
        "/Library/Developer/CommandLineTools",
        "/Applications/Xcode.app/Contents/Developer",
    ];
    const CHOSEN: &str = "/var/db/xcode_select_link";
    let has_git = |dir: &str| Path::new(dir).join("usr/bin/git").is_file();
    cfg!(target_os = "macos")
        && path == Path::new("/usr/bin/git")
        && match Path::new(CHOSEN).is_symlink() {
            true => !has_git(CHOSEN),
            false => !DEFAULTS.into_iter().any(has_git),
        }
}

// XDG_DATA_HOME/APPDATA/LOCALAPPDATA are read from the supplied `RuntimeEnvironment`
// rather than via `dirs::data_dir()`/`dirs::data_local_dir()`, which would read the
// process environment ambiently; the fallbacks below mirror what those functions
// compute from the same variables.
fn well_known_dirs(environment: &crate::env::RuntimeEnvironment) -> Vec<PathBuf> {
    let home = &environment.home_dir;
    let common = [
        ".local/bin",
        ".cargo/bin",
        ".claude/local",
        ".opencode/bin",
        ".bun/bin",
        ".volta/bin",
    ]
    .into_iter()
    .map(|seg| home.join(seg));

    #[cfg(target_os = "macos")]
    let platform = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    #[cfg(target_os = "windows")]
    let platform = [
        environment
            .var("LOCALAPPDATA")
            .map(|local| PathBuf::from(local).join("Programs")),
        Some(home.join("scoop").join("shims")),
        environment.var("LOCALAPPDATA").map(|local| {
            PathBuf::from(local)
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
        }),
        environment
            .var("APPDATA")
            .map(|appdata| PathBuf::from(appdata).join("npm")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let platform = [
        Some(PathBuf::from("/usr/local/bin")),
        Some(PathBuf::from("/home/linuxbrew/.linuxbrew/bin")),
        Some(home.join(".linuxbrew").join("bin")),
        Some(PathBuf::from("/var/lib/flatpak/exports/bin")),
        Some(PathBuf::from("/snap/bin")),
        Some(home.join(".nix-profile").join("bin")),
        Some(
            environment
                .var("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share"))
                .join("flatpak")
                .join("exports")
                .join("bin"),
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    common.chain(platform).collect()
}

#[cfg(unix)]
async fn capture_login_shell_path(shell: Option<&std::ffi::OsStr>) -> Option<OsString> {
    use super::login_shell::{LoginCommand, login_command, speaks_sh};
    /// What a non-sh shell's profile prints comes before it, as sh prints it after the exec.
    const MARK: &str = "hyprlayer-login-path:";
    let shell = shell
        .map(PathBuf::from)
        .unwrap_or_else(|| "/bin/zsh".into());
    let sh = speaks_sh(&shell);
    let line = if sh {
        r#"printf %s "$PATH""#.to_string()
    } else {
        format!(r#"printf '%s%s' '{MARK}' "$PATH""#)
    };
    let LoginCommand { program, args } = login_command(&shell, &line, true);
    let output = Exec::new(program)
        .args(args)
        .timeout(Duration::from_secs(8))
        .run_unchecked()
        .await
        .ok()?;
    let path = if sh {
        Some(output.stdout.trim())
    } else {
        output.stdout.rsplit_once(MARK).map(|(_, path)| path.trim())
    };
    path.filter(|path| output.exit_code == Some(0) && !path.is_empty())
        .map(OsString::from)
}

pub(crate) async fn probe_version(path: &Path) -> Option<String> {
    let output = Exec::new(path)
        .arg("--version")
        .timeout(Duration::from_secs(5))
        .run_unchecked()
        .await
        .ok()?;
    if output.exit_code != Some(0) {
        return None;
    }
    let line = output.stdout.lines().next()?.trim();
    line.split_whitespace()
        .find(|tok| parse_semver(tok).is_some())
        .map(|s| s.to_string())
}

pub(crate) fn parse_semver(s: &str) -> Option<[u64; 3]> {
    let core = s.trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some([major, minor, patch])
}
