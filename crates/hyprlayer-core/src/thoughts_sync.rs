use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::process::Exec;

pub const SYNC_TIMEOUT: Duration = Duration::from_secs(300);
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
// WHY: in the git dir, so every install and server syncing this repo takes the same lock.
const LOCK: &str = "hyprlayer-sync.lock";
// WHY: a killed server's lock goes with it while the CLI it ran keeps syncing, so the CLI's pid and
// start time stay here until its run ends; the next sync waits for that process.
const RUNNING: &str = "hyprlayer-sync.pid";
const ORPHAN_POLL: Duration = Duration::from_millis(250);

pub struct SyncLock {
    _file: std::fs::File,
    running: PathBuf,
    spawned: AtomicBool,
}

impl crate::process::RunHold for SyncLock {
    fn spawned(&self, pid: u32) {
        let stamp = format!("{pid} {}", started_at(pid).unwrap_or(0));
        self.spawned.store(
            std::fs::write(&self.running, stamp).is_ok(),
            Ordering::SeqCst,
        );
    }
}

impl Drop for SyncLock {
    fn drop(&mut self) {
        if self.spawned.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&self.running);
        }
    }
}

fn started_at(pid: u32) -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(|process| process.start_time())
}

fn orphan_running(running: &Path) -> bool {
    std::fs::read_to_string(running)
        .ok()
        .and_then(|stamp| {
            let (pid, start) = stamp.trim().split_once(' ')?;
            Some((pid.parse::<u32>().ok()?, start.parse::<u64>().ok()?))
        })
        .is_some_and(|(pid, start)| start != 0 && started_at(pid) == Some(start))
}

// WHY: a sync never undoes a rebase it finds, since nothing proves which run started it; it refuses
// with what the user can run, and its lock keeps the next sync waiting while one still rebases.
pub struct SyncGuard {
    git: PathBuf,
    root: PathBuf,
    git_dir: PathBuf,
    lock: Arc<SyncLock>,
}

enum Unsettled {
    Rebase,
    CutPull(Recovery),
    CutApply(Recovery),
    Am,
    Merge,
    CherryPick,
    Revert,
    Bisect,
    Conflicts,
    Detached(Recovery),
}

// WHY: a reset remedy is printed as the exact commands to run, so it names only the steps the repo
// needs: a stash with nothing to save pops someone's older one, and a kept branch of the cut's own
// copies conflicts when merged back.
struct Recovery {
    assumed: Vec<String>,
    skipped: Vec<String>,
    edits: bool,
    commits: Option<String>,
    branch: Branch,
}

enum Branch {
    Restored,
    Named(String),
    Choose(Vec<String>),
}

enum Step {
    Run(String),
    Say(String),
}

