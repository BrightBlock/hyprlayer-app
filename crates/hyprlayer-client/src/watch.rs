use std::collections::{HashMap, HashSet};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hyprlayer_core::models::{HostStats, WatchDown, WatchLine, WatchServerState, WatchSnapshot};
use hyprlayer_core::watch::{WatchSourceInput, format_stats_display, merge_snapshots};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::hosts::{Host, HostsFile, LOCAL_PROFILE};
use crate::paths::AppPaths;
use crate::ssh::{RemoteScript, Ssh, SshCommand, SshSetup};

const LOCAL_NAME: &str = "This machine";
const HOSTS_POLL_INTERVAL: Duration = Duration::from_secs(2);
const SIGN_IN_POLL_INTERVAL: Duration = Duration::from_secs(2);
const SLEEP_TICK_INTERVAL: Duration = Duration::from_secs(5);
const SLEEP_JUMP_THRESHOLD: Duration = Duration::from_secs(25);
const FIRST_LINE_TIMEOUT: Duration = Duration::from_secs(20);
const UPDATE_NEEDED_RECHECK: Duration = Duration::from_secs(300);
const BACKOFF_BASE_SECS: u64 = 5;
const BACKOFF_MAX_SECS: u64 = 300;
const STDERR_CAP: usize = 16 * 1024;
const MAX_REMOTE_LINE_BYTES: usize = 4 * 1024 * 1024;
const EOF_EXIT_GRACE: Duration = Duration::from_millis(500);
const MISSING_MARKER: &str = "@hl-watch-missing";

#[derive(Clone, Copy, PartialEq, Eq)]
enum StdinEvent {
    Closed,
    Open,
    Retry,
    Eof,
}

#[derive(Debug)]
enum SourceEvent {
    Snapshot {
        id: String,
        snapshot: WatchSnapshot,
        received_at_ms: f64,
    },
    State {
        id: String,
        state: WatchServerState,
    },
    Stats {
        id: String,
        stats: HostStats,
    },
}

#[derive(Debug, Clone)]
struct SourceSlot {
    id: String,
    name: String,
    local: bool,
    state: WatchServerState,
    snapshot: Option<WatchSnapshot>,
    received_at_ms: Option<f64>,
}

impl SourceSlot {
    fn new(id: String, name: String, local: bool) -> Self {
        Self {
            id,
            name,
            local,
            state: WatchServerState::Connecting,
            snapshot: None,
            received_at_ms: None,
        }
    }

    fn as_input(&self) -> WatchSourceInput {
        WatchSourceInput {
            id: self.id.clone(),
            name: self.name.clone(),
            local: self.local,
            state: self.state,
            snapshot: self.snapshot.clone(),
            received_at_ms: self.received_at_ms,
        }
    }
}

struct RemoteWorker {
    host: Host,
    slot: SourceSlot,
    cancel: watch::Sender<bool>,
    task: JoinHandle<()>,
}

#[derive(Clone, PartialEq)]
enum Emitted {
    Down(WatchDown),
    Snapshot(WatchSnapshot),
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

fn spawn_stdin_reader() -> mpsc::UnboundedReceiver<StdinEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    // WHY: a blocked stdout write_all holds the runtime task, so EOF watches on its own OS thread.
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(StdinEvent::Eof);
                    std::thread::sleep(EOF_EXIT_GRACE);
                    std::process::exit(0);
                }
                Ok(_) => match line.trim() {
                    "open" => {
                        let _ = tx.send(StdinEvent::Open);
                    }
                    "closed" => {
                        let _ = tx.send(StdinEvent::Closed);
                    }
                    "retry" => {
                        let _ = tx.send(StdinEvent::Retry);
                    }
                    _ => {}
                },
            }
        }
    });
    rx
}

fn write_line(stdout: &mut io::Stdout, line: &WatchLine) -> io::Result<()> {
    let mut bytes =
        serde_json::to_vec(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    stdout.write_all(&bytes)?;
    stdout.flush()
}

fn is_valid_destination(dest: &str) -> bool {
    !dest.is_empty()
        && dest != LOCAL_PROFILE
        && !dest.starts_with('-')
        && !dest.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn read_hosts_strict(path: &Path) -> Result<Vec<Host>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let parsed: HostsFile = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for host in parsed.hosts {
        let dest = host.destination.trim().to_string();
        if !is_valid_destination(&dest) || !seen.insert(dest.clone()) {
            continue;
        }
        let label = host.label.trim().to_string();
        out.push(Host {
            label: if label.is_empty() {
                dest.clone()
            } else {
                label
            },
            destination: dest,
        });
    }
    Ok(out)
}

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
}

