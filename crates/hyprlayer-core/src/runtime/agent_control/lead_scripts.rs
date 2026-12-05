//! The sandbox a Lead's scripts run in. A project's script runs files from the worktree
//! (`package.json`, a setup script it calls), which a Lead can write, so what a Lead starts is
//! confined to that worktree, or refused. Tools that insist on `/tmp` (pnpm's store lock) get a
//! private one on Linux; macOS has no way to give them one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::Duration;

use super::blocking;
use super::lead_sandbox::{Reach, Sandbox, Unconfined};
use crate::error::{CoreError, Result};
use crate::process::{binaries::BinaryKind, Exec};
use crate::runtime::HyprlayerRuntime;
use crate::scripts::ScriptKind;
use crate::store::Workstream;

const NOTICE: &str = "[hyprlayer] Sandboxed for the Lead: this script writes only its worktree, \
    and local ports stay closed. To reach a dev server, run the script yourself.";

pub(crate) struct ScriptSandbox {
    sandbox: Sandbox,
    /// What runs the shell inside the sandbox: nothing, or what gives it a private `/tmp`.
    wrapper: Vec<OsString>,
    notice: String,
}

impl ScriptSandbox {
    pub fn codex(&self) -> &Path {
        self.sandbox.codex()
    }

    /// codex's working folder; the script block changes to the worktree itself.
    pub fn home(&self) -> &Path {
        self.sandbox.home()
    }

    /// codex's arguments up to the script's own, which follow `shell`.
    pub fn args(&self, shell: &Path) -> Vec<OsString> {
        let mut inner = self.wrapper.iter().cloned().chain([shell.into()]);
        let program = PathBuf::from(inner.next().unwrap_or_default());
        self.sandbox
            .args(&program)
            .into_iter()
            .chain(inner)
            .collect()
    }

    pub fn env(&self) -> impl Iterator<Item = (&'static str, OsString)> {
        let cache = self.sandbox.cache();
        // Package managers keep their caches under the home folder, which the sandbox can't write.
        self.sandbox.env().into_iter().chain([
            ("npm_config_cache", cache.join("npm").into()),
            ("npm_config_store_dir", cache.join("pnpm").into()),
            ("pnpm_config_store_dir", cache.join("pnpm").into()),
            ("XDG_RUNTIME_DIR", self.sandbox.runtime_dir().into()),
            (NOTICE_ENV, self.notice.clone().into()),
        ])
    }
}

/// The variable holding what the script prints first.
pub(crate) const NOTICE_ENV: &str = "HL_SANDBOX_NOTICE";

impl HyprlayerRuntime {
    pub(crate) async fn lead_script_sandbox(
        &self,
        item: &Workstream,
        kind: ScriptKind,
    ) -> Result<ScriptSandbox> {
        self.open_script_sandbox(item)
            .await
            .map_err(|why| CoreError::LeadScriptUnconfined { kind, why })
    }

