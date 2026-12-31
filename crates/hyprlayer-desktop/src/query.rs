//! One generic cached read. Its fetch runs on the io thread; a reconnect, an `EventsMissed`, or
//! a runtime event whose topic it lists (`events::topics_for`) re-reads it.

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
use crate::events::{Topic, topics_for};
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

    pub fn seed(&mut self, last: Option<T>) {
        self.value = self.value.take().or(last.map(|value| (0, value)));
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
    pub fn fresh(&self, cx: &App) -> Option<&T> {
        self.current(cx)
            .filter(|_| self.settled() && self.error.is_none())
    }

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

    pub fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.read = match self.read {
            Read::InFlight { .. } => Read::InFlight { again: true },
            Read::Fresh | Read::Stale => Read::Stale,
        };
        self.start(cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        if self.in_flight.is_none()
            && self._retry.is_none()
            && self.value.is_none()
            && self.read_at.is_none()
            && self.error.is_none()
            && self.read == Read::Stale
        {
            return;
        }
        if let Some(handle) = self.in_flight.take() {
            handle.abort();
        }
        self._retry = None;
        self.value = None;
        self.read_at = None;
        self.error = None;
        self.read = Read::Stale;
        cx.notify();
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
