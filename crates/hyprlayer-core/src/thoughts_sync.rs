use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::process::Exec;

pub const SYNC_TIMEOUT: Duration = Duration::from_secs(300);
const MARKER: &str = "hyprlayer-sync.json";
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const CLOCK_SLACK: Duration = Duration::from_secs(5);

// WHY: written before the CLI's sync and removed once it leaves no rebase, so a rebase found later
// is ours to undo only when it started inside a sync this file records.
#[derive(Serialize, Deserialize)]
struct Marker {
    branch: Option<String>,
    head: Option<String>,
}

pub struct SyncGuard {
    git: PathBuf,
    root: PathBuf,
    git_dir: PathBuf,
}

enum Unsettled {
    Rebase,
    Merge,
    CherryPick,
    Revert,
    Bisect,
    Conflicts,
}

impl Unsettled {
    fn state(&self) -> &'static str {
        match self {
            Unsettled::Rebase => "in the middle of a rebase",
            Unsettled::Merge => "in the middle of a merge",
            Unsettled::CherryPick => "in the middle of a cherry-pick",
            Unsettled::Revert => "in the middle of a revert",
            Unsettled::Bisect => "in the middle of a bisect",
            Unsettled::Conflicts => "holding unresolved conflicts",
        }
    }

    fn remedy(&self) -> &'static str {
        match self {
            Unsettled::Rebase => {
                "Finish it there (`git rebase --continue`) or abort it, then sync again."
            }
            Unsettled::Merge => {
                "Finish it there (`git commit`) or abort it (`git merge --abort`), then sync again."
            }
            Unsettled::CherryPick => {
                "Finish it there (`git cherry-pick --continue`) or abort it, then sync again."
            }
            Unsettled::Revert => {
                "Finish it there (`git revert --continue`) or abort it, then sync again."
            }
            Unsettled::Bisect => "End it there (`git bisect reset`), then sync again.",
            Unsettled::Conflicts => "Resolve them there and commit, then sync again.",
        }
    }
}

