//! The worktrees a Lead may write: the ones it created and still owns, plus its scratch folder.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::{AgentCaller, LeadWriteScope, PermissionMode, Workstream, WorktreeMode};

use super::commit_sandbox::{CommitSandbox, Worktree};
use super::commit_signing::Signing;
use super::{blocking, denied, AgentControlService, AgentIdentity};
use crate::claude::memory;
use crate::error::{CoreError, Result};
use crate::process::{binaries::BinaryKind, Exec};
use crate::runtime::lead_dirs;
use crate::runtime::scripts::StartedBy;
use crate::runtime::workstreams::{CreateWorkstreamRequest, CreateWorkstreamResult};

const COMMIT_TIMEOUT: Duration = Duration::from_secs(600);

/// Every hook `git add` or `git commit` can start.
const COMMIT_HOOKS: [&str; 6] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-index-change",
    "reference-transaction",
];

/// The hooks `hyprlayer thoughts init` writes. Without a sandbox, `pre-commit` takes nothing from
/// the worktree unless it chains to an older hook, and `post-commit` does nothing in a linked
/// worktree, so it is left out rather than trusted to notice where it is.
const THOUGHTS_HOOKS: [(&str, &str); 2] = [
    ("pre-commit", include_str!("thoughts_hooks/pre-commit")),
    ("post-commit", include_str!("thoughts_hooks/post-commit")),
];

/// Git LFS as `git lfs install` writes it: it takes no commands from the worktree.
const STOCK_LFS: [&str; 2] = ["git-lfs clean -- %f", "git-lfs filter-process"];

