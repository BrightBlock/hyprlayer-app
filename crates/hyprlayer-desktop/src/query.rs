//! One generic cached read. Its fetch runs on the io thread; a reconnect, an `EventsMissed`, or
//! a runtime event whose topic it lists (`events::topics_for`) re-reads it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, Context, Entity, Subscription, Task};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_proto::WireError;
use tokio::task::AbortHandle;

use crate::connection::{Connection, Focused, Notice};
use crate::error::UiError;
use crate::events::{topics_for, Topic};
use crate::io::Io;

pub type Fetched<T> = Pin<Box<dyn Future<Output = Result<T, UiError>> + Send>>;
pub type Fetch<K, T> = Arc<dyn Fn(Arc<RpcClient>, K) -> Fetched<T> + Send + Sync>;
pub type Scope = Box<dyn Fn(&RuntimeEvent) -> bool>;
/// Applies an event to the held value; true when it changed it.
pub type Patch<T> = fn(&mut T, &RuntimeEvent) -> bool;

pub fn fetch<K, T, Fut>(
    call: impl Fn(Arc<RpcClient>, K) -> Fut + Send + Sync + 'static,
) -> Fetch<K, T>
where
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    Arc::new(move |client, key| {
        let read = call(client, key);
        Box::pin(async move { read.await.map_err(UiError::from) })
    })
}

/// How long an answer a sign-in outside the app can change stays good: a signed-in one for 5
/// minutes, as the account may switch, and a signed-out one only long enough not to spawn the
/// CLI on every focus.
pub fn sign_in_stale(signed_in: bool) -> Duration {
    Duration::from_secs(if signed_in { 300 } else { 10 })
}

/// A read the server answered with an error is tried again after 1, 2, 4 and 8 s, then waits
/// for a reconnect, a gap, an event or a refresh.
const RETRIES: u32 = 4;

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1 << failures.min(RETRIES - 1))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    Fresh,
    /// Wanted; waits for a live client.
    Stale,
    /// `again`: invalidated while in flight, so it reads once more when this one lands.
    InFlight {
        again: bool,
    },
}

pub struct Query<K, T> {
    key: K,
    topics: &'static [Topic],
    scope: Option<Scope>,
    patch: Option<Patch<T>>,
    fetch: Fetch<K, T>,
    connection: Entity<Connection>,
    io: Io,
    /// With the connection generation it was read on.
    value: Option<(u64, T)>,
    /// Which of `fetches` read `value`.
    value_read: u64,
    read_at: Option<Instant>,
    error: Option<UiError>,
    read: Read,
    active: bool,
    fetches: u64,
    /// Failed reads in a row since the last good one or reconnect.
    failures: u32,
    in_flight: Option<AbortHandle>,
    _retry: Option<Task<()>>,
    _notices: Subscription,
    _focus: Option<Subscription>,
}

impl<K, T> Drop for Query<K, T> {
    fn drop(&mut self) {
        if let Some(handle) = self.in_flight.take() {
            handle.abort();
        }
    }
}