fn file_stamp(path: &Path) -> FileStamp {
    match std::fs::metadata(path) {
        Ok(meta) => FileStamp {
            exists: true,
            len: meta.len(),
            modified: meta.modified().ok(),
        },
        Err(_) => FileStamp {
            exists: false,
            len: 0,
            modified: None,
        },
    }
}

fn remote_watch_script() -> RemoteScript {
    RemoteScript::sh(
        "r=\"$HOME/.hyprlayer/server\"; \
         v=\"$(for d in \"$r\"/*; do \
           [ -x \"$d/hyprlayer-server\" ] || continue; \
           n=\"${d##*/}\"; \
           case \"$n\" in *.tmp) continue ;; esac; \
           printf '%s\\n' \"$n\"; \
         done | awk -F'[.+-]' 'NF { printf \"%09d.%09d.%09d %s\\n\", $1+0, $2+0, $3+0, $0 }' | sort | tail -n 1 | cut -d' ' -f2-)\"; \
         if [ -z \"$v\" ]; then echo '@hl-watch-missing' >&2; exit 127; fi; \
         exec \"$r/$v/hyprlayer-server\" watch --json",
    )
}

fn down_to_server_state(reason: WatchDown) -> WatchServerState {
    match reason {
        WatchDown::NotRunning => WatchServerState::NotRunning,
        WatchDown::TooOld => WatchServerState::UpdateNeeded,
        WatchDown::Refused => WatchServerState::Refused,
        WatchDown::Unknown => WatchServerState::Offline,
    }
}

fn server_state_to_down(state: WatchServerState) -> WatchDown {
    match state {
        WatchServerState::NotRunning => WatchDown::NotRunning,
        WatchServerState::UpdateNeeded => WatchDown::TooOld,
        WatchServerState::Refused => WatchDown::Refused,
        _ => WatchDown::NotRunning,
    }
}

fn classify_remote_exit(
    exit_code: Option<i32>,
    stderr: &str,
    saw_valid_line: bool,
) -> WatchServerState {
    let seen = stderr.trim();
    if exit_code == Some(255) || exit_code.is_none() {
        if seen.contains("Permission denied")
            || seen.contains("Host key verification failed")
            || seen.contains("Too many authentication failures")
            || seen.contains("has changed and you have requested strict checking")
        {
            return WatchServerState::SignIn;
        }
        return WatchServerState::Offline;
    }
    if seen.contains(MISSING_MARKER)
        || exit_code == Some(127)
        || seen.contains("command not found")
        || seen.contains("No such file or directory")
    {
        return WatchServerState::UpdateNeeded;
    }
    if !saw_valid_line && exit_code == Some(2) {
        return WatchServerState::UpdateNeeded;
    }
    WatchServerState::Offline
}

fn jittered_backoff(host: &str, attempt: u32) -> Duration {
    let shift = attempt.min(6);
    let base_secs = BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(BACKOFF_MAX_SECS);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(attempt);
    for byte in host.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    hash ^= nanos;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    let pct = 80 + (hash % 41);
    Duration::from_millis((base_secs * 1000 * pct) / 100)
}

