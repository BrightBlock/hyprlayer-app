//! The worktrees a Lead may write: the ones it created and still owns, plus its scratch folder.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::{AgentCaller, LeadWriteScope, PermissionMode, Workstream, WorktreeMode};

use super::commit_sandbox::{CommitSandbox, Worktree};
use super::commit_signing::Signing;
use super::{AgentControlService, AgentIdentity, blocking, denied};
use crate::claude::memory;
use crate::error::{CoreError, Result};
use crate::process::{Exec, binaries::BinaryKind};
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
        if let Some(identity) = identity {
            self.check_not_protected(identity, "create a workstream")
                .await?;
        }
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
        let claimed = self.runtime.claimed_seats.contains(session_id);
        let scope = self.scope_of(session_id, project_path, claimed).await?;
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
        self.scope_of(session_id, project_path, false).await
    }

    async fn scope_of(
        &self,
        session_id: &str,
        project_path: &str,
        claims_seat: bool,
    ) -> Result<LeadWriteScope> {
        let caller = AgentCaller::Session {
            session_id: session_id.to_string(),
        };
        let sits = self.lead_seat(&caller).await?.is_some_and(|s| s.sits());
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
            let owned = match (claims_seat, sits) {
                (true, _) => db.seat_worktree_ids(&owner)?,
                (false, true) => db.lead_worktree_ids(&owner)?,
                (false, false) => Vec::new(),
            };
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
        self.check_not_protected(identity, "commit through the server")
            .await?;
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
    crate::process::write_executable(&hook, script)?;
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
    !path.is_empty() && crate::gitops::is_confined(Path::new(path))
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
