use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hyprlayer_models::{
    MergeBlock, MergeHold, MergeMethod, MergeStop, PermissionMode, RuntimeEvent,
};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;

use super::blocking;
use super::combine::{Combined, Git, Made, Pick};
use crate::error::{CoreError, Result};
use crate::merge_line::{
    Ask, Asked, Entry, Group, Hold, Landing, Line, Owe, Phase, Ready, Seen, Status, Step, WentOut,
    status_fingerprint,
};
use crate::pr::{
    self, ChecksState, MergeFacts, MergeState, PrLookupFailure, PrState, Repository, ReviewDecision,
};
use crate::process::binaries::BinaryKind;
use crate::process::login_shell::LoginCommand;
use crate::process::{Exec, try_lock_exclusive};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::goals::OVERLAY_WAIT;
use crate::runtime::pr_watcher::failure_cause;
use crate::runtime::shutdown::TrackedTask;
use crate::runtime::terminals::login_command;
use crate::store::now_ms;
use crate::{gitops, repo_settings, scripts, worktree};

const LOOK: Duration = Duration::from_secs(60);
const SOON: Duration = Duration::from_secs(5);
const LOOKS_APART: u8 = 3;
const RETRY: Duration = Duration::from_secs(30);
const MOST_TOGETHER: usize = 8;
const CHECK_LIMIT: Duration = Duration::from_secs(60 * 60);
const CHECK_RING: usize = 64 * 1024;
const KEPT_TAIL: usize = 4 * 1024;
const REFUSALS_IN_PASSING: u8 = 3;
// WHY: GitHub may finish a request whose caller died; nothing documents how long that can take.
const STILL_LANDING: Duration = Duration::from_secs(30);
const READ_BACK: Duration = Duration::from_secs(3);
const READS_BACK: usize = 10;

type Key = (String, String);

#[derive(Default)]
pub(crate) struct MergeRunners {
    pub(super) check: tokio::sync::Mutex<()>,
    live: Mutex<HashMap<Key, Live>>,
    generations: AtomicU64,
}

struct Live {
    generation: u64,
    again: bool,
    wake: Arc<Notify>,
    task: TrackedTask,
}

struct Registration {
    runners: Arc<MergeRunners>,
    key: Key,
    generation: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut live = self.runners.live();
        if live
            .get(&self.key)
            .is_some_and(|l| l.generation == self.generation)
        {
            live.remove(&self.key);
        }
    }
}

impl MergeRunners {
    fn live(&self) -> MutexGuard<'_, HashMap<Key, Live>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn kick(self: &Arc<Self>, rt: &HyprlayerRuntime, project: &str, target: &str) {
        let key = (project.to_string(), target.to_string());
        let mut live = self.live();
        if let Some(running) = live.get_mut(&key) {
            running.again = true;
            running.wake.notify_one();
            return;
        }
        if rt.coordinator.is_stopped() {
            return;
        }
        let Some(runtime) = rt.handle.upgrade() else {
            return;
        };
        let generation = self.generations.fetch_add(1, Ordering::SeqCst);
        let wake = Arc::new(Notify::new());
        let registration = Registration {
            runners: self.clone(),
            key: key.clone(),
            generation,
        };
        let runner = Runner {
            runners: self.clone(),
            rt: runtime,
            project: key.0.clone(),
            target: key.1.clone(),
            wake: wake.clone(),
            apart: AtomicU8::new(0),
        };
        let task = TrackedTask::spawn(async move |stop| {
            let _registration = registration;
            tokio::select! {
                () = runner.drive() => {}
                _ = stop.notified() => {}
            }
        });
        let running = Live {
            generation,
            again: false,
            wake,
            task,
        };
        live.insert(key, running);
    }

    fn ends(&self, key: &Key) -> bool {
        let mut live = self.live();
        match live.get_mut(key) {
            Some(running) if running.again => {
                running.again = false;
                false
            }
            _ => {
                live.remove(key);
                true
            }
        }
    }

    pub(crate) fn take_all(&self) -> Vec<TrackedTask> {
        self.live().drain().map(|(_, l)| l.task).collect()
    }

    pub(super) fn take(&self, project: &str) -> Vec<TrackedTask> {
        self.live()
            .extract_if(|key, _| key.0 == project)
            .map(|(_, l)| l.task)
            .collect()
    }
}