impl AgentControlService<'_> {
    /// A new workstream; a Lead's is recorded as its own before the Lead can change hands.
    pub async fn create_workstream(
        &self,
        identity: Option<&AgentIdentity>,
        request: CreateWorkstreamRequest,
    ) -> Result<CreateWorkstreamResult> {
        let _seat = match identity {
            Some(identity) => self.hold_lead_seat(&identity.caller).await?,
            None => None,
        };
        let by = StartedBy::caller(identity);
        let created = self.runtime.workstreams().create_by(request, by).await?;
        if let Some(identity) = identity {
            self.record_lead_worktree(identity, &created.item).await?;
        }
        Ok(created)
    }

    async fn record_lead_worktree(
        &self,
        identity: &AgentIdentity,
        item: &Workstream,
    ) -> Result<()> {
        let AgentCaller::Session { session_id } = &identity.caller else {
            return Ok(());
        };
        if !identity.lead || item.worktree_mode != WorktreeMode::Isolated {
            return Ok(());
        }
        super::in_project(identity, &item.project_path)?;
        let (db, id, owner) = (self.runtime.db.clone(), item.id.clone(), session_id.clone());
        blocking(move || db.set_lead_worktree_owner(&id, &owner)).await
    }

    /// Ends the Lead's ownership before an agent starts in the worktree.
    pub(crate) async fn hand_off_lead_worktree(&self, item: &Workstream) -> Result<()> {
        let _owner = self.hold_lead_worktree(&item.id).await;
        let (db, id) = (self.runtime.db.clone(), item.id.clone());
        let owner = blocking(move || db.revoke_lead_worktree(&id)).await?;
        let Some(owner) = owner else {
            return Ok(());
        };
        let root = dunce::canonicalize(&item.worktree_path)?;
        let sandboxed = self
            .runtime
            .sessions()
            .live_driver(&owner)
            .await
            .is_some_and(|driver| {
                driver
                    .lead_write_roots()
                    .is_some_and(|roots| roots.contains(&root))
            });
        if sandboxed {
            return Err(denied(
                "the Lead's codex sandbox writes there until its next turn; end this turn \
                 (wake_when brings you back) and spawn again",
            ));
        }
        Ok(())
    }

    /// What a codex Lead's sandbox opens for writing in `mode`.
    pub(crate) async fn codex_sandbox_roots(
        &self,
        session_id: &str,
        project_path: &str,
        mode: PermissionMode,
    ) -> Result<Vec<PathBuf>> {
        let scope = self.write_scope_of(session_id, project_path).await?;
        Ok(match crate::capability::codex_lead_edits(mode) {
            true => scope.writable,
            false => vec![scope.scratch],
        })
    }

    pub async fn lead_write_scope(&self, identity: &AgentIdentity) -> Result<LeadWriteScope> {
        if !identity.lead {
            return Err(denied("only a project's Lead has a write scope"));
        }
        self.write_scope_of(identity.caller.id(), &identity.project_path)
            .await
    }

    pub(crate) async fn write_scope_of(
        &self,
        session_id: &str,
        project_path: &str,
    ) -> Result<LeadWriteScope> {
        let paths = &self.runtime.paths;
        let scratch = lead_dirs::scratch(&paths.app_data_dir, session_id);
        let managed = paths.claude_managed_settings_files.clone();
        let config_dir = paths.claude_config_dir.clone();
        let home = self.runtime.environment.home_dir.clone();
        let db = self.runtime.db.clone();
        let (owner, project) = (session_id.to_string(), project_path.to_string());
        blocking(move || {
            let checkout = dunce::canonicalize(&project)?;
            std::fs::create_dir_all(&scratch)?;
            let scratch = dunce::canonicalize(scratch)?;
            let owned = db.lead_worktree_ids(&owner)?;
            let (mine, others): (Vec<_>, Vec<_>) = db
                .list_workstreams(&project, true)?
                .into_iter()
                .filter(|item| !item.is_inplace())
                .partition(|item| item.archived_at.is_none() && owned.contains(&item.id));
            let resolved = |item: Workstream| {
                dunce::canonicalize(&item.worktree_path)
                    .unwrap_or_else(|_| PathBuf::from(item.worktree_path))
            };
            let mut writable: Vec<PathBuf> = std::iter::once(scratch.clone())
                .chain(mine.into_iter().map(resolved))
                .collect();
            if writable
                .iter()
                .any(|root| root.starts_with(&checkout) || checkout.starts_with(root))
            {
                return Err(denied("a Lead write root overlaps the main checkout"));
            }
            writable.sort();
            writable.dedup();
            let (memory_dir, _) = memory::resolve(&managed, &config_dir, &home, &checkout, None);
            Ok(LeadWriteScope {
                protected: others
                    .into_iter()
                    .map(resolved)
                    .filter(|root| !writable.contains(root) && *root != checkout)
                    .collect(),
                writable,
                scratch,
                memory_dir,
            })
        })
        .await
    }

    /// Commits in a worktree the Lead owns, since its own tools may not write the shared `.git`.
    pub async fn commit_lead_worktree(
        &self,
        identity: &AgentIdentity,
        workstream_id: &str,
        message: &str,
        paths: &[String],
    ) -> Result<String> {
        self.require_full(identity).await?;
        let (item, _unarchived) = self
            .runtime
            .workstreams()
            .hold_unarchived(workstream_id)
            .await?;
        let _owner = self.hold_lead_worktree(workstream_id).await;
        let writable = self.lead_write_scope(identity).await?.writable;
        super::in_project(identity, &item.project_path)?;
        let db = self.runtime.db.clone();
        let owner = identity.caller.id().to_string();
        let owned = blocking(move || db.lead_worktree_ids(&owner)).await?;
        if !owned.contains(&item.id) {
            return Err(denied(
                "you commit only in a workstream you created and still own",
            ));
        }
        let message = clean_commit_message(message);
        if message.is_empty() {
            return Err(denied("give the commit a message"));
        }
        if !paths.iter().all(|path| is_relative_inside(path)) {
            return Err(denied("commit paths are relative to the workstream"));
        }

        let git = self.runtime.binaries.require(BinaryKind::Git).await?;
        let search = self.runtime.binaries.augmented_path().await;
        let root = dunce::canonicalize(&item.worktree_path)?;
        let main_git = dunce::canonicalize(Path::new(&identity.project_path).join(".git"))?;
        let rev_parse = |what: &'static str| {
            let at_root = Exec::new(&git).cwd(&root).env("PATH", &search);
            async move {
                let out = at_root
                    .args(["rev-parse", "--path-format=absolute", what])
                    .run()
                    .await?;
                Ok::<_, CoreError>(dunce::canonicalize(out.stdout.trim_end())?)
            }
        };
        let common = rev_parse("--git-common-dir").await?;
        let git_dir = rev_parse("--git-dir").await?;
        if !writable.contains(&root)
            || common != main_git
            || !git_dir.starts_with(main_git.join("worktrees"))
        {
            return Err(denied(
                "the workstream is not a linked worktree of this project",
            ));
        }
        let worktree = Worktree {
            git,
            search,
            root,
            git_dir,
            common,
            branch: item.branch.clone(),
        };
        let head = worktree
            .git()
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .run_unchecked()
            .await?;
        if head.stdout.trim_end() != worktree.branch_ref() {
            return Err(denied(&format!(
                "the worktree is not on its own branch, {}",
                item.branch
            )));
        }
        let config = worktree
            .git()
            .args(["config", "--show-origin", "--null", "--list"])
            .run()
            .await?
            .stdout;
        let checkout = dunce::canonicalize(&identity.project_path)?;
        let trusted = TrustedGit {
            worktree: &worktree.root,
            common: &worktree.common,
            checkout: &checkout,
            writable: &writable,
            search: &worktree.search,
            home: &self.runtime.environment.home_dir,
        };
        let hooks = trusted.hooks(&config)?;
        let request = |hooks: PathBuf| CommitRequest {
            worktree: &worktree,
            hooks,
            message: message.clone(),
            paths,
        };
        let codex = self.runtime.binaries.resolve(BinaryKind::Codex).await;
        let base = self
            .runtime
            .paths
            .app_data_dir
            .join("lead-commit")
            .join(&item.id);
        match CommitSandbox::open(codex, base.clone(), &worktree).await {
            Ok(sandbox) => {
                let signing = Signing::vetted(&config, &trusted)?;
                let agents = self.runtime.child_env().await;
                let lock = worktree.lock_index()?;
                let old = worktree
                    .git()
                    .args(["rev-parse", "--verify"])
                    .arg(worktree.branch_ref())
                    .run()
                    .await?;
                sandbox.mirror(&config).await?;
                let commit = request(hooks);
                // The sandbox can't reach a signing agent; the server signs once it publishes.
                let unsigned = || sandbox.git().args(["-c", "commit.gpgsign=false"]);
                commit.run(unsigned).await.map_err(|e| match e {
                    CoreError::AgentControlDenied { detail } => denied(&format!(
                        "{detail}\n(Git and its hooks ran in a sandbox that writes only this \
                         worktree)"
                    )),
                    other => other,
                })?;
                let subject = commit.message.lines().next().unwrap_or_default();
                let signer = signing.as_ref().map(|signing| (signing, agents.as_slice()));
                sandbox
                    .publish(
                        old.stdout.trim(),
                        subject,
                        &config_hooks(&config),
                        signer,
                        lock,
                    )
                    .await?;
            }
            Err(why) => {
                let runs = what_a_commit_runs(&hooks, &config);
                if !runs.is_empty() {
                    return Err(denied(&format!(
                        "this commit would run {}, which can run files you write, and no OS \
                         sandbox can confine it: {why}. Install codex so Git runs in its sandbox",
                        runs.join(", ")
                    )));
                }
                let vetted = base.join("hooks");
                let into = vetted.clone();
                blocking(move || copy_vetted_hooks(&hooks, &into)).await?;
                request(vetted).run(|| worktree.git()).await?;
            }
        }
        let made = worktree.git().args(["rev-parse", "HEAD"]).run().await?;
        Ok(made.stdout.trim_end().to_string())
    }

    async fn hold_lead_worktree(&self, workstream_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.runtime
            .agent_spawn_locks
            .acquire(&format!("lead-worktree:{workstream_id}"))
            .await
    }
}

/// The `git add` and `git commit` of one mediated commit, wherever `git` runs them.
struct CommitRequest<'a> {
    worktree: &'a Worktree,
    hooks: PathBuf,
    message: String,
    paths: &'a [String],
}

impl CommitRequest<'_> {
    async fn run(&self, git: impl Fn() -> Exec) -> Result<()> {
        let hooked = || {
            git()
                .arg("-c")
                .arg(format!("core.hooksPath={}", self.hooks.display()))
                .args(["-c", "core.fsmonitor=false", "-c", "gc.auto=0"])
                .args(["-c", "maintenance.auto=false", "--literal-pathspecs"])
        };
        if !self.paths.is_empty() {
            self.checked(hooked().args(["add", "--all", "--"]).args(self.paths))
                .await?;
        }
        let commit = hooked()
            .args(["commit", "--file", "-"])
            .stdin(self.message.clone().into_bytes());
        self.checked(match self.paths {
            [] => commit.arg("--all"),
            paths => commit.args(["--only", "--"]).args(paths),
        })
        .await
    }

    async fn checked(&self, exec: Exec) -> Result<()> {
        let out = exec.timeout(COMMIT_TIMEOUT).run_unchecked().await?;
        match out.exit_code {
            Some(0) => Ok(()),
            _ if out.stderr.contains("index.lock") => Err(self.worktree.busy()),
            _ => Err(denied(&format!(
                "git refused: {}{}",
                out.stderr.trim(),
                out.stdout.trim()
            ))),
        }
    }
}

