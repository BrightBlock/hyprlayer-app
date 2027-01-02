//! Reaping a long-lived child that outlived the app.
//!
//! `spawn_supervised` keeps a child tree tied to this process on Windows through a
//! kill-on-close job object, and `kill_on_drop` covers the ordinary quit path
//! everywhere. Neither runs after a `SIGKILL` or a crash, so on unix a server the
//! app spawned is reparented to init and survives. Recording its pid lets the next
//! run finish the job.

use std::path::Path;

use super::Identity;
use crate::agent::Harness;

struct Record {
    pid: u32,
    program: String,
}

/// Note the pid of a child that must not outlive the app. `program` is matched
/// against the live process's command line before anything is signalled, so a
/// reused pid belonging to an unrelated process is left alone.
pub fn record(pid_file: &Path, pid: u32, program: &str) {
    if let Some(parent) = pid_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(pid_file, format!("{pid}\n{program}")) {
        tracing::warn!("could not record orphan pid at {}: {e}", pid_file.display());
    }
}

/// Forget a child that was shut down through the normal path.
pub fn clear(pid_file: &Path) {
    let _ = std::fs::remove_file(pid_file);
}

/// Kill a child recorded by a previous run, if it is still the process we
/// recorded. Returns the pid that was signalled.
pub fn reap(pid_file: &Path) -> Option<u32> {
    reap_with(pid_file, cmdline, kill_group)
}

/// `reap`, with `SIGKILL`: a codex app-server mid-turn ignores `SIGTERM` and keeps its thread.
pub fn reap_now(pid_file: &Path) -> Option<u32> {
    reap_with(pid_file, cmdline, kill_group_now)
}

fn reap_with(
    pid_file: &Path,
    cmdline: impl Fn(u32) -> Option<String>,
    kill: impl Fn(u32),
) -> Option<u32> {
    let record = read_record(pid_file);
    // Drop the record either way: a pid we decline to kill is not worth
    // re-examining on every future launch.
    clear(pid_file);
    let record = record?;
    if record.pid <= 1 {
        return None;
    }
    let live = cmdline(record.pid)?;
    if !live.contains(&record.program) {
        tracing::info!(
            "orphan pid {} is now an unrelated process; not signalling it",
            record.pid
        );
        return None;
    }
    tracing::warn!(
        "reaping orphan process {} ({}) left by a previous run",
        record.pid,
        record.program
    );
    kill(record.pid);
    Some(record.pid)
}

fn read_record(pid_file: &Path) -> Option<Record> {
    let raw = std::fs::read_to_string(pid_file).ok()?;
    let (pid, program) = raw.split_once('\n')?;
    let pid: u32 = pid.trim().parse().ok()?;
    let program = program.trim();
    if program.is_empty() {
        return None;
    }
    Some(Record {
        pid,
        program: program.to_string(),
    })
}

/// The executable a live pid is running, or `None` once it has exited.
pub fn running_program(pid: u32) -> Option<String> {
    let line = cmdline(pid)?;
    let program = line.split_whitespace().next()?;
    Some(
        std::path::Path::new(program)
            .file_name()
            .map_or(program.to_string(), |name| {
                name.to_string_lossy().into_owned()
            }),
    )
}