async fn read_capped(mut reader: impl tokio::io::AsyncRead + Unpin, cap: usize) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let take = n.min(cap.saturating_sub(buf.len()));
                if take > 0 {
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

enum CappedLine {
    Line(String),
    Eof,
    TooLong,
    Err,
}

struct CappedLineReader<R> {
    reader: BufReader<R>,
    buf: Vec<u8>,
    cap: usize,
}

impl<R: tokio::io::AsyncRead + Unpin> CappedLineReader<R> {
    fn new(reader: R, cap: usize) -> Self {
        Self {
            reader: BufReader::new(reader),
            buf: Vec::new(),
            cap,
        }
    }

    async fn next_line(&mut self) -> CappedLine {
        loop {
            let available = match self.reader.fill_buf().await {
                Ok(bytes) => bytes,
                Err(_) => return CappedLine::Err,
            };
            if available.is_empty() {
                if self.buf.is_empty() {
                    return CappedLine::Eof;
                }
                let line = std::mem::take(&mut self.buf);
                return CappedLine::Line(String::from_utf8_lossy(&line).into_owned());
            }
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                if self.buf.len() + pos > self.cap {
                    self.buf.clear();
                    return CappedLine::TooLong;
                }
                self.buf.extend_from_slice(&available[..pos]);
                self.reader.consume(pos + 1);
                if self.buf.last() == Some(&b'\r') {
                    self.buf.pop();
                }
                let line = std::mem::take(&mut self.buf);
                return CappedLine::Line(String::from_utf8_lossy(&line).into_owned());
            }
            let take = available.len();
            if self.buf.len() + take > self.cap {
                self.buf.clear();
                return CappedLine::TooLong;
            }
            self.buf.extend_from_slice(available);
            self.reader.consume(take);
        }
    }
}

async fn kill_child(child: &mut tokio::process::Child) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_millis(250), child.wait()).await;
}

async fn run_local_worker(
    data_dir: PathBuf,
    open_rx: watch::Receiver<bool>,
    events_tx: mpsc::Sender<SourceEvent>,
) {
    let (tx, mut rx) = mpsc::channel::<WatchLine>(32);
    let stream_task = tokio::spawn(hyprlayer_server::watch::stream_local(data_dir, open_rx, tx));
    while let Some(line) = rx.recv().await {
        let ev = match line {
            WatchLine::Snapshot(snapshot) => SourceEvent::Snapshot {
                id: LOCAL_PROFILE.to_string(),
                snapshot,
                received_at_ms: now_ms(),
            },
            WatchLine::Stats(stats) | WatchLine::ServerStats { stats, .. } => SourceEvent::Stats {
                id: LOCAL_PROFILE.to_string(),
                stats,
            },
            WatchLine::Down { reason } => SourceEvent::State {
                id: LOCAL_PROFILE.to_string(),
                state: down_to_server_state(reason),
            },
            WatchLine::Unknown => continue,
        };
        if events_tx.send(ev).await.is_err() {
            break;
        }
    }
    stream_task.abort();
}

enum WaitWake {
    RetryNow,
    ResetBackoff,
    Cancelled,
}

async fn wait_sign_in_or_retry(
    ssh: &Ssh,
    host: &Host,
    cancel_rx: &mut watch::Receiver<bool>,
    retry_rx: &mut watch::Receiver<u64>,
) -> bool {
    let sock_path = ssh.control_socket_path(host).await;
    let initial_stamp = sock_path.as_deref().map(file_stamp);
    let mut poll = tokio::time::interval(SIGN_IN_POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    poll.tick().await;
    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return false;
                }
            }
            res = retry_rx.changed() => {
                if res.is_err() {
                    return false;
                }
                return true;
            }
            _ = poll.tick() => {
                if let Some(path) = sock_path.as_deref() {
                    let cur = file_stamp(path);
                    if cur.exists && initial_stamp.as_ref() != Some(&cur) {
                        return true;
                    }
                }
            }
        }
    }
}

async fn wait_update_needed(
    ssh: &Ssh,
    host: &Host,
    cancel_rx: &mut watch::Receiver<bool>,
    retry_rx: &mut watch::Receiver<u64>,
) -> bool {
    let sock_path = ssh.control_socket_path(host).await;
    let initial_stamp = sock_path.as_deref().map(file_stamp);
    let deadline = Instant::now() + UPDATE_NEEDED_RECHECK;
    let mut poll = tokio::time::interval(SIGN_IN_POLL_INTERVAL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    poll.tick().await;
    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return false;
                }
            }
            res = retry_rx.changed() => {
                if res.is_err() {
                    return false;
                }
                return true;
            }
            () = tokio::time::sleep_until(deadline) => return true,
            _ = poll.tick() => {
                if let Some(path) = sock_path.as_deref() {
                    let cur = file_stamp(path);
                    if cur.exists && initial_stamp.as_ref() != Some(&cur) {
                        return true;
                    }
                }
            }
        }
    }
}

