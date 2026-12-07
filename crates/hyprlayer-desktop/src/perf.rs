//! The perf harness's probe (`scripts/perf`), behind the `perf-probe` feature. It adds drive ops
//! the harness's driver calls: `perf-stats` (counters, no draw), `perf-frames` (a per-frame
//! driver and its frame times) and `perf-type` (bytes to the active terminal, timed to the frame
//! that shows a marker). The driver owns the scenario; this file owns what only the process can see.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    point, px, size, AnyWindowHandle, App, Entity, Modifiers, PlatformInput, ScrollDelta, Window,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::desktop::Desktop;
use crate::features::terminal;

static RENDERS: AtomicU64 = AtomicU64::new(0);
static FIRST_INTERACTIVE_NS: AtomicU64 = AtomicU64::new(0);
static FIRST_ARMED: AtomicU64 = AtomicU64::new(0);
static FRAMES_ACKED: AtomicU64 = AtomicU64::new(0);
static BYTES_ACKED: AtomicU64 = AtomicU64::new(0);
static WAIT: Mutex<Option<Wait>> = Mutex::new(None);

/// Main-thread time inside one terminal output event, by part, in ns; `perf-stats` reports them.
pub static NS_DECODE: AtomicU64 = AtomicU64::new(0);
pub static NS_WRITE: AtomicU64 = AtomicU64::new(0);
pub static NS_STATE: AtomicU64 = AtomicU64::new(0);
pub static NS_ACK: AtomicU64 = AtomicU64::new(0);
pub static EVENTS: AtomicU64 = AtomicU64::new(0);
/// Socket task to UI thread, summed over output events; one terminal streams during a measured run.
static NS_HOP: AtomicU64 = AtomicU64::new(0);
static ARRIVED: Mutex<VecDeque<Instant>> = Mutex::new(VecDeque::new());

pub fn arrived() {
    if let Ok(mut queue) = ARRIVED.lock() {
        queue.push_back(Instant::now());
    }
}

pub fn handled() {
    if let Some(at) = ARRIVED.lock().ok().and_then(|mut q| q.pop_front()) {
        NS_HOP.fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
    }
}

pub fn timed<T>(slot: &AtomicU64, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = work();
    slot.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    out
}

struct Wait {
    id: u64,
    needle: String,
    tail: String,
    started_ns: u64,
    done: Option<oneshot::Sender<Value>>,
}

pub enum Reply {
    Now(Value),
    Later(oneshot::Receiver<Value>),
}

fn wall_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// Called from `Desktop::render`: counts the draw, and marks the frame after the sidebar first
/// shows the projects.
pub fn rendered(window: &Window, projects_shown: bool) {
    RENDERS.fetch_add(1, Relaxed);
    if projects_shown && FIRST_ARMED.swap(1, Relaxed) == 0 {
        window.on_next_frame(|_, _| FIRST_INTERACTIVE_NS.store(wall_ns(), Relaxed));
    }
}

/// Called from the terminal view once a frame's bytes are in its screen.
pub fn terminal_frame(bytes: &[u8]) {
    FRAMES_ACKED.fetch_add(1, Relaxed);
    BYTES_ACKED.fetch_add(bytes.len() as u64, Relaxed);
    let Ok(mut guard) = WAIT.lock() else { return };
    let Some(wait) = guard.as_mut() else { return };
    wait.tail.push_str(&String::from_utf8_lossy(bytes));
    if wait.tail.contains(&wait.needle) {
        let at = wall_ns();
        if let Some(done) = wait.done.take() {
            let _ = done.send(json!({
                "ok": true,
                "wallMs": (at - wait.started_ns) as f64 / 1e6,
            }));
        }
        *guard = None;
    } else if wait.tail.len() > 256 {
        let keep = wait.tail.len() - 128;
        let cut = (keep..wait.tail.len())
            .find(|i| wait.tail.is_char_boundary(*i))
            .unwrap_or(wait.tail.len());
        wait.tail.drain(..cut);
    }
}