impl<K: Clone + Send + 'static, T: Send + 'static> Query<K, T> {
    pub fn new(
        key: K,
        topics: &'static [Topic],
        fetch: Fetch<K, T>,
        connection: Entity<Connection>,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let notices = cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
            let wanted = match notice {
                Notice::Connected => {
                    this.failures = 0;
                    true
                }
                Notice::EventsMissed => true,
                Notice::Runtime(event) => {
                    this.apply_patch(event, cx);
                    topics_for(event).iter().any(|t| this.topics.contains(t))
                        && this.scope.as_ref().is_none_or(|matches| matches(event))
                }
                Notice::Lost => false,
            };
            if wanted {
                this.invalidate(cx);
            }
        });
        let mut this = Self {
            key,
            topics,
            scope: None,
            patch: None,
            fetch,
            connection,
            io,
            value: None,
            value_read: 0,
            read_at: None,
            error: None,
            read: Read::Stale,
            active: true,
            fetches: 0,
            failures: 0,
            in_flight: None,
            _retry: None,
            _notices: notices,
            _focus: None,
        };
        this.start(cx);
        this
    }

    /// Restricts `Notice::Runtime` invalidations to events matching `scope`; reconnects and gaps
    /// still invalidate unconditionally.
    pub fn with_scope(mut self, scope: impl Fn(&RuntimeEvent) -> bool + 'static) -> Self {
        self.scope = Some(Box::new(scope));
        self
    }

    /// Folds events that carry their own change into the held value, with no re-read.
    pub fn set_patch(&mut self, patch: Patch<T>) {
        self.patch = Some(patch);
    }

    fn apply_patch(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        let changed = match (self.patch, self.value.as_mut()) {
            (Some(patch), Some((_, value))) => patch(value, event),
            _ => false,
        };
        if changed {
            // A read that started before this event would land without it.
            if let Read::InFlight { again } = &mut self.read {
                *again = true;
            }
            cx.notify();
        }
    }

    /// Pauses or resumes background refetches for off-screen views; invalidations received while
    /// inactive are coalesced and run once `set_active(true, cx)` is called.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.start(cx);
        }
    }

    /// The value, only if it was read on the live connection: a lost link's lists are not current.
    pub fn current(&self, cx: &App) -> Option<&T> {
        let live = self.connection.read(cx).live_generation()?;
        self.value
            .as_ref()
            .filter(|(read_on, _)| *read_on == live)
            .map(|(_, value)| value)
    }

    /// The last value read, on any connection: what a page keeps showing while the link is down.
    pub fn last(&self) -> Option<&T> {
        self.value.as_ref().map(|(_, value)| value)
    }

    pub fn error(&self) -> Option<&UiError> {
        self.error.as_ref()
    }

    /// No read is wanted or in flight.
    pub fn settled(&self) -> bool {
        self.read == Read::Fresh
    }

    /// Reads started, so a check can tell a re-read from a value that merely survived.
    pub fn fetches(&self) -> u64 {
        self.fetches
    }

    /// The `fetches` count when the read that gave the value started.
    pub fn value_read(&self) -> u64 {
        self.value_read
    }

    /// `setQueryData`: a mutation's answer stands in until the next read; dropped while offline.
    pub fn set(&mut self, value: T, cx: &mut Context<Self>) {
        if let Some(generation) = self.connection.read(cx).live_generation() {
            self.value = Some((generation, value));
            self.value_read = self.fetches;
            self.error = None;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn seed(&mut self, value: T, cx: &mut Context<Self>) {
        self.value = Some((0, value));
        self.read = Read::Fresh;
        self.error = None;
        cx.notify();
    }

    pub fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.read = match self.read {
            Read::InFlight { .. } => Read::InFlight { again: true },
            Read::Fresh | Read::Stale => Read::Stale,
        };
        self.start(cx);
    }

    /// react-query's refetch on window focus: once the window is back, a value older than
    /// `stale` says it stays good is read again.
    pub fn reread_on_focus(&mut self, stale: fn(&T) -> Duration, cx: &mut Context<Self>) {
        self._focus = Some(
            cx.subscribe(&self.connection, move |this, _, _: &Focused, cx| {
                let good_for = this.last().map_or(Duration::ZERO, stale);
                this.refresh(good_for, cx);
            }),
        );
    }

    /// react-query's refetch on mount: a settled read older than `stale`, or one that failed.
    pub fn refresh(&mut self, stale: Duration, cx: &mut Context<Self>) {
        let old = self.read_at.is_none_or(|at| at.elapsed() > stale);
        if self.read == Read::Fresh && (old || self.error.is_some()) {
            self.invalidate(cx);
        }
    }

    fn retry_later(&mut self, cx: &mut Context<Self>) {
        if self.failures >= RETRIES {
            return;
        }
        let delay = retry_delay(self.failures);
        self.failures += 1;
        self._retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.read == Read::Fresh && this.error.is_some() {
                    this.invalidate(cx);
                }
            });
        }));
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if !self.active || self.read != Read::Stale {
            return;
        }
        let connection = self.connection.read(cx);
        let (Some(client), Some(generation)) = (connection.client(), connection.live_generation())
        else {
            return;
        };
        self.read = Read::InFlight { again: false };
        self.fetches += 1;
        let read = self.fetches;
        let (landed, abort) = self
            .io
            .spawn_abortable((self.fetch)(client, self.key.clone()));
        self.in_flight = Some(abort);
        cx.spawn(async move |this, cx| {
            let result = landed.await;
            let _ = this.update(cx, |this, cx| {
                this.in_flight = None;
                let again = matches!(this.read, Read::InFlight { again: true });
                this.read = if again { Read::Stale } else { Read::Fresh };
                match result {
                    Ok(Ok(value)) => {
                        this.value = Some((generation, value));
                        this.value_read = read;
                        this.read_at = Some(Instant::now());
                        this.error = None;
                        this.failures = 0;
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error);
                        if !again {
                            this.retry_later(cx);
                        }
                    }
                    Err(_) => this.read = Read::Stale,
                }
                cx.notify();
                this.start(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use gpui::{AppContext as _, TestAppContext};
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::ScriptKind;
    use hyprlayer_models::RunPhase;
    use hyprlayer_proto::frame::Frame;
    use hyprlayer_proto::{Features, Outcome, PROTOCOL_VERSION};
    use hyprlayer_server::rpc::{AnnouncedClient, Request, Response};
    use hyprlayer_server::socket::Listener;
    use hyprlayer_server::transport::{parse_control, Control, FrameReader, FrameWriter};
    use hyprlayer_ui::theme::Mode;

    use super::*;
    use crate::appearance::{self, ThemeMode};
    use crate::config::Config;
    use crate::events;

    pub(crate) fn connected_test_env(
        cx: &mut TestAppContext,
        io: &Io,
    ) -> (std::path::PathBuf, Entity<Connection>) {
        let dir =
            std::env::temp_dir().join(format!("hyprlayer-query-test-{}", uuid::Uuid::new_v4()));
        let server_dir = dir.join("server");
        std::fs::create_dir_all(&server_dir).unwrap();
        let server_dir_bg = server_dir.clone();
        io.handle().spawn(async move {
            let mut listener = Listener::bind(&server_dir_bg).expect("bind mock socket");
            let Ok(stream) = listener.accept().await else {
                return;
            };
            let (rd, wr) = tokio::io::split(stream);
            let mut reader = FrameReader::new(rd);
            let mut writer = FrameWriter::new(wr);
            let _ = reader.next_control().await;
            let _ = writer
                .write_control(&Control::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    build: Some("test".into()),
                    version: Some(hyprlayer_client::server_version::SERVER_VERSION.into()),
                    features: Features::ALL.names(),
                    stream_window: None,
                })
                .await;
            while let Ok(Some(Frame::Control(line))) = reader.next_frame().await {
                if let Ok(Control::Request { id, body }) = parse_control(&line) {
                    let outcome = match body {
                        Request::WorktreeRoot {} => {
                            Outcome::Ok(Response::WorktreeRoot("/tmp".into()))
                        }
                        Request::SetEnvOverlay { .. } => Outcome::Ok(Response::SetEnvOverlay(())),
                        Request::TerminalTheme { .. } => Outcome::Ok(Response::TerminalTheme(())),
                        Request::AnnounceClient { .. } => {
                            Outcome::Ok(Response::AnnounceClient(AnnouncedClient {
                                features: vec![],
                            }))
                        }
                        _ => Outcome::Err(WireError::protocol("unused")),
                    };
                    let _ = writer
                        .write_control(&Control::Response { id, outcome })
                        .await;
                }
            }
        });
        std::thread::sleep(Duration::from_millis(30));

        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = Config::new(
            "ai.brightblock.hyprlayer.unit".into(),
            paths,
            Some(Target::LocalProfile(server_dir)),
        )
        .expect("prepare test profile");
        let terminal = appearance::look(ThemeMode::Dark, Mode::Dark, None).terminal;
        let conn = cx.new(|cx| Connection::new(config, io.clone(), terminal, cx));
        conn.update(cx, |c, cx| c.connect(cx));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            cx.run_until_parked();
            if conn.read_with(cx, |c, _| c.live_generation().is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(conn.read_with(cx, |c, _| c.live_generation().is_some()));
        (dir, conn)
    }

    #[test]
    fn scope_filters_runtime_events_to_matching_workstream_and_script() {
        let io = Io::start();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let (dir, conn) = connected_test_env(&mut cx, &io);

        let calls_a = Arc::new(AtomicUsize::new(0));
        let calls_b = Arc::new(AtomicUsize::new(0));
        let ca = calls_a.clone();
        let cb = calls_b.clone();
        let fetch_a: Fetch<(), usize> = Arc::new(move |_, ()| {
            let n = ca.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move { Ok(n) })
        });
        let fetch_b: Fetch<(), usize> = Arc::new(move |_, ()| {
            let n = cb.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move { Ok(n) })
        });

        let qa = cx.new(|cx| {
            Query::new((), &[Topic::Scripts], fetch_a, conn.clone(), io.clone(), cx)
                .with_scope(events::for_script("ws-a", ScriptKind::Run))
        });
        let qb = cx.new(|cx| {
            Query::new((), &[Topic::Scripts], fetch_b, conn.clone(), io.clone(), cx)
                .with_scope(events::for_script("ws-b", ScriptKind::Run))
        });

        let wait_settled = |cx: &mut TestAppContext| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                cx.run_until_parked();
                if qa.read_with(cx, |q, _| q.settled()) && qb.read_with(cx, |q, _| q.settled()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_settled(&mut cx);
        assert_eq!(calls_a.load(Ordering::SeqCst), 1);
        assert_eq!(calls_b.load(Ordering::SeqCst), 1);

        // Emit ScriptRunChanged for ws-a / Run -> only qa refetches.
        conn.update(&mut cx, |_, cx| {
            cx.emit(Notice::Runtime(Arc::new(RuntimeEvent::ScriptRunChanged {
                workstream_id: "ws-a".into(),
                kind: ScriptKind::Run,
                phase: RunPhase::Running,
                exit_code: None,
                port: None,
            })));
        });
        wait_settled(&mut cx);
        assert_eq!(calls_a.load(Ordering::SeqCst), 2);
        assert_eq!(calls_b.load(Ordering::SeqCst), 1);

        // Emit ScriptRunChanged for ws-a / Setup -> neither Run query refetches.
        conn.update(&mut cx, |_, cx| {
            cx.emit(Notice::Runtime(Arc::new(RuntimeEvent::ScriptRunChanged {
                workstream_id: "ws-a".into(),
                kind: ScriptKind::Setup,
                phase: RunPhase::Running,
                exit_code: None,
                port: None,
            })));
        });
        wait_settled(&mut cx);
        assert_eq!(calls_a.load(Ordering::SeqCst), 2);
        assert_eq!(calls_b.load(Ordering::SeqCst), 1);

        // Inactive query defers invalidations until re-activated.
        qb.update(&mut cx, |q, cx| q.set_active(false, cx));
        conn.update(&mut cx, |_, cx| {
            cx.emit(Notice::Runtime(Arc::new(RuntimeEvent::ScriptRunChanged {
                workstream_id: "ws-b".into(),
                kind: ScriptKind::Run,
                phase: RunPhase::Running,
                exit_code: Some(0),
                port: None,
            })));
        });
        cx.run_until_parked();
        assert_eq!(calls_b.load(Ordering::SeqCst), 1);
        qb.update(&mut cx, |q, cx| q.set_active(true, cx));
        wait_settled(&mut cx);
        assert_eq!(calls_b.load(Ordering::SeqCst), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn settle<K: Clone + Send + 'static, T: Send + 'static>(
        query: &Entity<Query<K, T>>,
        cx: &mut TestAppContext,
    ) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            cx.run_until_parked();
            if query.read_with(cx, |q, _| q.settled()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_read_the_server_failed_is_tried_again() {
        let io = Io::start();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let (dir, conn) = connected_test_env(&mut cx, &io);
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let flaky: Fetch<(), usize> = Arc::new(move |_, ()| {
            let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                match n {
                    1 => Err(UiError::from(WireError::internal("starting up"))),
                    n => Ok(n),
                }
            })
        });
        let query = cx.new(|cx| Query::new((), &[], flaky, conn.clone(), io.clone(), cx));
        settle(&query, &mut cx);
        assert!(query.read_with(&cx, |q, _| q.error().is_some()));

        cx.executor().advance_clock(retry_delay(0));
        settle(&query, &mut cx);
        assert_eq!(query.read_with(&cx, |q, _| q.last().copied()), Some(2));
        assert!(query.read_with(&cx, |q, _| q.error().is_none()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_event_patched_in_during_a_read_is_not_lost() {
        let io = Io::start();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let (dir, conn) = connected_test_env(&mut cx, &io);
        let calls = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(AtomicBool::new(true));
        let (counted, gate) = (calls.clone(), open.clone());
        let gated: Fetch<(), usize> = Arc::new(move |_, ()| {
            let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
            let gate = gate.clone();
            Box::pin(async move {
                while !gate.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Ok(n)
            })
        });
        let query = cx.new(|cx| {
            let mut q = Query::new((), &[], gated, conn.clone(), io.clone(), cx);
            q.set_patch(|value, event| {
                let config = matches!(event, RuntimeEvent::ConfigChanged);
                if config {
                    *value = 100;
                }
                config
            });
            q
        });
        settle(&query, &mut cx);
        assert_eq!(query.read_with(&cx, |q, _| q.last().copied()), Some(1));

        // A read starts, the event lands while it waits, then the read answers from before it.
        open.store(false, Ordering::SeqCst);
        query.update(&mut cx, |q, cx| q.invalidate(cx));
        conn.update(&mut cx, |_, cx| {
            cx.emit(Notice::Runtime(Arc::new(RuntimeEvent::ConfigChanged)))
        });
        assert_eq!(query.read_with(&cx, |q, _| q.last().copied()), Some(100));
        open.store(true, Ordering::SeqCst);
        settle(&query, &mut cx);

        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "the stale read is followed by another"
        );
        assert_eq!(query.read_with(&cx, |q, _| q.last().copied()), Some(3));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_query_aborts_in_flight_io_task() {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let io = Io::start();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let (dir, conn) = connected_test_env(&mut cx, &io);

        let started = Arc::new(AtomicBool::new(false));
        let aborted = Arc::new(AtomicBool::new(false));
        let (started_bg, aborted_bg) = (started.clone(), aborted.clone());
        let slow: Fetch<(), ()> = Arc::new(move |_, ()| {
            let started = started_bg.clone();
            let aborted = aborted_bg.clone();
            Box::pin(async move {
                let _guard = DropFlag(aborted);
                started.store(true, Ordering::SeqCst);
                std::future::pending::<Result<(), UiError>>().await
            })
        });

        let query = cx.new(|cx| Query::new((), &[], slow, conn.clone(), io.clone(), cx));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !started.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(started.load(Ordering::SeqCst), "fetch task should start");
        assert!(!aborted.load(Ordering::SeqCst));

        // Dropping the last strong handle releases the Query entity on the next GPUI effect flush,
        // aborting the in-flight io task.
        drop(query);
        cx.update(|_| {});
        let deadline = Instant::now() + Duration::from_secs(2);
        while !aborted.load(Ordering::SeqCst) && Instant::now() < deadline {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            aborted.load(Ordering::SeqCst),
            "in-flight io future must be aborted when Query is dropped"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
