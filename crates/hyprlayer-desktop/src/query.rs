//! One generic cached read. Its fetch runs on the io thread; a reconnect, an `EventsMissed`, or
//! a runtime event whose topic it lists (`events::topics_for`) re-reads it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, Context, Entity, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_proto::WireError;

use crate::connection::{Connection, Focused, Notice};
use crate::error::UiError;
use crate::events::{topics_for, Topic};
use crate::io::Io;

pub type Fetched<T> = Pin<Box<dyn Future<Output = Result<T, UiError>> + Send>>;
pub type Fetch<K, T> = Arc<dyn Fn(Arc<RpcClient>, K) -> Fetched<T> + Send + Sync>;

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
    fetches: u64,
    _notices: Subscription,
    _focus: Option<Subscription>,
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
                Notice::Connected | Notice::EventsMissed => true,
                Notice::Runtime(event) => topics_for(event).iter().any(|t| this.topics.contains(t)),
                Notice::Lost => false,
            };
            if wanted {
                this.invalidate(cx);
            }
        });
        let mut this = Self {
            key,
            topics,
            fetch,
            connection,
            io,
            value: None,
            value_read: 0,
            read_at: None,
            error: None,
            read: Read::Stale,
            fetches: 0,
            _notices: notices,
            _focus: None,
        };
        this.start(cx);
        this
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

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.read != Read::Stale {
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
        let landed = self.io.spawn((self.fetch)(client, self.key.clone()));
        cx.spawn(async move |this, cx| {
            let result = landed.await;
            let _ = this.update(cx, |this, cx| {
                let again = matches!(this.read, Read::InFlight { again: true });
                this.read = if again { Read::Stale } else { Read::Fresh };
                match result {
                    Ok(Ok(value)) => {
                        this.value = Some((generation, value));
                        this.value_read = read;
                        this.read_at = Some(Instant::now());
                        this.error = None;
                    }
                    Ok(Err(error)) => this.error = Some(error),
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
mod tests {
    use super::*;

    #[test]
    fn a_signed_out_answer_goes_stale_in_seconds_and_a_signed_in_one_in_minutes() {
        assert_eq!(sign_in_stale(false), Duration::from_secs(10));
        assert_eq!(sign_in_stale(true), Duration::from_secs(300));
    }
}