impl Recovery {
    fn steps(&self, undo: &str) -> Vec<Step> {
        let unflag = |flag: &str, paths: &[String]| {
            (!paths.is_empty()).then(|| {
                Step::Run(format!(
                    "git update-index --no-{flag} {}",
                    paths
                        .iter()
                        .map(|path| quoted(path))
                        .collect::<Vec<_>>()
                        .join(" ")
                ))
            })
        };
        let checkout = match &self.branch {
            Branch::Restored => None,
            Branch::Named(branch) => Some(Step::Run(format!("git checkout {}", quoted(branch)))),
            Branch::Choose(branches) if branches.is_empty() => {
                Some(Step::Say("check out your branch".into()))
            }
            Branch::Choose(branches) => Some(Step::Say(format!(
                "check out the branch that tracks the remote (one of {})",
                branches.join(", ")
            ))),
        };
        [
            unflag("assume-unchanged", &self.assumed),
            unflag("skip-worktree", &self.skipped),
            self.edits.then(|| Step::Run("git stash push -u".into())),
            (!undo.is_empty()).then(|| Step::Run(undo.into())),
            checkout,
            self.commits
                .as_ref()
                .map(|range| Step::Run(format!("git cherry-pick {range}"))),
            self.edits.then(|| Step::Run("git stash pop".into())),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn remedy(&self, undo: &str) -> String {
        let steps: Vec<String> = self
            .steps(undo)
            .into_iter()
            .map(|step| match step {
                Step::Run(command) => format!("`{command}`"),
                Step::Say(text) => text,
            })
            .collect();
        format!("run there {}, then sync again.", steps.join(", "))
    }
}

fn quoted(word: &str) -> String {
    match word
        .chars()
        .any(|c| c.is_whitespace() || "'\"$`\\".contains(c))
    {
        true => format!("'{}'", word.replace('\'', "'\\''")),
        false => word.to_string(),
    }
}

impl Unsettled {
    fn state(&self) -> &'static str {
        match self {
            Unsettled::Rebase => "in the middle of a rebase",
            Unsettled::CutPull(_) => {
                "in the middle of a `git pull --rebase` that has not stopped at a commit"
            }
            Unsettled::CutApply(_) => {
                "in the middle of a rebase cut short before git recorded its branch"
            }
            Unsettled::Am => "in the middle of a `git am`",
            Unsettled::Merge => "in the middle of a merge",
            Unsettled::CherryPick => "in the middle of a cherry-pick",
            Unsettled::Revert => "in the middle of a revert",
            Unsettled::Bisect => "in the middle of a bisect",
            Unsettled::Conflicts => "holding unresolved conflicts",
            Unsettled::Detached(_) => "not on a branch",
        }
    }

    fn remedy(&self) -> String {
        const WAIT: &str = "If a sync may still be running there, wait and sync again. Otherwise";
        match self {
            Unsettled::Rebase => {
                "Finish it there (`git rebase --continue`) or abort it (`git rebase --abort`), then sync again.".into()
            }
            Unsettled::CutPull(recovery) => format!(
                "{WAIT} {} Continuing the rebase instead can drop the commit it was cut in.",
                recovery.remedy("git rebase --abort")
            ),
            Unsettled::CutApply(recovery) => {
                format!("{WAIT} {}", recovery.remedy("git am --abort"))
            }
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
            Unsettled::Detached(recovery) => {
                let remedy = recovery.remedy("");
                format!("R{}", &remedy[1..])
            }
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
        let running = git_dir.join(RUNNING);
        let waited = tokio::time::Instant::now();
        while orphan_running(&running) {
            if waited.elapsed() >= SYNC_TIMEOUT {
                return Err(CoreError::ThoughtsUnsettled {
                    path: root.display().to_string(),
                    state: "still being synced by a run a stopped server left".into(),
                    remedy: "Wait for it to end, then sync again.".into(),
                });
            }
            tokio::time::sleep(ORPHAN_POLL).await;
        }
        let guard = Self {
            git,
            root: root.to_path_buf(),
            git_dir,
            lock: Arc::new(SyncLock {
                _file: lock,
                running,
                spawned: AtomicBool::new(false),
            }),
        };
        match guard.unsettled().await? {
            None => Ok(Some(guard)),
            Some(found) => Err(CoreError::ThoughtsUnsettled {
                path: guard.root.display().to_string(),
                state: found.state().to_string(),
                remedy: found.remedy(),
            }),
        }
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    // WHY: the CLI's run keeps this until its git ends, past a stop that drops the request.
    pub fn lock(&self) -> Arc<dyn crate::process::RunHold> {
        self.lock.clone()
    }

    async fn unsettled(&self) -> Result<Option<Unsettled>> {
        let has = |name: &str| self.git_dir.join(name).exists();
        let unmerged = !self.git(&["ls-files", "-u"]).await?.trim().is_empty();
        let found = if has("rebase-merge") {
            let stopped = has("rebase-merge/stopped-sha") || has("REBASE_HEAD") || unmerged;
            let picking = has("rebase-merge/done");
            match !stopped && picking && self.started_by_pull().await {
                true => Some(Unsettled::CutPull(
                    self.recovery(Branch::Restored, self.commits_since_cut().await)
                        .await?,
                )),
                false => Some(Unsettled::Rebase),
            }
        } else if has("rebase-apply/applying") {
            Some(Unsettled::Am)
        } else if has("rebase-apply/head-name") {
            Some(Unsettled::Rebase)
        } else if has("rebase-apply") {
            Some(Unsettled::CutApply(
                self.recovery(
                    self.branch_to_restore().await,
                    self.commits_since_cut().await,
                )
                .await?,
            ))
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
            None if detached => Some(Unsettled::Detached(
                self.recovery(
                    self.branch_to_restore().await,
                    self.commits_off_branches().await,
                )
                .await?,
            )),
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

    async fn recovery(&self, branch: Branch, commits: Option<String>) -> Result<Recovery> {
        let (assumed, skipped) = self.hidden_edits().await?;
        let shown = !self
            .git(&["status", "--porcelain"])
            .await?
            .trim()
            .is_empty();
        Ok(Recovery {
            edits: shown || !assumed.is_empty() || !skipped.is_empty(),
            assumed,
            skipped,
            commits,
            branch,
        })
    }

    // WHY: the apply backend writes `head-name` only once `am` stops and moves the branch only at the
    // end, so the branch is one at ORIG_HEAD, or the one a checkout left; several leave it to the user
    // unless one alone tracks a remote.
    async fn branch_to_restore(&self) -> Branch {
        let at_orig = self
            .git(&[
                "for-each-ref",
                "--points-at",
                "ORIG_HEAD",
                "--format=%(refname:short)%09%(upstream)",
                "refs/heads/",
            ])
            .await
            .unwrap_or_default();
        let left = self
            .git(&["reflog", "-50", "--format=%gs", "HEAD"])
            .await
            .unwrap_or_default()
            .lines()
            .find_map(|subject| {
                subject
                    .strip_prefix("checkout: moving from ")
                    .and_then(|moved| moved.split_once(" to "))
                    .map(|(from, _)| from.to_string())
            });
        let tracked = |branch: &str| {
            let upstream = format!("branch.{branch}.remote");
            async move { self.git(&["config", &upstream]).await.is_ok() }
        };
        let mut candidates: Vec<String> = at_orig
            .lines()
            .filter_map(|line| line.split('\t').next())
            .map(str::to_string)
            .filter(|branch| !branch.is_empty())
            .collect();
        if let Some(left) = left {
            let exists = self
                .git(&["show-ref", "--verify", "-q", &format!("refs/heads/{left}")])
                .await
                .is_ok();
            if exists && !candidates.contains(&left) {
                candidates.push(left);
            }
        }
        let mut tracking = Vec::new();
        for branch in &candidates {
            if tracked(branch).await {
                tracking.push(branch.clone());
            }
        }
        match (candidates.as_slice(), tracking.as_slice()) {
            ([only], _) | (_, [only]) => Branch::Named(only.clone()),
            _ => Branch::Choose(candidates),
        }
    }

    // WHY: HEAD's reflog since the rebase's last step holds only commits made after the cut; the
    // rebase's own copies come back with the pull, so only these are picked back.
    async fn commits_since_cut(&self) -> Option<String> {
        let log = self
            .git(&["reflog", "-200", "--format=%H%x09%gs", "HEAD"])
            .await
            .ok()?;
        let entries: Vec<(&str, &str)> = log.lines().filter_map(|l| l.split_once('\t')).collect();
        let head = entries.first()?.0;
        let cut = entries
            .iter()
            .find(|(_, subject)| subject.starts_with("pull ") || subject.starts_with("rebase"))?
            .0;
        (cut != head).then(|| format!("{cut}..{head}"))
    }

    async fn commits_off_branches(&self) -> Option<String> {
        let off = self
            .git(&["rev-list", "--reverse", "HEAD", "--not", "--branches"])
            .await
            .ok()?;
        let oldest = off.lines().next()?;
        let base = self.git(&["rev-parse", &format!("{oldest}^")]).await.ok()?;
        let head = self.git(&["rev-parse", "HEAD"]).await.ok()?;
        Some(format!("{}..{}", base.trim(), head.trim()))
    }

    // WHY: `git stash` skips an edit git is told to ignore, and the reset that follows wipes it; each
    // flag needs its own `update-index`, and only edited paths need it.
    async fn hidden_edits(&self) -> Result<(Vec<String>, Vec<String>)> {
        let flagged: Vec<(char, String)> = self
            .git(&["ls-files", "-v"])
            .await?
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(tag, path)| tag.chars().next().map(|tag| (tag, path.to_string())))
            .filter(|(tag, _)| *tag == 'S' || tag.is_ascii_lowercase())
            .filter(|(_, path)| self.root.join(path).is_file())
            .collect();
        if flagged.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let paths: Vec<&str> = flagged.iter().map(|(_, path)| path.as_str()).collect();
        let staged = self
            .git(&[&["ls-files", "-s", "--"][..], &paths].concat())
            .await?;
        let on_disk = self
            .git(&[&["hash-object", "--"][..], &paths].concat())
            .await?;
        let edited: Vec<(char, String)> = flagged
            .into_iter()
            .zip(on_disk.lines())
            .filter(|((_, path), disk)| {
                !staged.lines().any(|line| {
                    line.split_once('\t').is_some_and(|(meta, staged_path)| {
                        staged_path == path && meta.split(' ').nth(1) == Some(disk)
                    })
                })
            })
            .map(|(entry, _)| entry)
            .collect();
        let with = |pick: fn(char) -> bool| {
            edited
                .iter()
                .filter(|(tag, _)| pick(*tag))
                .map(|(_, path)| path.clone())
                .collect::<Vec<_>>()
        };
        Ok((
            with(|tag| tag.is_ascii_lowercase()),
            with(|tag| tag.eq_ignore_ascii_case(&'s')),
        ))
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

// WHY: the sync's git holds `index.lock` while it writes the index and keeps a rebase dir through
// the rebase; a cut in either leaves the thoughts repo wedged.
pub fn writing(git_dir: &Path) -> bool {
    ["index.lock", "rebase-merge", "rebase-apply"]
        .iter()
        .any(|name| git_dir.join(name).exists())
}
