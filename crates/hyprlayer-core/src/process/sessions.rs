use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const DIR: &str = ".exec-runs";
const RECORD: &str = "run";
const STAGING: &str = "part";
const MAX_RECORD_BYTES: u64 = 256;
const WATCH_POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Ends,
    // WHY: a sync a killed server left keeps writing the user's repo, and the next sync waits for it
    // through `hyprlayer-sync.pid` instead, so it gets no record and no sweep ends it.
    Kept,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Identity {
    pid: u32,
    start: u64,
}

impl Identity {
    pub(crate) fn of(pid: u32) -> Option<Self> {
        sys::started(pid).map(|start| Self { pid, start })
    }

    pub(crate) fn runs(self) -> bool {
        sys::is(self) == Some(true)
    }

    pub(crate) fn is_gone(self) -> bool {
        gone(self)
    }

    pub(crate) fn pid(self) -> u32 {
        self.pid
    }
}

struct Server {
    dir: PathBuf,
    boot: String,
    me: Identity,
}

static SERVER: OnceLock<Server> = OnceLock::new();

// WHY: a SIGKILLed server's runs are reparented, and macOS hides the environment of its own
// binaries (`sh`, `git`), so a run is found again through the session its leader leads.
pub(crate) struct RunRecord(Option<Record>);

