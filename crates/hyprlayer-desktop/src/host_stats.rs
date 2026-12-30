use std::sync::Arc;
use std::time::Duration;

use gpui::{App, AppContext as _, Context, Entity, Subscription, Task};
use hyprlayer_client::client::RpcClient;
use hyprlayer_models::HostStats;

use crate::connection::{Connection, Notice};
use crate::io::Io;
use crate::query::{Query, fetch};

pub const POLL_INTERVAL: Duration = Duration::from_secs(3);

pub struct HostStatsFeed {
    pub query: Entity<Query<(), HostStats>>,
    connection: Entity<Connection>,
    lead_panel: bool,
    status_bar: bool,
    window_visible: bool,
    poll: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl HostStatsFeed {
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        window_visible: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let read = fetch(|c: Arc<RpcClient>, ()| async move { c.host_stats().await });
        let query = cx.new(|cx| {
            let mut q = Query::new((), &[], read, connection.clone(), io, cx);
            q.set_active(false, cx);
            q
        });
        let observe_query = cx.observe(&query, |_, _, cx| cx.notify());
        let observe_conn = cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
            if matches!(notice, Notice::Connected | Notice::Lost) {
                this.sync_poll(cx);
                cx.notify();
            }
        });
        Self {
            query,
            connection,
            lead_panel: false,
            status_bar: false,
            window_visible,
            poll: None,
            _subscriptions: vec![observe_query, observe_conn],
        }
    }

    pub fn set_lead_panel(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.lead_panel == active {
            return;
        }
        self.lead_panel = active;
        self.sync_poll(cx);
    }

    pub fn set_status_bar(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.status_bar == active {
            return;
        }
        self.status_bar = active;
        self.sync_poll(cx);
    }

    pub fn set_window_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.window_visible == visible {
            return;
        }
        self.window_visible = visible;
        self.sync_poll(cx);
    }

    pub fn current(&self, cx: &App) -> Option<HostStats> {
        self.query.read(cx).current(cx).cloned()
    }

    pub fn fetches(&self, cx: &App) -> u64 {
        self.query.read(cx).fetches()
    }

    pub fn polling(&self) -> bool {
        self.poll.is_some()
    }

    fn sync_poll(&mut self, cx: &mut Context<Self>) {
        let connected = self.connection.read(cx).client().is_some();
        let consumers = self.lead_panel || self.status_bar;
        let wanted = self.window_visible && connected && consumers;
        let should_clear = !connected || !consumers;
        self.query.update(cx, |q, cx| {
            q.set_active(wanted, cx);
            if wanted {
                q.refresh(POLL_INTERVAL, cx);
            } else if should_clear {
                q.clear(cx);
            }
        });
        if wanted && self.poll.is_none() {
            let polled = self.query.downgrade();
            self.poll = Some(cx.spawn(async move |_, cx| {
                loop {
                    cx.background_executor().timer(POLL_INTERVAL).await;
                    if polled.update(cx, |q, cx| q.invalidate(cx)).is_err() {
                        return;
                    }
                }
            }));
        } else if !wanted {
            self.poll = None;
        }
    }
}
