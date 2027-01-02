pub mod engines;
pub mod frames;
pub mod screen;
pub mod text;

use std::borrow::Borrow;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use hyprlayer_models::TerminalTheme;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::watch;

use screen::Screen;

#[cfg(unix)]
use crate::process::{Identity, orphan::force_kill_group};

const RING_CAP_BYTES: usize = 256 * 1024;
const FLUSH_BYTES: usize = 64 * 1024;
/// VS Code's `TerminalDataBufferer` interval: a sustained burst of line-sized writes flushes
/// once per interval, not once per write, so each reader wakes and frames that much less.
const FLUSH_INTERVAL: Duration = Duration::from_millis(5);
/// Flushes less than an interval apart that still go out at once: an echo, and a repaint the
/// pty splits across reads. A timed wait here would cost a timer tick on Windows (~15.6 ms).
const FLUSH_BURST: u32 = 4;
// At most one flush mark per KiB, so the marks stay under 2 KiB however small the flushes.
const MARK_BYTES: u64 = 1024;

/// Chunks the pty reader may run ahead of the coalescer. Each is at most 8 KiB, so
/// the reader can hold ~128 KiB in flight — near VS Code's 100,000-char high
/// watermark. Blocking the reader stops it draining the pty, and the kernel's own
/// buffer then backpressures the shell: the effect of VS Code's
/// `ptyProcess.pause()` without needing an ack protocol, because both ends are
/// threads in one process. Unbounded, a `cat` of a large file outruns the
/// coalescer and the queue grows without limit.
const READ_QUEUE_CHUNKS: usize = 16;
/// How long an exited child's output may take to reach EOF before the exit is signalled anyway.
const EXIT_DRAIN: Duration = Duration::from_millis(500);
#[cfg(unix)]
const HANGUP_GRACE: Duration = Duration::from_millis(100);
const IDLE_COMPRESS: Duration = Duration::from_millis(250);

pub use hyprlayer_models::terminal::TerminalEvent;

/// A terminal's output as its readers take it: raw bytes at their absolute offset, then the exit.
/// A viewer's reader also gets each size the output that follows was written for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalChunk {
    Output { offset: u64, bytes: Vec<u8> },
    Resized { cols: u16, rows: u16 },
    Exited { code: Option<i32> },
}

/// `(rows, cols)`, as `PtySize` orders them.
type Size = (u16, u16);

/// The one copy of a pty's output: a byte-capped ring every subscriber reads
/// through its own cursor, so scrollback replay and the live stream are the
/// same bytes.
struct OutputRing {
    inner: StdMutex<RingInner>,
    /// Absolute offset already fed to `screen`; updated by the one coalescer thread after `feed`.
    fed: AtomicU64,
    tail_tx: watch::Sender<u64>,
    screen: Arc<Screen>,
}

struct RingInner {
    bytes: VecDeque<u8>,
    // Absolute offset of bytes[0]. Moves only on trim.
    head: u64,
    // Where a *new* attach starts replaying. Raised by clear_scrollback, which
    // must not move head — an attached reader's cursor may still be below it.
    snapshot_floor: u64,
    // End offsets of retained flushes, ascending, at most one per MARK_BYTES. A trim
    // drops back to one, so head always lands on a flush end — a char boundary.
    flush_ends: VecDeque<u64>,
    // The size from each offset on, ascending; the first is the size at head.
    sizes: VecDeque<(u64, Size)>,
    exited: Option<Option<i32>>,
}

impl OutputRing {
    fn new(size: Size, screen: Arc<Screen>) -> Self {
        let (tail_tx, _) = watch::channel(0);
        Self {
            inner: StdMutex::new(RingInner {
                bytes: VecDeque::with_capacity(RING_CAP_BYTES),
                head: 0,
                snapshot_floor: 0,
                flush_ends: VecDeque::new(),
                sizes: VecDeque::from([(0, size)]),
                exited: None,
            }),
            fed: AtomicU64::new(0),
            tail_tx,
            screen,
        }
    }