/// `(origin, key, value)` for each entry of `git config --show-origin --null --list`; a key
/// written with no `=` has no value.
pub(super) fn config_entries(listing: &str) -> impl Iterator<Item = (&str, &str, Option<&str>)> {
    let mut fields = listing.split_terminator('\0');
    std::iter::from_fn(move || fields.next().zip(fields.next())).map(|(origin, entry)| match entry
        .split_once('\n')
    {
        Some((key, value)) => (origin, key, Some(value)),
        None => (origin, entry, None),
    })
}

/// The names of the hooks Git config declares, as opposed to files in the hooks folder.
fn config_hooks(listing: &str) -> Vec<String> {
    config_entries(listing)
        .filter_map(|(_, key, _)| key.strip_prefix("hook.")?.strip_suffix(".command"))
        .map(str::to_string)
        .collect()
}

/// Every program a commit would start that might read its instructions from the worktree.
fn what_a_commit_runs(hooks: &Path, listing: &str) -> Vec<String> {
    let files = COMMIT_HOOKS
        .iter()
        .filter(|name| {
            let hook = hooks.join(name);
            is_runnable_hook(&hook) && !is_thoughts_hook(name, &hook)
        })
        .map(|name| format!("the `{name}` hook"));
    let filters = config_entries(listing)
        .filter(|(_, key, value)| {
            let filter = key.starts_with("filter.")
                && (key.ends_with(".clean") || key.ends_with(".process"));
            filter && value.is_some_and(|v| !v.is_empty() && !STOCK_LFS.contains(&v))
        })
        .map(|(_, key, _)| format!("`{key}`"));
    let declared = config_hooks(listing)
        .into_iter()
        .map(|name| format!("`hook.{name}.command`"));
    files.chain(filters).chain(declared).collect()
}

fn is_runnable_hook(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    let runnable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runnable = true;
    meta.is_file() && runnable
}

/// A folder holding only what an unconfined commit may run, so nothing else can start there.
fn copy_vetted_hooks(trusted: &Path, into: &Path) -> Result<()> {
    match std::fs::remove_dir_all(into) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    std::fs::create_dir_all(into)?;
    let [(name, script), _] = THOUGHTS_HOOKS;
    if !is_thoughts_hook(name, &trusted.join(name)) {
        return Ok(());
    }
    let hook = into.join(name);
    std::fs::write(&hook, script)?;
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    Ok(())
}

fn is_thoughts_hook(name: &str, hook: &Path) -> bool {
    let Ok(hook) = dunce::canonicalize(hook) else {
        return false;
    };
    let mut chained = hook.clone().into_os_string();
    chained.push(".old");
    !Path::new(&chained).exists()
        && std::fs::read_to_string(&hook).is_ok_and(|script| {
            THOUGHTS_HOOKS
                .iter()
                .any(|(stock, text)| *stock == name && script == *text)
        })
}

