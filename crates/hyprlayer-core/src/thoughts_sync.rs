use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::process::Exec;
use crate::worktree::notes_guard;

pub const SYNC_TIMEOUT: Duration = Duration::from_secs(300);
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
// WHY: in the git dir, so every install and server syncing this repo takes the same lock.
const LOCK: &str = "hyprlayer-sync.lock";
// WHY: a killed server's lock goes with it while the CLI it ran keeps syncing, so the CLI's pid and
// start time stay here until its run ends; the next sync waits for that process.
const RUNNING: &str = "hyprlayer-sync.pid";
const ORPHAN_POLL: Duration = Duration::from_millis(250);
// WHY: Linux derives a start time from boot time and ticks, so two reads can differ by a second.
const START_SLACK: u64 = 2;
// WHY: an editor's or prompt's own `git status` holds index.lock for a moment.
const INDEX_RETRY: Duration = Duration::from_millis(250);
// WHY: a sparse checkout can flag thousands of paths, and the refusal is shown whole.
const LISTED: usize = 20;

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

// WHY: only a process proven to be the CLI counts: one at its pid started when it did, or, with no
// process at that pid, a git or hyprlayer of the session it led, started within its run and working
// in this repo, since no pid is reused while that session lives.
fn orphan_running(running: &Path, dirs: &[PathBuf]) -> Option<Orphan> {
    let (pid, start) = std::fs::read_to_string(running)
        .ok()
        .and_then(|stamp| {
            let (pid, start) = stamp.trim().split_once(' ')?;
            Some((pid.parse::<u32>().ok()?, start.parse::<u64>().ok()?))
        })
        .filter(|&(pid, start)| pid > 1 && pid <= i32::MAX as u32 && start > 0)?;
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing()
            .with_cmd(sysinfo::UpdateKind::Always)
            .with_cwd(sysinfo::UpdateKind::Always),
    );
    match system.process(sysinfo::Pid::from_u32(pid)) {
        Some(leader) if leader.start_time().abs_diff(start) > START_SLACK => None,
        Some(leader) if leader.status() != sysinfo::ProcessStatus::Zombie => {
            Some(Orphan::Process(pid, start))
        }
        _ => Some(session_workers(&system, pid, start, dirs))
            .filter(|workers| !workers.is_empty())
            .map(|workers| Orphan::Workers(workers, start)),
    }
}