    fn push(&self, flush: &[u8]) {
        if flush.is_empty() {
            return;
        }
        let tail = {
            let mut inner = self.inner.lock().unwrap();
            inner.make_room(flush.len());
            inner.bytes.extend(flush.iter().copied());
            let tail = inner.tail();
            if inner
                .flush_ends
                .back()
                .is_none_or(|&end| tail - end >= MARK_BYTES)
            {
                inner.flush_ends.push_back(tail);
            }
            tail
        };
        // Outside the lock, before `fed` and the wakeup: one thread pushes, so order holds and
        // `advance` never moves a reader's cursor past bytes `screen` hasn't seen yet.
        self.screen.feed(flush);
        self.fed.store(tail, Ordering::Release);
        self.tail_tx.send_replace(tail);
    }

    fn size(&self) -> Size {
        self.inner.lock().unwrap().size()
    }

    /// Marks where output starts being for `size`; `false` when it already is.
    fn set_size(&self, size: Size) -> bool {
        let tail = {
            let mut inner = self.inner.lock().unwrap();
            if inner.size() == size {
                return false;
            }
            let tail = inner.tail();
            // A resize with no output since the last one replaces it.
            if inner.sizes.len() > 1 && inner.sizes.back().is_some_and(|&(at, _)| at == tail) {
                inner.sizes.pop_back();
            }
            if inner.size() != size {
                inner.sizes.push_back((tail, size));
            }
            // Under the ring lock: a quiet pty's screen takes the size before any output does.
            self.screen.resize(size);
            tail
        };
        self.tail_tx.send_replace(tail);
        true
    }

    fn exit(&self, code: Option<i32>) {
        let tail = {
            let mut inner = self.inner.lock().unwrap();
            inner.exited = Some(code);
            inner.tail()
        };
        self.tail_tx.send_replace(tail);
    }

    // `next_event` without copying: `true` when output has reached `screen` past `cursor`, `false` once exited.
    fn advance(&self, cursor: &mut u64) -> Option<bool> {
        let inner = self.inner.lock().unwrap();
        let fed = self.fed.load(Ordering::Acquire);
        *cursor = (*cursor).max(inner.head);
        if *cursor < fed {
            *cursor = fed;
            return Some(true);
        }
        if *cursor == inner.tail() {
            inner.exited.map(|_| false)
        } else {
            None
        }
    }

    // One lock for cursor and wakeup, so nothing lands between snapshot and stream.
    // `from` resumes when the ring still holds it; otherwise the replay starts at the floor.
    fn attach(&self, from: Option<u64>) -> (u64, bool, watch::Receiver<u64>) {
        let inner = self.inner.lock().unwrap();
        let resumed = from.filter(|&offset| (inner.head..=inner.tail()).contains(&offset));
        (
            resumed.unwrap_or_else(|| inner.replay_start()),
            resumed.is_some(),
            self.tail_tx.subscribe(),
        )
    }

    fn scrollback_bytes(&self) -> Vec<u8> {
        let inner = self.inner.lock().unwrap();
        let from = (inner.replay_start() - inner.head) as usize;
        inner.bytes.range(from..).copied().collect()
    }

    fn tail_bytes(&self, max: usize) -> Vec<u8> {
        let inner = self.inner.lock().unwrap();
        let from = inner.bytes.len().saturating_sub(max);
        inner.bytes.range(from..).copied().collect()
    }

    fn clear_scrollback(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.snapshot_floor = inner.tail();
    }