async fn wait_backoff(
    delay: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    retry_rx: &mut watch::Receiver<u64>,
    wake_rx: &mut watch::Receiver<u64>,
) -> WaitWake {
    tokio::select! {
        () = tokio::time::sleep(delay) => WaitWake::RetryNow,
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() {
                WaitWake::Cancelled
            } else {
                WaitWake::RetryNow
            }
        }
        res = retry_rx.changed() => {
            if res.is_err() {
                WaitWake::Cancelled
            } else {
                WaitWake::ResetBackoff
            }
        }
        res = wake_rx.changed() => {
            if res.is_err() {
                WaitWake::Cancelled
            } else {
                WaitWake::ResetBackoff
            }
        }
    }
}

async fn run_remote_worker(
    host: Host,
    ssh: Ssh,
    mut open_rx: watch::Receiver<bool>,
    mut retry_rx: watch::Receiver<u64>,
    mut wake_rx: watch::Receiver<u64>,
    mut cancel_rx: watch::Receiver<bool>,
    events_tx: mpsc::Sender<SourceEvent>,
) {
    let script = remote_watch_script();
    let id = host.destination.clone();
    let mut attempt: u32 = 0;

    loop {
        if *cancel_rx.borrow() {
            return;
        }
        let _ = retry_rx.borrow_and_update();
        let _ = wake_rx.borrow_and_update();

        let SshCommand { mut cmd, .. } = tokio::select! {
            cmd = ssh.command(&host, &script) => cmd,
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return;
                }
                continue;
            }
        };

        let spawned = cmd
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(_) => {
                if events_tx
                    .send(SourceEvent::State {
                        id: id.clone(),
                        state: WatchServerState::Offline,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                let delay = jittered_backoff(&id, attempt);
                attempt = attempt.saturating_add(1);
                match wait_backoff(delay, &mut cancel_rx, &mut retry_rx, &mut wake_rx).await {
                    WaitWake::Cancelled => return,
                    WaitWake::ResetBackoff => attempt = 0,
                    WaitWake::RetryNow => {}
                }
                continue;
            }
        };

        let mut child_stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped ssh stdout");
        let stderr = child.stderr.take().expect("piped ssh stderr");
        let stderr_task = tokio::spawn(read_capped(stderr, STDERR_CAP));
        let mut lines = CappedLineReader::new(stdout, MAX_REMOTE_LINE_BYTES);

        let mut panel_open = *open_rx.borrow_and_update();
        if panel_open && let Some(stdin) = child_stdin.as_mut() {
            let _ = stdin.write_all(b"open\n").await;
            let _ = stdin.flush().await;
        }

        let mut saw_valid_line = false;
        let mut timed_out = false;
        let mut line_too_long = false;
        let first_deadline = Instant::now() + FIRST_LINE_TIMEOUT;

        loop {
            let wait_timeout = async {
                if saw_valid_line {
                    std::future::pending::<()>().await;
                } else {
                    tokio::time::sleep_until(first_deadline).await;
                }
            };
            tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        drop(child_stdin.take());
                        kill_child(&mut child).await;
                        stderr_task.abort();
                        return;
                    }
                }
                () = wait_timeout => {
                    timed_out = true;
                    drop(child_stdin.take());
                    kill_child(&mut child).await;
                    break;
                }
                changed = open_rx.changed() => {
                    if changed.is_err() {
                        drop(child_stdin.take());
                        kill_child(&mut child).await;
                        stderr_task.abort();
                        return;
                    }
                    let next_open = *open_rx.borrow_and_update();
                    if next_open != panel_open {
                        panel_open = next_open;
                        if let Some(stdin) = child_stdin.as_mut() {
                            let msg: &[u8] = if panel_open { b"open\n" } else { b"closed\n" };
                            let _ = stdin.write_all(msg).await;
                            let _ = stdin.flush().await;
                        }
                    }
                }
                next = lines.next_line() => match next {
                    CappedLine::Line(raw) => {
                        let Ok(parsed) = serde_json::from_str::<WatchLine>(&raw) else {
                            continue;
                        };
                        saw_valid_line = true;
                        attempt = 0;
                        let ev = match parsed {
                            WatchLine::Snapshot(snapshot) => SourceEvent::Snapshot {
                                id: id.clone(),
                                snapshot,
                                received_at_ms: now_ms(),
                            },
                            WatchLine::Stats(stats) | WatchLine::ServerStats { stats, .. } => {
                                SourceEvent::Stats {
                                    id: id.clone(),
                                    stats,
                                }
                            }
                            WatchLine::Down { reason } => SourceEvent::State {
                                id: id.clone(),
                                state: down_to_server_state(reason),
                            },
                            WatchLine::Unknown => continue,
                        };
                        if events_tx.send(ev).await.is_err() {
                            drop(child_stdin.take());
                            kill_child(&mut child).await;
                            stderr_task.abort();
                            return;
                        }
                    }
                    CappedLine::TooLong => {
                        line_too_long = true;
                        drop(child_stdin.take());
                        kill_child(&mut child).await;
                        break;
                    }
                    CappedLine::Eof | CappedLine::Err => break,
                }
            }
        }

        drop(child_stdin.take());
        let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .ok()
            .and_then(|res| res.ok());
        if status.is_none() {
            kill_child(&mut child).await;
        }
        let stderr_text = tokio::time::timeout(Duration::from_secs(1), stderr_task)
            .await
            .ok()
            .and_then(|res| res.ok())
            .unwrap_or_default();

        if *cancel_rx.borrow() {
            return;
        }

        let next_state = if timed_out || line_too_long {
            WatchServerState::Offline
        } else {
            classify_remote_exit(status.and_then(|s| s.code()), &stderr_text, saw_valid_line)
        };

        if events_tx
            .send(SourceEvent::State {
                id: id.clone(),
                state: next_state,
            })
            .await
            .is_err()
        {
            return;
        }

        match next_state {
            WatchServerState::SignIn => {
                if !wait_sign_in_or_retry(&ssh, &host, &mut cancel_rx, &mut retry_rx).await {
                    return;
                }
                attempt = 0;
            }
            WatchServerState::UpdateNeeded => {
                if !wait_update_needed(&ssh, &host, &mut cancel_rx, &mut retry_rx).await {
                    return;
                }
                attempt = 0;
            }
            _ => {
                let delay = jittered_backoff(&id, attempt);
                attempt = attempt.saturating_add(1);
                match wait_backoff(delay, &mut cancel_rx, &mut retry_rx, &mut wake_rx).await {
                    WaitWake::Cancelled => return,
                    WaitWake::ResetBackoff => attempt = 0,
                    WaitWake::RetryNow => {}
                }
            }
        }
    }
}