#[cfg(target_os = "linux")]
pub fn cmdline(pid: u32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    Some(
        raw.split(|b| *b == 0)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

#[cfg(target_os = "macos")]
pub fn cmdline(pid: u32) -> Option<String> {
    // `-ww` is belt and braces, not a fix: BSD ps can wrap to the width of an
    // attached terminal, and the recorded string ends in `--port <n>`, so a
    // truncated line would fail the match. Measured on macOS 26.6.2 it makes no
    // difference here — `output()` always pipes, and a 177-character command
    // line came back whole either way, even under COLUMNS=40.
    let out = std::process::Command::new("/bin/ps")
        .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let cmd = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!cmd.is_empty()).then_some(cmd)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn cmdline(_pid: u32) -> Option<String> {
    None
}

/// `ps` reports whole seconds, so a start read back can trail its record by about one.
const START_SLACK_MS: f64 = 2_000.0;

/// Whether a process that started at `started_ms` can be the one recorded at `recorded_ms`:
/// a reused pid started after the recorded process was gone.
pub fn started_by(started_ms: Option<f64>, recorded_ms: f64) -> bool {
    started_ms.is_some_and(|started| started <= recorded_ms + START_SLACK_MS)
}

/// When a live pid started, in milliseconds since the epoch.
#[cfg(target_os = "linux")]
pub fn started_at_ms(pid: u32) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and parens; field 22, `starttime`, is the 20th after it.
    let ticks: f64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    let boot: f64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (hz > 0).then(|| (boot + ticks / hz as f64) * 1000.0)
}

#[cfg(target_os = "macos")]
pub fn started_at_ms(pid: u32) -> Option<f64> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "etime="])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let elapsed = parse_etime(String::from_utf8_lossy(&out.stdout).trim())?;
    Some(crate::contract::files::now_ms() - elapsed as f64 * 1000.0)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn started_at_ms(_pid: u32) -> Option<f64> {
    None
}

/// Seconds from `ps`'s `[[dd-]hh:]mm:ss`.
#[cfg(target_os = "macos")]
fn parse_etime(etime: &str) -> Option<u64> {
    let (days, clock) = match etime.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, etime),
    };
    let mut secs = 0u64;
    for part in clock.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(days * 86_400 + secs)
}

#[cfg(unix)]
pub fn kill_group(pid: u32) {
    // Matches `SupervisedChild::kill_blocking`: the server is spawned into its own
    // process group, so signalling the group takes its children with it.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGTERM);
    }
}

#[cfg(not(unix))]
pub fn kill_group(_pid: u32) {}

// WHY: a pid with no process, or with our own unreaped child, can't have gone to another program: the
// system keeps it while its group has members, so those left are what `process` started.
#[cfg(unix)]
pub(crate) fn force_kill_group(pid: u32, process: Option<Identity>) {
    let reused = !process.is_some_and(Identity::runs) && alive(pid) && !super::exited_unreaped(pid);
    if !reused {
        kill_group_now(pid);
    }
}

#[cfg(not(unix))]
pub(crate) fn force_kill_group(_pid: u32, _process: Option<Identity>) {}

/// For a child that may ignore `SIGTERM` while it holds state the next run needs.
#[cfg(unix)]
fn kill_group_now(pid: u32) {
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_group_now(_pid: u32) {}

#[cfg(unix)]
pub fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(not(unix))]
pub fn alive(_pid: u32) -> bool {
    false
}

/// Whether a live command line is a harness the session left behind.
pub fn harness_orphan_matches(cmdline: &str, harness: Harness, session_id: &str) -> bool {
    let mut tokens = cmdline.split_whitespace();
    match harness {
        // `--session-id` or `--resume` put it in argv; the program may be a `sh` stub.
        Harness::Claude => tokens.any(|token| token == session_id),
        // The native app-server outlives its wrapper and holds the thread. Its argv names no
        // thread, so only our goals-off flag tells it from another client's app-server.
        Harness::Codex => {
            tokens.any(|token| token.ends_with("codex"))
                && cmdline.contains("app-server")
                && cmdline
                    .split_whitespace()
                    .any(|token| token == crate::codex::driver::GOALS_DISABLED_CONFIG)
        }
        // Its per-profile server is reaped through `OPENCODE_PID_FILE`.
        Harness::Opencode => false,
        Harness::Antigravity => {
            tokens.any(|token| {
                Path::new(token)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.eq_ignore_ascii_case("agy") || name.eq_ignore_ascii_case("agy.exe")
                    })
            }) && cmdline.split_whitespace().any(|token| token == "acp")
        }
    }
}