    // A cursor below head has lagged; it resumes at head, and the chunk's offset shows the gap.
    // A chunk cut short ends on a char boundary, since a resume can start at its end.
    // With `shown`, a size change comes before the output written for it, which it bounds.
    fn next_chunk(
        &self,
        cursor: &mut u64,
        max: usize,
        shown: Option<&mut Option<Size>>,
    ) -> Option<TerminalChunk> {
        let inner = self.inner.lock().unwrap();
        *cursor = (*cursor).max(inner.head);
        let mut until = inner.tail();
        if let Some(shown) = shown {
            let (size, changes_at) = inner.size_at(*cursor);
            if *shown != Some(size) {
                *shown = Some(size);
                return Some(TerminalChunk::Resized {
                    cols: size.1,
                    rows: size.0,
                });
            }
            until = changes_at.unwrap_or(until);
        }
        if *cursor == inner.tail() {
            return inner.exited.map(|code| TerminalChunk::Exited { code });
        }
        let offset = *cursor;
        let from = (offset - inner.head) as usize;
        let end = ((until - inner.head) as usize).min(from.saturating_add(max));
        let mut bytes: Vec<u8> = inner.bytes.range(from..end).copied().collect();
        let torn = torn_utf8_tail(&bytes);
        if end < inner.bytes.len() && torn < bytes.len() {
            bytes.truncate(bytes.len() - torn);
        }
        *cursor = offset + bytes.len() as u64;
        Some(TerminalChunk::Output { offset, bytes })
    }
}

impl RingInner {
    fn tail(&self) -> u64 {
        self.head + self.bytes.len() as u64
    }

    fn replay_start(&self) -> u64 {
        self.snapshot_floor.max(self.head)
    }

    fn size(&self) -> Size {
        self.sizes.back().expect("a ring always has a size").1
    }

    // The size output at `offset` was written for, and where the next size starts.
    fn size_at(&self, offset: u64) -> (Size, Option<u64>) {
        let next = self.sizes.partition_point(|&(at, _)| at <= offset);
        (
            self.sizes[next.saturating_sub(1)].1,
            self.sizes.get(next).map(|&(at, _)| at),
        )
    }

    fn make_room(&mut self, incoming: usize) {
        let mut new_head = self.head;
        while (self.tail() - new_head) as usize + incoming > RING_CAP_BYTES {
            match self.flush_ends.pop_front() {
                Some(end) => new_head = end,
                None => break,
            }
        }
        if new_head > self.head {
            self.bytes.drain(0..(new_head - self.head) as usize);
            self.head = new_head;
            self.snapshot_floor = self.snapshot_floor.max(new_head);
            while self.sizes.len() > 1 && self.sizes[1].0 <= new_head {
                self.sizes.pop_front();
            }
        }
    }
}

/// A client watching a pty. One that `follows` renders at the pty's size; an older one
/// renders at its own fit, so each fit it sends takes the size. One that `takes` the size
/// gets it only by asking; an older one also gets it by typing or focusing. One that renders
/// `frames` leaves the program's queries to the screen; any other answers them itself.
#[derive(Debug, Clone)]
pub struct Viewer {
    pub id: u64,
    pub client: Option<String>,
    pub follows: bool,
    pub takes: bool,
    pub frames: bool,
    pub theme: Option<TerminalTheme>,
}

struct Seat {
    viewer: Viewer,
    readers: usize,
    fit: Option<Size>,
}

/// A pty's viewers, the size's owner first, then the rest by how recently they reported a fit:
/// the pty takes the owner's fit, and when the owner leaves the next one owns it.
#[derive(Default)]
struct Viewers(Vec<Seat>);

impl Viewers {
    fn find(&self, id: u64) -> Option<usize> {
        self.0.iter().position(|seat| seat.viewer.id == id)
    }

    fn join(&mut self, viewer: Viewer) {
        match self.find(viewer.id) {
            Some(i) => self.0[i].readers += 1,
            None => self.0.push(Seat {
                viewer,
                readers: 1,
                fit: None,
            }),
        }
    }

    fn leave(&mut self, id: u64) {
        if let Some(i) = self.find(id) {
            self.0[i].readers -= 1;
            if self.0[i].readers == 0 {
                self.0.remove(i);
            }
        }
    }