    async fn open_script_sandbox(
        &self,
        item: &Workstream,
    ) -> std::result::Result<ScriptSandbox, Unconfined> {
        let said = |e: CoreError| Unconfined::Failed {
            detail: e.to_string(),
        };
        let git = self.binaries.require(BinaryKind::Git).await.map_err(said)?;
        let search = self.binaries.augmented_path().await;
        let (path, project) = (
            PathBuf::from(&item.worktree_path),
            PathBuf::from(&item.project_path),
        );
        let base = self.paths.app_data_dir.join("lead-script").join(&item.id);
        let (root, project, base) = blocking(move || {
            std::fs::create_dir_all(&base)?;
            // A symlink here would move what the sandbox may write.
            let root = match std::fs::symlink_metadata(&path)?.is_symlink() {
                true => Err(CoreError::InvalidPath {
                    path: path.display().to_string(),
                }),
                false => Ok(dunce::canonicalize(&path)?),
            }?;
            Ok((
                root,
                dunce::canonicalize(project)?,
                dunce::canonicalize(base)?,
            ))
        })
        .await
        .map_err(said)?;
        let rev_parse = |at: &Path, what: &'static str| {
            let asked = Exec::new(&git).cwd(at).env("PATH", &search).args([
                "rev-parse",
                "--path-format=absolute",
                what,
            ]);
            async move {
                let out = asked.run().await?;
                Ok::<_, CoreError>(dunce::canonicalize(out.stdout.trim_end())?)
            }
        };
        let top = rev_parse(&root, "--show-toplevel").await.map_err(said)?;
        let common = rev_parse(&root, "--git-common-dir").await.map_err(said)?;
        let shared = rev_parse(&project, "--git-common-dir")
            .await
            .map_err(said)?;
        if top != root || common != shared {
            return Err(Unconfined::Failed {
                detail: "the workstream is not a worktree of this project".into(),
            });
        }
        // In the project's own checkout, `.hyprlayer` holds the commands the user's runs execute.
        let read_only = std::iter::once(root.join(".git"))
            .chain(Some(root.join(".hyprlayer")).filter(|dir| root == project && dir.exists()))
            .collect();
        let scratch = base.join("scratch");
        let sandbox = Sandbox::open(Reach {
            codex: self.binaries.resolve(BinaryKind::Codex).await,
            git,
            search: search.clone(),
            home: base.join("home").join(uuid::Uuid::new_v4().to_string()),
            scratch: scratch.clone(),
            writable: vec![root.clone()],
            read_only,
        })
        .await?;
        let tmp = private_tmp(&sandbox, &search, [&root, &scratch], &common).await;
        let (wrapper, missing) = match tmp {
            Ok(wrapper) => (wrapper, None),
            Err(why) => (Vec::new(), Some(why)),
        };
        let notice = std::iter::once(NOTICE.to_string())
            .chain(missing.map(|why| format!("[hyprlayer] /tmp is read-only here: {why}")))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(ScriptSandbox {
            sandbox,
            wrapper,
            notice,
        })
    }
}

/// The command that, inside the sandbox, mounts an empty `/tmp` of the run's own and puts back
/// what the script needs should it live under `/tmp`. The host's `/tmp` is never writable.
#[cfg(target_os = "linux")]
async fn private_tmp(
    sandbox: &Sandbox,
    search: &std::ffi::OsStr,
    writable: [&PathBuf; 2],
    git_common: &Path,
) -> std::result::Result<Vec<OsString>, String> {
    let bwrap = std::env::split_paths(search)
        .map(|dir| dir.join("bwrap"))
        .find(|path| path.is_file())
        .ok_or("bubblewrap (`bwrap`) is not installed")?;
    let bind = |flag: &str, path: &Path| [flag.into(), path.into(), path.into()];
    let wrapper: Vec<OsString> = std::iter::once(bwrap.clone().into_os_string())
        .chain(["--die-with-parent".into()])
        .chain(bind("--bind", Path::new("/")))
        .chain(bind("--dev-bind", Path::new("/dev")))
        .chain(["--tmpfs".into(), "/tmp".into()])
        .chain(bind("--ro-bind", git_common))
        .chain(writable.into_iter().flat_map(|path| bind("--bind", path)))
        .chain(["--".into()])
        .collect();
    let tried = sandbox
        .command(&bwrap)
        .args(&wrapper[1..])
        .arg("true")
        .timeout(Duration::from_secs(15))
        .run_unchecked()
        .await
        .map_err(|e| e.to_string())?;
    match tried.exit_code {
        Some(0) => Ok(wrapper),
        _ => Err(format!(
            "bubblewrap (`bwrap`) can't run in the sandbox: {}",
            tried.stderr.trim()
        )),
    }
}

/// macOS has no mount namespaces.
#[cfg(not(target_os = "linux"))]
async fn private_tmp(
    _sandbox: &Sandbox,
    _search: &std::ffi::OsStr,
    _writable: [&PathBuf; 2],
    _git_common: &Path,
) -> std::result::Result<Vec<OsString>, String> {
    Err("this system can't give the script one of its own. pnpm 12.8 needs it, and pnpm 12.26 does not".into())
}