pub fn op(
    op: &str,
    request: &Value,
    window: AnyWindowHandle,
    desktop: &Entity<Desktop>,
    cx: &mut App,
) -> Reply {
    match op {
        "perf-stats" => Reply::Now(json!({
            "ok": true,
            "renders": RENDERS.load(Relaxed),
            "firstInteractiveNs": FIRST_INTERACTIVE_NS.load(Relaxed),
            "t0Ns": std::env::var("HYPRLAYER_PERF_T0_NS").ok().and_then(|v| v.parse::<u64>().ok()),
            "framesAcked": FRAMES_ACKED.load(Relaxed),
            "bytesAcked": BYTES_ACKED.load(Relaxed),
            "ns": {
                "decode": NS_DECODE.load(Relaxed),
                "write": NS_WRITE.load(Relaxed),
                "state": NS_STATE.load(Relaxed),
                "ack": NS_ACK.load(Relaxed),
                "events": EVENTS.load(Relaxed),
                "hop": NS_HOP.load(Relaxed),
            },
        })),
        "perf-type" => type_and_wait(request, desktop, cx),
        "perf-rpc" => rpc_latency(request, desktop, cx),
        "perf-frames" => frames(request, window, desktop, cx),
        // Stops every text cursor blinking, to tell its redraws from other idle ones.
        "perf-steady-cursor" => {
            gpui_component::Theme::update(cx, |theme| {
                theme.cursor_blink = gpui_component::input::CursorBlink::steady();
            });
            Reply::Now(json!({ "ok": true }))
        }
        other => Reply::Now(json!({ "ok": false, "error": format!("unknown perf op {other:?}") })),
    }
}

fn number(request: &Value, key: &str, fallback: f64) -> f64 {
    request.get(key).and_then(Value::as_f64).unwrap_or(fallback)
}

/// Back-to-back round trips on the socket runtime, so the UI thread is not in the figure.
fn rpc_latency(request: &Value, desktop: &Entity<Desktop>, cx: &mut App) -> Reply {
    let services = desktop.read(cx).perf_services();
    let Some(client) = services.connection.read(cx).client() else {
        return Reply::Now(json!({ "ok": false, "error": "not connected" }));
    };
    let samples = number(request, "samples", 200.0) as usize;
    let project = request
        .get("projectPath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let (tx, rx) = oneshot::channel();
    services.io.handle().spawn(async move {
        let mut agents = Vec::with_capacity(samples);
        let mut workstreams = Vec::with_capacity(samples);
        for _ in 0..samples {
            let started = Instant::now();
            let listed = client.list_pty_agents(None).await.is_ok();
            agents.push((listed, started.elapsed()));
            let started = Instant::now();
            let listed = client
                .list_workstreams(project.clone(), false)
                .await
                .is_ok();
            workstreams.push((listed, started.elapsed()));
        }
        let _ = tx.send(json!({
            "ok": true,
            "listPtyAgents": spread(&agents),
            "listWorkstreams": spread(&workstreams),
        }));
    });
    Reply::Later(rx)
}

fn spread(samples: &[(bool, Duration)]) -> Value {
    let mut ms: Vec<f64> = samples.iter().map(|(_, d)| d.as_secs_f64() * 1e3).collect();
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| {
        let index = ((ms.len() as f64 * q) as usize).min(ms.len().saturating_sub(1));
        ms.get(index).copied().unwrap_or(0.0)
    };
    json!({
        "samples": ms.len(),
        "errors": samples.iter().filter(|(ok, _)| !ok).count(),
        "p50Ms": at(0.5),
        "p95Ms": at(0.95),
        "p99Ms": at(0.99),
        "maxMs": at(1.0),
    })
}

fn type_and_wait(request: &Value, desktop: &Entity<Desktop>, cx: &mut App) -> Reply {
    let text = request
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let needle = request
        .get("needle")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let timeout = Duration::from_millis(number(request, "timeoutMs", 180_000.0) as u64);
    let Some(view) = terminal::active(desktop.read(cx).navigation.read(cx)) else {
        return Reply::Now(json!({ "ok": false, "error": "no terminal tab is open" }));
    };
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Relaxed);
    let (tx, rx) = oneshot::channel();
    if let Ok(mut guard) = WAIT.lock() {
        *guard = Some(Wait {
            id,
            needle: needle.clone(),
            tail: String::new(),
            started_ns: wall_ns(),
            done: Some(tx),
        });
    }
    view.update(cx, |v, cx| v.type_text(text, cx));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(timeout).await;
        if let Ok(mut guard) = WAIT.lock() {
            if guard.as_ref().is_some_and(|w| w.id == id) {
                if let Some(done) = guard.take().and_then(|mut w| w.done.take()) {
                    let _ = done.send(json!({ "ok": false, "error": format!("no frame showed {needle:?} within {timeout:?}") }));
                }
            }
        }
    })
    .detach();
    Reply::Later(rx)
}

struct Run {
    started: Option<Instant>,
    last: Instant,
    deltas: Vec<f64>,
    secs: f64,
    mode: String,
    px_per_sec: f64,
    min_w: f64,
    max_w: f64,
    height: f64,
    dir: f64,
    travel: f64,
    last_y: Option<f32>,
    scroll: Option<gpui::ScrollHandle>,
    done: Option<oneshot::Sender<Value>>,
}