    /// `false` for a viewer with no reader here.
    fn fit(&mut self, id: u64, size: Size) -> bool {
        let Some(i) = self.find(id) else {
            return false;
        };
        self.0[i].fit = Some(size);
        if !self.0[i].viewer.follows || self.0[0].fit.is_none() {
            self.take(id);
        } else if i > 1 {
            let seat = self.0.remove(i);
            self.0.insert(1, seat);
        }
        true
    }

    /// Typing or focusing, which moves the size only for a viewer that can't ask for it.
    fn claim(&mut self, id: u64) {
        if self.find(id).is_some_and(|i| !self.0[i].viewer.takes) {
            self.take(id);
        }
    }

    fn take(&mut self, id: u64) {
        if let Some(i) = self.find(id) {
            let seat = self.0.remove(i);
            self.0.insert(0, seat);
        }
    }

    fn owner(&self) -> Option<u64> {
        Some(self.0.first()?.viewer.id)
    }

    fn wanted(&self) -> Option<Size> {
        self.0.first()?.fit
    }

    fn set_theme(&mut self, id: u64, theme: TerminalTheme) {
        if let Some(i) = self.find(id) {
            self.0[i].viewer.theme = Some(theme);
        }
    }

    fn screen_answers(&self) -> bool {
        self.0.iter().all(|seat| seat.viewer.frames)
    }

    fn owner_theme(&self) -> Option<TerminalTheme> {
        self.0.first()?.viewer.theme
    }
}

/// Keeps the pty at the size its viewers settle on, marked in the output where it changes.
struct Sizing {
    master: Arc<StdMutex<Option<Box<dyn MasterPty + Send>>>>,
    ring: Arc<OutputRing>,
    viewers: StdMutex<Viewers>,
}

impl Sizing {
    fn update(&self, change: impl FnOnce(&mut Viewers)) {
        let mut viewers = self.viewers.lock().unwrap_or_else(PoisonError::into_inner);
        let owner = viewers.owner();
        change(&mut viewers);
        self.settle(&viewers);
        if viewers.owner() != owner {
            // A new owner at the same size changes no output, so its readers are woken to tell their clients.
            self.ring.tail_tx.send_modify(|_| {});
        }
    }

    fn settle(&self, viewers: &Viewers) {
        if let Some(size) = viewers.wanted() {
            self.set(size);
        }
        self.ring
            .screen
            .follow(viewers.screen_answers(), viewers.owner_theme());
    }

    // Marked before the resize: output read after it may already answer the SIGWINCH.
    fn set(&self, (rows, cols): Size) {
        if !self.ring.set_size((rows, cols)) {
            return;
        }
        if let Some(master) = self.master.lock().unwrap().as_ref() {
            let size = PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            };
            if let Err(e) = master.resize(size) {
                tracing::debug!("pty resize to {cols}x{rows} failed: {e}");
            }
        }
    }

    fn fit(&self, viewer: Option<u64>, size: Size) {
        self.update(|viewers| {
            let seated = viewer.is_some_and(|id| viewers.fit(id, size));
            if !seated && viewers.0.is_empty() {
                // No viewer to weigh it against, as for an in-process caller: the fit stands.
                self.set(size);
            }
        });
    }
}

struct ReaderSeat {
    id: u64,
    follows: bool,
    shown: Option<Size>,
}

/// One subscriber's cursor into a session's output ring.
pub struct RingReader {
    sizing: Arc<Sizing>,
    tail_rx: watch::Receiver<u64>,
    cursor: u64,
    done: bool,
    seat: Option<ReaderSeat>,
    lease: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl Drop for RingReader {
    fn drop(&mut self) {
        if let Some(seat) = &self.seat {
            self.sizing.update(|viewers| viewers.leave(seat.id));
        }
    }
}

impl RingReader {
    fn attach(sizing: Arc<Sizing>, from: Option<u64>) -> (Self, bool) {
        let (cursor, resumed, tail_rx) = sizing.ring.attach(from);
        let reader = Self {
            sizing,
            tail_rx,
            cursor,
            done: false,
            seat: None,
            lease: None,
        };
        (reader, resumed)
    }

