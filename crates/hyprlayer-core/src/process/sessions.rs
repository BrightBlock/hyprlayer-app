use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const DIR: &str = ".exec-runs";
const RECORD: &str = "run";
const STAGING: &str = "part";
const WATCH_POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Ends,
    // WHY: a sync a killed server left keeps writing the user's repo, and the next sync waits for it
    // through `hyprlayer-sync.pid` instead, so it gets no record and no sweep ends it.
    Kept,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Identity {
    pid: u32,
    start: u64,
}

struct Server {
    dir: PathBuf,
    boot: String,
    me: Identity,
}

static SERVER: OnceLock<Server> = OnceLock::new();

// WHY: a SIGKILLed server's runs are reparented, and macOS hides the environment of its own
// binaries (`sh`, `git`), so a run is found again through the session its leader leads.
pub(crate) struct RunRecord(Option<PathBuf>);

impl RunRecord {
    pub(crate) fn new(leader: Option<u32>, fate: Fate) -> Self {
        let path = SERVER
            .get()
            .zip(leader)
            .filter(|_| fate == Fate::Ends)
            .and_then(|(server, leader)| {
                let start = sys::started(leader)?;
                let stamp = format!(
                    "{} {} {} {start}",
                    server.boot, server.me.pid, server.me.start
                );
                let path = server.dir.join(format!("{leader}.{RECORD}"));
                // WHY: the name identifies both processes even if a crash leaves the file empty.
                let part = server.dir.join(format!(
                    "{leader}_{start}_{}_{}_{}.{STAGING}",
                    server.boot, server.me.pid, server.me.start
                ));
                let mut file = std::fs::File::create_new(&part)
                    .inspect_err(
                        |error| tracing::warn!(leader, %error, "cannot stage Exec run record"),
                    )
                    .ok()?;
                match file
                    .write_all(stamp.as_bytes())
                    .and_then(|()| std::fs::rename(&part, &path))
                {
                    Ok(()) => Some(path),
                    Err(error) => {
                        tracing::warn!(leader, %error, "Exec run record remains staged");
                        Some(part)
                    }
                }
            });
        Self(path)
    }

    pub(crate) fn release(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(PartialEq, Eq)]
struct Record {
    path: PathBuf,
    boot: String,
    server: Identity,
    leader: Identity,
}

fn pid(text: &str) -> Option<u32> {
    text.parse::<u32>()
        .ok()
        .filter(|&pid| pid > 0 && pid <= i32::MAX as u32)
}

fn parse(path: &Path, stamp: &str) -> Option<Record> {
    let leader = pid(path.file_stem()?.to_str()?)?;
    let mut fields = stamp.split_whitespace();
    let boot = fields.next()?.to_string();
    let server_pid = pid(fields.next()?)?;
    let starts = (
        fields.next()?.parse::<u64>().ok()?,
        fields.next()?.parse::<u64>().ok()?,
    );
    (fields.next().is_none() && starts.0 > 0 && starts.1 > 0).then(|| Record {
        path: path.to_path_buf(),
        boot,
        server: Identity {
            pid: server_pid,
            start: starts.0,
        },
        leader: Identity {
            pid: leader,
            start: starts.1,
        },
    })
}

fn staged(path: &Path) -> Option<Record> {
    let mut fields = path.file_stem()?.to_str()?.split('_');
    let leader = Identity {
        pid: pid(fields.next()?)?,
        start: fields.next()?.parse().ok()?,
    };
    let boot = fields.next()?.to_string();
    let server = Identity {
        pid: pid(fields.next()?)?,
        start: fields.next()?.parse().ok()?,
    };
    (fields.next().is_none() && !boot.is_empty() && server.start > 0 && leader.start > 0).then(
        || Record {
            path: path.to_path_buf(),
            boot,
            server,
            leader,
        },
    )
}

// WHY: `Err` is a record read in full that names no run. One that cannot be read may be a live
// server's, so it is skipped.
fn identify(path: &Path) -> Option<Result<Record, PathBuf>> {
    let stamped = || -> Option<Result<Record, PathBuf>> {
        let stamp = std::fs::read(path).ok()?;
        Some(parse(path, &String::from_utf8_lossy(&stamp)).ok_or_else(|| path.to_path_buf()))
    };
    match path.extension()?.to_str()? {
        RECORD => stamped(),
        // WHY: an older server's staging name has only the leader's pid, so its content must name the rest.
        STAGING => staged(path).or_else(|| stamped()?.ok()).map(Ok),
        _ => None,
    }
}

// WHY: a run a live server started meanwhile may have reused the leader's pid, and so the path.
fn forget(record: &Record) {
    if identify(&record.path).is_some_and(|now| now.as_ref() == Ok(record)) {
        let _ = std::fs::remove_file(&record.path);
    }
}

fn records(profile: &Path) -> (Vec<Record>, Vec<PathBuf>) {
    let (parsed, garbage): (Vec<_>, Vec<_>) = std::fs::read_dir(profile.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| identify(&entry.path()))
        .partition(Result::is_ok);
    (
        parsed.into_iter().flatten().collect(),
        garbage.into_iter().filter_map(Result::err).collect(),
    )
}

pub async fn record_runs(profile: &Path) {
    let dir = profile.join(DIR);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("no run records in {}: {e}", dir.display());
        return;
    }
    let pid = std::process::id();
    let (Some(start), Some(boot)) = (sys::started(pid), sys::boot()) else {
        if cfg!(unix) {
            tracing::warn!("no run records: this server's start time or boot is unreadable");
        }
        return;
    };
    let me = Identity { pid, start };
    let _ = SERVER.set(Server { dir, boot, me });
    let profile = profile.to_path_buf();
    let serving = sweep_blocking(profile.clone()).await;
    if !serving.is_empty() {
        tokio::spawn(watch(profile, serving));
    }
}

