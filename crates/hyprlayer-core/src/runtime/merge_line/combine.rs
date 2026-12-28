use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::MergeMethod;

use crate::error::{CoreError, Result};
use crate::process::{Exec, ExecOutput};
use crate::worktree;

#[derive(Clone)]
pub(super) struct Git {
    pub program: PathBuf,
    pub repo: PathBuf,
    pub overlay: Vec<(String, String)>,
}

pub(super) struct Pick {
    pub head: String,
    pub method: MergeMethod,
}

#[derive(Debug, Clone)]
pub(super) struct Made {
    pub commit: String,
    pub tree: String,
}

pub(super) struct Combined {
    pub made: Vec<Made>,
    pub clash: Option<Clash>,
}

pub(super) struct Clash {
    pub files: Vec<String>,
    pub with: Option<usize>,
}

enum Merged {
    Tree(String),
    Conflict(Vec<String>),
}

fn kept_ref(target: &str) -> String {
    format!("refs/hyprlayer/merge-line/{target}")
}

impl Git {
    fn exec(&self, args: &[&str]) -> Exec {
        worktree::git_in(&self.program, &self.repo, args, &self.overlay)
            .timeout(Duration::from_secs(120))
    }

    async fn line(&self, args: &[&str]) -> Result<String> {
        Ok(self.exec(args).run().await?.stdout.trim().to_string())
    }

    pub async fn fetch_target(&self, remote: &str, target: &str) -> Result<String> {
        let kept = kept_ref(target);
        self.fetch(remote, &[format!("+refs/heads/{target}:{kept}")])
            .await?;
        self.line(&["rev-parse", "--verify", &format!("{kept}^{{commit}}")])
            .await
    }

    pub async fn fetch_commit(&self, remotes: &[String], commit: &str) -> Result<()> {
        let mut first = None;
        for remote in remotes {
            match self.fetch(remote, &[commit.to_string()]).await {
                Ok(()) => return Ok(()),
                Err(e) => first.get_or_insert(e),
            };
        }
        first.map_or(Ok(()), Err)
    }

    async fn fetch(&self, remote: &str, what: &[String]) -> Result<()> {
        let mut args = vec![
            "-c",
            "core.askPass=",
            "-c",
            "credential.interactive=never",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            remote,
        ];
        args.extend(what.iter().map(String::as_str));
        worktree::git_in(
            &self.program,
            &self.repo,
            &args,
            &worktree::unattended(&self.overlay),
        )
        .timeout(Duration::from_secs(120))
        .run()
        .await
        .map(drop)
    }

    pub async fn has(&self, commit: &str) -> bool {
        let object = format!("{commit}^{{commit}}");
        self.exec(&["rev-parse", "--verify", "--quiet", &object])
            .run()
            .await
            .is_ok()
    }

    async fn merge(&self, base: Option<&str>, ours: &str, theirs: &str) -> Result<Merged> {
        let base = base.map(|base| format!("--merge-base={base}"));
        let mut args = vec!["merge-tree", "--write-tree", "--name-only", "--no-messages"];
        args.extend(base.as_deref());
        args.extend([ours, theirs]);
        let exec = self.exec(&args);
        let out: ExecOutput = exec.run_unchecked().await?;
        let mut lines = out.stdout.lines().map(str::to_string);
        match (out.exit_code, lines.next()) {
            (Some(0), Some(tree)) => Ok(Merged::Tree(tree)),
            (Some(1), Some(_)) => Ok(Merged::Conflict(lines.filter(|l| !l.is_empty()).collect())),
            _ => Err(CoreError::Exec {
                program: "git".into(),
                exit: out.exit_code,
                stderr_tail: out.stderr.trim().to_string(),
            }),
        }
    }

    async fn commit(&self, tree: &str, parents: &[&str]) -> Result<String> {
        let mut args = vec!["commit-tree", tree, "-m", "Merge line check"];
        args.extend(parents.iter().flat_map(|parent| ["-p", *parent]));
        let who = [
            ("GIT_AUTHOR_NAME", "Hyprlayer"),
            ("GIT_AUTHOR_EMAIL", "merge-line@localhost"),
            ("GIT_COMMITTER_NAME", "Hyprlayer"),
            ("GIT_COMMITTER_EMAIL", "merge-line@localhost"),
        ];
        let out = self.exec(&args).envs(who).run().await?;
        Ok(out.stdout.trim().to_string())
    }

    async fn add(&self, onto: &str, pick: &Pick) -> Result<std::result::Result<Made, Vec<String>>> {
        if pick.method == MergeMethod::Rebase {
            return self.replay(onto, &pick.head).await;
        }
        let tree = match self.merge(None, onto, &pick.head).await? {
            Merged::Tree(tree) => tree,
            Merged::Conflict(files) => return Ok(Err(files)),
        };
        let commit = match pick.method {
            MergeMethod::Merge => self.commit(&tree, &[onto, &pick.head]).await?,
            _ => self.commit(&tree, &[onto]).await?,
        };
        Ok(Ok(Made { commit, tree }))
    }

