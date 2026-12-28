use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::process::binaries::{BinaryKind, BinaryResolver};
use crate::process::{Exec, ExecOutput, RunHold, lock_exclusive};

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
}

impl RunHold for CliUpdateHold {}

impl<'a> HyprCli<'a> {
    pub fn new(resolver: &'a BinaryResolver) -> Self {
        Self { resolver }
    }

    async fn raw_command(&self, cwd: &Path, args: &[&str], timeout: Duration) -> Result<Exec> {
        let bin = self.resolver.require(BinaryKind::Hyprlayer).await?;
        let path = self.resolver.augmented_path().await;
        Ok(Exec::new(bin)
            .args(args.iter().copied())
            .cwd(cwd)
            .env("PATH", path)
            .timeout(timeout))
    }

    async fn command(&self, cwd: &Path, args: &[&str], timeout: Duration) -> Result<Exec> {
        let started = std::time::Instant::now();
        let hold = self.resolver.enter_cli_command(timeout).await?;
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(CoreError::CliUpdating);
        }
        Ok(self.raw_command(cwd, args, remaining).await?.holding(hold))
    }

    async fn exec(&self, cwd: &Path, args: &[&str], timeout: Duration) -> Result<String> {
        let output = self.command(cwd, args, timeout).await?.run().await?;
        Ok(output.stdout)
    }

    pub async fn storage_info(&self, repo_path: &Path) -> Result<StorageInfo> {
        let stdout = self
            .exec(
                repo_path,
                &["storage", "info", "--json"],
                Duration::from_secs(30),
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
        let exec = self
            .command(repo_path, &args, crate::thoughts_sync::SYNC_TIMEOUT)
            .await?;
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
        Ok(exec.run().await?.stdout)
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
        self.exec(repo_path, &args, Duration::from_secs(120)).await
    }

    pub async fn thoughts_uninit(&self, repo_path: &Path) -> Result<String> {
        self.exec(repo_path, &["thoughts", "uninit"], Duration::from_secs(60))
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
        self.exec(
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
        )
        .await
    }

    pub async fn ai_status(&self, cwd: &Path) -> Result<AiStatus> {
        let stdout = self
            .exec(cwd, &["ai", "status", "--json"], Duration::from_secs(300))
            .await?;
        serde_json::from_str(&stdout).map_err(|e| CoreError::OutputParse {
            program: "hyprlayer ai status".into(),
            detail: parse_detail(&e, &stdout),
        })
    }

    pub async fn ai_reinstall(&self, cwd: &Path) -> Result<String> {
        self.exec(cwd, &["ai", "reinstall"], Duration::from_secs(300))
            .await
    }

    pub async fn ai_versions(&self, cwd: &Path, limit: u32) -> Result<AiVersions> {
        let limit = limit.to_string();
        let stdout = self
            .exec(
                cwd,
                &["ai", "versions", "--json", "--limit", &limit],
                Duration::from_secs(30),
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
        self.command(cwd, &args, Duration::from_secs(300))
            .await?
            .run_unchecked()
            .await
    }

    pub async fn self_update_check_output(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        self.command(cwd, &["self-update", "--check"], timeout)
            .await?
            .run_unchecked()
            .await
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
        // WHY: poll try_lock instead of write_owned().await so tokio's write-preferring
        // RwLock never queues user CLI commands behind a waiting update.
        let write = loop {
            if stop.borrow().is_some() {
                return Err(CoreError::RuntimeStopped);
            }
            if let Some(guard) = self.resolver.try_lock_cli_update() {
                break guard;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(CoreError::CliBusy);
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
        });
        let exec = self
            .raw_command(cwd, &["self-update"], timeout)
            .await?
            .finishes_on_stop()
            .holding(hold);
        exec.run_unchecked().await
    }
}

/// The start of what the CLI printed: a shell shim's banner on stdout (mise
/// prints one) is otherwise just "expected value at line 1".
fn parse_detail(e: &serde_json::Error, stdout: &str) -> String {
    let head: String = stdout.trim_start().chars().take(160).collect();
    format!("{e}; the output began {head:?}")
}