// WHY: a stopped server still finishing its runs is alive at this start; its runs are ended only if
// it dies before they do.
async fn watch(profile: PathBuf, mut serving: HashSet<Identity>) {
    while !serving.is_empty() {
        tokio::time::sleep(WATCH_POLL).await;
        let probe = serving.clone();
        let died = tokio::task::spawn_blocking(move || probe.iter().any(|&server| gone(server)))
            .await
            .unwrap_or(false);
        if died {
            serving = sweep_blocking(profile.clone()).await;
        }
    }
}

async fn sweep_blocking(profile: PathBuf) -> HashSet<Identity> {
    tokio::task::spawn_blocking(move || sweep(&profile))
        .await
        .unwrap_or_default()
}

fn sweep(profile: &Path) -> HashSet<Identity> {
    let Some(server) = SERVER.get() else {
        return HashSet::new();
    };
    let (records, garbage) = records(profile);
    for path in garbage {
        let _ = std::fs::remove_file(path);
    }
    let (serving, orphaned): (Vec<Record>, Vec<Record>) = records
        .into_iter()
        .filter(|record| record.server != server.me)
        .partition(|record| record.boot == server.boot && !gone(record.server));
    let (live, settled): (Vec<Record>, Vec<Record>) = orphaned
        .into_iter()
        .partition(|record| record.boot == server.boot && !gone(record.leader));
    let leaders: Vec<Identity> = live
        .iter()
        .map(|record| record.leader)
        .filter(|&leader| sys::is(leader) == Some(true))
        .collect();
    if !leaders.is_empty() {
        end(&leaders);
    }
    settled
        .iter()
        .chain(live.iter().filter(|record| gone(record.leader)))
        .for_each(forget);
    serving.into_iter().map(|record| record.server).collect()
}

pub fn recorded_runs(profile: &Path) -> Vec<(u32, String)> {
    let boot = sys::boot();
    let leaders: Vec<Identity> = records(profile)
        .0
        .into_iter()
        .filter(|record| boot.as_ref() == Some(&record.boot))
        .map(|record| record.leader)
        .filter(|&leader| sys::is(leader) == Some(true))
        .collect();
    sys::members(&leaders)
        .into_iter()
        .map(|(member, name)| (member.pid, name))
        .collect()
}

// WHY: only a positive read counts as gone, since a misread would end a live server's runs.
fn gone(process: Identity) -> bool {
    sys::is(process) == Some(false)
}