    async fn replay(
        &self,
        onto: &str,
        head: &str,
    ) -> Result<std::result::Result<Made, Vec<String>>> {
        let range = format!("{onto}..{head}");
        let picks = self
            .line(&[
                "rev-list",
                "--reverse",
                "--topo-order",
                "--no-merges",
                &range,
            ])
            .await?;
        let mut commit = onto.to_string();
        for pick in picks.lines() {
            match self.merge(Some(&format!("{pick}^")), &commit, pick).await? {
                Merged::Tree(tree) => commit = self.commit(&tree, &[&commit]).await?,
                Merged::Conflict(files) => return Ok(Err(files)),
            }
        }
        let tree = self.tree(&commit).await?;
        Ok(Ok(Made { commit, tree }))
    }

    async fn tree(&self, commit: &str) -> Result<String> {
        self.line(&["rev-parse", "--verify", &format!("{commit}^{{tree}}")])
            .await
    }

    pub async fn combine(&self, onto: &str, picks: &[Pick]) -> Result<Combined> {
        let mut made: Vec<Made> = Vec::new();
        for pick in picks {
            let on = made.last().map_or(onto, |m| m.commit.as_str()).to_string();
            match self.add(&on, pick).await? {
                Ok(step) => made.push(step),
                Err(files) => {
                    let with = self.last_to_touch(onto, &made, &files).await?;
                    let clash = Some(Clash { files, with });
                    return Ok(Combined { made, clash });
                }
            }
        }
        Ok(Combined { made, clash: None })
    }

    async fn last_to_touch(
        &self,
        onto: &str,
        made: &[Made],
        files: &[String],
    ) -> Result<Option<usize>> {
        for at in (0..made.len()).rev() {
            let before = at.checked_sub(1).map_or(onto, |b| made[b].commit.as_str());
            let changed = self
                .line(&[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    before,
                    &made[at].commit,
                ])
                .await?;
            if changed.lines().any(|path| files.iter().any(|f| f == path)) {
                return Ok(Some(at));
            }
        }
        Ok(None)
    }

    pub async fn check_out(&self, dir: &Path, commit: &str) -> Result<bool> {
        let there = Git {
            repo: dir.to_path_buf(),
            ..self.clone()
        };
        // WHY: on Windows `git clean` empties the folder behind a junction, so nothing is reused there.
        if !cfg!(windows)
            && dir.join(".git").exists()
            && there
                .exec(&["checkout", "--quiet", "--force", "--detach", commit])
                .run()
                .await
                .is_ok()
        {
            there.exec(&["clean", "-fdq"]).run().await?;
            return Ok(false);
        }
        self.drop_checkout(dir).await;
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path = dir.to_string_lossy();
        self.exec(&[
            "worktree", "add", "--quiet", "--force", "--detach", &path, commit,
        ])
        .run()
        .await?;
        Ok(true)
    }

    async fn paths(&self, dir: &Path, args: &[&str]) -> Result<HashSet<PathBuf>> {
        let there = Git {
            repo: dir.to_path_buf(),
            ..self.clone()
        };
        let out = there.exec(args).run().await?;
        let paths = out.stdout.split('\0').filter(|path| !path.is_empty());
        Ok(paths.map(PathBuf::from).collect())
    }

    pub async fn tracked(&self, dir: &Path) -> Result<HashSet<PathBuf>> {
        self.paths(dir, &["ls-files", "-z"]).await
    }

    pub async fn changed(&self, dir: &Path) -> Result<HashSet<PathBuf>> {
        self.paths(dir, &["diff", "--name-only", "--no-ext-diff", "-z", "HEAD"])
            .await
    }

    pub async fn forget(&self, dir: &Path, target: &str) {
        self.drop_checkout(dir).await;
        let kept = kept_ref(target);
        let _ = self.exec(&["update-ref", "-d", &kept]).run().await;
    }

    async fn drop_checkout(&self, dir: &Path) {
        if !dir.exists() {
            return;
        }
        if let Err(e) = worktree::take_out_links(&self.repo, dir) {
            tracing::warn!("{} is left in place: {e}", dir.display());
            return;
        }
        let path = dir.to_string_lossy();
        let removed = self
            .exec(&["worktree", "remove", "--force", "--force", &path])
            .run()
            .await;
        if removed.is_err() {
            let _ = std::fs::remove_dir_all(dir);
            let _ = self.exec(&["worktree", "prune"]).run().await;
        }
    }
}
