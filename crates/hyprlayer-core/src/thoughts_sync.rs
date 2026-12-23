use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::process::Exec;

pub const SYNC_TIMEOUT: Duration = Duration::from_secs(300);
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
// WHY: in the git dir, so every install and server syncing this repo takes the same lock.
const LOCK: &str = "hyprlayer-sync.lock";

// WHY: a sync never undoes a rebase it finds, since nothing proves which run started it; it refuses
// with what the user can run, and its lock keeps the next sync waiting while one still rebases.
pub struct SyncGuard {
    git: PathBuf,
    root: PathBuf,
    git_dir: PathBuf,
    lock: Arc<std::fs::File>,
}

enum Unsettled {
    Rebase,
    CutPull,
    CutApply { branch: Option<String> },
    Am,
    Merge,
    CherryPick,
    Revert,
    Bisect,
    Conflicts,
    Detached { branch: Option<String> },
}

impl Unsettled {
    fn resets_tree(&self) -> bool {
        matches!(
            self,
            Unsettled::CutPull | Unsettled::CutApply { .. } | Unsettled::Detached { .. }
        )
    }

    fn state(&self) -> &'static str {
        match self {
            Unsettled::Rebase => "in the middle of a rebase",
            Unsettled::CutPull => {
                "in the middle of a `git pull --rebase` that has not stopped at a commit"
            }
            Unsettled::CutApply { .. } => {
                "in the middle of a rebase cut short before git recorded its branch"
            }
            Unsettled::Am => "in the middle of a `git am`",
            Unsettled::Merge => "in the middle of a merge",
            Unsettled::CherryPick => "in the middle of a cherry-pick",
            Unsettled::Revert => "in the middle of a revert",
            Unsettled::Bisect => "in the middle of a bisect",
            Unsettled::Conflicts => "holding unresolved conflicts",
            Unsettled::Detached { .. } => "not on a branch",
        }
    }

    fn remedy(&self) -> String {
        match self {
            Unsettled::Rebase => {
                "Finish it there (`git rebase --continue`) or abort it (`git rebase --abort`), then sync again.".into()
            }
            Unsettled::CutPull => {
                "If a sync may still be running there, wait and sync again. Otherwise save any edits (`git stash -u`) and commits (`git branch kept`) there, run `git rebase --abort`, restore them (`git stash pop`, `git merge kept`, `git branch -d kept`), then sync again; `git rebase --continue` can drop the commit it was cut in.".into()
            }
            Unsettled::CutApply { branch } => format!(
                "Save any edits (`git stash -u`) and commits (`git branch kept`) there, run `git am --abort` and `git checkout {}`, restore them (`git stash pop`, `git merge kept`, `git branch -d kept`), then sync again.",
                branch.as_deref().unwrap_or("<your branch>")
            ),
            Unsettled::Am => {
                "Finish it there (`git am --continue`) or abort it (`git am --abort`), then sync again.".into()
            }
            Unsettled::Merge => {
                "Finish it there (`git commit`) or abort it (`git merge --abort`), then sync again.".into()
            }
            Unsettled::CherryPick => {
                "Finish it there (`git cherry-pick --continue`) or abort it, then sync again.".into()
            }
            Unsettled::Revert => {
                "Finish it there (`git revert --continue`) or abort it, then sync again.".into()
            }
            Unsettled::Bisect => "End it there (`git bisect reset`), then sync again.".into(),
            Unsettled::Conflicts => "Resolve them there and commit, then sync again.".into(),
            Unsettled::Detached { branch } => format!(
                "Keep any commits there (`git branch kept`), check out your branch (`git checkout {}`) and merge them (`git merge kept`, `git branch -d kept`), then sync again.",
                branch.as_deref().unwrap_or("<your branch>")
            ),
        }
    }
}