pub(crate) fn spawn_worker(rt: &Arc<HyprlayerRuntime>) -> TrackedTask {
    let mut events = rt.events.subscribe();
    let mut arrived = rt.overlay_arrived.subscribe();
    let runtime = Arc::downgrade(rt);
    TrackedTask::spawn(async move |stop| {
        let kick_all = async {
            let _ = tokio::time::timeout(OVERLAY_WAIT, arrived.wait_for(|there| *there)).await;
            if let Some(rt) = runtime.upgrade() {
                rt.merge_lines().kick_all().await;
            }
        };
        tokio::select! {
            () = kick_all => {}
            _ = stop.notified() => return,
        }
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                _ = stop.notified() => return,
            };
            match event {
                Ok(RuntimeEvent::PrStatusChanged { workstream_id, .. }) => {
                    let Some(rt) = runtime.upgrade() else { return };
                    rt.merge_lines().kick_for(&workstream_id).await;
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    })
}

enum Turn {
    Again,
    Wait(Duration),
}

enum Trouble {
    Passing(CoreError),
    Broken(CoreError),
    Apart(String),
}

impl From<CoreError> for Trouble {
    fn from(e: CoreError) -> Self {
        Trouble::Passing(e)
    }
}

fn broken(e: CoreError) -> Trouble {
    match disk_full(&e) {
        true => Trouble::Passing(e),
        false => Trouble::Broken(e),
    }
}

fn disk_full(e: &CoreError) -> bool {
    matches!(e, CoreError::Io(io) if io.kind() == std::io::ErrorKind::StorageFull)
        || e.to_string().contains("No space left on device")
}

type Outcome<T> = std::result::Result<T, Trouble>;

struct Look {
    seen: HashMap<u32, Seen>,
    onto: String,
    check: Option<String>,
    line: Line,
}

enum Answer {
    Said,
    Refused(String),
    Unclear(String),
    Unknown,
}

enum Settled {
    Merged,
    Conflict,
    Other,
}

enum Verdict {
    Passed,
    Failed(String),
    Broken(String),
    Cancelled,
}

struct Runner {
    runners: Arc<MergeRunners>,
    rt: Arc<HyprlayerRuntime>,
    project: String,
    target: String,
    wake: Arc<Notify>,
    apart: AtomicU8,
}

pub(super) fn checkout(rt: &HyprlayerRuntime, project: &str, target: &str) -> PathBuf {
    let name = xxhash_rust::xxh3::xxh3_64(format!("{project}\n{target}").as_bytes());
    rt.paths
        .app_data_dir
        .join("merge-lines")
        .join(format!("{name:016x}"))
}

pub(super) async fn git(rt: &HyprlayerRuntime, project: &str) -> Result<Git> {
    Ok(Git {
        program: rt.binaries.require(BinaryKind::Git).await?,
        repo: PathBuf::from(project),
        overlay: rt.child_env().await,
    })
}

impl Runner {
    async fn drive(self) {
        let Some(_lock) = self.lock().await else {
            return;
        };
        let started = self
            .change(|line| {
                line.hold = None;
                line.cut_test_off();
            })
            .await;
        if let Err(e) = started {
            tracing::warn!("merge line {}: {e}", self.target);
        }
        loop {
            let line = match self.line().await {
                Ok(line) => line.filter(Line::has_work),
                Err(e) => {
                    tracing::warn!("merge line {} is unreadable: {e}", self.target);
                    self.woken_within(LOOK).await;
                    continue;
                }
            };
            let Some(line) = line else {
                if let Ok(git) = git(&self.rt, &self.project).await {
                    git.forget(&self.dir(), &self.target).await;
                }
                if self.runners.ends(&self.key()) {
                    return;
                }
                continue;
            };
            let wait = match self.turn(line).await {
                Ok(Turn::Again) => None,
                Ok(Turn::Wait(wait)) => Some(wait),
                Err(Trouble::Passing(e)) => Some(self.hold(&e).await),
                Err(Trouble::Apart(_))
                    if self.apart.fetch_add(1, Ordering::SeqCst) + 1 < LOOKS_APART =>
                {
                    Some(SOON)
                }
                Err(Trouble::Apart(detail)) => {
                    self.held(MergeHold::NoRemote, detail, RETRY).await;
                    Some(RETRY)
                }
                Err(Trouble::Broken(e)) => {
                    self.stop(MergeStop::CheckBroken, e.to_string()).await;
                    None
                }
            };
            if let Some(wait) = wait {
                self.woken_within(wait).await;
            }
        }
    }

    fn key(&self) -> Key {
        (self.project.clone(), self.target.clone())
    }

    fn dir(&self) -> PathBuf {
        checkout(&self.rt, &self.project, &self.target)
    }

    async fn woken_within(&self, wait: Duration) -> bool {
        tokio::time::timeout(wait, self.wake.notified())
            .await
            .is_ok()
    }

    // WHY: two servers with a profile each can hold the same checkout; the system frees this lock when
    // its process dies.
    async fn lock(&self) -> Option<std::fs::File> {
        let mut tries = 0;
        loop {
            let (project, target) = self.key();
            let taken = blocking(move || {
                let repo = gitops::open_repo(std::path::Path::new(&project))?;
                let name = xxhash_rust::xxh3::xxh3_64(target.as_bytes());
                let file = format!("hyprlayer-merge-line-{name:016x}.lock");
                try_lock_exclusive(&gitops::common_dir(&repo).join(file))
            })
            .await;
            match taken {
                Ok(Some(lock)) => return Some(lock),
                Ok(None) if tries < 10 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                Ok(None) => {
                    let detail = "Another Hyprlayer server is merging this queue.".to_string();
                    self.held(MergeHold::OtherServer, detail, RETRY).await;
                }
                Err(e) => {
                    self.hold(&e).await;
                }
            }
            self.woken_within(RETRY).await;
            if matches!(self.line().await, Ok(None)) && self.runners.ends(&self.key()) {
                return None;
            }
        }
    }

    async fn line(&self) -> Result<Option<Line>> {
        let (db, (project, target)) = (self.rt.db.clone(), self.key());
        blocking(move || {
            Ok(db
                .merge_lines(&project)?
                .into_iter()
                .find(|line| line.target == target))
        })
        .await
    }

    async fn change<T: Send + 'static>(
        &self,
        edit: impl FnOnce(&mut Line) -> T + Send + 'static,
    ) -> Result<Option<T>> {
        let target = self.target.clone();
        self.rt
            .merge_lines()
            .change(&self.project, move |lines| {
                Ok(lines
                    .iter_mut()
                    .find(|line| line.target == target)
                    .map(edit))
            })
            .await
    }

    async fn held(&self, hold: MergeHold, detail: String, wait: Duration) {
        tracing::info!("merge line {} waits: {detail}", self.target);
        let retry_at = Some(now_ms() + wait.as_millis() as f64);
        let hold = Hold {
            hold,
            detail,
            retry_at,
        };
        let _ = self
            .change(move |line| {
                line.hold = Some(hold);
                line.cut_test_off();
            })
            .await;
    }

    async fn hold(&self, e: &CoreError) -> Duration {
        let budget = &self.rt.watchers.pr_budget;
        let (hold, wait) = match (e, failure_cause(e, budget)) {
            _ if disk_full(e) => (MergeHold::DiskFull, RETRY),
            (CoreError::BinaryMissing { name }, _) if name == "gh" => (MergeHold::GhMissing, RETRY),
            (_, PrLookupFailure::GhMissing) => (MergeHold::GhMissing, RETRY),
            (_, PrLookupFailure::SignedOut) => (MergeHold::GhSignedOut, RETRY),
            (_, PrLookupFailure::RateLimited { resumes_at }) => {
                let ms = resumes_at.map_or(0.0, |at| (at - now_ms()).max(0.0));
                let wait = Duration::from_millis(ms as u64).max(RETRY);
                (MergeHold::RateLimited, wait)
            }
            _ => (MergeHold::Offline, RETRY),
        };
        self.held(hold, e.to_string(), wait).await;
        wait
    }

    async fn stop(&self, reason: MergeStop, detail: String) {
        tracing::warn!("merge line {} stops: {detail}", self.target);
        let stopped = self
            .change(move |line| line.stop(reason, detail, now_ms()))
            .await;
        if let Err(e) = stopped {
            tracing::warn!("merge line {}: {e}", self.target);
        }
    }

    async fn turn(&self, line: Line) -> Outcome<Turn> {
        if let Some(ask) = line.ask {
            self.settle(&line.repo, ask.pr, Answer::Unknown).await?;
            return Ok(Turn::Again);
        }
        let Some(look) = self.look().await? else {
            return Ok(Turn::Again);
        };
        self.hand_off().await?;
        if look.line.stop.is_some() {
            return Ok(Turn::Wait(LOOK));
        }
        if matches!(look.line.owe, Owe::CheckNow { .. }) {
            return self.check_target(&look).await;
        }
        if let Some(group) = &look.line.group {
            if matches!(group.phase, Phase::Testing { .. }) {
                self.change(Line::cut_test_off).await?;
                return Ok(Turn::Again);
            }
            return self.go(group, &look).await;
        }
        let ready = look.line.candidates(&look.seen, MOST_TOGETHER);
        if !ready.is_empty() {
            return self.plan(ready, &look).await;
        }
        match look.line.owe {
            Owe::CheckIfLeftOver => self.check_target(&look).await,
            _ => Ok(Turn::Wait(LOOK)),
        }
    }

    async fn look(&self) -> Outcome<Option<Look>> {
        let Some(line) = self.line().await? else {
            return Ok(None);
        };
        let service = self.rt.merge_lines();
        let check = service.check(&self.project).await?;
        let mut facts: HashMap<u32, MergeFacts> = HashMap::new();
        let target = Some(self.target.as_str());
        for pr in line.watched() {
            let of_pr = service.facts(&self.project, &line.repo, pr, target).await?;
            facts.insert(pr, of_pr);
        }
        let stopped = line.stop.is_some();
        for e in line
            .entries
            .iter()
            .filter(|e| e.was_on.is_some() && !stopped)
        {
            let elsewhere = facts.get(&e.pr).is_some_and(|f| {
                f.status.state == PrState::Open && f.status.base_ref_name != self.target
            });
            if elsewhere && service.check(&self.project).await?.changed.is_none() {
                self.retarget(&line.repo, e).await?;
                let of_pr = service
                    .facts(&self.project, &line.repo, e.pr, target)
                    .await?;
                facts.insert(e.pr, of_pr);
            }
        }
        let checks = check.approved.is_some();
        let mut seen = HashMap::new();
        for (pr, f) in &facts {
            let trusted = line
                .entries
                .iter()
                .chain(&line.out)
                .find(|e| e.pr == *pr)
                .and_then(|e| e.trusted.clone());
            let own = f.status.state == PrState::Open
                && service
                    .is_the_users_own(&self.project, &line.repo, f, trusted.as_deref())
                    .await;
            seen.insert(*pr, saw(f, own, checks));
        }
        if !facts.is_empty() && facts.values().all(|f| f.target_head.is_none()) {
            let known = seen.clone();
            self.change(move |line| line.observe(&known, "", now_ms()))
                .await?;
        }
        let git = git(&self.rt, &self.project).await?;
        let (dir, of) = (PathBuf::from(&self.project), line.repo.clone());
        let remotes = blocking(move || Ok(gitops::remotes_by_guess(&dir, &of))).await?;
        let onto = self
            .fetch_target(&git, &line.repo, &facts, &remotes)
            .await?;
        for s in seen.values().filter(|s| s.state == PrState::Open) {
            if !git.has(&s.head).await {
                git.fetch_commit(&remotes, &s.head).await?;
            }
        }
        self.apart.store(0, Ordering::SeqCst);
        let queue = facts
            .values()
            .any(|f| f.github_queue && f.status.base_ref_name == self.target);
        let (known, at, target) = (seen.clone(), onto.clone(), self.target.clone());
        let (_holding, now) = service.hold_check(&self.project).await?;
        if now.approved != check.approved {
            return Ok(None);
        }
        let (check, approved) = (now, check.approved);
        let newly_merged: Vec<(String, String, pr::PrStatus)> = line
            .entries
            .iter()
            .chain(&line.out)
            .filter(|e| {
                !matches!(e.status, Status::Merged { .. }) && !line.merging(&e.workstream_id)
            })
            .filter_map(|e| {
                let f = facts.get(&e.pr)?;
                (f.status.state == PrState::Merged).then(|| {
                    (
                        e.workstream_id.clone(),
                        f.head_ref.clone(),
                        f.status.clone(),
                    )
                })
            })
            .collect();
        let line = self
            .change(move |line| {
                let now = now_ms();
                line.hold = None;
                line.forget_old(now);
                line.observe(&known, &at, now);
                let on_queue = |line: &Line| {
                    line.stop
                        .as_ref()
                        .is_some_and(|stop| stop.reason == MergeStop::GithubQueue)
                };
                match queue {
                    true if line.stop.is_none() => line.stop(
                        MergeStop::GithubQueue,
                        format!("{target} merges through GitHub's merge queue now."),
                        now,
                    ),
                    false if on_queue(line) => line.stop = None,
                    _ => {}
                }
                line.use_check(&check, line.needs_check(&known), now);
                line.clone()
            })
            .await?;
        for (ws_id, head_ref, status) in newly_merged {
            self.rt
                .workstreams()
                .note_pr_merged(&ws_id, &head_ref, status)
                .await;
        }
        Ok(line.map(|line| Look {
            seen,
            onto,
            check: approved,
            line,
        }))
    }

    // WHY: only the commit says that a remote is the pull requests' repository, whatever its name.
    async fn fetch_target(
        &self,
        git: &Git,
        repo: &Repository,
        facts: &HashMap<u32, MergeFacts>,
        remotes: &[String],
    ) -> Outcome<String> {
        let target = &self.target;
        let mut known: Vec<String> = facts
            .values()
            .filter_map(|f| f.target_head.clone())
            .collect();
        if facts.is_empty() {
            known.extend(self.target_head(repo).await?);
        }
        if known.is_empty() {
            return Err(Trouble::Apart(format!("{repo} has no branch {target}.")));
        }
        let mut first = None;
        for remote in remotes {
            let trouble = match git.fetch_target(remote, target).await {
                Ok(onto) if known.contains(&onto) => return Ok(onto),
                Ok(onto) => {
                    known.extend(self.target_head(repo).await?);
                    if known.contains(&onto) {
                        return Ok(onto);
                    }
                    Trouble::Apart(format!(
                        "{target} is at {} on the remote {remote}, but at {} on {repo}.",
                        short(&onto),
                        known.last().map_or("", |oid| short(oid)),
                    ))
                }
                Err(e) if e.to_string().contains("couldn't find remote ref") => Trouble::Apart(
                    format!("The remote {remote} has no {target}, but {repo} does."),
                ),
                Err(e) => e.into(),
            };
            first.get_or_insert(trouble);
        }
        Err(first.unwrap_or_else(|| {
            Trouble::Apart(format!("This project has no remote to fetch {repo} from."))
        }))
    }

    async fn target_head(&self, repo: &Repository) -> Result<Option<String>> {
        let gh = self.rt.binaries.require(BinaryKind::Gh).await?;
        let overlay = self.rt.child_env().await;
        let dir = PathBuf::from(&self.project);
        pr::branch_head(&gh, &dir, repo, &self.target, &overlay).await
    }

    async fn retarget(&self, repo: &Repository, e: &Entry) -> Result<()> {
        let gh = self.rt.binaries.require(BinaryKind::Gh).await?;
        let overlay = self.rt.child_env().await;
        let dir = PathBuf::from(&self.project);
        pr::retarget(&gh, &dir, repo, e.pr, &self.target, &overlay).await
    }

    async fn hand_off(&self) -> Result<()> {
        let owed = self.change(|line| line.owed_notes(now_ms())).await?;
        for e in owed.unwrap_or_default() {
            if !self
                .rt
                .merge_lines()
                .tell_agent(&self.project, &self.target, &e)
                .await
            {
                let id = e.workstream_id.clone();
                self.change(move |line| line.nobody_told(&id)).await?;
            }
        }
        Ok(())
    }

    async fn plan(&self, ready: Vec<Entry>, look: &Look) -> Outcome<Turn> {
        let heads: Vec<&Seen> = ready.iter().filter_map(|e| look.seen.get(&e.pr)).collect();
        let picks: Vec<Pick> = ready
            .iter()
            .zip(&heads)
            .map(|(e, s)| Pick {
                head: s.head.clone(),
                method: e.method,
            })
            .collect();
        let git = git(&self.rt, &self.project).await?;
        let Combined { made, clash } = git.combine(&look.onto, &picks).await.map_err(broken)?;
        if let Some(clash) = clash {
            let at = made.len();
            let e = &ready[at];
            let stack = look.line.stack_below(e);
            let own_stack = !stack.is_empty()
                && clash.with.is_none_or(|i| {
                    stack
                        .iter()
                        .any(|below| below.workstream_id == ready[i].workstream_id)
                });
            if !own_stack {
                let id = e.workstream_id.clone();
                let out = WentOut {
                    head: heads[at].head.clone(),
                    facts: heads[at].facts.clone(),
                };
                let kept = e.was_on.is_some() && clash.with.is_none();
                let with = clash.with.map(|i| ready[i].party());
                let picks: Vec<_> = ready[..=at]
                    .iter()
                    .map(|e| (e.workstream_id.clone(), e.pr, e.method))
                    .collect();
                let seen = look.seen.clone();
                self.change(move |line| {
                    if !line.still_picks(&picks, &seen, MOST_TOGETHER) {
                        return;
                    }
                    let now = now_ms();
                    if kept {
                        return line.keep_conflicted(&id, clash.files, out, now);
                    }
                    let status = Status::Conflict {
                        with,
                        files: clash.files,
                        since: now,
                    };
                    line.send_out(&id, status, out, true, now);
                })
                .await?;
                return Ok(Turn::Again);
            }
        }
        let steps = ready
            .iter()
            .zip(&heads)
            .zip(&made)
            .map(|((e, s), m)| Step {
                workstream_id: e.workstream_id.clone(),
                pr: e.pr,
                head: s.head.clone(),
                method: e.method,
                tree: m.tree.clone(),
                ran: false,
                strange: e.trusted.as_deref() != Some(&s.head),
            })
            .collect();
        let group = Group {
            id: uuid::Uuid::new_v4().to_string(),
            onto: look.onto.clone(),
            check: look.check.clone(),
            steps,
            phase: Phase::Testing { since: now_ms() },
        };
        let (id, seen) = (group.id.clone(), look.seen.clone());
        let begun = self.change(move |line| line.begin(group, &seen, MOST_TOGETHER));
        match begun.await? {
            Some(true) => self.test(&id, &made, look).await,
            _ => Ok(Turn::Again),
        }
    }

    async fn test(&self, group: &str, made: &[Made], look: &Look) -> Outcome<Turn> {
        let Some(command) = look.check.clone() else {
            let id = group.to_string();
            self.under_check(None, move |line| line.passed(&id, now_ms()))
                .await?;
            return Ok(Turn::Again);
        };
        let size = made.len();
        let (mut good, mut bad) = (None, size + 1);
        let mut why = String::new();
        loop {
            if good.map_or(0, |g: usize| g + 1) == bad {
                break;
            }
            let probe = match bad {
                b if b == size + 1 => size,
                1 => 0,
                b => (good.unwrap_or(0) + b).div_euclid(2).max(1),
            };
            let commit = probe
                .checked_sub(1)
                .map_or(look.onto.as_str(), |at| made[at].commit.as_str());
            match self.run_check(&command, commit, Some(group)).await? {
                Verdict::Passed => {
                    good = Some(probe);
                    let (id, all) = (group.to_string(), probe == size);
                    self.under_check(Some(&command), move |line| {
                        line.ran(&id, probe);
                        if all {
                            line.passed(&id, now_ms());
                        }
                    })
                    .await?;
                    if all {
                        return Ok(Turn::Again);
                    }
                }
                Verdict::Failed(tail) => {
                    bad = probe;
                    why = tail;
                }
                Verdict::Broken(detail) => {
                    self.stop_under(&command, MergeStop::CheckBroken, detail)
                        .await?;
                    return Ok(Turn::Again);
                }
                Verdict::Cancelled => {
                    let id = group.to_string();
                    self.change(move |line| {
                        if line.group.as_ref().is_some_and(|g| g.id == id) {
                            line.group = None;
                        }
                    })
                    .await?;
                    return Ok(Turn::Again);
                }
            }
        }
        if bad == 0 {
            self.stop_under(&command, MergeStop::TargetFails, why)
                .await?;
            return Ok(Turn::Again);
        }
        let id = group.to_string();
        let name = one_line(&command);
        self.under_check(Some(&command), move |line| {
            let at = line
                .group
                .as_ref()
                .and_then(|g| g.steps.get(bad - 1))
                .map(|step| WentOut {
                    head: step.head.clone(),
                    facts: String::new(),
                });
            if let Some(at) = at {
                line.blame(&id, bad - 1, &name, &why, at, now_ms());
            }
        })
        .await?;
        Ok(Turn::Again)
    }

    async fn under_check<T: Send + 'static>(
        &self,
        command: Option<&str>,
        edit: impl FnOnce(&mut Line) -> T + Send + 'static,
    ) -> Result<Option<T>> {
        let service = self.rt.merge_lines();
        let (_holding, check) = service.hold_check(&self.project).await?;
        match check.changed.is_none() && check.approved.as_deref() == command {
            true => self.change(edit).await,
            false => {
                self.change(Line::cut_test_off).await?;
                Ok(None)
            }
        }
    }

    async fn stop_under(&self, command: &str, reason: MergeStop, detail: String) -> Result<()> {
        tracing::warn!("merge line {} stops: {detail}", self.target);
        self.under_check(Some(command), move |line| {
            line.stop(reason, detail, now_ms());
        })
        .await
        .map(drop)
    }

    async fn check_target(&self, look: &Look) -> Outcome<Turn> {
        let Some(command) = &look.check else {
            self.under_check(None, |line| line.owe = Owe::Nothing)
                .await?;
            return Ok(Turn::Again);
        };
        self.change(|line| {
            if line.owe == Owe::CheckIfLeftOver {
                line.owe = Owe::CheckNow { since: now_ms() };
            }
        })
        .await?;
        match self.run_check(command, &look.onto, None).await? {
            Verdict::Passed => {
                self.under_check(Some(command), |line| line.owe = Owe::Nothing)
                    .await?;
            }
            Verdict::Failed(tail) => {
                self.stop_under(command, MergeStop::TargetFails, tail)
                    .await?;
            }
            Verdict::Broken(detail) => {
                self.stop_under(command, MergeStop::CheckBroken, detail)
                    .await?;
            }
            Verdict::Cancelled => {}
        }
        Ok(Turn::Again)
    }

    async fn run_check(
        &self,
        command: &str,
        commit: &str,
        group: Option<&str>,
    ) -> Outcome<Verdict> {
        let dir = self.dir();
        let git = git(&self.rt, &self.project).await?;
        git.check_out(&dir, commit).await.map_err(broken)?;
        self.seed(&git, &dir, commit).await?;
        if self.under_check(Some(command), |_| ()).await?.is_none() {
            return Ok(Verdict::Cancelled);
        }
        let path = self.rt.binaries.augmented_path().await;
        let env = [
            ("PATH", path.to_string_lossy().into_owned()),
            (scripts::ENV_WORKTREE, dir.to_string_lossy().into_owned()),
            (scripts::ENV_BRANCH, self.target.clone()),
            (scripts::ENV_PROJECT, self.project.clone()),
        ];
        let LoginCommand { program, args } = login_command(&scripts::build_block(command));
        let exec = Exec::new(program)
            .args(args)
            .cwd(&dir)
            .envs(env)
            .envs(git.overlay.iter().cloned())
            .timeout(CHECK_LIMIT)
            .ends_with_child();
        let cancel = Notify::new();
        let run = exec.run_bounded(CHECK_RING, &cancel);
        tokio::pin!(run);
        let mut next_look = Instant::now() + LOOK;
        let ended = loop {
            tokio::select! {
                ended = &mut run => break ended,
                () = self.wake.notified() => {}
                () = tokio::time::sleep_until(next_look) => {
                    next_look = Instant::now() + LOOK;
                    if group.is_some() {
                        let _ = self.look().await;
                    }
                }
            }
            if !self.still_wanted(group).await {
                cancel.notify_one();
            }
        };
        let out = ended.map_err(broken)?;
        let tail = crate::redact::tail(&out.tail, KEPT_TAIL).trim().to_string();
        Ok(match out.exit_code {
            _ if out.cancelled => Verdict::Cancelled,
            _ if out.timed_out => Verdict::Broken(format!(
                "The check ran for {} minutes and was ended.",
                CHECK_LIMIT.as_secs() / 60
            )),
            Some(0) => Verdict::Passed,
            _ if tail.contains("No space left on device") => {
                return Err(Trouble::Passing(CoreError::Io(
                    std::io::ErrorKind::StorageFull.into(),
                )));
            }
            Some(126 | 127) => Verdict::Broken(format!("The check command can't run: {tail}")),
            Some(_) => Verdict::Failed(tail),
            None => Verdict::Broken("The check was ended by a signal.".into()),
        })
    }

    async fn seed(&self, git: &Git, dir: &std::path::Path, commit: &str) -> Outcome<()> {
        let (tracked, before) = (git.tracked(dir).await?, git.changed(dir).await?);
        let (repo, copy) = (PathBuf::from(&self.project), dir.to_path_buf());
        blocking(move || {
            let patterns = repo_settings::read(&repo)?.worktree.copy;
            Ok(worktree::seed::seed_untracked(
                &repo, &copy, &patterns, &tracked,
            ))
        })
        .await?;
        // WHY: where names ignore case, a copied file can still land on a tracked one spelled otherwise.
        if git.changed(dir).await? != before {
            git.check_out(dir, commit).await.map_err(broken)?;
        }
        Ok(())
    }

    async fn still_wanted(&self, group: Option<&str>) -> bool {
        match (self.line().await, group) {
            (Ok(None), _) => false,
            (Ok(Some(line)), Some(id)) => line.group.is_some_and(|g| g.id == id),
            _ => true,
        }
    }

    async fn bypass(&self) -> bool {
        let mode = self.rt.agent_control().lead_mode(&self.project).await;
        matches!(mode, Ok(Some(PermissionMode::BypassPermissions)))
    }

    async fn go(&self, group: &Group, look: &Look) -> Outcome<Turn> {
        let first = group.steps.first().and_then(|step| look.seen.get(&step.pr));
        let since = Instant::now();
        loop {
            let Some(line) = self.line().await? else {
                return Ok(Turn::Again);
            };
            if line.group.as_ref().is_none_or(|g| g.id != group.id) {
                return Ok(Turn::Again);
            }
            let bypass = self.bypass().await;
            if line.may_go(bypass) {
                if since.elapsed() > SOON {
                    return Ok(Turn::Again);
                }
                if first.is_none_or(|s| s.ready != Ready::Yes) {
                    return Ok(Turn::Wait(SOON * 3));
                }
                return self.merge(&group.id, bypass).await;
            }
            self.change(|line| line.wants_ok(true)).await?;
            if self.woken_within(SOON).await || since.elapsed() >= LOOK {
                return Ok(Turn::Again);
            }
        }
    }

    async fn merge(&self, group: &str, bypass: bool) -> Outcome<Turn> {
        let gh = self.rt.binaries.require(BinaryKind::Gh).await?;
        let overlay = self.rt.child_env().await;
        let id = group.to_string();
        let service = self.rt.merge_lines();
        let (holding, check) = service.hold_check(&self.project).await?;
        let asked = self
            .change(move |line| {
                line.use_check(&check, true, now_ms());
                let asked = line.ask(&id, bypass, now_ms())?;
                Some((line.repo.clone(), asked))
            })
            .await?
            .flatten();
        drop(holding);
        let Some((repo, Asked { ask, method })) = asked else {
            return Ok(Turn::Wait(SOON));
        };
        let said = self.ask(&gh, &repo, &ask, method, &overlay).await;
        let refused = !matches!(said, Answer::Said);
        let settled = self.settle(&repo, ask.pr, said).await?;
        if !matches!(settled, Settled::Merged) {
            self.rt.watchers.pr_kick.kick(&ask.workstream_id);
        }
        Ok(match settled {
            Settled::Merged | Settled::Conflict => Turn::Again,
            Settled::Other if refused => Turn::Wait(SOON),
            Settled::Other => Turn::Again,
        })
    }

    async fn ask(
        &self,
        gh: &std::path::Path,
        repo: &Repository,
        ask: &Ask,
        method: MergeMethod,
        overlay: &[(String, String)],
    ) -> Answer {
        let pr = ask.pr;
        tracing::info!("merge line {}: asking GitHub to merge #{pr}", self.target);
        let dir = PathBuf::from(&self.project);
        match pr::merge_pinned(gh, &dir, repo, pr, method, &ask.head, overlay).await {
            Ok(()) => Answer::Said,
            Err(CoreError::Exec {
                exit: Some(_),
                stderr_tail,
                ..
            }) if github_answered(&stderr_tail) => Answer::Refused(stderr_tail),
            Err(CoreError::Exec { stderr_tail, .. }) => Answer::Unclear(stderr_tail),
            Err(e) => {
                tracing::warn!("merge line {}: #{pr}: {e}", self.target);
                Answer::Unknown
            }
        }
    }

    async fn settle(&self, repo: &Repository, pr: u32, answer: Answer) -> Outcome<Settled> {
        if matches!(answer, Answer::Unknown | Answer::Unclear(_)) {
            tokio::time::sleep(STILL_LANDING).await;
        }
        let asked_ws = self
            .line()
            .await?
            .and_then(|l| l.ask.filter(|a| a.pr == pr).map(|a| a.workstream_id));
        let mut read = 1;
        let mut merged_status = None;
        let mut retry_conflict = false;
        let landing = loop {
            let facts = self
                .rt
                .merge_lines()
                .facts(&self.project, repo, pr, None)
                .await?;
            let last = read >= READS_BACK;
            match (facts.status.state, &answer) {
                (PrState::Merged, _) if facts.merged.is_some() || last => {
                    merged_status = Some((facts.head_ref.clone(), facts.status.clone()));
                    break Landing::Merged(facts.merged, facts.status.base_ref_name);
                }
                (PrState::Merged, _) => {}
                (PrState::Open, Answer::Said) if !last => {}
                (PrState::Open, Answer::Said) => {
                    break Landing::Refused {
                        why: "GitHub took the request and didn't merge it.".into(),
                        facts: fingerprint(&facts),
                        for_good: true,
                    };
                }
                (PrState::Open, Answer::Refused(why) | Answer::Unclear(why)) => {
                    let entry = self
                        .line()
                        .await?
                        .and_then(|l| l.entries.into_iter().find(|e| e.pr == pr));
                    let conflict =
                        facts.status.merge_state == MergeState::Dirty || is_conflict_refusal(why);
                    let passing = matches!(answer, Answer::Unclear(_))
                        || facts.status.merge_state == MergeState::Unknown
                        || conflict
                        || why.contains("try the merge again");
                    let tries = entry.map_or(0, |e| e.refusals);
                    let for_good = !passing || tries + 1 >= REFUSALS_IN_PASSING;
                    retry_conflict = conflict && !for_good;
                    break Landing::Refused {
                        why: why.clone(),
                        facts: fingerprint(&facts),
                        for_good,
                    };
                }
                _ => break Landing::NotAsked,
            }
            read += 1;
            tokio::time::sleep(READ_BACK).await;
        };
        self.change(move |line| line.settle(landing, now_ms()))
            .await?;
        if let Some((head_ref, status)) = merged_status {
            if let Some(ws_id) = asked_ws {
                self.rt
                    .workstreams()
                    .note_pr_merged(&ws_id, &head_ref, status)
                    .await;
            }
            return Ok(Settled::Merged);
        }
        Ok(if retry_conflict {
            Settled::Conflict
        } else {
            Settled::Other
        })
    }
}