fn frames(
    request: &Value,
    window: AnyWindowHandle,
    desktop: &Entity<Desktop>,
    cx: &mut App,
) -> Reply {
    let scroll = desktop
        .read(cx)
        .session_tab(cx)
        .and_then(|tab| tab.read(cx).transcript(cx))
        .map(|t| t.read(cx).perf_scroll());
    let mode = request
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if mode == "scroll" && scroll.is_none() {
        return Reply::Now(json!({ "ok": false, "error": "no transcript is shown" }));
    }
    let (tx, rx) = oneshot::channel();
    let run = Rc::new(RefCell::new(Run {
        started: None,
        last: Instant::now(),
        deltas: Vec::new(),
        secs: number(request, "secs", 10.0),
        mode: mode.to_string(),
        px_per_sec: number(request, "pxPerSec", 1500.0),
        min_w: number(request, "minWidth", 1100.0),
        max_w: number(request, "maxWidth", 1500.0),
        height: number(request, "height", 900.0),
        dir: 1.0,
        travel: 0.0,
        last_y: None,
        scroll,
        done: Some(tx),
    }));
    let started = window.update(cx, |_, window, _| {
        let run = run.clone();
        window.on_next_frame(move |window, cx| tick(run, window, cx));
    });
    if started.is_err() {
        return Reply::Now(json!({ "ok": false, "error": "no window" }));
    }
    Reply::Later(rx)
}

fn tick(run: Rc<RefCell<Run>>, window: &mut Window, cx: &mut App) {
    let now = Instant::now();
    let finished = {
        let mut r = run.borrow_mut();
        let dt = now.duration_since(r.last).as_secs_f64() * 1000.0;
        let start = *r.started.get_or_insert(now);
        if r.last != start && now != start {
            r.deltas.push(dt);
        }
        r.last = now;
        let elapsed = now.duration_since(start).as_secs_f64();
        match r.mode.as_str() {
            "scroll" => scroll_step(&mut r, dt, window, cx),
            "resize" => {
                let w =
                    r.min_w + (r.max_w - r.min_w) * (1.0 + (elapsed * 1000.0 / 700.0).sin()) / 2.0;
                window.resize(size(px(w.round() as f32), px(r.height as f32)));
            }
            _ => {}
        }
        elapsed >= r.secs
    };
    if !finished {
        window.on_next_frame(move |window, cx| tick(run, window, cx));
        return;
    }
    let mut r = run.borrow_mut();
    let mut sorted = r.deltas.clone();
    sorted.sort_by(f64::total_cmp);
    let q = |p: f64| {
        sorted
            .get(((sorted.len() as f64 * p) as usize).min(sorted.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0.0)
    };
    let over = sorted.iter().filter(|d| **d > 33.4).count() as f64;
    let n = sorted.len().max(1) as f64;
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let reply = json!({
        "ok": true,
        "frames": sorted.len(),
        "p50": round(q(0.5)),
        "p95": round(q(0.95)),
        "p99": round(q(0.99)),
        "max": round(sorted.last().copied().unwrap_or(0.0)),
        "over33Pct": round(over / n * 100.0),
        "over6p5Pct": round(sorted.iter().filter(|d| **d > 6.5).count() as f64 / n * 100.0),
        "scrollTravelPx": r.travel.round(),
        "window": { "w": f32::from(window.bounds().size.width), "h": f32::from(window.bounds().size.height) },
    });
    if let Some(done) = r.done.take() {
        let _ = done.send(reply);
    }
}

/// One wheel event of `px_per_sec * dt` through the window's own input path, bouncing at either end.
fn scroll_step(r: &mut Run, dt: f64, window: &mut Window, cx: &mut App) {
    let Some(handle) = r.scroll.clone() else {
        return;
    };
    let y = f32::from(handle.offset().y);
    let max = f32::from(handle.max_offset().y);
    if let Some(last) = r.last_y {
        r.travel += f64::from((y - last).abs());
    }
    r.last_y = Some(y);
    if y >= -1.0 {
        r.dir = -1.0;
    } else if y <= -max + 1.0 {
        r.dir = 1.0;
    }
    let delta = (r.dir * r.px_per_sec * dt / 1000.0) as f32;
    let bounds = window.bounds();
    window.dispatch_event(
        PlatformInput::Scroll(gpui::ScrollEvent {
            position: point(bounds.size.width / 2.0, bounds.size.height / 2.0),
            delta: ScrollDelta::Pixels(point(px(0.0), px(delta))),
            modifiers: Modifiers::default(),
            ..Default::default()
        }),
        cx,
    );
}