fn build_sources(local: &SourceSlot, remotes: &[RemoteWorker]) -> Vec<WatchSourceInput> {
    let mut out = Vec::with_capacity(1 + remotes.len());
    out.push(local.as_input());
    for worker in remotes {
        out.push(worker.slot.as_input());
    }
    out
}

async fn emit_merged(
    out: &mpsc::Sender<WatchLine>,
    local: &SourceSlot,
    remotes: &[RemoteWorker],
    last_emitted: &mut Option<Emitted>,
) -> bool {
    if remotes.is_empty() {
        if local.state == WatchServerState::Connecting {
            return true;
        }
        if local.state != WatchServerState::Connected {
            let reason = server_state_to_down(local.state);
            if *last_emitted != Some(Emitted::Down(reason)) {
                if out.send(WatchLine::Down { reason }).await.is_err() {
                    return false;
                }
                *last_emitted = Some(Emitted::Down(reason));
            }
            return true;
        }
    }

    let sources = build_sources(local, remotes);
    let snapshot = merge_snapshots(&sources, now_ms());
    let unchanged = matches!(
        last_emitted,
        Some(Emitted::Snapshot(prev)) if prev.same_state(&snapshot)
    );
    if !unchanged {
        if out
            .send(WatchLine::Snapshot(snapshot.clone()))
            .await
            .is_err()
        {
            return false;
        }
        *last_emitted = Some(Emitted::Snapshot(snapshot));
    }
    true
}

fn active_server_ids(local: &SourceSlot, remotes: &[RemoteWorker]) -> HashSet<String> {
    let mut seen_machine_ids = HashSet::new();
    let mut live_ids = HashSet::new();
    for slot in std::iter::once(local).chain(remotes.iter().map(|r| &r.slot)) {
        if slot.state != WatchServerState::Connected {
            continue;
        }
        if let Some(sid) = slot.snapshot.as_ref().and_then(|s| s.server_id.as_deref())
            && !seen_machine_ids.insert(sid.to_string())
        {
            continue;
        }
        live_ids.insert(slot.id.clone());
    }
    live_ids
}