impl RunRecord {
    pub(crate) fn new(leader: Option<u32>, fate: Fate) -> Self {
        let record = SERVER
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
                let path = match file
                    .write_all(stamp.as_bytes())
                    .and_then(|()| std::fs::rename(&part, &path))
                {
                    Ok(()) => path,
                    Err(error) => {
                        tracing::warn!(leader, %error, "Exec run record remains staged");
                        part
                    }
                };
                Some(Record {
                    path,
                    boot: server.boot.clone(),
                    server: server.me,
                    leader: Identity { pid: leader, start },
                })
            });
        Self(record)
    }

    pub(crate) fn release(&mut self) {
        if let Some(record) = self.0.take() {
            forget(&record);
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

// WHY: `None` skips a non-regular or unreadable file; `Some(None)` marks an oversized regular file
// without reading it whole.
fn read_stamp(path: &Path) -> Option<Option<String>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // WHY: O_NONBLOCK and O_NOFOLLOW stop a FIFO or symlink swapped in after lstat from blocking or redirecting the read.
        opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    if meta.len() > MAX_RECORD_BYTES {
        return Some(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(
        (bytes.len() <= MAX_RECORD_BYTES as usize)
            .then(|| String::from_utf8_lossy(&bytes).into_owned()),
    )
}

// WHY: `Err` is a regular record read in full (or past the size cap) that names no run. Non-regular
// entries and unreadable files are skipped so a FIFO cannot block startup and a live server's file is kept.
fn identify(path: &Path) -> Option<Result<Record, PathBuf>> {
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let stamped = || -> Option<Result<Record, PathBuf>> {
        let parsed = read_stamp(path)?.and_then(|stamp| parse(path, &stamp));
        Some(parsed.ok_or_else(|| path.to_path_buf()))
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

// WHY: a live run that reused the pid during the scan may have replaced the junk file.
fn forget_garbage(path: &Path) {
    if matches!(identify(path), Some(Err(_))) {
        let _ = std::fs::remove_file(path);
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
    garbage.iter().for_each(|path| forget_garbage(path));
    let mut server_gone = HashMap::new();
    let (serving, orphaned): (Vec<Record>, Vec<Record>) = records
        .into_iter()
        .filter(|record| record.server != server.me)
        .partition(|record| {
            record.boot == server.boot
                && !*server_gone
                    .entry(record.server)
                    .or_insert_with(|| gone(record.server))
        });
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
// member that leads a group of its own is still in the session. Each signal verifies identity right
// before sending, one pid at a time, so a pid reused since listing is not signalled.
fn end(leaders: &[Identity]) {
    let found = sys::members(leaders);
    tracing::warn!(
        "ending {} process(es) a dead server's runs left: {found:?}",
        found.len()
    );
    let seen: HashSet<Identity> = found
        .iter()
        .map(|(member, _)| *member)
        .chain(leaders.iter().copied())
        .collect();
    end_each(&seen.into_iter().collect::<Vec<_>>());
}

#[cfg(unix)]
const SESSION_PASSES: usize = 3;

// WHY: the caller holds the leader unreaped, so the session's id is still its own. A member can fork
// while it is being ended, so the session is read again until it is empty.
#[cfg(unix)]
pub(crate) fn end_session(leader: u32) {
    each_pass(leader, end_each);
}

#[cfg(unix)]
pub(crate) fn kill_session(leader: u32) {
    each_pass(leader, |left| {
        left.iter()
            .for_each(|&member| sys::signal(member, sys::Signal::Kill));
    });
}

#[cfg(unix)]
fn each_pass(leader: u32, end: impl Fn(&[Identity])) {
    for _ in 0..SESSION_PASSES {
        let left: Vec<Identity> = sys::in_sessions(|| vec![leader])
            .into_iter()
            .map(|(member, _)| member)
            .collect();
        if left.is_empty() {
            return;
        }
        end(&left);
    }
}

fn end_each(seen: &[Identity]) {
    let signal_each = |signal: sys::Signal| {
        for &member in seen {
            if sys::is(member) == Some(true) {
                sys::signal(member, signal);
            }
        }
    };
    signal_each(sys::Signal::Term);
    let started = std::time::Instant::now();
    while seen.iter().any(|&member| !gone(member)) && started.elapsed() < sys::TERM_GRACE {
        std::thread::sleep(Duration::from_millis(50));
    }
    signal_each(sys::Signal::Kill);
}

#[cfg(unix)]
mod sys {
    use super::Identity;
    use std::time::Duration;

    pub(super) const TERM_GRACE: Duration = Duration::from_secs(2);
    const READ_TRIES: usize = 3;
    const READ_RETRY: Duration = Duration::from_millis(20);
    const GIT_DAEMONS: [&str; 2] = ["credential-cache--daemon", "fsmonitor--daemon"];

    #[derive(Clone, Copy)]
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
            // WHY: proc_pidinfo returns EPERM on root and other users' processes, while sysctl
            // can read them; sysctl waits during execve, so it is used only as the EPERM fallback.
            (false, Some(libc::EPERM)) => seen_sysctl(pid),
            (false, Some(libc::ESRCH)) if exists(pid) => Seen::Vanishing,
            (false, Some(libc::ESRCH)) => Seen::Gone,
            (false, _) => Seen::Unread,
        }
    }

    #[cfg(target_os = "macos")]
    fn seen_sysctl(pid: u32) -> Seen {
        // WHY: KERN_PROC_PID reads another user's process start time and zombie state from XNU's
        // fixed 64-bit kinfo_proc ABI.
        #[repr(C)]
        struct KinfoProc {
            start: libc::timeval,
            _pad0: [u8; 20],
            stat: libc::c_char,
            _pad1: [u8; 3],
            pid: libc::pid_t,
            _rest: [u8; 648 - 44],
        }
        const _: () = {
            assert!(std::mem::size_of::<KinfoProc>() == 648);
            assert!(std::mem::offset_of!(KinfoProc, start) == 0);
            assert!(std::mem::offset_of!(KinfoProc, stat) == 36);
            assert!(std::mem::offset_of!(KinfoProc, pid) == 40);
        };
        let mut mib = [
            libc::CTL_KERN,
            libc::KERN_PROC,
            libc::KERN_PROC_PID,
            pid as libc::c_int,
        ];
        // SAFETY: all-zero is a valid `KinfoProc`, a plain C struct.
        let mut info: KinfoProc = unsafe { std::mem::zeroed() };
        let expected = std::mem::size_of::<KinfoProc>();
        let mut size = expected;
        // SAFETY: `mib` has 4 entries and `info` has `size` writable bytes for KERN_PROC_PID.
        let read = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as libc::c_uint,
                std::ptr::addr_of_mut!(info).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        match (read, size) {
            (0, s) if s == expected && info.pid == pid as libc::pid_t => {
                if u32::try_from(info.stat).ok() == Some(libc::SZOMB) {
                    Seen::Zombie
                } else {
                    match (
                        u64::try_from(info.start.tv_sec),
                        u64::try_from(info.start.tv_usec),
                    ) {
                        (Ok(sec), Ok(usec)) if sec > 0 => sec
                            .checked_mul(1_000_000)
                            .and_then(|us| us.checked_add(usec))
                            .map_or(Seen::Unread, Seen::Live),
                        _ => Seen::Unread,
                    }
                }
            }
            (0, 0) if exists(pid) => Seen::Vanishing,
            (0, 0) => Seen::Gone,
            _ => Seen::Unread,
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
        in_sessions(|| {
            leaders
                .iter()
                .filter(|&&leader| is(leader) == Some(true))
                .map(|leader| leader.pid)
                .collect()
        })
    }

    pub(super) fn in_sessions(once_read: impl FnOnce() -> Vec<u32>) -> Vec<(Identity, String)> {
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
        let sids: Vec<sysinfo::Pid> = once_read()
            .into_iter()
            .map(sysinfo::Pid::from_u32)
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

    pub(super) fn signal(process: Identity, signal: Signal) {
        let sig = match signal {
            Signal::Term => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // SAFETY: a plain signal to one pid that was verified as this run's member just before.
        unsafe { libc::kill(process.pid as libc::pid_t, sig) };
    }
}

// windows: a run's job is kill-on-close, so a killed server's runs end with it and none is recorded
#[cfg(not(unix))]
mod sys {
    use super::Identity;
    use std::time::Duration;

    pub(super) const TERM_GRACE: Duration = Duration::ZERO;

    #[derive(Clone, Copy)]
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

    pub(super) fn signal(_process: Identity, _signal: Signal) {}
}
