//! The worktrees a Lead may write: the ones it created and still owns, plus its scratch folder.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::{AgentCaller, LeadWriteScope, PermissionMode, Workstream, WorktreeMode};

use super::{blocking, denied, AgentControlService, AgentIdentity};
use crate::claude::memory;
use crate::error::{CoreError, Result};
use crate::process::{binaries::BinaryKind, Exec};
use crate::runtime::lead_dirs;
use crate::runtime::workstreams::{CreateWorkstreamRequest, CreateWorkstreamResult};

const COMMIT_TIMEOUT: Duration = Duration::from_secs(600);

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
        let created = self.runtime.workstreams().create(request).await?;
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
        let at_root = || Exec::new(&git).cwd(&root).env("PATH", &search);
        let rev_parse = |what: &'static str| async move {
            let out = at_root()
                .args(["rev-parse", "--path-format=absolute", what])
                .run()
                .await?;
            Ok::<_, CoreError>(dunce::canonicalize(out.stdout.trim_end())?)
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
        // Named outright, so a rewritten `.git` file can't point the commit elsewhere.
        let pinned = || {
            at_root()
                .arg("--git-dir")
                .arg(&git_dir)
                .arg("--work-tree")
                .arg(&root)
        };
        let head = pinned()
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .run_unchecked()
            .await?;
        if head.stdout.trim_end() != format!("refs/heads/{}", item.branch) {
            return Err(denied(&format!(
                "the worktree is not on its own branch, {}",
                item.branch
            )));
        }
        let config = pinned()
            .args(["config", "--show-origin", "--null", "--list"])
            .run()
            .await?;
        let hooks = TrustedGit {
            worktree: &root,
            common: &common,
            writable: &writable,
            search: &search,
            home: &self.runtime.environment.home_dir,
        }
        .hooks(&config.stdout)?;
        let run = |exec: Exec| async {
            let out = exec.timeout(COMMIT_TIMEOUT).run_unchecked().await?;
            match out.exit_code {
                Some(0) => Ok(out),
                _ if out.stderr.contains("index.lock") => Err(CoreError::LeadCommitBusy {
                    path: root.display().to_string(),
                }),
                _ => Err(denied(&format!(
                    "git refused: {}{}",
                    out.stderr.trim(),
                    out.stdout.trim()
                ))),
            }
        };
        let hooked = || {
            pinned()
                .arg("-c")
                .arg(format!("core.hooksPath={}", hooks.display()))
                .arg("--literal-pathspecs")
        };
        if !paths.is_empty() {
            run(hooked().args(["add", "--all", "--"]).args(paths)).await?;
        }
        let commit = hooked()
            .args(["commit", "--file", "-"])
            .stdin(message.into_bytes());
        run(match paths {
            [] => commit.arg("--all"),
            _ => commit.args(["--only", "--"]).args(paths),
        })
        .await?;
        let made = pinned().args(["rev-parse", "HEAD"]).run().await?;
        Ok(made.stdout.trim_end().to_string())
    }

    async fn hold_lead_worktree(&self, workstream_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.runtime
            .agent_spawn_locks
            .acquire(&format!("lead-worktree:{workstream_id}"))
            .await
    }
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
struct TrustedGit<'a> {
    worktree: &'a Path,
    common: &'a Path,
    writable: &'a [PathBuf],
    search: &'a OsStr,
    home: &'a Path,
}

impl TrustedGit<'_> {
    /// The hooks directory to pin, from `git config --show-origin --null --list`.
    fn hooks(&self, config: &str) -> Result<PathBuf> {
        let fields: Vec<&str> = config.split_terminator('\0').collect();
        let entries = fields.as_chunks::<2>().0.iter().filter_map(|pair| {
            let (key, value) = pair[1].split_once('\n')?;
            Some((pair[0], key, value))
        });
        let mut hooks = self.common.join("hooks");
        for (origin, key, value) in entries {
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

    fn command(&self, value: &str) -> Result<()> {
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

    fn outside(&self, path: &Path) -> Result<PathBuf> {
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
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyprlayer_models::{AgentControlLevel, Stage};

    use super::super::test_runtime;
    use super::*;
    use crate::agent::Harness;
    use crate::runtime::HyprlayerRuntime;
    use crate::store::{NewSession, NewWorkstream};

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
    fn attribution_lines_leave_the_message() {
        let message = "fix: typo\n\nBody.\n\n🤖 Generated with [Claude Code](https://x)\nCo-Authored-By: Claude <a@b>\nAssisted-by: codex\n";
        assert_eq!(clean_commit_message(message), "fix: typo\n\nBody.");
        assert_eq!(
            clean_commit_message("Generated by protoc, now checked in"),
            "Generated by protoc, now checked in"
        );
    }
}
