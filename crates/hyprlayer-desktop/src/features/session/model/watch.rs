use std::time::Duration;

use gpui::{Context, Entity, Subscription, Task, WeakEntity};
use hyprlayer_core::models::{ClientRef, SessionRev};
use hyprlayer_server::rpc::WatchedSession;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use super::SessionModel;
#[cfg(feature = "test-support")]
use super::{HOLD_WATCH_REPLIES, WATCH_REPLIES_HELD};
use crate::connection::{Connection, Notice};
use crate::io::Io;

const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_secs(15);
const IDLE_POLL: Duration = Duration::from_secs(60);

enum Timer {
    Schedule,
    Every(Duration),
}

/// Who has the session open. The server reads a `watch_sessions` reply's list before the reply
/// leaves, so a `SessionViewers` heard after the call went out is the newer of the two.
#[derive(Default)]
pub(super) struct Viewers {
    pub(super) list: Vec<ClientRef>,
    heard: u64,
}

impl Viewers {
    pub(super) fn heard(&mut self, list: &[ClientRef]) {
        self.list = list.to_vec();
        self.heard += 1;
    }

    /// Taken as a `watch_sessions` call goes out, and handed back with its reply.
    pub(super) fn mark(&self) -> u64 {
        self.heard
    }

    /// A reply's list recovers an event this client missed, unless one arrived after the call.
    pub(super) fn polled(&mut self, list: &[ClientRef], sent: u64) {
        if sent == self.heard {
            self.list = list.to_vec();
        }
    }
}

/// `syncStore`'s watch: one `watch_sessions` per connection for every open session, debounced,
/// then polled; the server counts this client a viewer of each.
pub struct Watch {
    connection: Entity<Connection>,
    io: Io,
    models: Vec<WeakEntity<SessionModel>>,
    /// The server replaces a connection's watched set, so an empty one goes out once to clear it.
    serving: bool,
    every: Duration,
    // Drop `_drain` before `timer` so production teardown closes `ticks` on the UI thread first;
    // GPUI tests stay deterministic via `Watch::for_test`, which spawns no tokio clock.
    _drain: Task<()>,
    timer: UnboundedSender<Timer>,
    sends: u64,
    _notices: Subscription,
}

