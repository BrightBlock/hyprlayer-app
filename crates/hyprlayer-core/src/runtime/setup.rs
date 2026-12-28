use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_models::Harness;
use serde::{Deserialize, Serialize};

use super::HyprlayerRuntime;
use super::agent_control::inject::CODEX_LEAD_MIN;
use super::projects::thoughts_location;
use crate::agent_bundle::{self, AgentConflict};
use crate::config::BackendConfig;
use crate::error::{CoreError, Result};
use crate::hyprcli::{AiConflict, AiStatus, ConflictResolution, HyprCli, SETUP_CLI};
use crate::process::RunHold;
use crate::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use crate::settings::LeadSettings;

const CLI_UPDATE_PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    pub cli: ToolStatus,
    pub git: ToolStatus,
    pub agents: Vec<AgentStatus>,
    pub agent_files_current: bool,
    pub agents_error: Option<String>,
    pub lead: LeadStatus,
    pub thoughts: ThoughtsStatus,
    pub has_projects: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolStatus {
    pub binary: BinaryStatus,
    pub update: Option<ToolUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolUpdate {
    pub version: String,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub harness: Harness,
    pub binary: BinaryStatus,
    pub needs_command: bool,
    pub linked: bool,
    pub conflicts: Vec<AgentConflict>,
    pub edited: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadStatus {
    pub harness: Option<Harness>,
    pub chosen: bool,
    pub needs: Option<LeadNeed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LeadNeed {
    Install,
    Update { min: String },
    SignIn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ThoughtsStatus {
    Missing,
    Ready {
        backend_kind: String,
        path: Option<String>,
    },
    Unreachable {
        path: String,
        why: FolderProblem,
    },
    ConfigError {
        message: String,
        remedy: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FolderProblem {
    NotFound,
    NeedsDeveloperMode { can_turn_on: bool },
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CoreError::Io(std::io::Error::other(e.to_string())))
}

fn dotted([major, minor, patch]: [u64; 3]) -> String {
    format!("{major}.{minor}.{patch}")
}

fn lead_status(
    lead: &LeadSettings,
    has_projects: bool,
    claude: &BinaryStatus,
    codex: &BinaryStatus,
) -> LeadStatus {
    let needs = |harness: Harness| match harness {
        Harness::Codex => lead_need(codex, Some(CODEX_LEAD_MIN)),
        _ => lead_need(claude, None),
    };
    let chosen = lead.harness.is_some() || !lead.enabled || has_projects;
    let harness = if chosen {
        Some(lead.harness.unwrap_or_default())
    } else {
        [Harness::Claude, Harness::Codex]
            .into_iter()
            .find(|harness| needs(*harness).is_none())
    };
    LeadStatus {
        harness,
        chosen,
        needs: harness.filter(|_| lead.enabled).and_then(needs),
    }
}

fn lead_need(binary: &BinaryStatus, lead_min: Option<[u64; 3]>) -> Option<LeadNeed> {
    match (&binary.state, lead_min) {
        (BinaryState::Missing, _) => Some(LeadNeed::Install),
        (_, Some(min)) if !binary.is_at_least(min) => Some(LeadNeed::Update { min: dotted(min) }),
        (BinaryState::TooOld { min }, _) => Some(LeadNeed::Update { min: min.clone() }),
        (BinaryState::Ok, _) => None,
    }
}

pub struct SetupService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn setup(&self) -> SetupService<'_> {
        SetupService { runtime: self }
    }
}

impl SetupService<'_> {
    fn ensure_running(&self) -> Result<()> {
        if self.runtime.coordinator.is_stopped() {
            return Err(CoreError::RuntimeStopped);
        }
        Ok(())
    }

    // WHY: an update of the CLI in the middle would make it look missing and every agent unlinked, or slip in
    // between the check for edited files and what replaces them.
    pub(crate) async fn hold_off_cli_updates(&self) -> Result<Arc<dyn RunHold>> {
        self.runtime
            .binaries
            .enter_cli_command(CLI_UPDATE_PATIENCE)
            .await
    }

    fn home(&self) -> &Path {
        &self.runtime.environment.home_dir
    }

    pub async fn status(&self) -> Result<SetupStatus> {
        self.ensure_running()?;
        let _cli = self.hold_off_cli_updates().await?;
        let binaries = &self.runtime.binaries;
        let (cli, git, claude, codex, antigravity, opencode) = tokio::join!(
            binaries.status(BinaryKind::Hyprlayer),
            binaries.status(BinaryKind::Git),
            binaries.status(BinaryKind::Claude),
            binaries.status(BinaryKind::Codex),
            binaries.status(BinaryKind::Antigravity),
            binaries.status(BinaryKind::OpenCode),
        );
        let cli_update = self.cli_update(&cli).await;
        let (links, agents_error) = match self.ai_status(&cli).await {
            Ok(links) => (links, None),
            Err(e) => (None, Some(e.to_string())),
        };
        let conflicts = self.conflicts_in(links.clone()).await;
        let has_projects = !self.runtime.db.list_projects()?.is_empty();
        let lead = self.runtime.settings.get().await.agent_control.lead();
        let lead = lead_status(&lead, has_projects, &claude, &codex);
        let codex_needs_command = binaries.needs_command(BinaryKind::Codex).await;
        let agents = [
            (Harness::Claude, claude),
            (Harness::Codex, codex),
            (Harness::Antigravity, antigravity),
            (Harness::Opencode, opencode),
        ]
        .into_iter()
        .map(|(harness, binary)| AgentStatus {
            harness,
            binary,
            needs_command: harness == Harness::Codex && codex_needs_command,
            linked: links
                .as_ref()
                .is_some_and(|links| agent_bundle::is_linked(links, harness)),
            conflicts: conflicts
                .iter()
                .filter(|found| found.affects.iter().any(|id| id == harness.as_str()))
                .map(|found| found.conflict.clone())
                .collect(),
            edited: links
                .as_ref()
                .and_then(|links| links.edited.as_ref())
                .map(|edited| {
                    edited
                        .iter()
                        .filter(|file| file.affects.iter().any(|id| id == harness.as_str()))
                        .map(|file| file.path.clone())
                        .collect()
                }),
        })
        .collect();
        Ok(SetupStatus {
            cli: ToolStatus {
                binary: cli,
                update: cli_update,
            },
            git: ToolStatus {
                binary: git,
                update: None,
            },
            agents,
            agent_files_current: links.as_ref().is_some_and(agent_bundle::is_current),
            agents_error,
            lead,
            thoughts: self.thoughts().await?,
            has_projects,
        })
    }

    async fn cli_update(&self, cli: &BinaryStatus) -> Option<ToolUpdate> {
        let version = cli.recommended_update()?;
        if self.runtime.cli_auto_update.is_running().await {
            return None;
        }
        let required = blocking(links::symlinks_are_refused).await.unwrap_or(false);
        Some(ToolUpdate {
            version: version.into(),
            required,
        })
    }

    // WHY: asking a CLI older than 1.6.6 with no config of its own downloads and links the agent files.
    async fn ai_status(&self, cli: &BinaryStatus) -> Result<Option<AiStatus>> {
        let only_reads = cli.is_at_least(SETUP_CLI)
            || (cli.state == BinaryState::Ok && self.runtime.config.exists());
        if !only_reads {
            return Ok(None);
        }
        HyprCli::new(&self.runtime.binaries)
            .ai_status(self.home())
            .await
            .inspect_err(|e| tracing::warn!("setup can't tell which agents are linked: {e}"))
            .map(Some)
    }

    pub(crate) async fn refuse_unseen_edits(&self, seen: &[String]) -> Result<()> {
        let cli = self.runtime.binaries.status(BinaryKind::Hyprlayer).await;
        if !cli.is_at_least(SETUP_CLI) {
            return Ok(());
        }
        let unchecked = |detail: String| CoreError::AgentFilesUnchecked { detail };
        let links = self.ai_status(&cli).await;
        let unseen: Vec<String> = links
            .map_err(|e| unchecked(e.to_string()))?
            .and_then(|links| links.edited)
            .ok_or_else(|| unchecked("The CLI doesn't say.".into()))?
            .into_iter()
            .map(|file| file.path)
            .filter(|path| !seen.contains(path))
            .collect();
        match unseen.is_empty() {
            true => Ok(()),
            false => Err(CoreError::AgentFilesEdited { paths: unseen }),
        }
    }

    async fn conflicts_in(&self, links: Option<AiStatus>) -> Vec<AiConflict> {
        let Some(links) = links else {
            return Vec::new();
        };
        let home = self.home().to_path_buf();
        blocking(move || agent_bundle::conflicts(&links, &home))
            .await
            .unwrap_or_default()
    }

    pub(crate) async fn unsettled_conflicts(&self) -> Vec<AgentConflict> {
        let cli = self.runtime.binaries.status(BinaryKind::Hyprlayer).await;
        let links = self.ai_status(&cli).await.unwrap_or_default();
        self.conflicts_in(links)
            .await
            .into_iter()
            .map(|found| found.conflict)
            .filter(|conflict| !conflict.kept)
            .collect()
    }

    pub async fn resolve_agent_conflicts(
        &self,
        replace: &[String],
        keep: &[String],
        backup: bool,
    ) -> Result<ConflictResolution> {
        self.ensure_running()?;
        let _cli = self.hold_off_cli_updates().await?;
        self.require_setup_cli().await?;
        self.refuse_unseen_edits(&[]).await?;
        HyprCli::new(&self.runtime.binaries)
            .ai_resolve(self.home(), replace, keep, backup)
            .await
    }

    async fn require_setup_cli(&self) -> Result<()> {
        self.runtime.binaries.require(BinaryKind::Hyprlayer).await?;
        let cli = self.runtime.binaries.status(BinaryKind::Hyprlayer).await;
        if cli.is_at_least(SETUP_CLI) {
            return Ok(());
        }
        Err(CoreError::BinaryTooOld {
            name: cli.name,
            found: cli.version.unwrap_or_else(|| "unknown".into()),
            min: dotted(SETUP_CLI),
        })
    }

    async fn thoughts(&self) -> Result<ThoughtsStatus> {
        let loaded = match self.runtime.config.load().await {
            Ok(loaded) => loaded,
            Err(CoreError::ConfigMissing { .. }) => return Ok(ThoughtsStatus::Missing),
            Err(e) => {
                return Ok(ThoughtsStatus::ConfigError {
                    message: e.to_string(),
                    remedy: e.remedy(),
                });
            }
        };
        let Some(thoughts) = loaded
            .config
            .thoughts
            .as_ref()
            .filter(|thoughts| thoughts.is_configured())
        else {
            return Ok(ThoughtsStatus::Missing);
        };
        let backend_kind = thoughts.backend.kind().as_str().to_string();
        let root = thoughts.backend.thoughts_root(self.home());
        let BackendConfig::Git(git) = &thoughts.backend else {
            return Ok(ThoughtsStatus::Ready {
                backend_kind,
                path: root.filter(|p| p.is_dir()).map(|p| p.display().to_string()),
            });
        };
        let folder = root.unwrap_or_else(|| PathBuf::from(&git.thoughts_repo));
        let path = folder.display().to_string();
        let problem = blocking(move || match folder.is_dir() {
            true => links::folder_problem(&folder),
            false => Some(FolderProblem::NotFound),
        })
        .await?;
        Ok(match problem {
            None => ThoughtsStatus::Ready {
                backend_kind,
                path: Some(path),
            },
            Some(why) => ThoughtsStatus::Unreachable { path, why },
        })
    }

    pub async fn check_thoughts_location(&self, path: &str) -> Result<Option<FolderProblem>> {
        self.ensure_running()?;
        let folder = thoughts_location(path, self.home())?;
        blocking(move || links::folder_problem(&folder)).await
    }

    pub(crate) async fn require_linkable(&self, folder: &Path) -> Result<()> {
        let owned = folder.to_path_buf();
        let path = folder.display().to_string();
        match blocking(move || links::folder_problem(&owned)).await? {
            None => Ok(()),
            Some(FolderProblem::NotFound) => Err(CoreError::PathNotADirectory { path }),
            Some(FolderProblem::NeedsDeveloperMode { .. }) => {
                Err(CoreError::ThoughtsNeedDeveloperMode { path })
            }
        }
    }

    pub(crate) async fn why_not_linked(
        &self,
        repo: &Path,
        profile: Option<&str>,
        error: CoreError,
    ) -> CoreError {
        if !matches!(error, CoreError::Exec { .. }) {
            return error;
        }
        let project = repo.to_path_buf();
        let drive = blocking(move || links::drive_without_links(&project)).await;
        if let Ok(Some(drive)) = drive {
            return CoreError::ProjectDriveCannotLink { drive };
        }
        if let Some(folder) = self.thoughts_folder(profile).await
            && let Err(e @ CoreError::ThoughtsNeedDeveloperMode { .. }) =
                self.require_linkable(&folder).await
        {
            return e;
        }
        match blocking(links::symlinks_are_refused).await {
            Ok(true) => self.require_setup_cli().await.err().unwrap_or(error),
            _ => error,
        }
    }

    async fn thoughts_folder(&self, profile: Option<&str>) -> Option<PathBuf> {
        let loaded = self.runtime.config.load().await.ok()?;
        let thoughts = loaded.config.thoughts.as_ref()?;
        profile
            .and_then(|name| thoughts.profiles.get(name))
            .map_or(&thoughts.backend, |profile| &profile.backend)
            .thoughts_root(self.home())
    }
}

#[cfg(not(windows))]
mod links {
    use super::{FolderProblem, Path};

    pub fn folder_problem(_: &Path) -> Option<FolderProblem> {
        None
    }

    pub fn drive_without_links(_: &Path) -> Option<String> {
        None
    }

    pub fn symlinks_are_refused() -> bool {
        false
    }
}

#[cfg(windows)]
mod links {
    use std::path::{Component, Prefix};

    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
    };

    use super::{FolderProblem, Path};

    const DEVELOPER_MODE: &str = "AllowDevelopmentWithoutDevLicense";
    const SETTING: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock";
    const POLICY: &str = "SOFTWARE\\Policies\\Microsoft\\Windows\\Appx";
    const DRIVE_REMOTE: u32 = 4;
    const FILE_SUPPORTS_REPARSE_POINTS: u32 = 0x80;

    struct Volume {
        root: String,
        on_a_letter: bool,
    }

    pub fn folder_problem(folder: &Path) -> Option<FolderProblem> {
        match volume_of(folder) {
            None => Some(FolderProblem::NotFound),
            Some(volume) if links_without_a_symlink(&volume) || !symlinks_are_refused() => None,
            Some(_) => Some(FolderProblem::NeedsDeveloperMode {
                can_turn_on: machine_dword(POLICY) != Some(0) && machine_dword(SETTING) != Some(1),
            }),
        }
    }

    // WHY: a junction needs no Developer Mode, and points only at a folder on this machine's own drives.
    fn links_without_a_symlink(target: &Volume) -> bool {
        let root = wide(&target.root);
        // SAFETY: `root` ends in a NUL and outlives the call.
        target.on_a_letter && unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOTE
    }

    pub fn drive_without_links(project: &Path) -> Option<String> {
        let root = volume_of(project)?.root;
        let name = wide(&root);
        let mut flags = 0u32;
        // SAFETY: `name` ends in a NUL, `flags` outlives the call, and every other buffer is null with size 0.
        let read = unsafe {
            GetVolumeInformationW(
                name.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        } != 0;
        (read && flags & FILE_SUPPORTS_REPARSE_POINTS == 0).then_some(root)
    }

    // WHY: a company policy can refuse symlinks with Developer Mode on, so only making one tells.
    pub fn symlinks_are_refused() -> bool {
        let temp = std::env::temp_dir();
        let link = temp.join(format!("hyprlayer-link-{}", uuid::Uuid::new_v4()));
        let made = std::os::windows::fs::symlink_dir(&temp, &link).is_ok();
        let _ = std::fs::remove_dir(&link);
        !made
    }

    // WHY: canonicalizing sees through a mapped letter, a `subst` and a link to the drive a folder is really on.
    fn volume_of(path: &Path) -> Option<Volume> {
        let real = path
            .ancestors()
            .find_map(|folder| std::fs::canonicalize(folder).ok())?;
        let Some(Component::Prefix(prefix)) = real.components().next() else {
            return None;
        };
        Some(match prefix.kind() {
            Prefix::VerbatimDisk(letter) | Prefix::Disk(letter) => Volume {
                root: format!("{}:\\", char::from(letter)),
                on_a_letter: true,
            },
            Prefix::VerbatimUNC(server, share) | Prefix::UNC(server, share) => Volume {
                root: format!("\\\\{}\\{}\\", server.display(), share.display()),
                on_a_letter: false,
            },
            _ => Volume {
                root: format!("{}\\", prefix.as_os_str().display()),
                on_a_letter: false,
            },
        })
    }

    fn machine_dword(key: &str) -> Option<u32> {
        let (key, name) = (wide(key), wide(DEVELOPER_MODE));
        let mut value = 0u32;
        let mut bytes = size_of::<u32>() as u32;
        // SAFETY: both names end in a NUL, and `bytes` is the size of `value`.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut value).cast(),
                &mut bytes,
            )
        };
        (status == 0).then_some(value)
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }
}