// WHY: SIGTERM first, so a `git` removes its `index.lock`. Signalled by pid, not group, since a
// member that leads a group of its own is still in the session. The SIGKILL goes to the members
// first seen and still the same process, so neither a pid reused meanwhile nor a member that
// outlives its ended leader is missed.
fn end(leaders: &[Identity]) {
    let found = sys::members(leaders);
    tracing::warn!(
        "ending {} process(es) a dead server's runs left: {found:?}",
        found.len()
    );
    let seen: Vec<Identity> = found
        .iter()
        .map(|(member, _)| *member)
        .chain(leaders.iter().copied())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    sys::signal(&seen, sys::Signal::Term);
    let started = std::time::Instant::now();
    let remaining = || -> Vec<Identity> {
        seen.iter()
            .copied()
            .filter(|&member| !gone(member))
            .collect()
    };
    while !remaining().is_empty() && started.elapsed() < sys::TERM_GRACE {
        std::thread::sleep(Duration::from_millis(50));
    }
    let same: Vec<Identity> = remaining()
        .into_iter()
        .filter(|&member| sys::is(member) == Some(true))
        .collect();
    sys::signal(&same, sys::Signal::Kill);
}

#[cfg(unix)]
mod sys {
    use super::Identity;
    use std::time::Duration;

    pub(super) const TERM_GRACE: Duration = Duration::from_secs(2);
    const READ_TRIES: usize = 3;
    const READ_RETRY: Duration = Duration::from_millis(20);
    const GIT_DAEMONS: [&str; 2] = ["credential-cache--daemon", "fsmonitor--daemon"];

    pub(super) enum Signal {
        Term,
        Kill,
    }

    enum Seen {
        Gone,
        Zombie,
        // WHY: only macOS fails to look up a pid that still exists.
        #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
        Vanishing,
        Unread,
        Live(u64),
    }

    fn settled(pid: u32) -> Seen {
        std::iter::successors(Some(seen(pid)), |last| {
            matches!(last, Seen::Unread | Seen::Vanishing).then(|| {
                std::thread::sleep(READ_RETRY);
                seen(pid)
            })
        })
        .take(READ_TRIES)
        .last()
        .unwrap_or(Seen::Unread)
    }

    pub(super) fn started(pid: u32) -> Option<u64> {
        match settled(pid) {
            Seen::Live(start) => Some(start),
            Seen::Gone | Seen::Zombie | Seen::Vanishing | Seen::Unread => None,
        }
    }

    // WHY: `Some(false)` only on positive evidence: no such pid, a zombie, or another start.
    pub(super) fn is(process: Identity) -> Option<bool> {
        match settled(process.pid) {
            Seen::Gone | Seen::Zombie => Some(false),
            Seen::Live(start) => Some(start == process.start),
            Seen::Vanishing | Seen::Unread => None,
        }
    }