struct WorkerContext {
    ssh: Ssh,
    open_rx: watch::Receiver<bool>,
    retry_rx: watch::Receiver<u64>,
    wake_rx: watch::Receiver<u64>,
    events_tx: mpsc::Sender<SourceEvent>,
}

fn reconcile_hosts(
    desired: Vec<Host>,
    remotes: &mut Vec<RemoteWorker>,
    ctx: &WorkerContext,
) -> bool {
    let current_pairs: Vec<(&str, &str)> = remotes
        .iter()
        .map(|w| (w.host.destination.as_str(), w.host.label.as_str()))
        .collect();
    let desired_pairs: Vec<(&str, &str)> = desired
        .iter()
        .map(|h| (h.destination.as_str(), h.label.as_str()))
        .collect();
    if current_pairs == desired_pairs {
        return false;
    }

    let mut existing: HashMap<String, RemoteWorker> = remotes
        .drain(..)
        .map(|w| (w.host.destination.clone(), w))
        .collect();
    let mut next = Vec::with_capacity(desired.len());
    for host in desired {
        if let Some(mut worker) = existing.remove(&host.destination) {
            worker.host.label = host.label.clone();
            worker.slot.name = host.label;
            next.push(worker);
        } else {
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let slot = SourceSlot::new(host.destination.clone(), host.label.clone(), false);
            let task = tokio::spawn(run_remote_worker(
                host.clone(),
                ctx.ssh.clone(),
                ctx.open_rx.clone(),
                ctx.retry_rx.clone(),
                ctx.wake_rx.clone(),
                cancel_rx,
                ctx.events_tx.clone(),
            ));
            next.push(RemoteWorker {
                host,
                slot,
                cancel: cancel_tx,
                task,
            });
        }
    }
    for (_, removed) in existing {
        let _ = removed.cancel.send(true);
    }
    *remotes = next;
    true
}