impl SyncGuard {
    pub async fn begin(git: PathBuf, root: &Path) -> Result<Option<Self>> {
        let Some(git_dir) = crate::gitops::git_dir(root) else {
            return Ok(None);
        };
        let guard = Self {
            git,
            root: root.to_path_buf(),
            git_dir,
        };
        match guard.unsettled().await? {
            None => {}
            Some(Unsettled::Rebase) if guard.cut_by_us().await => guard.undo_cut().await?,
            Some(found) => return Err(guard.refuse(found.state(), found.remedy())),
        }
        guard.write_marker().await?;
        Ok(Some(guard))
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn end(self) {
        if !rebase_left(&self.git_dir) {
            let _ = std::fs::remove_file(self.git_dir.join(MARKER));
        }
    }

    async fn unsettled(&self) -> Result<Option<Unsettled>> {
        let found = [
            ("rebase-merge", Unsettled::Rebase),
            ("rebase-apply", Unsettled::Rebase),
            ("MERGE_HEAD", Unsettled::Merge),
            ("CHERRY_PICK_HEAD", Unsettled::CherryPick),
            ("REVERT_HEAD", Unsettled::Revert),
            ("BISECT_LOG", Unsettled::Bisect),
        ]
        .into_iter()
        .find(|(name, _)| self.git_dir.join(name).exists())
        .map(|(_, found)| found);
        match found {
            Some(found) => Ok(Some(found)),
            None => Ok((!self.git(&["ls-files", "-u"]).await?.trim().is_empty())
                .then_some(Unsettled::Conflicts)),
        }
    }

    // WHY: a rebase someone is resolving has stopped (`stopped-sha`, `REBASE_HEAD`, unmerged paths);
    // one a cut run left has not, and began from our sync's branch and HEAD while that sync ran.
    async fn cut_by_us(&self) -> bool {
        let rebase = self.git_dir.join("rebase-merge");
        let Some(marker) = std::fs::read_to_string(self.git_dir.join(MARKER))
            .ok()
            .and_then(|text| serde_json::from_str::<Marker>(&text).ok())
        else {
            return false;
        };
        let read = |name: &str| {
            std::fs::read_to_string(rebase.join(name))
                .ok()
                .map(|text| text.trim().to_string())
        };
        let stopped =
            rebase.join("stopped-sha").exists() || self.git_dir.join("REBASE_HEAD").exists();
        let in_sync = started_within(
            &self.git_dir.join(MARKER),
            &rebase.join("onto"),
            SYNC_TIMEOUT,
        );
        let (Some(head), Some(orig)) = (marker.head.as_deref(), read("orig-head")) else {
            return false;
        };
        let unmerged = self.git(&["ls-files", "-u"]).await;
        !stopped
            && in_sync
            && marker.branch.is_some()
            && read("head-name") == marker.branch
            && unmerged.is_ok_and(|paths| paths.trim().is_empty())
            && self
                .git(&["merge-base", "--is-ancestor", head, &orig])
                .await
                .is_ok()
    }

    // WHY: `rebase --abort` resets the tree hard and moves HEAD back, so edits or commits made since the
    // cut must stop it; it already refuses to overwrite untracked files.
    async fn undo_cut(&self) -> Result<()> {
        let last = self.git(&["reflog", "-1", "--format=%gs", "HEAD"]).await?;
        if !(last.starts_with("rebase") || last.starts_with("pull --rebase")) {
            return Err(self.refuse(
                "in the middle of a rebase a stopped sync left, with commits made on it since",
                "Keep them on a branch there (`git branch kept`), run `git rebase --abort` and `git merge kept`, then sync again.",
            ));
        }
        let edits = self
            .git(&["status", "--porcelain", "--untracked-files=no"])
            .await?;
        if !edits.trim().is_empty() {
            return Err(self.refuse(
                "in the middle of a rebase a stopped sync left, with edits made since",
                "Save those edits there (`git stash -u`), run `git rebase --abort` and `git stash pop`, then sync again.",
            ));
        }
        self.git(&["rebase", "--abort"]).await.map_err(|e| {
            self.refuse(
                "in the middle of a rebase a stopped sync left, which could not be undone",
                &format!("Move what git names out of the way, then sync again. ({e})"),
            )
        })?;
        tracing::info!(
            "aborted the rebase a cut sync left in {}",
            self.root.display()
        );
        Ok(())
    }

    async fn write_marker(&self) -> Result<()> {
        let marker = Marker {
            branch: self.git_opt(&["symbolic-ref", "-q", "HEAD"]).await,
            head: self.git_opt(&["rev-parse", "-q", "--verify", "HEAD"]).await,
        };
        let body = serde_json::to_vec(&marker).map_err(std::io::Error::other)?;
        let staged = self.git_dir.join(format!("{MARKER}.tmp"));
        std::fs::write(&staged, body)?;
        std::fs::rename(&staged, self.git_dir.join(MARKER))?;
        Ok(())
    }

    fn refuse(&self, state: &str, remedy: &str) -> CoreError {
        CoreError::ThoughtsUnsettled {
            path: self.root.display().to_string(),
            state: state.to_string(),
            remedy: remedy.to_string(),
        }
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

    async fn git_opt(&self, args: &[&str]) -> Option<String> {
        self.git(args)
            .await
            .ok()
            .map(|out| out.trim().to_string())
            .filter(|out| !out.is_empty())
    }
}

fn started_within(marker: &Path, onto: &Path, timeout: Duration) -> bool {
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let (Some(sync), Some(rebase)) = (modified(marker), modified(onto)) else {
        return false;
    };
    let earliest = sync
        .checked_sub(CLOCK_SLACK)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    rebase >= earliest && rebase <= sync + timeout + CLOCK_SLACK
}

fn rebase_left(git_dir: &Path) -> bool {
    ["rebase-merge", "rebase-apply"]
        .iter()
        .any(|name| git_dir.join(name).exists())
}

// WHY: the sync's git holds `index.lock` while it writes the index and keeps a rebase dir through
// the rebase; a cut in either leaves the thoughts repo wedged.
pub fn writing(git_dir: &Path) -> bool {
    git_dir.join("index.lock").exists() || rebase_left(git_dir)
}