    fn exists(pid: u32) -> bool {
        // SAFETY: signal 0 sends nothing; it only checks that the pid exists.
        let sent = unsafe { libc::kill(pid as libc::pid_t, 0) };
        sent == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    #[cfg(target_os = "macos")]
    fn seen(pid: u32) -> Seen {
        if !exists(pid) {
            return Seen::Gone;
        }
        // SAFETY: all-zero is a valid `proc_bsdinfo`, a plain C struct.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // WHY: without this argument the lookup of a zombie fails, and a dead server would never read as gone.
        const FIND_ZOMBIES: u64 = 1;
        // SAFETY: `info` is a `proc_bsdinfo` of `size` bytes, which PROC_PIDTBSDINFO fills.
        let read = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                FIND_ZOMBIES,
                std::ptr::addr_of_mut!(info).cast(),
                size,
            )
        };
        let errno = std::io::Error::last_os_error().raw_os_error();
        match (read == size, errno) {
            (true, _) if info.pbi_status == libc::SZOMB => Seen::Zombie,
            (true, _) => Seen::Live(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec),
            (false, Some(libc::ESRCH)) if exists(pid) => Seen::Vanishing,
            (false, Some(libc::ESRCH)) => Seen::Gone,
            (false, _) => Seen::Unread,
        }
    }

    // WHY: field 22 of `stat` is the start in clock ticks since boot: exact, unlike a time derived
    // from it, and a record carries the boot id to match it against.
    #[cfg(not(target_os = "macos"))]
    fn seen(pid: u32) -> Seen {
        if !exists(pid) {
            return Seen::Gone;
        }
        let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Seen::Gone,
            Err(_) => return Seen::Unread,
        };
        let fields: Vec<&str> = stat
            .rsplit_once(')')
            .map(|(_, rest)| rest.split_whitespace().collect())
            .unwrap_or_default();
        match (
            fields.first(),
            fields.get(19).and_then(|start| start.parse().ok()),
        ) {
            (Some(&("Z" | "X" | "x")), _) => Seen::Zombie,
            (Some(_), Some(start)) => Seen::Live(start),
            _ => Seen::Unread,
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn boot() -> Option<String> {
        // SAFETY: all-zero is a valid `timeval`, a plain C struct.
        let mut booted: libc::timeval = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::timeval>();
        // SAFETY: `booted` is a `timeval` of `size` bytes, which kern.boottime fills.
        let read = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                std::ptr::addr_of_mut!(booted).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (read == 0 && booted.tv_sec > 0).then(|| format!("{}.{}", booted.tv_sec, booted.tv_usec))
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn boot() -> Option<String> {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty() && !id.contains(char::is_whitespace))
    }

    // WHY: while a leader lives no other session can take its pid, so every member is the run's.
    // A full scan can miss processes under bursts; one that lacks this process is read again.
    pub(super) fn members(leaders: &[Identity]) -> Vec<(Identity, String)> {
        if leaders.is_empty() {
            return Vec::new();
        }
        let me = sysinfo::Pid::from_u32(std::process::id());
        let Some(system) = (0..READ_TRIES).find_map(|_| {
            let mut system = sysinfo::System::new().ok()?;
            system.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::All,
                true,
                sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
            );
            system.process(me).is_some().then_some(system)
        }) else {
            return Vec::new();
        };
        let sids: Vec<sysinfo::Pid> = leaders
            .iter()
            .filter(|&&leader| is(leader) == Some(true))
            .map(|leader| sysinfo::Pid::from_u32(leader.pid))
            .collect();
        let mut found: Vec<(Identity, String)> = system
            .processes()
            .values()
            .filter(|process| {
                process.session_id().is_some_and(|sid| sids.contains(&sid)) && !git_daemon(process)
            })
            .filter_map(|process| {
                let pid = process.pid().as_u32();
                let start = started(pid)?;
                Some((
                    Identity { pid, start },
                    process.name().to_string_lossy().into_owned(),
                ))
            })
            .collect();
        found.sort_unstable_by_key(|(member, _)| member.pid);
        found
    }

    // WHY: git starts these helpers to outlive the command that needed them.
    fn git_daemon(process: &sysinfo::Process) -> bool {
        let args: Vec<String> = process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let program = args.first().and_then(|arg| {
            std::path::Path::new(arg)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });
        match program.as_deref() {
            Some("git") => args[1..]
                .iter()
                .any(|arg| GIT_DAEMONS.contains(&arg.as_str())),
            Some(program) => program
                .strip_prefix("git-")
                .is_some_and(|sub| GIT_DAEMONS.contains(&sub)),
            None => false,
        }
    }

    pub(super) fn signal(processes: &[Identity], signal: Signal) {
        let sig = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        for process in processes {
            // SAFETY: a plain signal to one pid that was read as this run's member just before.
            unsafe { libc::kill(process.pid as libc::pid_t, sig) };
        }
    }
}

// windows: a run's job is kill-on-close, so a killed server's runs end with it and none is recorded
#[cfg(not(unix))]
mod sys {
    use super::Identity;
    use std::time::Duration;

    pub(super) const TERM_GRACE: Duration = Duration::ZERO;

    pub(super) enum Signal {
        Term,
        Kill,
    }

    pub(super) fn started(_pid: u32) -> Option<u64> {
        None
    }

    pub(super) fn boot() -> Option<String> {
        None
    }

    pub(super) fn is(_process: Identity) -> Option<bool> {
        None
    }

    pub(super) fn members(_leaders: &[Identity]) -> Vec<(Identity, String)> {
        Vec::new()
    }

    pub(super) fn signal(_processes: &[Identity], _signal: Signal) {}
}