pub async fn stream_all_with_ssh(
    paths: AppPaths,
    mut ssh_setup: SshSetup,
    open_rx: watch::Receiver<bool>,
    retry_rx: watch::Receiver<u64>,
    out: mpsc::Sender<WatchLine>,
) {
    let (wake_tx, wake_rx) = watch::channel(0u64);
    let (events_tx, mut events_rx) = mpsc::channel::<SourceEvent>(128);

    ssh_setup.askpass = None;
    let worker_ctx = WorkerContext {
        ssh: Ssh::new(ssh_setup).batch(),
        open_rx: open_rx.clone(),
        retry_rx,
        wake_rx,
        events_tx: events_tx.clone(),
    };

    let local_task = tokio::spawn(run_local_worker(
        paths.data.clone(),
        open_rx,
        events_tx.clone(),
    ));

    let hosts_path = paths.config.join("hosts.json");
    let mut last_hosts_stamp = file_stamp(&hosts_path);
    let mut hosts_error_logged = false;
    let mut local = SourceSlot::new(LOCAL_PROFILE.to_string(), LOCAL_NAME.to_string(), true);
    let mut remotes: Vec<RemoteWorker> = Vec::new();
    match read_hosts_strict(&hosts_path) {
        Ok(initial) => {
            reconcile_hosts(initial, &mut remotes, &worker_ctx);
        }
        Err(e) => {
            eprintln!("watch: {e}");
            hosts_error_logged = true;
        }
    }

    let mut last_emitted: Option<Emitted> = None;
    let mut hosts_poll = tokio::time::interval(HOSTS_POLL_INTERVAL);
    hosts_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    hosts_poll.tick().await;

    let mut sleep_poll = tokio::time::interval(SLEEP_TICK_INTERVAL);
    sleep_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    sleep_poll.tick().await;
    let mut last_wall = SystemTime::now();

    loop {
        tokio::select! {
            () = out.closed() => break,
            ev = events_rx.recv() => match ev {
                Some(SourceEvent::Snapshot { id, snapshot, received_at_ms }) => {
                    let updated = if id == LOCAL_PROFILE {
                        local.state = WatchServerState::Connected;
                        local.snapshot = Some(snapshot);
                        local.received_at_ms = Some(received_at_ms);
                        true
                    } else if let Some(worker) = remotes.iter_mut().find(|w| w.slot.id == id) {
                        worker.slot.state = WatchServerState::Connected;
                        worker.slot.snapshot = Some(snapshot);
                        worker.slot.received_at_ms = Some(received_at_ms);
                        true
                    } else {
                        false
                    };
                    if updated
                        && !emit_merged(&out, &local, &remotes, &mut last_emitted).await
                    {
                        break;
                    }
                }
                Some(SourceEvent::State { id, state }) => {
                    let updated = if id == LOCAL_PROFILE {
                        local.state = state;
                        local.snapshot = None;
                        local.received_at_ms = None;
                        true
                    } else if let Some(worker) = remotes.iter_mut().find(|w| w.slot.id == id) {
                        worker.slot.state = state;
                        worker.slot.snapshot = None;
                        worker.slot.received_at_ms = None;
                        true
                    } else {
                        false
                    };
                    if updated
                        && !emit_merged(&out, &local, &remotes, &mut last_emitted).await
                    {
                        break;
                    }
                }
                Some(SourceEvent::Stats { id, stats }) => {
                    if active_server_ids(&local, &remotes).contains(&id) {
                        let display = format_stats_display(&stats);
                        if out
                            .send(WatchLine::ServerStats {
                                server_id: id,
                                stats,
                                display,
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                None => break,
            },
            _ = hosts_poll.tick() => {
                let stamp = file_stamp(&hosts_path);
                if stamp != last_hosts_stamp {
                    last_hosts_stamp = stamp;
                    match read_hosts_strict(&hosts_path) {
                        Ok(desired) => {
                            hosts_error_logged = false;
                            if reconcile_hosts(desired, &mut remotes, &worker_ctx)
                                && !emit_merged(&out, &local, &remotes, &mut last_emitted).await
                            {
                                break;
                            }
                        }
                        Err(e) => {
                            if !hosts_error_logged {
                                eprintln!("watch: {e}");
                                hosts_error_logged = true;
                            }
                        }
                    }
                }
            },
            _ = sleep_poll.tick() => {
                let now = SystemTime::now();
                let jumped = now
                    .duration_since(last_wall)
                    .is_ok_and(|delta| delta > SLEEP_JUMP_THRESHOLD);
                last_wall = now;
                if jumped {
                    let next = wake_tx.borrow().wrapping_add(1);
                    let _ = wake_tx.send(next);
                }
            },
        }
    }

    for worker in &remotes {
        let _ = worker.cancel.send(true);
    }
    drop(worker_ctx);
    drop(events_tx);
    local_task.abort();
    for worker in remotes {
        let _ = tokio::time::timeout(Duration::from_millis(300), worker.task).await;
    }
}

pub async fn run(paths: &AppPaths) -> i32 {
    if std::env::var_os("HYPRLAYER_AGENT_TOKEN").is_some_and(|t| !t.is_empty()) {
        eprintln!("hyprlayer-native: watch is not available inside a hyprlayer agent");
        return 2;
    }

    let mut stdin_rx = spawn_stdin_reader();
    let (open_tx, open_rx) = watch::channel(false);
    let (retry_tx, retry_rx) = watch::channel(0u64);
    let (line_tx, mut line_rx) = mpsc::channel::<WatchLine>(64);
    let ssh_setup = SshSetup::for_app(&paths.data);
    let worker = tokio::spawn(stream_all_with_ssh(
        paths.clone(),
        ssh_setup,
        open_rx,
        retry_rx,
        line_tx,
    ));
    let mut stdout = io::stdout();

    loop {
        tokio::select! {
            ev = stdin_rx.recv() => match ev {
                Some(StdinEvent::Open) => {
                    let _ = open_tx.send(true);
                }
                Some(StdinEvent::Closed) => {
                    let _ = open_tx.send(false);
                }
                Some(StdinEvent::Retry) => {
                    let next = retry_tx.borrow().wrapping_add(1);
                    let _ = retry_tx.send(next);
                }
                Some(StdinEvent::Eof) | None => break,
            },
            line = line_rx.recv() => match line {
                Some(line) => {
                    if write_line(&mut stdout, &line).is_err() {
                        break;
                    }
                }
                None => break,
            },
        }
    }

    drop(line_rx);
    drop(open_tx);
    drop(retry_tx);
    let _ = tokio::time::timeout(Duration::from_millis(400), worker).await;
    0
}
