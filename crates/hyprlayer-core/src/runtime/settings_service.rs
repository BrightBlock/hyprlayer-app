use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_models::RuntimeEvent;
use serde::{Deserialize, Serialize};

use crate::config::EffectiveConfig;
use crate::error::{CoreError, Result};
use crate::hyprcli::{CliUpdateCheck, HyprCli};
use crate::pr;
use crate::process::Exec;
use crate::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use crate::process::login_shell::LoginCommand;
use crate::runtime::cli_auto_update::CliAutoUpdateOutcome;
use crate::runtime::terminals::login_command;
use crate::settings::AppSettings;

use super::HyprlayerRuntime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CliInstallMethodId {
    Homebrew,
    Winget,
    Scoop,
    Yay,
    Paru,
    AppleTools,
    Pacman,
    Apt,
    Dnf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliInstallMethod {
    pub id: CliInstallMethodId,
    pub label: String,
    pub command: String,
    pub available: bool,
    /// It asks for a password (an AUR helper's `sudo pacman`), so it runs in a
    /// terminal the user can type into rather than through `install_hyprlayer_cli`.
    pub in_terminal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliUpdateResult {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInstallMethods {
    pub kind: BinaryKind,
    pub methods: Vec<CliInstallMethod>,
}

struct Manager {
    id: CliInstallMethodId,
    label: &'static str,
    probe: &'static str,
    in_terminal: bool,
}

const fn manager(
    id: CliInstallMethodId,
    label: &'static str,
    probe: &'static str,
    in_terminal: bool,
) -> Manager {
    Manager {
        id,
        label,
        probe,
        in_terminal,
    }
}

#[cfg(target_os = "linux")]
const MANAGERS: &[Manager] = &[
    manager(CliInstallMethodId::Yay, "yay", "yay", true),
    manager(CliInstallMethodId::Paru, "paru", "paru", true),
    manager(CliInstallMethodId::Homebrew, "Homebrew", "brew", false),
    manager(CliInstallMethodId::Pacman, "pacman", "pacman", true),
    manager(CliInstallMethodId::Apt, "apt", "apt-get", true),
    manager(CliInstallMethodId::Dnf, "dnf", "dnf", true),
];
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
const MANAGERS: &[Manager] = &[
    manager(CliInstallMethodId::Homebrew, "Homebrew", "brew", false),
    manager(
        CliInstallMethodId::AppleTools,
        "Apple's developer tools",
        "xcode-select",
        false,
    ),
];
#[cfg(target_os = "windows")]
const MANAGERS: &[Manager] = &[
    manager(CliInstallMethodId::Winget, "winget", "winget", false),
    manager(CliInstallMethodId::Scoop, "Scoop", "scoop", false),
];

const HYPRLAYER_WINGET: &str = "winget install BrightBlock.Hyprlayer --force --accept-source-agreements --accept-package-agreements";

struct Package {
    kind: BinaryKind,
    scoop: &'static str,
    homebrew: &'static str,
    arch: &'static str,
}

const fn package(
    kind: BinaryKind,
    scoop: &'static str,
    homebrew: &'static str,
    arch: &'static str,
) -> Package {
    Package {
        kind,
        scoop,
        homebrew,
        arch,
    }
}

const PACKAGES: [Package; BinaryKind::INSTALLABLE.len()] = [
    package(
        BinaryKind::Hyprlayer,
        "hyprlayer",
        "brightblock/tap/hyprlayer",
        "hyprlayer-bin",
    ),
    package(BinaryKind::Git, "git", "git", "git"),
    package(
        BinaryKind::Claude,
        "claude-code",
        "--cask claude-code",
        "claude-code",
    ),
    package(BinaryKind::Codex, "codex", "--cask codex", "openai-codex"),
    package(
        BinaryKind::Antigravity,
        "antigravity-cli",
        "--cask antigravity-cli",
        "antigravity-cli",
    ),
    package(BinaryKind::OpenCode, "opencode", "opencode", "opencode"),
];

impl Package {
    fn command(&self, method: CliInstallMethodId) -> Option<String> {
        use CliInstallMethodId as By;
        match (method, self.kind) {
            (By::Winget, BinaryKind::Hyprlayer) => Some(HYPRLAYER_WINGET.into()),
            (By::Winget, kind) => kind.winget_id().map(|id| {
                format!(
                    "winget install --id {id} -e --source winget --silent --accept-package-agreements --accept-source-agreements --disable-interactivity"
                )
            }),
            (By::Scoop, _) => Some(format!("scoop install {}", self.scoop)),
            (By::Homebrew, BinaryKind::Antigravity) if !cfg!(target_os = "macos") => None,
            (By::Homebrew, _) => Some(format!("brew install {}", self.homebrew)),
            (By::Yay, _) => Some(format!("yay -S --needed --noconfirm {}", self.arch)),
            (By::Paru, _) => Some(format!("paru -S --needed --noconfirm {}", self.arch)),
            (By::AppleTools, BinaryKind::Git) => Some("xcode-select --install".into()),
            (By::Pacman, BinaryKind::Git) => {
                Some("sudo pacman -S --needed --noconfirm git".into())
            }
            (By::Apt, BinaryKind::Git) => {
                Some("sudo apt-get update && sudo apt-get install -y git".into())
            }
            (By::Dnf, BinaryKind::Git) => Some("sudo dnf install -y git".into()),
            (By::AppleTools | By::Pacman | By::Apt | By::Dnf, _) => None,
        }
    }
}

fn unattended_command(kind: BinaryKind, method: CliInstallMethodId) -> Result<String> {
    MANAGERS
        .iter()
        .find(|manager| manager.id == method && !manager.in_terminal)
        .and_then(|_| PACKAGES.iter().find(|package| package.kind == kind))
        .and_then(|package| package.command(method))
        .ok_or(CoreError::CliInstallUnsupported)
}

async fn package_manager_available(path: &std::ffi::OsStr, manager: &str) -> bool {
    let LoginCommand { program, args } = login_command(&format!("{manager} --version"));
    Exec::new(program)
        .args(args)
        .env("PATH", path)
        .timeout(Duration::from_secs(15))
        .run()
        .await
        .is_ok()
}

pub struct SettingsService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn settings(&self) -> SettingsService<'_> {
        SettingsService { runtime: self }
    }
}

impl SettingsService<'_> {
    pub async fn get(&self) -> AppSettings {
        self.runtime.settings.get().await
    }

    pub async fn set(&self, settings: AppSettings) -> Result<()> {
        self.changing(self.runtime.settings.set(settings)).await
    }

    pub async fn update<F>(&self, mutate: F) -> Result<AppSettings>
    where
        F: FnOnce(&mut AppSettings),
    {
        self.changing(self.runtime.settings.update(mutate)).await
    }

    async fn changing<T>(&self, write: impl Future<Output = Result<T>>) -> Result<T> {
        let _changing = self.runtime.lead_clearance.write().await;
        let lead_mode = async || self.get().await.agent_control.lead().permission_mode();
        let before = lead_mode().await;
        let written = write.await;
        if lead_mode().await != before {
            let registry = &self.runtime.session_registry;
            registry.forget_chosen_lead_modes().await;
        }
        written
    }

    pub async fn effective_config_for(&self, project_path: &str) -> Result<EffectiveConfig> {
        let loaded = self.runtime.config.load().await?;
        let thoughts = loaded
            .config
            .thoughts
            .as_ref()
            .ok_or(CoreError::ThoughtsNotConfigured)?;
        Ok(thoughts.effective_config_for(project_path))
    }

    pub async fn set_binary_override(
        &self,
        kind: BinaryKind,
        path: Option<String>,
    ) -> Result<Vec<BinaryStatus>> {
        self.runtime
            .settings
            .update(|s| match kind {
                BinaryKind::Antigravity => {
                    s.binary_overrides.remove(&BinaryKind::Antigravity);
                    s.providers.antigravity.binary_path = path.clone();
                }
                _ => match &path {
                    Some(p) => {
                        s.binary_overrides.insert(kind, p.clone());
                    }
                    None => {
                        s.binary_overrides.remove(&kind);
                    }
                },
            })
            .await?;

        self.runtime
            .binaries
            .set_override(kind, path.map(PathBuf::from))
            .await;

        let statuses = self.runtime.binaries.status_all().await;
        let _ = self.runtime.events.send(RuntimeEvent::BinariesChanged);
        Ok(statuses)
    }

    pub async fn redetect_binaries(&self) -> Vec<BinaryStatus> {
        self.runtime.binaries.redetect().await;
        let statuses = self.runtime.binaries.status_all().await;
        let _ = self.runtime.events.send(RuntimeEvent::BinariesChanged);
        if self.runtime.migrate_config_if_needed().await {
            let _ = self.runtime.events.send(RuntimeEvent::ConfigChanged);
        }
        statuses
    }

    pub async fn github_username(&self) -> Option<String> {
        let Ok(gh) = self.runtime.binaries.require(BinaryKind::Gh).await else {
            return None;
        };
        pr::github_login(&gh, &self.runtime.child_env().await).await
    }

    /// The username a branch created here is attributed to: this machine's
    /// own `USER`, not whichever client happens to be attached, because this
    /// process's git makes the commit (ADR-0009, plan Phase 5).
    pub async fn default_username(&self) -> String {
        self.runtime
            .environment
            .var("USER")
            .or_else(|| self.runtime.environment.var("USERNAME"))
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_else(|| "user".to_string())
    }

    pub async fn detect_cli_install_methods(&self) -> Vec<CliInstallMethod> {
        let every = self.install_methods(&[BinaryKind::Hyprlayer]).await;
        every.into_iter().flat_map(|tool| tool.methods).collect()
    }

    pub async fn detect_tool_install_methods(&self) -> Vec<ToolInstallMethods> {
        let tools: Vec<BinaryKind> = BinaryKind::INSTALLABLE
            .into_iter()
            .filter(|kind| *kind != BinaryKind::Hyprlayer)
            .collect();
        self.install_methods(&tools).await
    }

    async fn install_methods(&self, tools: &[BinaryKind]) -> Vec<ToolInstallMethods> {
        let path = self.runtime.binaries.augmented_path().await;
        let packages = || PACKAGES.iter().filter(|p| tools.contains(&p.kind));
        let mut managers = Vec::new();
        for manager in MANAGERS {
            if packages().any(|package| package.command(manager.id).is_some()) {
                let available = package_manager_available(&path, manager.probe).await;
                managers.push((manager, available));
            }
        }
        packages()
            .map(|package| ToolInstallMethods {
                kind: package.kind,
                methods: managers
                    .iter()
                    .filter_map(|(manager, available)| {
                        Some(CliInstallMethod {
                            id: manager.id,
                            label: manager.label.to_string(),
                            command: package.command(manager.id)?,
                            available: *available,
                            in_terminal: manager.in_terminal,
                        })
                    })
                    .collect(),
            })
            .collect()
    }

    pub async fn install_hyprlayer_cli(&self, method: CliInstallMethodId) -> Result<()> {
        let command = unattended_command(BinaryKind::Hyprlayer, method)?;
        self.run_installer(&command).await
    }

    pub async fn install_tool(
        &self,
        kind: BinaryKind,
        method: CliInstallMethodId,
    ) -> Result<BinaryStatus> {
        if kind == BinaryKind::Hyprlayer {
            return Err(CoreError::CliInstallUnsupported);
        }
        let command = unattended_command(kind, method)?;
        let binaries = &self.runtime.binaries;
        let only_unnamed = method == CliInstallMethodId::Winget
            && binaries.status(kind).await.state == BinaryState::Ok
            && binaries.needs_command(kind).await;
        let ran = match only_unnamed {
            true => Ok(()),
            false => self.run_installer(&command).await,
        };
        let status = binaries.status(kind).await;
        match (&status.version, ran) {
            (Some(_), Err(e)) if status.state != BinaryState::Ok => Err(e),
            (Some(_), _) => {
                binaries.add_command(kind).await?;
                if only_unnamed {
                    let _ = self.runtime.events.send(RuntimeEvent::BinariesChanged);
                }
                Ok(status)
            }
            (None, Err(e)) => Err(e),
            (None, Ok(())) if method == CliInstallMethodId::AppleTools => Ok(status),
            (None, Ok(())) => Err(CoreError::BinaryMissing {
                name: kind.command_name().into(),
            }),
        }
    }

    async fn run_installer(&self, command: &str) -> Result<()> {
        let path = self.runtime.binaries.augmented_path().await;
        let LoginCommand { program, args } = login_command(command);

        let ran = Exec::new(program)
            .args(args)
            .env("PATH", path)
            .timeout(Duration::from_secs(300))
            .finishes_on_stop()
            .exclusive(self.runtime.paths.app_data_dir.join("install.lock"))
            .run()
            .await;

        self.runtime.binaries.redetect().await;
        let _ = self.runtime.events.send(RuntimeEvent::BinariesChanged);
        ran.map(drop)
    }

    pub async fn hyprlayer_cli_update_check(&self) -> Result<CliUpdateCheck> {
        HyprCli::new(&self.runtime.binaries)
            .self_update_check(&self.runtime.environment.home_dir)
            .await
    }

    pub async fn update_hyprlayer_cli(&self) -> Result<CliUpdateResult> {
        let output = HyprCli::new(&self.runtime.binaries)
            .self_update(
                &self.runtime.environment.home_dir,
                &self.runtime.paths.app_data_dir.join("install.lock"),
            )
            .await?;

        self.runtime.binaries.redetect().await;
        let _ = self.runtime.events.send(RuntimeEvent::BinariesChanged);

        Ok(CliUpdateResult {
            ok: output.exit_code == Some(0),
            exit_code: output.exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    pub async fn auto_update_hyprlayer_cli(&self, app_version: String) -> CliAutoUpdateOutcome {
        super::cli_auto_update::run(self.runtime, app_version).await
    }

    pub async fn install_opencode(&self) -> Result<()> {
        let path = self.runtime.binaries.augmented_path().await;

        #[cfg(windows)]
        {
            let has_npm = Exec::new(crate::runtime::terminals::default_shell())
                .args([
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    "npm --version".to_string(),
                ])
                .env("PATH", path.as_os_str())
                .timeout(Duration::from_secs(20))
                .run()
                .await
                .is_ok();
            if !has_npm {
                return Err(CoreError::NpmMissing);
            }
        }

        #[cfg(not(windows))]
        let line = "curl -fsSL https://opencode.ai/v2/install | bash";
        #[cfg(windows)]
        let line = "npm install -g @opencode/cli";
        let LoginCommand { program, args } = login_command(line);

        let result = Exec::new(program)
            .args(args)
            .env("PATH", path)
            .timeout(Duration::from_secs(300))
            .finishes_on_stop()
            .exclusive(self.runtime.paths.app_data_dir.join("install.lock"))
            .run()
            .await;

        #[cfg(windows)]
        result.map_err(|e| CoreError::OpencodeInstallFailed {
            detail: e.to_string(),
        })?;
        #[cfg(not(windows))]
        result?;

        self.runtime.binaries.redetect().await;
        let _ = self.runtime.events.send(RuntimeEvent::BinariesChanged);
        Ok(())
    }
}