enum Orphan {
    Process(u32, u64),
    Workers(Vec<(u32, &'static str)>, u64),
}

const WORKERS: [&str; 2] = ["git", "hyprlayer"];

fn named(workers: &[(u32, &str)]) -> String {
    WORKERS
        .iter()
        .filter_map(|kind| {
            let pids: Vec<String> = workers
                .iter()
                .filter(|(_, worker)| worker == kind)
                .map(|(pid, _)| pid.to_string())
                .collect();
            match pids.len() {
                0 => None,
                1 => Some(format!("{kind} process {}", pids[0])),
                _ => Some(format!("{kind} processes {}", pids.join(", "))),
            }
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

// WHY: git chdirs to the worktree top, which a subdirectory root does not contain.
fn repo_dirs(root: &Path, git_dir: &Path) -> Vec<PathBuf> {
    let top = crate::gitops::open_repo(root)
        .ok()
        .and_then(|repo| repo.workdir().map(Path::to_path_buf));
    [Some(root.to_path_buf()), top, Some(git_dir.to_path_buf())]
        .into_iter()
        .flatten()
        .filter_map(|dir| dir.canonicalize().ok())
        .collect()
}

#[cfg(unix)]
fn session_workers(
    system: &sysinfo::System,
    sid: u32,
    start: u64,
    dirs: &[PathBuf],
) -> Vec<(u32, &'static str)> {
    let run = start.saturating_sub(START_SLACK)..=start + (SYNC_TIMEOUT + GIT_TIMEOUT).as_secs();
    let mut workers: Vec<(u32, &'static str)> = system
        .processes()
        .values()
        .filter(|process| {
            process.session_id() == Some(sysinfo::Pid::from_u32(sid))
                && process.status() != sysinfo::ProcessStatus::Zombie
                && run.contains(&process.start_time())
        })
        .filter_map(|process| Some((process.pid().as_u32(), sync_worker(process, dirs)?)))
        .collect();
    workers.sort_unstable();
    workers
}

// WHY: a git helper daemon the sync started (credential-cache, fsmonitor) outlives the sync by design.
const DAEMONS: [&str; 2] = ["credential-cache--daemon", "fsmonitor--daemon"];
// WHY: git's global options that take their value as the next argument, before the subcommand.
const VALUED: [&str; 7] = [
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--super-prefix",
];

// WHY: the sync's own processes run as this user, so their cwd always reads; an unreadable one is
// another user's, which the sync never started.
#[cfg(unix)]
fn sync_worker(process: &sysinfo::Process, dirs: &[PathBuf]) -> Option<&'static str> {
    let name = process.name().to_string_lossy();
    let kind = WORKERS.into_iter().find(|worker| *worker == name)?;
    let in_repo = process
        .cwd()
        .is_some_and(|cwd| dirs.iter().any(|dir| cwd.starts_with(dir)));
    let daemon = kind == "git"
        && git_subcommand(process.cmd()).is_some_and(|sub| DAEMONS.contains(&sub.as_str()));
    (in_repo && !daemon).then_some(kind)
}

fn git_subcommand(cmd: &[std::ffi::OsString]) -> Option<String> {
    let mut args = cmd.iter().skip(1).map(|arg| arg.to_string_lossy());
    while let Some(arg) = args.next() {
        match arg.as_ref() {
            valued if VALUED.contains(&valued) => {
                args.next();
            }
            flag if flag.starts_with('-') => {}
            sub => return Some(sub.to_string()),
        }
    }
    None
}

// WHY: `git remote get-url origin` runs during CLI startup checks before config.json is saved;
// any other non-daemon child git process means `thoughts sync` has already moved past startup.
pub(crate) fn has_sync_git_child(sync_pid: u32) -> bool {
    let Ok(mut system) = sysinfo::System::new() else {
        return false;
    };
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
    );
    let parent = sysinfo::Pid::from_u32(sync_pid);
    system.processes().values().any(|process| {
        if process.parent() != Some(parent) || process.status() == sysinfo::ProcessStatus::Zombie {
            return false;
        }
        let name = process.name().to_string_lossy();
        let is_git = name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe");
        is_git
            && git_subcommand(process.cmd())
                .is_some_and(|sub| sub != "remote" && !DAEMONS.contains(&sub.as_str()))
    })
}

// windows: the CLI's job object is not reopened here, so only its own pid is watched
#[cfg(windows)]
fn session_workers(
    _system: &sysinfo::System,
    _sid: u32,
    _start: u64,
    _dirs: &[PathBuf],
) -> Vec<(u32, &'static str)> {
    Vec::new()
}

fn age(start: u64) -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs().saturating_sub(start))
        .unwrap_or(0)
}

// WHY: a sync never undoes a rebase it finds, since nothing proves which run started it; it refuses
// naming the state, and its lock keeps the next sync waiting while one still rebases.
pub struct SyncGuard {
    git: PathBuf,
    root: PathBuf,
    git_dir: PathBuf,
    lock: Arc<SyncLock>,
}

enum Unsettled {
    IndexLock(PathBuf),
    Rebase {
        branch: Option<String>,
        cut: bool,
        picked: bool,
        resets: Vec<String>,
    },
    Am,
    Merge,
    CherryPick,
    Revert,
    Bisect,
    Conflicts,
    Detached,
}

const SETTLE: &str = "Settle it there, then sync again.";

impl Unsettled {
    fn state(&self) -> String {
        match self {
            Unsettled::IndexLock(lock) => format!("locked by {}", lock.display()),
            Unsettled::Rebase { branch, cut, .. } => format!(
                "in the middle of a rebase{}{}",
                branch
                    .as_ref()
                    .map(|branch| format!(" of {branch}"))
                    .unwrap_or_else(|| " of a branch git did not record".into()),
                match cut {
                    true => ", which may be a sync's pull that was cut short",
                    false => "",
                }
            ),
            Unsettled::Am => "in the middle of a git am".into(),
            Unsettled::Merge => "in the middle of a merge".into(),
            Unsettled::CherryPick => "in the middle of a cherry-pick".into(),
            Unsettled::Revert => "in the middle of a revert".into(),
            Unsettled::Bisect => "in the middle of a bisect".into(),
            Unsettled::Conflicts => "holding unresolved conflicts".into(),
            Unsettled::Detached => "not on a branch".into(),
        }
    }

    // WHY: no git command is printed, since none is safe in every state a refusal can name; only the
    // index lock's removal cannot lose a commit.
    fn remedy(&self) -> String {
        match self {
            Unsettled::IndexLock(lock) if notes_guard::is_guard_lock(lock) => {
                notes_guard::LEAVE_LOCK.into()
            }
            Unsettled::IndexLock(_) => {
                "If no git is running there, delete that file, then sync again.".into()
            }
            Unsettled::Rebase {
                cut, picked, resets, ..
            } => format!(
                "Aborting it resets uncommitted edits, can overwrite or delete ignored and filtered files, and drops any commit made since it started, by git or any other tool.{}{} {SETTLE}",
                match resets.is_empty() {
                    true => String::new(),
                    false => format!(" Here it would reset {}.", resets.join("; ")),
                },
                match (cut, picked) {
                    (true, _) => " Continuing it can drop the commit the cut stopped in.",
                    (false, true) => " If a sync's pull was cut short there, continuing it can drop the commit the cut stopped in.",
                    (false, false) => "",
                }
            ),
            Unsettled::Am
            | Unsettled::Merge
            | Unsettled::CherryPick
            | Unsettled::Revert => SETTLE.into(),
            Unsettled::Bisect => "End it there, then sync again.".into(),
            Unsettled::Conflicts => "Resolve them there and commit, then sync again.".into(),
            Unsettled::Detached => {
                "Check out your branch there, keeping any commits made on this HEAD, then sync again."
                    .into()
            }
        }
    }
}

fn nul_fields(out: &str) -> impl Iterator<Item = &str> {
    out.split('\0').filter(|field| !field.is_empty())
}

// WHY: `-z` keeps each path as git stores it; a rename's second field is its old path.
fn status_paths(out: &str) -> Vec<String> {
    let mut fields = nul_fields(out);
    std::iter::from_fn(|| {
        let entry = fields.next()?;
        if entry.starts_with('R') || entry.starts_with('C') {
            fields.next();
        }
        Some(entry.get(3..).unwrap_or_default().to_string())
    })
    .collect()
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
        .await
        .map_err(|err| match err {
            CoreError::ExecTimeout { seconds, .. } => CoreError::ThoughtsUnsettled {
                path: root.display().to_string(),
                state: format!("held by another sync for over {} minutes", seconds / 60),
                remedy: "Try again once that sync ends.".into(),
            },
            err => err,
        })?;
        let running = git_dir.join(RUNNING);
        let dirs = repo_dirs(root, &git_dir);
        let waited = tokio::time::Instant::now();
        while let Some(orphan) = orphan_running(&running, &dirs) {
            let (who, hung, start) = match orphan {
                Orphan::Process(pid, start) => (
                    format!("process {pid}"),
                    format!(
                        "If process {pid} is hung, end it and its process group, then sync again. Otherwise wait for it to end."
                    ),
                    start,
                ),
                Orphan::Workers(workers, start) => {
                    let who = named(&workers);
                    let hung = match workers.len() {
                        1 => format!(
                            "If {who} is hung, end it, then sync again. Otherwise wait for it to end."
                        ),
                        _ => format!(
                            "If {who} are hung, end them, then sync again. Otherwise wait for them to end."
                        ),
                    };
                    (who, hung, start)
                }
            };
            let outlived = age(start) >= (SYNC_TIMEOUT + GIT_TIMEOUT).as_secs();
            if outlived || waited.elapsed() >= SYNC_TIMEOUT {
                return Err(CoreError::ThoughtsUnsettled {
                    path: root.display().to_string(),
                    state: format!(
                        "still being synced by {who}, which a stopped server left running"
                    ),
                    remedy: hung,
                });
            }
            tokio::time::sleep(ORPHAN_POLL).await;
        }
        let _ = std::fs::remove_file(&running);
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
                state: found.state(),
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

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.git_dir.join(name))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    async fn unsettled(&self) -> Result<Option<Unsettled>> {
        let has = |name: &str| self.git_dir.join(name).exists();
        if has("index.lock") {
            tokio::time::sleep(INDEX_RETRY).await;
            if has("index.lock") {
                return Ok(Some(Unsettled::IndexLock(self.git_dir.join("index.lock"))));
            }
        }
        let unmerged = !self.git(&["ls-files", "-u"]).await?.trim().is_empty();
        let branch = |dir: &str| {
            self.read(&format!("{dir}/head-name"))
                .map(|name| name.trim_start_matches("refs/heads/").to_string())
        };
        let found = if has("rebase-merge") {
            let stopped = has("rebase-merge/stopped-sha") || has("REBASE_HEAD") || unmerged;
            let picking = has("rebase-merge/done");
            Some(Unsettled::Rebase {
                branch: branch("rebase-merge"),
                cut: !stopped && picking && self.started_by_pull().await,
                picked: picking,
                resets: self.resets("rebase-merge/orig-head").await?,
            })
        } else if has("rebase-apply/applying") {
            Some(Unsettled::Am)
        } else if has("rebase-apply") {
            Some(Unsettled::Rebase {
                branch: branch("rebase-apply"),
                cut: !has("rebase-apply/head-name"),
                picked: !has("rebase-apply/head-name")
                    || self
                        .read("rebase-apply/next")
                        .and_then(|next| next.parse::<u32>().ok())
                        .is_some_and(|next| next > 1),
                resets: self.resets("ORIG_HEAD").await?,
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
        let detached = self
            .read("HEAD")
            .is_some_and(|head| !head.starts_with("ref:"));
        Ok(found.or(detached.then_some(Unsettled::Detached)))
    }

    // WHY: only words the refusal ("may be"); the newest rebase start in HEAD's whole reflog is this
    // rebase's when it checked out its `onto`, and a pull's carries the pull's action.
    async fn started_by_pull(&self) -> bool {
        let start = self
            .git(&[
                "log",
                "-g",
                "-1",
                "-F",
                "--grep-reflog= (start): ",
                "--format=%H%x09%gs",
                "HEAD",
            ])
            .await
            .unwrap_or_default();
        let onto = self.read("rebase-merge/onto");
        start
            .trim()
            .split_once('\t')
            .zip(onto)
            .is_some_and(|((at, subject), onto)| at == onto && subject.starts_with("pull "))
    }

    // WHY: an abort resets the tree to the rebase's start (`rebase-merge/orig-head`; `git am --abort`
    // uses ORIG_HEAD): tree edits, edits git is told not to look at, and ignored files that start tracks.
    async fn resets(&self, orig_head: &str) -> Result<Vec<String>> {
        let list = |what: &str, paths: Vec<String>| {
            let more = match paths.len().saturating_sub(LISTED) {
                0 => String::new(),
                rest => format!(" and {rest} more"),
            };
            (!paths.is_empty()).then(|| {
                format!(
                    "{what}: {}{more}",
                    paths[..paths.len().min(LISTED)].join(", ")
                )
            })
        };
        let edits = status_paths(&self.git(&["status", "--porcelain", "-z"]).await?);
        let flagged: Vec<String> = nul_fields(&self.git(&["ls-files", "-v", "-z"]).await?)
            .filter_map(|entry| entry.split_once(' '))
            .filter(|(tag, _)| *tag == "S" || tag.chars().all(|c| c.is_ascii_lowercase()))
            .map(|(_, path)| path.to_string())
            .collect();
        let start = self.read(orig_head);
        let tracked = match &start {
            Some(orig) => {
                self.git(&["ls-tree", "-r", "-z", "--name-only", orig])
                    .await?
            }
            None => String::new(),
        };
        let tracked: std::collections::HashSet<&str> = nul_fields(&tracked).collect();
        let ignored: Vec<String> = nul_fields(
            &self
                .git(&[
                    "ls-files",
                    "-z",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                ])
                .await?,
        )
        .filter(|path| tracked.contains(path))
        .map(str::to_string)
        .collect();
        Ok([
            list("the changes to", edits),
            list("the paths git is told to skip or assume unchanged", flagged),
            list("the ignored files its start tracks", ignored),
            start
                .is_none()
                .then(|| "whatever its start holds, which git did not record".to_string()),
        ]
        .into_iter()
        .flatten()
        .collect())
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