    pub fn with_lease(mut self, lease: Arc<dyn std::any::Any + Send + Sync>) -> Self {
        self.lease = Some(lease);
        self
    }

    /// `viewer`'s reader: it counts toward the pty's size until dropped, and a viewer that
    /// follows also gets each size in line with the output.
    pub fn view(mut self, viewer: Viewer) -> Self {
        if self.seat.is_none() {
            self.seat = Some(ReaderSeat {
                id: viewer.id,
                follows: viewer.follows,
                shown: None,
            });
            self.sizing.update(|viewers| viewers.join(viewer));
        }
        self
    }

    /// Everything past the cursor as one `Output`; `Exited` once the ring is
    /// drained and the child is gone; `None` after that. Cancel-safe.
    pub async fn recv(&mut self) -> Option<TerminalChunk> {
        self.recv_at_most(usize::MAX).await
    }

    /// `recv`, with at most `max` bytes in an `Output`.
    pub async fn recv_at_most(&mut self, max: usize) -> Option<TerminalChunk> {
        while !self.done {
            let shown = self
                .seat
                .as_mut()
                .filter(|seat| seat.follows)
                .map(|seat| &mut seat.shown);
            if let Some(chunk) = self.sizing.ring.next_chunk(&mut self.cursor, max, shown) {
                self.done = matches!(chunk, TerminalChunk::Exited { .. });
                return Some(chunk);
            }
            if self.tail_rx.changed().await.is_err() {
                break;
            }
        }
        None
    }

    /// Waits for output without copying it; `false` once the child is gone.
    /// A fresh reader's first wake is the retained scrollback.
    pub async fn skip(&mut self) -> bool {
        while !self.done {
            match self.sizing.ring.advance(&mut self.cursor) {
                Some(true) => return true,
                Some(false) => self.done = true,
                None => {
                    if self.tail_rx.changed().await.is_err() {
                        break;
                    }
                }
            }
        }
        false
    }

    pub fn screen(&self) -> Arc<Screen> {
        self.sizing.ring.screen.clone()
    }

    /// Waits for output, a size or the exit; `false` once nothing more can come.
    pub async fn changed(&mut self) -> bool {
        self.tail_rx.changed().await.is_ok()
    }

    /// The child's exit code, once all of its output is on the screen.
    pub fn exited(&self) -> Option<Option<i32>> {
        self.sizing.ring.inner.lock().unwrap().exited
    }

    pub fn owns_size(&self) -> bool {
        let viewers = self
            .sizing
            .viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let owner = viewers.owner();
        self.seat
            .as_ref()
            .is_some_and(|seat| owner == Some(seat.id))
    }
}

pub struct SpawnTerminal {
    pub shell: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub env: Vec<(String, String)>,
    pub workstream_id: String,
}

type PtyWriter = Arc<StdMutex<Box<dyn Write + Send>>>;

pub struct PtySession {
    killer: StdMutex<Box<dyn ChildKiller + Send + Sync>>,
    writer: PtyWriter,
    sizing: Arc<Sizing>,
    #[cfg(unix)]
    pid: Option<u32>,
    #[cfg(windows)]
    job: Option<crate::process::job::JobObject>,
    killed: Arc<AtomicBool>,
    pub workstream_id: String,
}

fn should_forward_env(key: &str, value: &str) -> bool {
    !(key == "TERM" && (value.is_empty() || value == "dumb"))
}

impl PtySession {
    pub fn spawn(cfg: SpawnTerminal) -> std::io::Result<Arc<Self>> {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: cfg.rows,
                cols: cfg.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(to_io)?;

        let mut cmd = CommandBuilder::new(&cfg.shell);
        for arg in &cfg.args {
            cmd.arg(arg);
        }
        cmd.cwd(&cfg.cwd);
        cmd.env("TERM", "xterm-256color");
        for (key, value) in crate::process::appimage::child_env_overrides() {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            }
        }
        for (k, v) in cfg.env.iter().filter(|(k, v)| should_forward_env(k, v)) {
            cmd.env(k, v);
        }
        let mut child = pair.slave.spawn_command(cmd).map_err(to_io)?;
        drop(pair.slave);
        let killer = child.clone_killer();
        #[cfg(unix)]
        let pid = child.process_id();
        #[cfg(windows)]
        let job = adopt_into_job(&*child);