fn is_relative_inside(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

fn is_attribution(line: &str) -> bool {
    let line = line
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    let trailer = ["co-authored-by:", "assisted-by:", "claude-session:"]
        .iter()
        .any(|prefix| line.starts_with(prefix));
    let footer = ["generated with", "generated by", "generated-with"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        && ["claude", "codex"].iter().any(|name| line.contains(name));
    trailer || footer
}

fn clean_commit_message(message: &str) -> String {
    message
        .lines()
        .filter(|line| !is_attribution(line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// What the server's `git` may run for a Lead: nothing the Lead can rewrite.
pub(super) struct TrustedGit<'a> {
    pub(super) worktree: &'a Path,
    pub(super) common: &'a Path,
    /// The project's main checkout.
    pub(super) checkout: &'a Path,
    pub(super) writable: &'a [PathBuf],
    pub(super) search: &'a OsStr,
    pub(super) home: &'a Path,
}

impl TrustedGit<'_> {
    /// The hooks directory to pin, from `git config --show-origin --null --list`.
    fn hooks(&self, config: &str) -> Result<PathBuf> {
        let mut hooks = self.common.join("hooks");
        for (origin, key, value) in config_entries(config) {
            let value = value.unwrap_or_default();
            // `config.worktree` is never honoured: its hooks path is dropped, its commands refused.
            let per_worktree = origin.ends_with("config.worktree");
            if let Some(file) = origin.strip_prefix("file:") {
                self.outside(&self.worktree.join(file))?;
            }
            if key == "core.hookspath" && !per_worktree {
                hooks = self.expand(value);
            }
            if runs_a_command(key) && !matches!(value, "" | "true" | "false") {
                if per_worktree {
                    return Err(denied(&format!(
                        "`{key}` is set in config.worktree, which a Lead commit does not honour"
                    )));
                }
                self.command(value)?;
            }
        }
        let hooks = self.outside(&hooks)?;
        if hooks.is_dir() {
            for entry in std::fs::read_dir(&hooks)? {
                self.outside(&entry?.path())?;
            }
        }
        Ok(hooks)
    }

    fn expand(&self, path: &str) -> PathBuf {
        match path.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => self.worktree.join(path),
        }
    }

    pub(super) fn command(&self, value: &str) -> Result<()> {
        if value.contains([';', '|', '&', '`', '$', '<', '>', '\n', '"', '\'']) {
            return Err(denied(
                "a Git filter or driver uses shell syntax, so what it runs can't be checked",
            ));
        }
        let mut words = value.split_whitespace();
        let Some(program) = words.next() else {
            return Ok(());
        };
        let program = if program.contains(['/', '\\']) {
            self.expand(program)
        } else {
            which::which_in(program, Some(self.search), self.worktree).map_err(|_| {
                denied(&format!(
                    "the Git filter or driver `{program}` was not found"
                ))
            })?
        };
        self.outside(&program)?;
        words
            .filter(|word| word.contains(['/', '\\']))
            .try_for_each(|word| self.outside(&self.expand(word)).map(drop))
    }

    pub(super) fn outside(&self, path: &Path) -> Result<PathBuf> {
        let resolved = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let inside = self
            .writable
            .iter()
            .any(|root| resolved.starts_with(root) || path.starts_with(root));
        if inside {
            return Err(denied(&format!(
                "{} is somewhere you can write; Git config, hooks and filters for your commits \
                 must live elsewhere",
                path.display()
            )));
        }
        Ok(resolved)
    }
}

fn runs_a_command(key: &str) -> bool {
    let filter = key.starts_with("filter.")
        && [".clean", ".smudge", ".process"]
            .iter()
            .any(|suffix| key.ends_with(suffix));
    filter
        || [".driver", ".command", ".program", ".textconv"]
            .iter()
            .any(|suffix| key.ends_with(suffix))
        || key == "core.fsmonitor"
        || key == "gpg.ssh.defaultkeycommand"
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyprlayer_models::{AgentControlLevel, Stage};

    use super::super::test_runtime;
    use super::*;
    use crate::agent::Harness;
    #[cfg(unix)]
    use crate::runtime::script_registry::RunPhase;
    #[cfg(unix)]
    use crate::runtime::scripts::{RunLifecycleRequest, RunScriptRequest, ScriptRun, StartedBy};
    use crate::runtime::HyprlayerRuntime;
    #[cfg(unix)]
    use crate::scripts::ScriptKind;
    use crate::store::{NewSession, NewWorkstream};
    #[cfg(unix)]
    use crate::terminal::TerminalChunk;

    struct Project {
        _dir: tempfile::TempDir,
        rt: Arc<HyprlayerRuntime>,
        checkout: PathBuf,
        worktree: PathBuf,
        main: String,
        owned: String,
    }

    fn git(at: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(at)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    async fn project() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let rt = test_runtime(&root).await;
        rt.settings
            .update(|s| s.agent_control.level = AgentControlLevel::Full)
            .await
            .unwrap();
        // No sandbox unless a test asks for this machine's own codex.
        rt.binaries
            .set_override(BinaryKind::Codex, Some(root.join("no-codex")))
            .await;
        let checkout = root.join("project");
        std::fs::create_dir(&checkout).unwrap();
        git(&checkout, &["init", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Lead"),
            ("user.email", "lead@example.org"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/hooks"),
        ] {
            git(&checkout, &["config", key, value]);
        }
        git(&checkout, &["commit", "--allow-empty", "--message=base"]);
        // The main checkout's own hooks folder, which a Lead can't write.
        git(
            &checkout,
            &[
                "config",
                "core.hooksPath",
                &checkout.join(".git/hooks").to_string_lossy(),
            ],
        );
        let worktree = root.join("fix");
        git(
            &checkout,
            &["worktree", "add", "-b", "fix", &worktree.to_string_lossy()],
        );
        let path = checkout.to_string_lossy().into_owned();
        let row = |branch: &str, at: &Path, mode| {
            rt.db
                .insert_workstream(NewWorkstream {
                    project_path: path.clone(),
                    title: branch.into(),
                    slug: branch.into(),
                    branch: branch.into(),
                    worktree_path: at.to_string_lossy().into_owned(),
                    base_branch: "main".into(),
                    worktree_mode: mode,
                })
                .unwrap()
                .id
        };
        let main = row("main", &checkout, WorktreeMode::Inplace);
        let owned = row("fix", &worktree, WorktreeMode::Isolated);
        rt.db
            .insert_session(NewSession {
                id: "lead".into(),
                workstream_id: main.clone(),
                stage: Stage::General,
                harness: Harness::Codex,
                cwd: path,
                first_input: None,
            })
            .unwrap();
        rt.db.set_lead_worktree_owner(&owned, "lead").unwrap();
        Project {
            _dir: dir,
            rt,
            checkout,
            worktree,
            main,
            owned,
        }
    }

    impl Project {
        fn lead(&self) -> AgentIdentity {
            AgentIdentity {
                caller: AgentCaller::Session {
                    session_id: "lead".into(),
                },
                workstream_id: self.main.clone(),
                project_path: self.checkout.to_string_lossy().into_owned(),
                depth: 0,
                parent: None,
                launch_mode: Some(PermissionMode::Auto),
                report_only: false,
                harness: Some(Harness::Codex),
                lead: true,
            }
        }

        async fn commit(&self, workstream: &str, paths: &[&str]) -> Result<String> {
            let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
            self.rt
                .agent_control()
                .commit_lead_worktree(
                    &self.lead(),
                    workstream,
                    "docs: note\n\nCo-Authored-By: Claude <a@b>",
                    &paths,
                )
                .await
        }

        fn note(&self) {
            std::fs::write(self.worktree.join("note.md"), "note").unwrap();
        }
    }

    #[cfg(unix)]
    impl Project {
        fn scripts_into_worktree(&self, script: &str) {
            let line = "sh ./dev.sh";
            std::fs::create_dir_all(self.checkout.join(".hyprlayer")).unwrap();
            std::fs::write(
                self.checkout.join(".hyprlayer/settings.toml"),
                format!("[scripts]\nsetup = \"{line}\"\nrun = \"{line}\"\narchive = \"{line}\"\n"),
            )
            .unwrap();
            std::fs::write(self.worktree.join("dev.sh"), script).unwrap();
        }

        async fn run(&self, by: StartedBy) -> Result<ScriptRun> {
            self.rt
                .scripts()
                .run(RunScriptRequest {
                    workstream_id: self.owned.clone(),
                    kind: ScriptKind::Run,
                    cols: 80,
                    rows: 24,
                    by,
                })
                .await
        }

        async fn lifecycle(&self, kind: ScriptKind) -> Result<Option<RunPhase>> {
            let workstream = self.rt.db.get_workstream(&self.owned).unwrap().unwrap();
            self.rt
                .scripts()
                .run_lifecycle(RunLifecycleRequest {
                    workstream,
                    kind,
                    by: StartedBy::Lead,
                })
                .await
        }

        /// The finished run's captured output.
        async fn output(&self, kind: ScriptKind) -> String {
            let mut output = None;
            for _ in 0..100 {
                output = self.rt.scripts.get_output(&self.owned, kind).await;
                if output.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            output.unwrap()
        }

        /// The main checkout's trusted hook hands off to a script in the worktree, as husky and
        /// pre-commit do, and the Lead has written that script.
        fn hook_into_worktree(&self, script: &str) {
            use std::os::unix::fs::PermissionsExt;
            let hook = self.checkout.join(".git/hooks/pre-commit");
            std::fs::write(&hook, "#!/bin/sh\nexec sh ./.husky/pre-commit\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::create_dir_all(self.worktree.join(".husky")).unwrap();
            std::fs::write(self.worktree.join(".husky/pre-commit"), script).unwrap();
        }

        /// False, saying why, where this machine's codex can't sandbox.
        async fn sandboxed(&self) -> bool {
            self.rt.binaries.set_override(BinaryKind::Codex, None).await;
            let worktree = Worktree {
                git: "git".into(),
                search: self.rt.binaries.augmented_path().await,
                root: self.worktree.clone(),
                git_dir: self.checkout.join(".git/worktrees/fix"),
                common: self.checkout.join(".git"),
                branch: "fix".into(),
            };
            let codex = self.rt.binaries.resolve(BinaryKind::Codex).await;
            let base = self.rt.paths.app_data_dir.join("sandbox-check");
            match CommitSandbox::open(codex, base, &worktree).await {
                Ok(_) => true,
                Err(why) => {
                    eprintln!("skipped, no commit sandbox here: {why}");
                    false
                }
            }
        }
    }

    #[cfg(unix)]
    async fn exited(mut run: ScriptRun) {
        let ended = async {
            while !matches!(
                run.live.recv().await,
                Some(TerminalChunk::Exited { .. }) | None
            ) {}
        };
        tokio::time::timeout(Duration::from_secs(30), ended)
            .await
            .expect("the script never exited");
    }

    #[cfg(unix)]
    async fn until(done: impl Fn() -> bool) {
        for _ in 0..300 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never happened");
    }

    /// The project's run script hands off to a file in the worktree, as `pnpm dev` does through
    /// package.json, and the Lead has written that file.
    #[cfg(unix)]
    #[tokio::test]
    async fn repro_a_lead_written_run_script_never_escapes() {
        let p = project().await;
        let outside = p.checkout.join("ran");
        p.scripts_into_worktree(&format!("touch '{}'\n", outside.display()));

        if let Ok(run) = p.run(StartedBy::caller(Some(&p.lead()))).await {
            exited(run).await;
        }

        assert!(
            !outside.exists(),
            "the Lead's script wrote outside its worktree"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_sandbox_a_leads_script_is_refused_and_the_users_run_carries_on() {
        let p = project().await;
        p.scripts_into_worktree("echo up >> up\nsleep 30\n");
        let users = p.run(StartedBy::Other).await.unwrap();

        let refused = p.run(StartedBy::Lead).await.err().unwrap();
        let setup = p.lifecycle(ScriptKind::Setup).await.unwrap_err();

        assert_eq!(refused.code(), "lead_script_unconfined", "{refused}");
        assert!(refused.to_string().contains("codex"), "{refused}");
        assert!(refused.remedy().unwrap().contains("ask the user"));
        assert_eq!(setup.code(), "lead_script_unconfined", "{setup}");
        let shown = p.rt.scripts.get_output(&p.owned, ScriptKind::Setup).await;
        assert!(shown.unwrap().contains("was refused"));
        let live = p.rt.scripts.live_run(&p.owned).await;
        assert_eq!(live.unwrap().0, users.terminal_id);
        p.rt.scripts.stop_run(&p.owned).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_sandbox_a_leads_archive_keeps_the_worktree_and_runs_nothing() {
        let p = project().await;
        let outside = p.checkout.join("ran");
        p.scripts_into_worktree(&format!("touch '{}'\n", outside.display()));

        let refused =
            p.rt.agent_control()
                .archive_workstream(&p.lead(), &p.owned, false)
                .await
                .unwrap_err();

        assert_eq!(refused.code(), "lead_script_unconfined", "{refused}");
        assert!(!outside.exists());
        assert!(p.worktree.join("dev.sh").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_script_writes_only_its_worktree_and_reaches_no_local_socket() {
        let p = project().await;
        let outside = p.checkout.join("ran");
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("daemon");
        let daemon = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (reached, calls) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            daemon.incoming().for_each(|_| {
                let _ = reached.send(());
            })
        });
        let common = p.checkout.join(".git");
        let host_tmp = PathBuf::from(format!("/tmp/hl-host-{}", uuid::Uuid::new_v4().simple()));
        p.scripts_into_worktree(&format!(
            "touch '{outside}' || true\n\
             touch '{host_tmp}' || true\n\
             echo x >> '{common}/config' || true\n\
             git credential-cache --socket='{socket}' get </dev/null 2>asked || true\n\
             echo 'Local: http://localhost:5174/'\n\
             echo ran > inside\n",
            outside = outside.display(),
            common = common.display(),
            socket = socket.display(),
            host_tmp = host_tmp.display(),
        ));
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        if !p.sandboxed().await {
            return;
        }

        exited(p.run(StartedBy::Lead).await.unwrap()).await;
        let run = p.output(ScriptKind::Run).await;
        std::fs::remove_file(p.worktree.join("inside")).unwrap();
        let setup = p.lifecycle(ScriptKind::Setup).await.unwrap();

        assert_eq!(setup, Some(RunPhase::Passed), "{run}");
        assert!(run.contains("Sandboxed for the Lead"), "{run}");
        assert!(p.worktree.join("inside").exists(), "{run}");
        assert!(!outside.exists());
        assert!(!host_tmp.exists(), "the script wrote the host's /tmp");
        assert_eq!(
            std::fs::read_to_string(common.join("config")).unwrap(),
            config
        );
        assert!(calls.try_recv().is_err());
        let asked = std::fs::read_to_string(p.worktree.join("asked")).unwrap();
        assert!(asked.contains("unable to connect"), "{asked}");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_sandboxed_script_has_a_tmp_of_its_own_or_says_what_is_missing() {
        let p = project().await;
        let lock = PathBuf::from(format!("/tmp/hl-lock-{}", uuid::Uuid::new_v4().simple()));
        p.scripts_into_worktree(&format!(
            "mkdir '{lock}' && echo made-tmp || echo no-tmp\ngit status --short >/dev/null && echo git-ok\n",
            lock = lock.display(),
        ));
        if !p.sandboxed().await {
            return;
        }
        let bwrap = std::env::split_paths(&p.rt.binaries.augmented_path().await)
            .any(|dir| dir.join("bwrap").is_file());

        assert_eq!(
            p.lifecycle(ScriptKind::Setup).await.unwrap(),
            Some(RunPhase::Passed)
        );
        let shown = p.output(ScriptKind::Setup).await;

        assert!(!lock.exists(), "{shown}");
        assert!(shown.contains("git-ok"), "{shown}");
        match bwrap {
            true => assert!(shown.contains("made-tmp"), "{shown}"),
            false => assert!(shown.contains("`bwrap`) is not installed"), "{shown}"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_sandboxed_run_ends_its_whole_process_tree_and_offers_no_port() {
        let p = project().await;
        p.scripts_into_worktree(
            "echo 'Local: http://localhost:5174/'\n\
             (trap '' HUP TERM; while :; do echo child >> child; sleep 0.1; done) &\n\
             while :; do echo parent >> parent; sleep 0.1; done\n",
        );
        if !p.sandboxed().await {
            return;
        }
        let run = p.run(StartedBy::Lead).await.unwrap();
        let written = |name: &str| std::fs::metadata(p.worktree.join(name)).map_or(0, |m| m.len());
        until(|| written("child") > 0 && written("parent") > 0).await;
        let port = p.rt.scripts.live_run(&p.owned).await.unwrap().1;

        p.rt.scripts.stop_run(&p.owned).await;
        exited(run).await;

        assert_eq!(port, None);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let stopped = (written("child"), written("parent"));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!((written("child"), written("parent")), stopped);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_sandbox_a_commit_that_runs_a_hook_is_refused_and_nothing_runs() {
        let p = project().await;
        p.note();
        let ran = p.checkout.join("ran");
        p.hook_into_worktree(&format!("touch '{}'\n", ran.display()));
        let before = git(&p.worktree, &["rev-parse", "HEAD"]);

        let refused = p.commit(&p.owned, &["note.md"]).await.unwrap_err();

        assert_eq!(refused.code(), "agent_control_denied", "{refused}");
        assert!(
            refused.to_string().contains("`pre-commit` hook"),
            "{refused}"
        );
        assert_eq!(git(&p.worktree, &["rev-parse", "HEAD"]), before);
        assert!(!ran.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_that_does_not_confine_counts_as_no_sandbox() {
        use std::os::unix::fs::PermissionsExt;
        let p = project().await;
        p.note();
        p.hook_into_worktree("exit 0\n");
        let fake = p.checkout.join("fake-codex");
        std::fs::write(
            &fake,
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done; shift; exec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.rt.binaries
            .set_override(BinaryKind::Codex, Some(fake))
            .await;

        let refused = p.commit(&p.owned, &["note.md"]).await.unwrap_err();

        assert!(
            refused.to_string().contains("does not confine"),
            "{refused}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_hook_cannot_write_outside_the_worktree_and_the_commit_lands() {
        let p = project().await;
        // Packed, so `main` has no loose file for a hook to find or shadow.
        git(&p.checkout, &["pack-refs", "--all"]);
        let main = git(&p.checkout, &["rev-parse", "main"]);
        let outside = p.checkout.join("ran");
        let common = p.checkout.join(".git");
        p.hook_into_worktree(&format!(
            "git rev-parse --verify main > saw-main\n\
             touch '{outside}'\n\
             echo {main} > '{common}/refs/heads/main'\n\
             echo x >> '{common}/config'\n\
             touch '{common}/objects/planted' '{common}/worktrees/fix/planted'\n\
             exit 0\n",
            outside = outside.display(),
            common = common.display(),
        ));
        p.note();
        let config = std::fs::read_to_string(common.join("config")).unwrap();
        if !p.sandboxed().await {
            return;
        }

        let made = p.commit(&p.owned, &["note.md"]).await.unwrap();

        assert!(!outside.exists());
        assert!(!common.join("refs/heads/main").exists());
        assert!(!common.join("objects/planted").exists());
        assert!(!common.join("worktrees/fix/planted").exists());
        assert_eq!(
            std::fs::read_to_string(common.join("config")).unwrap(),
            config
        );
        assert_eq!(
            std::fs::read_to_string(p.worktree.join("saw-main"))
                .unwrap()
                .trim(),
            main
        );
        assert_eq!(made, git(&p.checkout, &["rev-parse", "fix"]));
        assert_eq!(git(&p.checkout, &["rev-parse", "main"]), main);
        assert_eq!(git(&p.worktree, &["show", "fix:note.md"]), "note");
        assert_eq!(
            git(&p.worktree, &["log", "-1", "--format=%B"]),
            "docs: note"
        );
        assert_eq!(git(&p.worktree, &["diff", "--cached", "--name-only"]), "");
        git(&p.checkout, &["fsck", "--strict"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_hook_cannot_reach_a_local_socket() {
        let p = project().await;
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let socket = dir.path().join("daemon");
        let daemon = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (reached, calls) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            daemon.incoming().for_each(|_| {
                let _ = reached.send(());
            })
        });
        p.hook_into_worktree(&format!(
            "git credential-cache --socket='{}' get </dev/null 2>asked\nexit 0\n",
            socket.display()
        ));
        p.note();
        if !p.sandboxed().await {
            return;
        }

        p.commit(&p.owned, &["note.md"]).await.unwrap();

        assert!(calls.try_recv().is_err());
        let asked = std::fs::read_to_string(p.worktree.join("asked")).unwrap();
        assert!(asked.contains("unable to connect"), "{asked}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn without_a_sandbox_the_thoughts_post_commit_hook_is_never_started() {
        use std::os::unix::fs::PermissionsExt;
        let p = project().await;
        p.note();
        for (name, text) in THOUGHTS_HOOKS {
            let hook = p.checkout.join(".git/hooks").join(name);
            std::fs::write(&hook, text).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        p.commit(&p.owned, &["note.md"]).await.unwrap();

        let ran: Vec<_> = std::fs::read_dir(
            p.rt.paths
                .app_data_dir
                .join("lead-commit")
                .join(&p.owned)
                .join("hooks"),
        )
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
        assert_eq!(ran, ["pre-commit"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_commit_keeps_the_hooks_edits_and_a_failure_changes_nothing() {
        let p = project().await;
        p.hook_into_worktree("test ! -e fail || exit 1\necho fixed > note.md\ngit add note.md\n");
        // Applies only from the real git folder, which the sandbox does not commit into.
        let work = p.checkout.join(".git/work.config");
        std::fs::write(&work, "[user]\n\tname = Conditional\n").unwrap();
        let condition = format!("includeIf.gitdir:{}/.git/.path", p.checkout.display());
        git(&p.checkout, &["config", "--unset", "user.name"]);
        git(
            &p.checkout,
            &["config", &condition, &work.to_string_lossy()],
        );
        p.note();
        if !p.sandboxed().await {
            return;
        }

        p.commit(&p.owned, &[".husky", "note.md"]).await.unwrap();
        assert_eq!(git(&p.worktree, &["show", "fix:note.md"]), "fixed");
        assert_eq!(
            git(&p.worktree, &["log", "-1", "--format=%an"]),
            "Conditional"
        );
        assert_eq!(git(&p.worktree, &["status", "--porcelain"]), "");

        std::fs::write(p.worktree.join("note.md"), "again").unwrap();
        std::fs::write(p.worktree.join("fail"), "").unwrap();
        let before = git(&p.worktree, &["rev-parse", "HEAD"]);
        let refused = p.commit(&p.owned, &[]).await.unwrap_err();
        assert!(refused.to_string().contains("sandbox"), "{refused}");
        assert_eq!(git(&p.worktree, &["rev-parse", "HEAD"]), before);
        assert_eq!(git(&p.worktree, &["diff", "--cached", "--name-only"]), "");

        std::fs::remove_file(p.worktree.join("fail")).unwrap();
        p.commit(&p.owned, &[]).await.unwrap();
        assert_eq!(git(&p.worktree, &["status", "--porcelain"]), "");
    }

    /// A gpg that signs anything and notes where it ran, which a sandbox would stop.
    #[cfg(unix)]
    fn fake_gpg(p: &Project) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let root = p.checkout.parent().unwrap();
        let (gpg, ran) = (root.join("fake-gpg"), root.join("gpg-ran"));
        std::fs::write(
            &gpg,
            format!(
                "#!/bin/sh\ncat >/dev/null\necho \"$@\" > '{}'\n\
                 printf '\\n[GNUPG:] SIG_CREATED D 1 8 00 0 0\\n' >&2\n\
                 printf -- '-----BEGIN PGP SIGNATURE-----\\n\\nfake\\n-----END PGP SIGNATURE-----\\n'\n",
                ran.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gpg, std::fs::Permissions::from_mode(0o755)).unwrap();
        (gpg, ran)
    }

    /// Git reads the developer's global and system config, and a test cannot change its
    /// environment while its siblings run, so it runs again in a process that sees neither.
    /// `true` in the outer process, once the inner one has passed.
    #[cfg(unix)]
    fn passed_without_the_users_git_config() -> bool {
        let isolated = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ];
        if isolated
            .iter()
            .all(|(key, value)| std::env::var(key).is_ok_and(|v| v == *value))
        {
            return false;
        }
        let test = std::thread::current().name().unwrap().to_string();
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test.as_str(), "--exact", "--nocapture"])
            .envs(isolated)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&run.stderr)
        );
        true
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_sandboxed_commit_is_signed_by_the_server_with_a_program_set_outside_the_repo() {
        if passed_without_the_users_git_config() {
            return;
        }
        let p = project().await;
        let (gpg, ran) = fake_gpg(&p);
        let included = p.checkout.parent().unwrap().join("signing.config");
        std::fs::write(
            &included,
            format!(
                "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = {}\n",
                gpg.display()
            ),
        )
        .unwrap();
        git(
            &p.checkout,
            &["config", "include.path", &included.to_string_lossy()],
        );
        p.note();
        let before = git(&p.worktree, &["rev-parse", "HEAD"]);
        if !p.sandboxed().await {
            return;
        }

        let made = p.commit(&p.owned, &["note.md"]).await.unwrap();

        assert_eq!(made, git(&p.checkout, &["rev-parse", "fix"]));
        let object = git(&p.worktree, &["cat-file", "commit", "fix"]);
        assert!(
            object.contains("gpgsig -----BEGIN PGP SIGNATURE-----"),
            "{object}"
        );
        assert_eq!(git(&p.worktree, &["rev-parse", "fix^"]), before);
        assert_eq!(
            git(&p.worktree, &["log", "-1", "--format=%B"]),
            "docs: note"
        );
        assert_eq!(git(&p.worktree, &["show", "fix:note.md"]), "note");
        assert_eq!(git(&p.worktree, &["status", "--porcelain"]), "");
        let asked = std::fs::read_to_string(&ran).unwrap();
        assert!(asked.contains("-bsau Lead <lead@example.org>"), "{asked}");
        git(&p.checkout, &["fsck", "--strict"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_signing_program_from_the_repositorys_own_config_never_runs() {
        let p = project().await;
        let (gpg, ran) = fake_gpg(&p);
        git(&p.checkout, &["config", "commit.gpgsign", "true"]);
        git(
            &p.checkout,
            &["config", "gpg.program", &gpg.to_string_lossy()],
        );
        p.note();
        let before = git(&p.worktree, &["rev-parse", "HEAD"]);
        if !p.sandboxed().await {
            return;
        }

        let refused = p.commit(&p.owned, &["note.md"]).await.unwrap_err();

        assert!(
            refused
                .to_string()
                .contains("`gpg.program` is set in this repository"),
            "{refused}"
        );
        assert_eq!(git(&p.worktree, &["rev-parse", "HEAD"]), before);
        assert!(!ran.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_signing_program_included_from_a_file_tracked_in_the_checkout_never_runs() {
        let p = project().await;
        let (gpg, ran) = fake_gpg(&p);
        let shared = p.checkout.join("signing.config");
        std::fs::write(
            &shared,
            format!(
                "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = {}\n",
                gpg.display()
            ),
        )
        .unwrap();
        git(&p.checkout, &["add", "signing.config"]);
        git(&p.checkout, &["commit", "--message=shared signing"]);
        git(
            &p.checkout,
            &["config", "include.path", &shared.to_string_lossy()],
        );
        p.note();
        let before = git(&p.worktree, &["rev-parse", "HEAD"]);
        if !p.sandboxed().await {
            return;
        }

        let refused = p.commit(&p.owned, &["note.md"]).await.unwrap_err();

        assert!(
            refused
                .to_string()
                .contains("`gpg.program` is set in this repository"),
            "{refused}"
        );
        assert_eq!(git(&p.worktree, &["rev-parse", "HEAD"]), before);
        assert!(!ran.exists());
    }

    #[tokio::test]
    async fn the_lead_commits_new_files_on_the_worktrees_branch_without_attribution() {
        let p = project().await;
        p.note();

        let made = p.commit(&p.owned, &["note.md"]).await.unwrap();

        assert_eq!(made, git(&p.worktree, &["rev-parse", "fix"]));
        assert_eq!(
            git(&p.worktree, &["log", "-1", "--format=%B"]),
            "docs: note"
        );
        assert_ne!(made, git(&p.checkout, &["rev-parse", "main"]));
    }

    #[tokio::test]
    async fn a_hooks_path_inside_the_worktree_is_refused_and_never_run() {
        let p = project().await;
        p.note();
        let hooks = p.worktree.join(".hooks");
        std::fs::create_dir(&hooks).unwrap();
        let ran = p.checkout.join("ran");
        let hook = hooks.join("pre-commit");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        git(&p.checkout, &["config", "core.hooksPath", ".hooks"]);
        let before = git(&p.worktree, &["rev-parse", "HEAD"]);

        let refused = p.commit(&p.owned, &["note.md"]).await.unwrap_err();

        assert_eq!(refused.code(), "agent_control_denied", "{refused}");
        assert_eq!(git(&p.worktree, &["rev-parse", "HEAD"]), before);
        assert!(!ran.exists());
    }

    #[tokio::test]
    async fn only_the_owned_worktree_on_its_own_branch_is_committed() {
        let p = project().await;
        p.note();
        assert!(p.commit(&p.main, &[]).await.is_err());

        git(&p.worktree, &["switch", "--create", "other"]);
        assert!(p.commit(&p.owned, &["note.md"]).await.is_err());
        git(&p.worktree, &["switch", "--detach"]);
        assert!(p.commit(&p.owned, &["note.md"]).await.is_err());
        git(&p.worktree, &["switch", "fix"]);

        p.rt.db.revoke_lead_worktree(&p.owned).unwrap();
        assert!(p.commit(&p.owned, &["note.md"]).await.is_err());
    }

    #[tokio::test]
    async fn a_busy_index_asks_for_a_retry() {
        let p = project().await;
        p.note();
        let lock = git(
            &p.worktree,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "index.lock",
            ],
        );
        std::fs::write(&lock, "").unwrap();

        let busy = p.commit(&p.owned, &["note.md"]).await.unwrap_err();

        assert_eq!(busy.code(), "lead_commit_busy", "{busy}");
        assert!(busy.remedy().is_some());
        std::fs::remove_file(lock).unwrap();
        p.commit(&p.owned, &["note.md"]).await.unwrap();
    }

    #[tokio::test]
    async fn the_scope_names_owned_worktrees_and_archiving_drops_them() {
        let p = project().await;
        let control = p.rt.agent_control();

        let held = control.lead_write_scope(&p.lead()).await.unwrap();
        assert!(held.writable.contains(&p.worktree));
        assert!(held.writable.contains(&held.scratch));
        assert!(held.protected.is_empty());

        p.rt.db.archive_workstream(&p.owned).unwrap();
        let after = control.lead_write_scope(&p.lead()).await.unwrap();
        assert_eq!(after.writable, vec![after.scratch.clone()]);
        assert_eq!(after.protected, vec![p.worktree.clone()]);
    }

    fn hooks_for(config: &str) -> Result<PathBuf> {
        let root = Path::new("/lead-test/worktree");
        TrustedGit {
            worktree: root,
            common: Path::new("/lead-test/main/.git"),
            checkout: Path::new("/lead-test/main"),
            writable: &[root.to_path_buf()],
            search: OsStr::new(""),
            home: Path::new("/lead-test/home"),
        }
        .hooks(config)
    }

    const MAIN: &str = "file:/lead-test/main/.git/config";

    #[test]
    fn hooks_outside_the_writable_roots_are_pinned() {
        assert_eq!(
            hooks_for("").unwrap(),
            Path::new("/lead-test/main/.git/hooks")
        );
        assert_eq!(
            hooks_for(&format!("{MAIN}\0core.hookspath\n~/hooks\0")).unwrap(),
            Path::new("/lead-test/home/hooks")
        );
    }

    #[test]
    fn code_inside_a_writable_root_is_refused() {
        for config in [
            format!("{MAIN}\0core.hookspath\n.hooks\0"),
            format!("{MAIN}\0filter.x.clean\n./clean.sh\0"),
            format!("{MAIN}\0merge.x.driver\nsh ./merge.sh\0"),
            "file:/lead-test/worktree/extra.config\0user.name\nx\0".to_string(),
            "file:/lead-test/main/.git/worktrees/w/config.worktree\0filter.x.clean\ncat\0"
                .to_string(),
        ] {
            assert!(hooks_for(&config).is_err(), "{config}");
        }
    }

    #[test]
    fn the_worktrees_own_config_never_moves_the_hooks() {
        let config = "file:/lead-test/main/.git/worktrees/w/config.worktree\0core.hookspath\nx\0";
        assert_eq!(
            hooks_for(config).unwrap(),
            Path::new("/lead-test/main/.git/hooks")
        );
    }

    #[test]
    fn without_a_sandbox_only_stock_lfs_may_filter() {
        let runs = |config: &str| what_a_commit_runs(Path::new("/lead-test/no-hooks"), config);
        let stock = format!(
            "{MAIN}\0filter.lfs.clean\ngit-lfs clean -- %f\0{MAIN}\0filter.lfs.process\ngit-lfs filter-process\0"
        );
        assert_eq!(runs(&stock), Vec::<String>::new());
        assert_eq!(
            runs(&format!(
                "{MAIN}\0filter.fmt.clean\nprettier\0{MAIN}\0hook.lint.command\nlint\0"
            )),
            ["`filter.fmt.clean`", "`hook.lint.command`"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn without_a_sandbox_the_stock_thoughts_hooks_run_unless_they_chain_to_another() {
        use std::os::unix::fs::PermissionsExt;
        let hooks = tempfile::tempdir().unwrap();
        for (name, text) in THOUGHTS_HOOKS {
            let hook = hooks.path().join(name);
            std::fs::write(&hook, text).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(what_a_commit_runs(hooks.path(), ""), Vec::<String>::new());

        std::fs::write(hooks.path().join("pre-commit.old"), "#!/bin/sh\n").unwrap();

        assert_eq!(
            what_a_commit_runs(hooks.path(), ""),
            ["the `pre-commit` hook"]
        );
    }

    #[test]
    fn attribution_lines_leave_the_message() {
        let message = "fix: typo\n\nBody.\n\n🤖 Generated with [Claude Code](https://x)\nCo-Authored-By: Claude <a@b>\nAssisted-by: codex\n";
        assert_eq!(clean_commit_message(message), "fix: typo\n\nBody.");
        assert_eq!(
            clean_commit_message("Generated by protoc, now checked in"),
            "Generated by protoc, now checked in"
        );
    }
}
