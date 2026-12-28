use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agent_bundle::{self, AgentConflict, CollisionReport};
use crate::agents::{AgentContextFile, AgentFile, AgentMcpServer, AgentOverlay, HarnessCounts};
use crate::error::{CoreError, Result};
use crate::hyprcli::{AiVersions, BundleSelection, HyprCli};
use crate::skills::AgentSkill;
use serde::{Deserialize, Serialize};

use super::HyprlayerRuntime;
use super::ports::ProviderHttpRequest;

const BUNDLE_PROBE_TIMEOUT: Duration = Duration::from_secs(16);
/// A ref advertisement is a few KB; the cap keeps a hostile or runaway response
/// from being buffered whole just to find one SHA in it.
const MAX_REFS_BYTES: usize = 1024 * 1024;
const VERSION_LIST_LIMIT: u32 = 10;

fn ensure_running(runtime: &HyprlayerRuntime) -> Result<()> {
    if runtime.coordinator.is_stopped() {
        return Err(CoreError::RuntimeStopped);
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(join_err) => Err(CoreError::Io(std::io::Error::other(join_err.to_string()))),
    }
}

async fn require_manageable(cli: &HyprCli<'_>, cwd: &Path) -> Result<()> {
    if !agent_bundle::is_manageable_pair(&cli.ai_status(cwd).await?) {
        return Err(CoreError::AgentBundleNotManageable);
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleStatus {
    pub manageable: bool,
    pub installed_sha: Option<String>,
    pub latest_sha: Option<String>,
    pub installed_version: Option<String>,
    pub desired_version: Option<String>,
    pub last_checked: Option<f64>,
    pub update_available: bool,
}

// WHY: released desktops require `source` as `BundleSource`; older servers still send it.
#[derive(Debug, Clone, Copy, Default)]
struct WireReleaseAsset;

impl Serialize for WireReleaseAsset {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str("releaseAsset")
    }
}

impl<'de> Deserialize<'de> for WireReleaseAsset {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(d).map(|_| Self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleReport {
    #[serde(default)]
    source: WireReleaseAsset,
    pub stdout: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleInstall {
    pub ok: bool,
    pub exit_code: Option<i32>,
    #[serde(default)]
    source: WireReleaseAsset,
    pub stdout: String,
    pub stderr: String,
    pub resolved: Option<CollisionReport>,
    #[serde(default)]
    pub conflicts: Vec<AgentConflict>,
}

pub struct AgentService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn agents(&self) -> AgentService<'_> {
        AgentService { runtime: self }
    }
}

impl AgentService<'_> {
    fn home(&self) -> PathBuf {
        self.runtime.environment.home_dir.clone()
    }

    /// The CLI keeps the agent bundle it manages beside the config file it owns
    /// (ADR-0002), so the store root follows whichever config path the runtime
    /// was handed rather than being resolved again from the environment.
    fn store_root(&self) -> Option<PathBuf> {
        self.runtime
            .paths
            .hyprlayer_config_file
            .parent()
            .map(|dir| dir.join("agents"))
    }

    pub async fn list(&self, project_path: Option<String>) -> Result<Vec<AgentFile>> {
        ensure_running(self.runtime)?;
        let home = self.home();
        let store_root = self.store_root();
        blocking(move || {
            Ok(crate::agents::list_agents(
                project_path.as_deref().map(Path::new),
                Some(home.as_path()),
                store_root.as_deref(),
            ))
        })
        .await
    }

    pub async fn save(&self, agent: AgentFile) -> Result<AgentFile> {
        ensure_running(self.runtime)?;
        let store_root = self.store_root();
        blocking(move || crate::agents::save_agent(&agent, store_root.as_deref())).await
    }

    pub async fn delete(&self, path: String) -> Result<()> {
        ensure_running(self.runtime)?;
        let store_root = self.store_root();
        blocking(move || crate::agents::delete_agent(Path::new(&path), store_root.as_deref())).await
    }

    pub async fn new_file_path(
        &self,
        name: String,
        source: String,
        project_path: Option<String>,
    ) -> Result<Option<String>> {
        ensure_running(self.runtime)?;
        let home = self.home();
        blocking(move || {
            let dir = crate::agents::agents_dir_for(
                project_path.as_deref().map(Path::new),
                Some(home.as_path()),
                &source,
            );
            Ok(dir.map(|d| {
                d.join(format!("{}.md", crate::agents::file_stem_for(&name)))
                    .to_string_lossy()
                    .into_owned()
            }))
        })
        .await
    }

    pub async fn context_files(
        &self,
        project_path: Option<String>,
    ) -> Result<Vec<AgentContextFile>> {
        ensure_running(self.runtime)?;
        blocking(move || {
            Ok(crate::agents::context_candidates(
                project_path.as_deref().map(Path::new),
            ))
        })
        .await
    }

    pub async fn mcp_servers(&self, project_path: Option<String>) -> Result<Vec<AgentMcpServer>> {
        ensure_running(self.runtime)?;
        let home = self.home();
        blocking(move || {
            Ok(crate::agents::mcp_servers(
                project_path.as_deref().map(Path::new),
                Some(home.as_path()),
            ))
        })
        .await
    }

    pub async fn skills(&self, project_path: Option<String>) -> Result<Vec<AgentSkill>> {
        ensure_running(self.runtime)?;
        let home = self.runtime.skills().skill_home();
        blocking(move || {
            Ok(crate::skills::list_skills(
                project_path.as_deref().map(Path::new),
                &home,
            ))
        })
        .await
    }

    pub async fn harness_counts(&self) -> Result<Vec<HarnessCounts>> {
        ensure_running(self.runtime)?;
        let home = self.home();
        let status = HyprCli::new(&self.runtime.binaries)
            .ai_status_after_first_install(&home)
            .await?;
        blocking(move || Ok(crate::agents::harness_counts(&status.platforms, &home))).await
    }

    pub async fn export(&self, agent: AgentFile, overlay: AgentOverlay) -> Result<String> {
        ensure_running(self.runtime)?;
        let dir = self.runtime.paths.download_dir.clone();
        blocking(move || crate::agents::export_agent(&agent, &overlay, &dir)).await
    }

    async fn fetch_latest_bundle_sha(&self) -> Option<String> {
        let request = ProviderHttpRequest::new(agent_bundle::BUNDLE_REFS_URL)
            .timeout(BUNDLE_PROBE_TIMEOUT)
            .max_bytes(MAX_REFS_BYTES);
        let response = self.runtime.provider_http.get(request).await.ok()?;
        if response.status >= 400 {
            return None;
        }
        agent_bundle::parse_master_sha(&response.body)
    }

    pub async fn bundle_status(&self) -> Result<BundleStatus> {
        ensure_running(self.runtime)?;
        let home = self.home();
        let status = HyprCli::new(&self.runtime.binaries)
            .ai_status(&home)
            .await?;

        let latest_sha = if agent_bundle::needs_sha_probe(&status) {
            self.fetch_latest_bundle_sha().await
        } else {
            None
        };
        let manageable = agent_bundle::is_manageable_pair(&status);
        let update_available = agent_bundle::update_available(&status, latest_sha.as_deref());
        let desired_version = agent_bundle::desired_version(
            status.pinned_version.as_deref(),
            status.binary_version.as_deref(),
        )
        .map(str::to_string);

        Ok(BundleStatus {
            manageable,
            installed_sha: status.agents_installed_sha,
            latest_sha,
            installed_version: status.assets_version,
            desired_version,
            last_checked: status.last_agent_check,
            update_available,
        })
    }

    pub async fn update_bundle(&self) -> Result<BundleReport> {
        ensure_running(self.runtime)?;
        let _cli = self.runtime.setup().hold_off_cli_updates().await?;
        self.runtime.setup().refuse_unseen_edits(&[]).await?;
        let home = self.home();
        let stdout = HyprCli::new(&self.runtime.binaries)
            .ai_reinstall(&home)
            .await
            .map_err(|e| CoreError::AgentBundleUpdateFailed {
                detail: e.to_string(),
            })?;

        Ok(BundleReport {
            source: WireReleaseAsset,
            stdout,
        })
    }

    pub async fn bundle_versions(&self) -> Result<AiVersions> {
        ensure_running(self.runtime)?;
        let home = self.home();
        let cli = HyprCli::new(&self.runtime.binaries);
        require_manageable(&cli, &home).await?;
        cli.ai_versions(&home, VERSION_LIST_LIMIT).await
    }

    pub async fn repair_bundle(&self) -> Result<BundleInstall> {
        self.replace_edited(&[]).await
    }

    pub async fn replace_edited(&self, seen: &[String]) -> Result<BundleInstall> {
        ensure_running(self.runtime)?;
        let _cli = self.runtime.setup().hold_off_cli_updates().await?;
        self.runtime.setup().refuse_unseen_edits(seen).await?;
        self.reinstall().await
    }

    pub async fn reinstall_anyway(&self) -> Result<BundleInstall> {
        ensure_running(self.runtime)?;
        let _cli = self.runtime.setup().hold_off_cli_updates().await?;
        match self.runtime.setup().refuse_unseen_edits(&[]).await {
            Ok(()) | Err(CoreError::AgentFilesUnchecked { .. }) => self.reinstall().await,
            Err(e) => Err(e),
        }
    }

    async fn reinstall(&self) -> Result<BundleInstall> {
        let home = self.home();
        let cli = HyprCli::new(&self.runtime.binaries);
        let output = cli
            .ai_reinstall_selected(&home, BundleSelection::Force)
            .await?;
        let ok = output.exit_code == Some(0);
        let conflicts = if ok {
            Vec::new()
        } else {
            self.runtime.setup().unsettled_conflicts().await
        };

        Ok(BundleInstall {
            ok,
            exit_code: output.exit_code,
            source: WireReleaseAsset,
            stdout: output.stdout,
            stderr: output.stderr,
            resolved: None,
            conflicts,
        })
    }

    pub async fn install_bundle_version(&self, version: Option<String>) -> Result<BundleInstall> {
        ensure_running(self.runtime)?;
        let _cli = self.runtime.setup().hold_off_cli_updates().await?;
        self.runtime.setup().refuse_unseen_edits(&[]).await?;
        let home = self.home();
        let cli = HyprCli::new(&self.runtime.binaries);
        require_manageable(&cli, &home).await?;

        if let Some(v) = version.as_deref() {
            let listed = cli.ai_versions(&home, VERSION_LIST_LIMIT).await?;
            if !listed.versions.iter().any(|e| e.version == v) {
                return Err(CoreError::AgentBundleVersionUnavailable {
                    version: v.to_string(),
                });
            }
        }

        let selection = match version.as_deref() {
            Some(v) => BundleSelection::Version(v),
            None => BundleSelection::Unpin,
        };
        let output = cli.ai_reinstall_selected(&home, selection).await?;

        Ok(BundleInstall {
            ok: output.exit_code == Some(0),
            exit_code: output.exit_code,
            source: WireReleaseAsset,
            stdout: output.stdout,
            stderr: output.stderr,
            resolved: None,
            conflicts: Vec::new(),
        })
    }
}