        let reader = pair.master.try_clone_reader().map_err(to_io)?;
        let writer: PtyWriter = Arc::new(StdMutex::new(pair.master.take_writer().map_err(to_io)?));
        let (replies, answered) = std::sync::mpsc::channel();
        let size = (cfg.rows, cfg.cols);
        let screen = Screen::new(size, screen::spawn_theme(&cfg.env), replies).map_err(to_io)?;
        let ring = Arc::new(OutputRing::new(size, Arc::new(screen)));
        let master = Arc::new(StdMutex::new(Some(pair.master)));

        let reply_writer = writer.clone();
        // Its own thread: a child that doesn't read its input must not stop its output being read.
        std::thread::spawn(move || {
            for reply in answered {
                let mut w = reply_writer.lock().unwrap_or_else(PoisonError::into_inner);
                if w.write_all(&reply).and_then(|()| w.flush()).is_err() {
                    break;
                }
            }
        });

        let killed = Arc::new(AtomicBool::new(false));
        let session = Arc::new(Self {
            killer: StdMutex::new(killer),
            writer,
            sizing: Arc::new(Sizing {
                master: master.clone(),
                ring: ring.clone(),
                viewers: StdMutex::default(),
            }),
            #[cfg(unix)]
            pid,
            #[cfg(windows)]
            job,
            killed: killed.clone(),
            workstream_id: cfg.workstream_id,
        });

        let (drained_tx, drained_rx) = std::sync::mpsc::channel::<()>();