impl Watch {
    pub fn new(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let (timer, timers) = unbounded_channel();
        let (tick, mut ticks) = unbounded_channel::<()>();
        io.handle().spawn(clock(timers, tick));
        let drain = cx.spawn(async move |this, cx| {
            while ticks.recv().await.is_some() {
                if this.update(cx, |this, cx| this.send(cx)).is_err() {
                    return;
                }
            }
        });
        let notices = cx.subscribe(&connection, |this, _, notice: &Notice, _| match notice {
            // A new connection starts with nothing watched.
            Notice::Connected => {
                this.serving = false;
                this.schedule();
            }
            // A missed `SessionRevised` is read back from the server's rev state.
            Notice::EventsMissed => this.schedule(),
            Notice::Lost | Notice::Runtime(_) => {}
        });
        Self {
            connection,
            io,
            models: Vec::new(),
            serving: false,
            every: POLL,
            _drain: drain,
            timer,
            sends: 0,
            _notices: notices,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let (timer, _timers) = unbounded_channel();
        let notices = cx.subscribe(&connection, |_, _, _: &Notice, _| {});
        Self {
            connection,
            io,
            models: Vec::new(),
            serving: false,
            every: POLL,
            _drain: Task::ready(()),
            timer,
            sends: 0,
            _notices: notices,
        }
    }

    pub fn track(&mut self, model: &Entity<SessionModel>) {
        self.models.retain(|m| m.upgrade().is_some());
        self.models.push(model.downgrade());
        self.schedule();
    }

    pub fn schedule(&mut self) {
        self.every = POLL;
        let _ = self.timer.send(Timer::Schedule);
    }

    /// `watch_sessions` calls sent, for a check that the poll ran.
    pub fn sends(&self) -> u64 {
        self.sends
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        self.models.retain(|m| m.upgrade().is_some());
        let models: Vec<Entity<SessionModel>> =
            self.models.iter().filter_map(WeakEntity::upgrade).collect();
        let (sessions, marks): (Vec<WatchedSession>, Vec<(String, u64)>) = models
            .iter()
            .filter_map(|m| {
                let m = m.read(cx);
                m.watched().map(|w| (w, (m.id.clone(), m.viewers.mark())))
            })
            .unzip();
        let connection = self.connection.read(cx);
        if (sessions.is_empty() && !self.serving) || !connection.transcript_sync() {
            return;
        }
        let Some(client) = connection.client() else {
            return;
        };
        self.sends += 1;
        let watched = !sessions.is_empty();
        let replies = self.io.spawn(async move {
            let replies = client.watch_sessions(sessions).await;
            #[cfg(feature = "test-support")]
            if HOLD_WATCH_REPLIES.load(std::sync::atomic::Ordering::Relaxed) {
                WATCH_REPLIES_HELD.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                while HOLD_WATCH_REPLIES.load(std::sync::atomic::Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            replies
        });
        cx.spawn(async move |this, cx| {
            let replies = match replies.await {
                Ok(Ok(replies)) => replies,
                Ok(Err(e)) => {
                    log::warn!("watching sessions failed: {}", e.message);
                    return;
                }
                Err(_) => return,
            };
            let _ = this.update(cx, |this, cx| this.replied(watched, &marks, &replies, cx));
        })
        .detach();
    }

    fn replied(
        &mut self,
        watched: bool,
        marks: &[(String, u64)],
        replies: &[SessionRev],
        cx: &mut Context<Self>,
    ) {
        self.serving = watched;
        let models: Vec<Entity<SessionModel>> =
            self.models.iter().filter_map(WeakEntity::upgrade).collect();
        let stirred = replies.iter().any(|reply| {
            models
                .iter()
                .find(|m| m.read(cx).id() == reply.session_id)
                .is_some_and(|m| m.read(cx).stirred(reply))
        });
        self.every = if stirred {
            POLL
        } else {
            (self.every * 2).min(IDLE_POLL)
        };
        let _ = self.timer.send(Timer::Every(self.every));
        for model in models {
            let id = model.read(cx).id().to_string();
            let Some(&(_, sent)) = marks.iter().find(|(m, _)| *m == id) else {
                continue;
            };
            let reply = replies.iter().find(|r| r.session_id == id);
            model.update(cx, |m, cx| m.polled(reply, sent, cx));
        }
    }
}

/// The watch's timers run here: GPUI's test clock only moves when a test advances it.
async fn clock(mut timers: UnboundedReceiver<Timer>, tick: UnboundedSender<()>) {
    let mut every = POLL;
    loop {
        tokio::select! {
            timer = timers.recv() => match timer {
                None => return,
                Some(Timer::Every(d)) => every = d,
                Some(Timer::Schedule) => {
                    tokio::time::sleep(WATCH_DEBOUNCE).await;
                    while let Ok(timer) = timers.try_recv() {
                        if let Timer::Every(d) = timer {
                            every = d;
                        }
                    }
                    if tick.send(()).is_err() {
                        return;
                    }
                }
            },
            () = tokio::time::sleep(every) => {
                if tick.send(()).is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Viewers;
    use hyprlayer_core::models::ClientRef;

    fn on(devices: &[&str]) -> Vec<ClientRef> {
        devices
            .iter()
            .map(|d| ClientRef {
                client_id: d.to_string(),
                device: d.to_string(),
            })
            .collect()
    }

    fn devices(v: &Viewers) -> Vec<&str> {
        v.list.iter().map(|c| c.device.as_str()).collect()
    }

    #[test]
    fn a_reply_read_before_a_newer_viewers_event_does_not_undo_it() {
        let mut v = Viewers::default();
        v.heard(&on(&["desk"]));
        let sent = v.mark();
        v.heard(&on(&["desk", "other"]));
        v.polled(&on(&["desk"]), sent);
        assert_eq!(devices(&v), ["desk", "other"]);
    }

    #[test]
    fn a_reply_recovers_a_viewers_event_this_client_missed() {
        let mut v = Viewers::default();
        v.heard(&on(&["desk"]));
        let sent = v.mark();
        v.polled(&on(&["desk", "other"]), sent);
        assert_eq!(devices(&v), ["desk", "other"]);
    }
}
