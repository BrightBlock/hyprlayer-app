use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agent_bundle::{self, AgentConflict};
use crate::error::{CoreError, Result};
use crate::process::binaries::{BinaryKind, BinaryResolver};
use crate::process::{Exec, ExecOutput, RunHold, lock_exclusive};

pub const SETUP_CLI: [u64; 3] = [1, 6, 6];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StorageSettings {
    pub thoughts_repo: Option<String>,
    pub repos_dir: Option<String>,
    pub global_dir: Option<String>,
    pub vault_path: Option<String>,
    pub vault_subpath: Option<String>,
    pub content_root: Option<String>,
    pub parent_page_id: Option<String>,
    pub database_id: Option<String>,
    pub space_id: Option<String>,
    pub type_id: Option<String>,
    pub api_token_env: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchemaFieldInfo {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub options: Option<Vec<String>>,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageInfo {
    pub backend: String,
    #[serde(default)]
    pub settings: StorageSettings,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub mapped_name: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub schema: Vec<SchemaFieldInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiStatus {
    pub agent_tool: Option<String>,
    pub installed: bool,
    pub location: Option<String>,
    pub platforms: Vec<AiPlatformStatus>,
    pub agents_installed_sha: Option<String>,
    pub last_agent_check: Option<f64>,
    pub assets_version: Option<String>,
    pub binary_version: Option<String>,
    pub pinned_version: Option<String>,
    pub providers: Vec<AiProviderStatus>,
    pub conflicts: Vec<AiConflict>,
    pub edited: Option<Vec<AiEditedFile>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiEditedFile {
    pub path: String,
    pub affects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProviderStatus {
    pub id: String,
    pub linked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConflict {
    #[serde(flatten)]
    pub conflict: AgentConflict,
    pub affects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplacedFile {
    pub path: String,
    pub backup: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictResolution {
    pub replaced: Vec<ReplacedFile>,
    pub kept: Vec<String>,
    pub installed: bool,
    pub conflicts: Vec<AgentConflict>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiPlatformStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiVersionEntry {
    pub version: String,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub current: bool,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AiVersions {
    pub assets_version: Option<String>,
    pub binary_version: Option<String>,
    pub harness: Option<String>,
    pub pinned_version: Option<String>,
    pub versions: Vec<AiVersionEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CliUpdateCheck {
    pub current: Option<String>,
    pub latest: Option<String>,
    pub hint: Option<String>,
}

pub fn parse_self_update_check(stdout: &str) -> CliUpdateCheck {
    for line in stdout.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Update available: ") {
            let Some((versions, hint)) = rest.rsplit_once(" (") else {
                continue;
            };
            let Some(hint) = hint.strip_suffix(')') else {
                continue;
            };
            let Some((current, latest)) = versions.split_once(" \u{2192} ") else {
                continue;
            };
            return CliUpdateCheck {
                current: Some(current.trim().to_string()),
                latest: Some(latest.trim().to_string()),
                hint: Some(hint.trim().to_string()),
            };
        }
        if let Some(rest) = line.strip_prefix("hyprlayer is up to date (")
            && let Some(current) = rest.strip_suffix(").")
        {
            return CliUpdateCheck {
                current: Some(current.trim().to_string()),
                ..Default::default()
            };
        }
    }
    CliUpdateCheck::default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleSelection<'a> {
    Version(&'a str),
    Unpin,
    Force,
}

pub struct HyprCli<'a> {
    resolver: &'a BinaryResolver,
}

struct CliUpdateHold {
    _install_lock: std::fs::File,
    _cli_write: tokio::sync::OwnedRwLockWriteGuard<()>,
    _config_write: Arc<dyn RunHold>,
}

impl RunHold for CliUpdateHold {}

// WHY: `thoughts sync` saves config.json only during startup checks; releasing the lock once its
// child git command starts (or after the startup bound) keeps slow pushes from blocking other work.
struct BoundedSyncConfigHold {
    inner: Arc<std::sync::Mutex<Option<Arc<dyn RunHold>>>>,
    bound: Duration,
}

impl RunHold for BoundedSyncConfigHold {
    fn spawned(&self, pid: u32) {
        let inner = Arc::downgrade(&self.inner);
        let bound = self.bound;
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + bound;
            let poll = Duration::from_millis(100);
            loop {
                let Some(slot) = inner.upgrade() else {
                    return;
                };
                let entered_git = tokio::task::spawn_blocking(move || {
                    crate::thoughts_sync::has_sync_git_child(pid)
                })
                .await
                .unwrap_or(false);
                if entered_git || tokio::time::Instant::now() >= deadline {
                    let released = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    drop(released);
                    return;
                }
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    let released = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    drop(released);
                    return;
                }
                tokio::time::sleep(poll.min(left)).await;
            }
        });
    }
}

impl<'a> HyprCli<'a> {
    pub fn new(resolver: &'a BinaryResolver) -> Self {
        Self { resolver }
    }

    async fn raw_command(&self, cwd: &Path, args: &[&str], timeout: Duration) -> Result<Exec> {
        let bin = self.resolver.require(BinaryKind::Hyprlayer).await?;
        let path = self.resolver.augmented_path().await;
        let exec = Exec::new(bin)
            .args(args.iter().copied())
            .cwd(cwd)
            .env("PATH", path)
            .timeout(timeout);
        // WHY: any CLI command first checks the agent files and can replace ones the person edited, saying so
        // only on stderr. A CLI that doesn't know this variable ignores it.
        Ok(match args.first() {
            Some(&"ai") => exec,
            _ => exec.env("HYPRLAYER_SKIP_AGENT_CHECK", "1"),
        })
    }

    async fn command_read_only(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Exec> {
        let started = std::time::Instant::now();
        let hold = self.resolver.enter_cli_command(timeout).await?;
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(CoreError::CliUpdating);
        }
        Ok(self.raw_command(cwd, args, remaining).await?.holding(hold))
    }

    // WHY: the CLI loads its whole config at start and writes the whole file on exit,
    // so every config-writing command must hold the config lock until its process exits.
    async fn command_writing(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
        activity: Option<&str>,
    ) -> Result<Exec> {
        let hold = self.resolver.enter_cli_command(timeout).await?;
        let config_hold = self
            .resolver
            .enter_cli_config_write_default(activity)
            .await?;
        Ok(self
            .raw_command(cwd, args, timeout)
            .await?
            .holding(hold)
            .holding(config_hold))
    }

    async fn command_writing_with_hold(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
        config_hold: Arc<dyn RunHold>,
    ) -> Result<Exec> {
        let hold = self.resolver.enter_cli_command(timeout).await?;
        Ok(self
            .raw_command(cwd, args, timeout)
            .await?
            .holding(hold)
            .holding(config_hold))
    }

    async fn run_exec(&self, mut exec: Exec, check: bool) -> Result<ExecOutput> {
        let limit = exec.timeout_duration();
        let deadline = std::time::Instant::now() + limit;
        let first = exec.run_unchecked().await?;
        let Some(updated_to) = first
            .exit_code
            .filter(|&code| code == 0)
            .and_then(|_| self_updated_version(&first.stdout))
        else {
            return if check {
                exec.check_status(first)
            } else {
                Ok(first)
            };
        };
        let updated_to = updated_to.to_string();
        tracing::info!("hyprlayer CLI self-updated to {updated_to}; re-running command once");
        self.resolver.invalidate(BinaryKind::Hyprlayer).await;
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let retry = if remaining.is_zero() {
            Err(CoreError::ExecTimeout {
                program: BinaryKind::Hyprlayer.command_name().into(),
                seconds: limit.as_secs(),
            })
        } else {
            exec = exec.timeout(remaining);
            exec.run_unchecked().await
        };
        let output = match retry {
            Ok(second) => {
                if second.exit_code == Some(0)
                    && let Some(again) = self_updated_version(&second.stdout)
                {
                    Err(CoreError::Exec {
                        program: BinaryKind::Hyprlayer.command_name().into(),
                        exit: Some(0),
                        stderr_tail: format!(
                            "hyprlayer self-updated again ({again}) without running the command"
                        ),
                    })
                } else if check {
                    exec.check_status(second)
                } else {
                    Ok(second)
                }
            }
            Err(e) => Err(e),
        };
        drop(exec);
        self.resolver.refresh_cli().await;
        output
    }

    async fn run(&self, exec: Exec) -> Result<ExecOutput> {
        self.run_exec(exec, true).await
    }

    async fn run_unchecked(&self, exec: Exec) -> Result<ExecOutput> {
        self.run_exec(exec, false).await
    }

    async fn exec_read_only(&self, cwd: &Path, args: &[&str], timeout: Duration) -> Result<String> {
        let exec = self.command_read_only(cwd, args, timeout).await?;
        let output = self.run(exec).await?;
        Ok(output.stdout)
    }

    async fn exec_writing(
        &self,
        cwd: &Path,
        args: &[&str],
        timeout: Duration,
        activity: Option<&str>,
    ) -> Result<String> {
        let exec = self.command_writing(cwd, args, timeout, activity).await?;
        let output = self.run(exec).await?;
        Ok(output.stdout)
    }

    pub async fn storage_info(&self, repo_path: &Path) -> Result<StorageInfo> {
        let stdout = self
            .exec_writing(
                repo_path,
                &["storage", "info", "--json"],
                Duration::from_secs(30),
                None,
            )
            .await?;
        serde_json::from_str(&stdout).map_err(|e| CoreError::OutputParse {
            program: "hyprlayer storage info".into(),
            detail: parse_detail(&e, &stdout),
        })
    }

    pub async fn thoughts_sync(
        &self,
        repo_path: &Path,
        thoughts: Option<(&Path, &crate::thoughts_sync::SyncGuard)>,
        message: Option<&str>,
    ) -> Result<String> {
        let mut args = vec!["thoughts", "sync"];
        if let Some(m) = message {
            args.push("-m");
            args.push(m);
        }
        let hold = self
            .resolver
            .enter_cli_command(crate::thoughts_sync::SYNC_TIMEOUT)
            .await?;
        let config_hold = self
            .resolver
            .enter_cli_config_write_default(Some("syncing notes"))
            .await?;
        let bounded_config: Arc<dyn RunHold> = Arc::new(BoundedSyncConfigHold {
            inner: Arc::new(std::sync::Mutex::new(Some(config_hold))),
            bound: self.resolver.cli_sync_lock(),
        });
        let exec = self
            .raw_command(repo_path, &args, crate::thoughts_sync::SYNC_TIMEOUT)
            .await?
            .holding(hold)
            .holding(bounded_config);
        let exec = match thoughts {
            Some((root, guard)) => {
                let git_dir = guard.git_dir().to_path_buf();
                exec.in_repo(root)
                    .holding(guard.lock())
                    .kept_past_server()
                    .writing_while(move || crate::thoughts_sync::writing(&git_dir))
            }
            None => exec,
        };
        Ok(self.run(exec).await?.stdout)
    }

    pub async fn thoughts_init(
        &self,
        repo_path: &Path,
        directory: &str,
        profile: Option<&str>,
    ) -> Result<String> {
        let mut args = vec!["thoughts", "init", "--yes", "--directory", directory];
        if let Some(p) = profile {
            args.push("--profile");
            args.push(p);
        }
        self.exec_writing(
            repo_path,
            &args,
            Duration::from_secs(120),
            Some("linking a project's notes"),
        )
        .await
    }

    pub async fn thoughts_init_with_hold(
        &self,
        repo_path: &Path,
        directory: &str,
        profile: Option<&str>,
        config_hold: Arc<dyn RunHold>,
    ) -> Result<String> {
        let mut args = vec!["thoughts", "init", "--yes", "--directory", directory];
        if let Some(p) = profile {
            args.push("--profile");
            args.push(p);
        }
        let exec = self
            .command_writing_with_hold(repo_path, &args, Duration::from_secs(120), config_hold)
            .await?;
        Ok(self.run(exec).await?.stdout)
    }

    pub async fn thoughts_uninit(&self, repo_path: &Path) -> Result<String> {
        self.exec_writing(
            repo_path,
            &["thoughts", "uninit"],
            Duration::from_secs(60),
            Some("unlinking a project's notes"),
        )
        .await
    }

    pub async fn thoughts_profile_create(
        &self,
        cwd: &Path,
        name: &str,
        repo: &str,
        repos_dir: &str,
        global_dir: &str,
    ) -> Result<String> {
        self.exec_writing(
            cwd,
            &[
                "thoughts",
                "profile",
                "create",
                name,
                "--repo",
                repo,
                "--repos-dir",
                repos_dir,
                "--global-dir",
                global_dir,
            ],
            Duration::from_secs(30),
            Some("creating a notes profile"),
        )
        .await
    }

    // WHY: without `--read-only`, there since 1.6.6, the CLI first downloads and links the agent files, and
    // that replaces any the person edited.
    pub async fn ai_status(&self, cwd: &Path) -> Result<AiStatus> {
        let cli = self.resolver.status(BinaryKind::Hyprlayer).await;
        self.read_ai_status(cwd, cli.is_at_least(SETUP_CLI)).await
    }

    // WHY: released desktops show this status on a first run and count on asking for it to install the files.
    // They ask twice at once, and neither answer may come from a half-finished install. The lock is taken
    // before the CLI gate, and nothing that holds the gate calls this.
    pub async fn ai_status_after_first_install(&self, cwd: &Path) -> Result<AiStatus> {
        let cli = self.resolver.status(BinaryKind::Hyprlayer).await;
        let only_reads = cli.is_at_least(SETUP_CLI);
        let lock = &self.resolver.first_agent_install;
        let settled = |status: &AiStatus| !only_reads || !agent_bundle::was_never_installed(status);
        {
            let _no_install_runs = lock.read().await;
            let status = self.read_ai_status(cwd, only_reads).await?;
            if settled(&status) {
                return Ok(status);
            }
        }
        let _installing = lock.write().await;
        let status = self.read_ai_status(cwd, true).await?;
        match settled(&status) {
            true => Ok(status),
            false => self.read_ai_status(cwd, false).await,
        }
    }

    async fn read_ai_status(&self, cwd: &Path, read_only: bool) -> Result<AiStatus> {
        let stdout = match read_only {
            true => {
                self.exec_read_only(
                    cwd,
                    &["ai", "status", "--json", "--read-only"],
                    Duration::from_secs(30),
                )
                .await?
            }
            false => {
                self.exec_writing(
                    cwd,
                    &["ai", "status", "--json"],
                    Duration::from_secs(300),
                    Some("installing the agent files"),
                )
                .await?
            }
        };
        serde_json::from_str(&stdout).map_err(|e| CoreError::OutputParse {
            program: "hyprlayer ai status".into(),
            detail: parse_detail(&e, &stdout),
        })
    }

    pub async fn ai_resolve(
        &self,
        cwd: &Path,
        replace: &[String],
        keep: &[String],
        backup: bool,
    ) -> Result<ConflictResolution> {
        let chosen = |flag: &'static str, paths: &[String]| -> Vec<String> {
            paths
                .iter()
                .flat_map(|path| [flag.to_string(), path.clone()])
                .collect()
        };
        let choices = [chosen("--replace", replace), chosen("--keep", keep)].concat();
        let args: Vec<&str> = ["ai", "resolve", "--json"]
            .into_iter()
            .chain(choices.iter().map(String::as_str))
            .chain((!backup).then_some("--no-backup"))
            .collect();
        let exec = self
            .command_writing(
                cwd,
                &args,
                Duration::from_secs(300),
                Some("updating the agent files"),
            )
            .await?
            .finishes_on_stop();
        // WHY: the CLI keeps this wording fixed; its exit code is the same for every refusal.
        const REINSTALL_FIRST: &str = "of the agent files is missing, edited or unreadable";
        let ran = self.run(exec).await.map_err(|e| match e {
            CoreError::Exec { stderr_tail, .. } if stderr_tail.contains(REINSTALL_FIRST) => {
                CoreError::AgentFilesNeedReinstall
            }
            e => e,
        });
        let stdout = ran?.stdout;
        serde_json::from_str(&stdout).map_err(|e| CoreError::OutputParse {
            program: "hyprlayer ai resolve".into(),
            detail: parse_detail(&e, &stdout),
        })
    }

    pub async fn ai_reinstall(&self, cwd: &Path) -> Result<String> {
        self.exec_writing(
            cwd,
            &["ai", "reinstall"],
            Duration::from_secs(300),
            Some("installing the agent files"),
        )
        .await
    }

    pub async fn ai_versions(&self, cwd: &Path, limit: u32) -> Result<AiVersions> {
        let limit = limit.to_string();
        let stdout = self
            .exec_writing(
                cwd,
                &["ai", "versions", "--json", "--limit", &limit],
                Duration::from_secs(30),
                None,
            )
            .await?;
        serde_json::from_str(&stdout).map_err(|e| CoreError::OutputParse {
            program: "hyprlayer ai versions".into(),
            detail: parse_detail(&e, &stdout),
        })
    }

    pub async fn ai_reinstall_selected(
        &self,
        cwd: &Path,
        selection: BundleSelection<'_>,
    ) -> Result<ExecOutput> {
        let mut args = vec!["ai", "reinstall"];
        match selection {
            BundleSelection::Version(v) => {
                args.push("--version");
                args.push(v);
            }
            BundleSelection::Unpin => args.push("--unpin"),
            BundleSelection::Force => args.push("--force"),
        }
        let exec = self
            .command_writing(
                cwd,
                &args,
                Duration::from_secs(300),
                Some("installing the agent files"),
            )
            .await?;
        self.run_unchecked(exec).await
    }

    pub async fn self_update_check_output(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let exec = self
            .command_read_only(cwd, &["self-update", "--check"], timeout)
            .await?;
        self.run_unchecked(exec).await
    }

    pub async fn self_update_check(&self, cwd: &Path) -> Result<CliUpdateCheck> {
        let output = self
            .self_update_check_output(cwd, Duration::from_secs(30))
            .await?;
        if output.exit_code != Some(0) {
            return Ok(CliUpdateCheck::default());
        }
        Ok(parse_self_update_check(&output.stdout))
    }

    pub async fn self_update(&self, cwd: &Path, install_lock: &Path) -> Result<ExecOutput> {
        let timeout = Duration::from_secs(300);
        let held = lock_exclusive(install_lock, timeout, "hyprlayer").await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let mut stop = crate::process::stop_watch();
        // WHY: poll both locks together instead of holding `cli_gate.write()` while waiting on
        // `cli_config_lock`, so callers that acquired `cli_config_lock` first cannot deadlock.
        let (write, config_write) = loop {
            if stop.borrow().is_some() {
                return Err(CoreError::RuntimeStopped);
            }
            if let Some(guard) = self.resolver.try_lock_cli_update()
                && let Some(config) = self
                    .resolver
                    .try_enter_cli_config_write(Some("updating the hyprlayer CLI"))?
            {
                break (guard, config);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(CoreError::CliBusy {
                    activity: self.resolver.current_cli_config_activity(),
                });
            }
            let step = Duration::from_millis(100).min(deadline.saturating_duration_since(now));
            tokio::select! {
                () = tokio::time::sleep(step) => {}
                _ = stop.changed() => {}
            }
        };
        let hold: Arc<dyn RunHold> = Arc::new(CliUpdateHold {
            _install_lock: held,
            _cli_write: write,
            _config_write: config_write,
        });
        let exec = self
            .raw_command(cwd, &["self-update"], timeout)
            .await?
            .finishes_on_stop()
            .holding(hold);
        self.run_unchecked(exec).await
    }
}

fn self_updated_version(stdout: &str) -> Option<&str> {
    stdout.lines().find_map(|line| {
        let version = line
            .strip_prefix("hyprlayer updated to ")?
            .strip_suffix(", please re-run your command.")?;
        let valid = !version.is_empty()
            && version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
            && version.chars().any(|c| c.is_ascii_digit());
        valid.then_some(version)
    })
}

/// The start of what the CLI printed: a shell shim's banner on stdout (mise
/// prints one) is otherwise just "expected value at line 1".
fn parse_detail(e: &serde_json::Error, stdout: &str) -> String {
    let head: String = stdout.trim_start().chars().take(160).collect();
    format!("{e}; the output began {head:?}")
}
