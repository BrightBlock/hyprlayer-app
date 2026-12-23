use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const DIR: &str = ".exec-runs";
// WHY: Linux derives a start time from boot time and ticks, so two reads can differ by a second.
const START_SLACK: u64 = 2;
#[cfg(unix)]
const TERM_GRACE: Duration = Duration::from_secs(2);
const WATCH_POLL: Duration = Duration::from_secs(1);

struct Server {
    dir: PathBuf,
    pid: u32,
    start: u64,
}

static SERVER: OnceLock<Server> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Ends,
    // WHY: a sync a killed server left keeps writing the user's repo, and the next sync waits for it
    // through `hyprlayer-sync.pid` instead, so it gets no record and no sweep ends it.
    Kept,
}

// WHY: a SIGKILLed server's runs are reparented and macOS hides another process's environment, but
// each run leads its own session, so a record of that session lets the next server end it.
pub(crate) struct RunRecord(Option<PathBuf>);

impl RunRecord {
    pub(crate) fn new(leader: Option<u32>, fate: Fate, timeout: Duration) -> Self {
        let path = SERVER
            .get()
            .zip(leader)
            .filter(|_| cfg!(unix) && fate == Fate::Ends)
            .and_then(|(server, leader)| {
                let path = server.dir.join(format!("{leader}.run"));
                let start = started_at(leader).unwrap_or_else(now_secs);
                let deadline = start + timeout.as_secs();
                let stamp = format!("{} {} {start} {deadline}", server.pid, server.start);
                std::fs::write(&path, stamp).ok().map(|()| path)
            });
        Self(path)
    }

    pub(crate) fn release(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

// windows: no run is recorded there, so a record's session is never read
#[cfg_attr(not(unix), allow(dead_code))]
struct Record {
    path: PathBuf,
    leader: u32,
    server: (u32, u64),
    start: u64,
    deadline: u64,
}

fn records(profile: &Path) -> Vec<Record> {
    std::fs::read_dir(profile.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let leader = path.file_stem()?.to_str()?.parse().ok()?;
            let stamp = std::fs::read_to_string(&path).ok()?;
            let mut fields = stamp.split_whitespace().map(str::parse::<u64>);
            let (pid, server_start, start, deadline) = (
                fields.next()?.ok()?,
                fields.next()?.ok()?,
                fields.next()?.ok()?,
                fields.next()?.ok()?,
            );
            Some(Record {
                leader,
                server: (u32::try_from(pid).ok()?, server_start),
                start,
                deadline,
                path,
            })
        })
        .collect()
}

pub async fn record_runs(profile: &Path) {
    let dir = profile.join(DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("no run records in {}: {e}", dir.display());
        return;
    }
    let pid = std::process::id();
    let start = started_at(pid).unwrap_or(0);
    let _ = SERVER.set(Server { dir, pid, start });
    let profile = profile.to_path_buf();
    let serving = sweep_blocking(profile.clone()).await;
    if !serving.is_empty() {
        tokio::spawn(watch(profile, serving));
    }
}

// WHY: a stopped server still finishing its runs is alive at this start; its runs are ended only if
// it dies before they do.
async fn watch(profile: PathBuf, mut serving: HashSet<(u32, u64)>) {
    while !serving.is_empty() {
        tokio::time::sleep(WATCH_POLL).await;
        if serving.iter().any(|&(pid, start)| !running(pid, start)) {
            serving = sweep_blocking(profile.clone()).await;
        }
    }
}

async fn sweep_blocking(profile: PathBuf) -> HashSet<(u32, u64)> {
    tokio::task::spawn_blocking(move || sweep(&profile))
        .await
        .unwrap_or_default()
}

fn sweep(profile: &Path) -> HashSet<(u32, u64)> {
    let me = SERVER.get().map(|server| (server.pid, server.start));
    let (serving, orphaned): (Vec<Record>, Vec<Record>) = records(profile)
        .into_iter()
        .filter(|record| Some(record.server) != me)
        .partition(|record| running(record.server.0, record.server.1));
    let left = || members(&orphaned);
    let found = left();
    if !found.is_empty() {
        tracing::warn!(
            "ending {} process(es) a dead server's runs left: {found:?}",
            found.len()
        );
        end(&found, left);
    }
    for record in &orphaned {
        let _ = std::fs::remove_file(&record.path);
    }
    serving.into_iter().map(|record| record.server).collect()
}

pub fn recorded_runs(profile: &Path) -> Vec<(u32, String)> {
    members(&records(profile))
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or(0)
}

fn started_at(pid: u32) -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(sysinfo::Process::start_time)
}