        let (chunk_tx, chunk_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(READ_QUEUE_CHUNKS);

        let mut reader = reader;
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) if chunk_tx.send(buf[..n].to_vec()).is_err() => break,
                    Ok(_) => {}
                }
            }
        });

        let exit_ring = ring.clone();
        std::thread::spawn(move || {
            let mut pending: Vec<u8> = Vec::with_capacity(FLUSH_BYTES);
            let mut last_flush: Option<Instant> = None;
            let mut streak = 0;
            loop {
                let first = match chunk_rx.recv_timeout(IDLE_COMPRESS) {
                    Ok(chunk) => chunk,
                    Err(RecvTimeoutError::Timeout) => {
                        ring.screen.compress();
                        match chunk_rx.recv() {
                            Ok(chunk) => chunk,
                            Err(_) => break,
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                pending.extend_from_slice(&first);
                let mut disconnected = false;
                let quick = last_flush.is_some_and(|at| at.elapsed() < FLUSH_INTERVAL);
                streak = if quick { streak + 1 } else { 0 };
                // Held here rather than in the ring, so a fast child is backpressured, not trimmed.
                let hold_until = last_flush
                    .filter(|_| streak >= FLUSH_BURST)
                    .map(|at| at + FLUSH_INTERVAL);
                while pending.len() < FLUSH_BYTES {
                    match next_chunk_until(&chunk_rx, hold_until) {
                        Ok(c) => pending.extend_from_slice(&c),
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                // A torn trailing codepoint waits for its continuation, so every
                // flush end — and so every replay start — is a char boundary.
                let whole = pending.len() - torn_utf8_tail(&pending);
                ring.push(&pending[..whole]);
                pending.drain(..whole);
                last_flush = Some(Instant::now());
                if disconnected {
                    break;
                }
            }
            ring.push(&pending);
            let _ = drained_tx.send(());
        });

        std::thread::spawn(move || {
            let code = child.wait().ok().map(|s| s.exit_code() as i32);
            // Dropped outside the lock and on its own thread: a hung ClosePseudoConsole would hold up `resize`.
            let close_master = || {
                let closing = master.lock().ok().and_then(|mut guard| guard.take());
                std::thread::spawn(move || drop(closing));
            };
            if cfg!(windows) {
                // ConPTY's reader sees EOF only once conhost closes its output, which a hung one never does.
                close_master();
                let _ = drained_rx.recv_timeout(EXIT_DRAIN);
            } else if killed.load(Ordering::SeqCst) {
                // A job that ignored the hangup still holds the slave, so the reader may never see EOF.
                let _ = drained_rx.recv_timeout(EXIT_DRAIN);
                close_master();
            } else {
                // A Unix reader reaches EOF once every holder of the slave is gone, background jobs included.
                let _ = drained_rx.recv();
                close_master();
            }
            exit_ring.exit(code);
        });

        Ok(session)
    }

    /// A reader positioned at the replay floor: its first `recv()` is the
    /// retained scrollback, and it streams from there.
    pub fn subscribe(&self) -> RingReader {
        RingReader::attach(self.sizing.clone(), None).0
    }

    /// A reader from `offset` and `true` while the ring still holds it; otherwise `subscribe`'s and `false`.
    pub fn resume(&self, offset: u64) -> (RingReader, bool) {
        RingReader::attach(self.sizing.clone(), Some(offset))
    }

    pub fn scrollback_bytes(&self) -> Vec<u8> {
        self.sizing.ring.scrollback_bytes()
    }

    /// The newest `max` output bytes; may start mid-character.
    pub fn tail_bytes(&self, max: usize) -> Vec<u8> {
        self.sizing.ring.tail_bytes(max)
    }

    pub fn clear_scrollback(&self) {
        self.sizing.ring.clear_scrollback();
    }

    pub fn screen(&self) -> Arc<Screen> {
        self.sizing.ring.screen.clone()
    }

    pub fn write_input(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut w = self.writer.lock().unwrap();
        w.write_all(bytes)?;
        w.flush()
    }

    /// `(rows, cols)`.
    pub fn size(&self) -> (u16, u16) {
        self.sizing.ring.size()
    }

    /// `viewer`'s fit, which sizes the pty once that viewer is the most recently active.
    pub fn fit(&self, viewer: Option<u64>, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 {
            self.sizing.fit(viewer, (rows, cols));
        }
    }

    /// `viewer` typed or focused, so the pty takes its fit if it is a viewer that can't ask.
    pub fn claim(&self, viewer: u64) {
        self.sizing.update(|viewers| viewers.claim(viewer));
    }

    pub fn driver(&self) -> Option<String> {
        let viewers = (self.sizing.viewers.lock()).unwrap_or_else(PoisonError::into_inner);
        viewers.0.first()?.viewer.client.clone()
    }

    pub fn take_size(&self, viewer: u64) {
        self.sizing.update(|viewers| viewers.take(viewer));
    }

    pub fn set_theme(&self, viewer: u64, theme: TerminalTheme) {
        self.sizing
            .update(|viewers| viewers.set_theme(viewer, theme));
    }

    pub fn kill(&self) {
        Self::kill_all(&[self]);
    }

    pub fn kill_all<S: Borrow<PtySession>>(sessions: &[S]) {
        let sessions = || sessions.iter().map(Borrow::borrow);
        sessions().for_each(|s: &PtySession| s.killed.store(true, Ordering::SeqCst));
        // WHY: an interactive shell runs each background job in its own group and forwards a hangup
        // to them, but a SIGKILLed shell forwards nothing. Every group is hung up before the one
        // grace, which paid per shell kept a stop with many open past a restart's wait.
        #[cfg(unix)]
        {
            let groups: Vec<_> = sessions()
                .filter_map(|s| s.pid)
                .map(|pid| unsafe { libc::getpgid(pid as libc::pid_t) })
                .filter(|pgid| *pgid > 0)
                .map(|pgid| (pgid, Identity::of(pgid as u32)))
                .collect();
            if !groups.is_empty() {
                groups.iter().for_each(|&(pgid, _)| unsafe {
                    libc::killpg(pgid, libc::SIGHUP);
                });
                std::thread::sleep(HANGUP_GRACE);
                groups
                    .iter()
                    .for_each(|&(pgid, leader)| force_kill_group(pgid as u32, leader));
            }
        }
        sessions().for_each(|s: &PtySession| {
            #[cfg(windows)]
            if let Some(job) = &s.job {
                job.terminate();
            }
            let _ = s.killer.lock().unwrap().kill();
        });
    }

    pub fn exited(&self) -> Option<Option<i32>> {
        self.sizing.ring.inner.lock().unwrap().exited
    }

    pub fn has_foreground_command(&self) -> bool {
        if self.exited().is_some() {
            return false;
        }
        #[cfg(unix)]
        {
            let Some(pid) = self.pid else {
                return false;
            };
            let raw_pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
            let shell_pgid = if raw_pgid > 0 {
                raw_pgid
            } else {
                pid as libc::pid_t
            };
            let master = self
                .sizing
                .master
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            master
                .as_ref()
                .and_then(|m| m.process_group_leader())
                .is_some_and(|fg| fg > 0 && fg != shell_pgid)
        }
        #[cfg(windows)]
        {
            self.job
                .as_ref()
                .and_then(|job| job.active_processes())
                .is_some_and(|active| active > 1)
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }

    /// Whether every process the terminal started has exited, so none holds its cwd open.
    pub fn released(&self) -> bool {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            return job.is_empty();
        }
        self.sizing.ring.inner.lock().unwrap().exited.is_some()
    }

    /// Returns once the child has exited and its output is on the screen.
    pub async fn wait_exited(&self) {
        let ring = &self.sizing.ring;
        let mut tail = ring.tail_tx.subscribe();
        while ring.inner.lock().unwrap().exited.is_none() {
            if tail.changed().await.is_err() {
                return;
            }
        }
    }
}

#[cfg(windows)]
fn adopt_into_job(
    child: &(dyn portable_pty::Child + Send + Sync),
) -> Option<crate::process::job::JobObject> {
    let job = crate::process::job::JobObject::kill_on_close_allowing_breakaway().and_then(|job| {
        let process = child
            .as_raw_handle()
            .ok_or_else(|| std::io::Error::other("no process handle"))?;
        job.adopt_raw(process as _).map(|()| job)
    });
    job.inspect_err(|e| {
        tracing::warn!("terminal outside a job, so a kill ends only its shell: {e}")
    })
    .ok()
}

/// A queued chunk, waiting only while a burst is held: an echo never sits in a timed wait.
fn next_chunk_until(
    chunks: &Receiver<Vec<u8>>,
    hold_until: Option<Instant>,
) -> Result<Vec<u8>, RecvTimeoutError> {
    match hold_until.map(|at| at.saturating_duration_since(Instant::now())) {
        Some(wait) if !wait.is_zero() => chunks.recv_timeout(wait),
        _ => chunks.try_recv().map_err(|e| match e {
            TryRecvError::Empty => RecvTimeoutError::Timeout,
            TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
        }),
    }
}

fn to_io(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

// Trailing bytes of a multi-byte codepoint whose continuation has not arrived.
fn torn_utf8_tail(bytes: &[u8]) -> usize {
    (1..=bytes.len().min(3))
        .find(|&k| {
            matches!(
                std::str::from_utf8(&bytes[bytes.len() - k..]),
                Err(e) if e.error_len().is_none()
            )
        })
        .unwrap_or(0)
}