impl SyncGuard {
    pub async fn begin(git: PathBuf, root: &Path) -> Result<Option<Self>> {
        let Some(git_dir) = crate::gitops::git_dir(root) else {
            return Ok(None);
        };
        let lock = crate::process::lock_exclusive(
            &git_dir.join(LOCK),
            SYNC_TIMEOUT + GIT_TIMEOUT,
            "thoughts sync",
        )
        .await?;
        let guard = Self {
            git,
            root: root.to_path_buf(),
            git_dir,
            lock: Arc::new(lock),
        };
        match guard.unsettled().await? {
            None => Ok(Some(guard)),
            Some(found) => {
                let hidden = match found.resets_tree() {
                    true => guard.hidden_edits().await,
                    false => Vec::new(),
                };
                Err(CoreError::ThoughtsUnsettled {
                    path: guard.root.display().to_string(),
                    state: found.state().to_string(),
                    remedy: unflag_first(&hidden) + &found.remedy(),
                })
            }
        }
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    // WHY: the CLI's run keeps this until its git ends, past a stop that drops the request.
    pub fn lock(&self) -> Arc<std::fs::File> {
        self.lock.clone()
    }

    async fn unsettled(&self) -> Result<Option<Unsettled>> {
        let has = |name: &str| self.git_dir.join(name).exists();
        let unmerged = !self.git(&["ls-files", "-u"]).await?.trim().is_empty();
        let found = if has("rebase-merge") {
            let stopped = has("rebase-merge/stopped-sha") || has("REBASE_HEAD") || unmerged;
            let picking = has("rebase-merge/done");
            Some(match !stopped && picking && self.started_by_pull().await {
                true => Unsettled::CutPull,
                false => Unsettled::Rebase,
            })
        } else if has("rebase-apply/applying") {
            Some(Unsettled::Am)
        } else if has("rebase-apply/head-name") {
            Some(Unsettled::Rebase)
        } else if has("rebase-apply") {
            Some(Unsettled::CutApply {
                branch: self.branch_at_orig_head().await,
            })
        } else {
            [
                ("MERGE_HEAD", Unsettled::Merge),
                ("CHERRY_PICK_HEAD", Unsettled::CherryPick),
                ("REVERT_HEAD", Unsettled::Revert),
                ("BISECT_LOG", Unsettled::Bisect),
            ]
            .into_iter()
            .find(|(name, _)| has(name))
            .map(|(_, found)| found)
            .or(unmerged.then_some(Unsettled::Conflicts))
        };
        let detached = std::fs::read_to_string(self.git_dir.join("HEAD"))
            .is_ok_and(|head| !head.starts_with("ref:"));
        Ok(match found {
            None if detached => Some(Unsettled::Detached {
                branch: self.branch_at_orig_head().await,
            }),
            found => found,
        })
    }

    // WHY: picks the remedy only; a pull's rebase cut between picks loses the cut one to `--continue`.
    // A start older than this rebase's `onto` is an earlier one's.
    async fn started_by_pull(&self) -> bool {
        let began = std::fs::metadata(self.git_dir.join("rebase-merge/onto"))
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|at| at.as_secs().saturating_sub(1));
        let log = self
            .git(&[
                "reflog",
                "-50",
                "--date=unix",
                "--format=%gd%x09%gs",
                "HEAD",
            ])
            .await
            .ok();
        let start = log.as_deref().and_then(|log| {
            log.lines()
                .filter_map(|line| line.split_once('\t'))
                .find(|(_, subject)| subject.contains(" (start): "))
        });
        let at = |selector: &str| {
            selector
                .split_once("@{")
                .and_then(|(_, at)| at.trim_end_matches('}').parse::<u64>().ok())
        };
        start
            .zip(began)
            .is_some_and(|((selector, subject), began)| {
                subject.starts_with("pull ") && at(selector).is_some_and(|at| at >= began)
            })
    }

    // WHY: the apply backend writes `head-name` only once `am` stops, so a cut one names no branch;
    // it moves the branch only at the end, which leaves the branch at ORIG_HEAD.
    async fn branch_at_orig_head(&self) -> Option<String> {
        self.git(&[
            "for-each-ref",
            "--points-at",
            "ORIG_HEAD",
            "--format=%(refname:short)",
            "refs/heads/",
        ])
        .await
        .ok()
        .and_then(|out| out.lines().next().map(str::to_string))
        .filter(|branch| !branch.is_empty())
    }

    // WHY: `git stash` skips an edit git is told to ignore, and the abort or checkout then resets it.
    async fn hidden_edits(&self) -> Vec<String> {
        self.git(&["ls-files", "-v"])
            .await
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(tag, _)| tag == &"S" || tag.chars().all(|c| c.is_ascii_lowercase()))
            .map(|(_, path)| path.to_string())
            .collect()
    }

    async fn git(&self, args: &[&str]) -> Result<String> {
        Ok(Exec::new(&self.git)
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .finishes_on_stop()
            .timeout(GIT_TIMEOUT)
            .run()
            .await?
            .stdout)
    }
}

fn unflag_first(hidden: &[String]) -> String {
    match hidden {
        [] => String::new(),
        paths => format!(
            "First unflag {} there (`git update-index --no-assume-unchanged --no-skip-worktree <path>`), or the stash skips their edits. ",
            paths
                .iter()
                .take(3)
                .map(|path| format!("`{path}`"))
                .chain((paths.len() > 3).then(|| format!("{} more", paths.len() - 3)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

// WHY: the sync's git holds `index.lock` while it writes the index and keeps a rebase dir through
// the rebase; a cut in either leaves the thoughts repo wedged.
pub fn writing(git_dir: &Path) -> bool {
    ["index.lock", "rebase-merge", "rebase-apply"]
        .iter()
        .any(|name| git_dir.join(name).exists())
}