fn running(pid: u32, start: u64) -> bool {
    let pid = sysinfo::Pid::from_u32(pid);
    let Ok(mut system) = sysinfo::System::new() else {
        return true;
    };
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system
        .process(pid)
        .is_some_and(|process| live(process) && process.start_time().abs_diff(start) <= START_SLACK)
}

fn live(process: &sysinfo::Process) -> bool {
    !matches!(
        process.status(),
        sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead
    )
}

// WHY: no pid is reused while a session it named lives, so with the run's leader alive every member
// that started after it is the run's. Once the leader is gone its pid may name a later session, so
// only members started within the run's timeout count, and a record from before a boot names none.
#[cfg(unix)]
fn members(records: &[Record]) -> Vec<(u32, String)> {
    if records.is_empty() {
        return Vec::new();
    }
    let Ok(mut system) = sysinfo::System::new() else {
        return Vec::new();
    };
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
    );
    let booted = sysinfo::System::boot_time().unwrap_or(0);
    let runs: Vec<(sysinfo::Pid, std::ops::RangeInclusive<u64>)> = records
        .iter()
        .filter(|record| record.start + START_SLACK >= booted)
        .filter_map(|record| {
            let sid = sysinfo::Pid::from_u32(record.leader);
            let from = record.start.saturating_sub(START_SLACK);
            match system.process(sid) {
                Some(leader) if leader.start_time().abs_diff(record.start) > START_SLACK => None,
                Some(_) => Some((sid, from..=u64::MAX)),
                None => Some((sid, from..=record.deadline + START_SLACK)),
            }
        })
        .collect();
    let mut found: Vec<(u32, String)> = system
        .processes()
        .values()
        .filter(|process| {
            live(process)
                && !daemon(process)
                && runs.iter().any(|(sid, window)| {
                    process.session_id() == Some(*sid) && window.contains(&process.start_time())
                })
        })
        .map(|process| {
            (
                process.pid().as_u32(),
                process.name().to_string_lossy().into_owned(),
            )
        })
        .collect();
    found.sort_unstable();
    found
}

// windows: a run's job is kill-on-close, so a killed server's runs end with it and none is recorded
#[cfg(not(unix))]
fn members(_records: &[Record]) -> Vec<(u32, String)> {
    Vec::new()
}

// WHY: a git helper daemon (credential-cache, fsmonitor) outlives the run that started it by design.
#[cfg(unix)]
fn daemon(process: &sysinfo::Process) -> bool {
    process.name().to_string_lossy().ends_with("--daemon")
        || process
            .cmd()
            .iter()
            .any(|arg| arg.to_string_lossy().ends_with("--daemon"))
}

// WHY: SIGTERM first, so a `git` removes its `index.lock`. Signalled by pid, not group, since a
// member that leads a group of its own is still in the session; the SIGKILL goes only to members
// read again, so a pid that exited meanwhile is not signalled.
#[cfg(unix)]
fn end(found: &[(u32, String)], left: impl Fn() -> Vec<(u32, String)>) {
    let signal = |members: &[(u32, String)], sig| {
        for (pid, _) in members {
            unsafe { libc::kill(*pid as libc::pid_t, sig) };
        }
    };
    signal(found, libc::SIGTERM);
    let started = std::time::Instant::now();
    let mut remaining = left();
    while !remaining.is_empty() && started.elapsed() < TERM_GRACE {
        std::thread::sleep(Duration::from_millis(50));
        remaining = left();
    }
    signal(&remaining, libc::SIGKILL);
}

#[cfg(not(unix))]
fn end(_found: &[(u32, String)], _left: impl Fn() -> Vec<(u32, String)>) {}