fn is_conflict_refusal(stderr: &str) -> bool {
    ["has merge conflicts", "cannot be cleanly created"]
        .iter()
        .any(|sign| stderr.contains(sign))
}

// WHY: gh also fails when the connection drops after GitHub took the request, which may still land.
fn github_answered(stderr: &str) -> bool {
    ["GraphQL:", "is not mergeable", "HTTP 40", "HTTP 42"]
        .iter()
        .any(|sign| stderr.contains(sign))
}

fn short(oid: &str) -> &str {
    oid.get(..10).unwrap_or(oid)
}

fn one_line(command: &str) -> String {
    command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn fingerprint(facts: &MergeFacts) -> String {
    status_fingerprint(&facts.status)
}

fn saw(facts: &MergeFacts, own: bool, checks: bool) -> Seen {
    let s = &facts.status;
    Seen {
        head: s.head_ref_oid.clone(),
        state: s.state,
        base_ref: s.base_ref_name.clone(),
        url: s.url.clone(),
        title: s.title.clone(),
        ready: ready(facts, checks),
        checks_pending: s.checks.state == ChecksState::Pending,
        facts: fingerprint(facts),
        own,
    }
}

fn ready(facts: &MergeFacts, checks: bool) -> Ready {
    let s = &facts.status;
    let failing = || {
        let names: Vec<&str> = s
            .checks
            .list
            .iter()
            .filter(|c| matches!(c.bucket, pr::CheckBucket::Fail | pr::CheckBucket::Cancel))
            .map(|c| c.name.as_str())
            .collect();
        Ready::Blocked(MergeBlock::ChecksFailing, names.join(", "))
    };
    if s.is_draft {
        return Ready::Blocked(MergeBlock::Draft, "It is a draft.".into());
    }
    match (s.merge_state, s.review_decision, s.checks.state) {
        (MergeState::Behind, ..) => Ready::Blocked(
            MergeBlock::Behind,
            format!("{} must be merged into it first.", s.base_ref_name),
        ),
        (
            MergeState::Blocked,
            Some(ReviewDecision::ReviewRequired | ReviewDecision::ChangesRequested),
            _,
        ) => Ready::Blocked(
            MergeBlock::NeedsReview,
            "It needs an approving review.".into(),
        ),
        (MergeState::Blocked, _, ChecksState::Failing) => failing(),
        (MergeState::Blocked, _, ChecksState::Passing) => Ready::Blocked(
            MergeBlock::Refused,
            "The branch's rules on GitHub don't let it merge.".into(),
        ),
        (MergeState::Blocked, ..) => Ready::NotYet,
        (_, _, ChecksState::Pending) if !checks => Ready::NotYet,
        (_, _, ChecksState::Failing) if !checks => failing(),
        _ => Ready::Yes,
    }
}
