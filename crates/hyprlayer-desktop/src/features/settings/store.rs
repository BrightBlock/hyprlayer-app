//! The settings every tab reads (`get_bootstrap`) and the one writer of `set_app_settings`, which
//! takes the whole struct: each change is a patch, sent one at a time in the order made, over the
//! server's newest copy (`useSetAppSettings`' `app-settings` scope). RPCs that change settings on
//! the server's side (`write`) wait in the same queue, so a patch never resends what they replaced.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Context, Entity, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_core::branch_prefix;
use hyprlayer_core::runtime::projects::BootstrapResult;
use hyprlayer_core::settings::{AppSettings, GitSettings};
use hyprlayer_proto::WireError;
use serde_json::{json, Value};

use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::events::{topics_for, Topic};
use crate::io::Io;
use crate::query::Query;

type Patch = Rc<dyn Fn(&mut AppSettings)>;
type Saved = Box<dyn FnOnce(&mut App)>;
type Job = Box<dyn FnOnce(Arc<RpcClient>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

enum Op {
    Patch(Patch, Option<Saved>),
    /// Another RPC that changes settings; the store re-reads them after it.
    Rpc(Job),
}

pub struct Settings {
    pub bootstrap: Entity<Query<(), BootstrapResult>>,
    pub connection: Entity<Connection>,
    pub io: Io,
    /// The server's copy: a write's reply, or a settled bootstrap read while nothing is pending.
    confirmed: Option<AppSettings>,
    /// The front patch is in flight while `sending`; an RPC leaves the queue when it starts.
    queue: VecDeque<Op>,
    sending: bool,
    /// Bootstrap reads started by the time the last write landed; those can predate it.
    floor: u64,
    pub error: Option<UiError>,
    pub writes: u64,
    _subscriptions: [Subscription; 3],
}

impl Settings {
    pub fn new(
        bootstrap: Entity<Query<(), BootstrapResult>>,
        connection: Entity<Connection>,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = [
            cx.observe(&bootstrap, |this, _, cx| {
                this.adopt(cx);
                cx.notify();
            }),
            // A queued RPC waits for the link rather than failing.
            cx.observe(&connection, |this, _, cx| this.pump(cx)),
            // SettingsChanged re-reads settings alone instead of re-running full bootstrap.
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
                if let Notice::Runtime(event) = notice {
                    if topics_for(event).contains(&Topic::Settings) {
                        this.reread_settings(cx);
                    }
                }
            }),
        ];
        let mut this = Self {
            bootstrap,
            connection,
            io,
            confirmed: None,
            queue: VecDeque::new(),
            sending: false,
            floor: 0,
            error: None,
            writes: 0,
            _subscriptions: subscriptions,
        };
        this.adopt(cx);
        this
    }

    fn reread_settings(&mut self, cx: &mut Context<Self>) {
        if self.sending || !self.queue.is_empty() {
            return;
        }
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let writes = self.writes;
        let landed = self
            .io
            .spawn(async move { client.get_app_settings().await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(settings)) = landed.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if !this.sending && this.queue.is_empty() && this.writes == writes {
                    this.confirmed = Some(settings);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A read that started before a write landed would undo it, so only a later, settled read counts.
    fn adopt(&mut self, cx: &App) {
        let query = self.bootstrap.read(cx);
        // A failed re-read keeps the value from before the last write.
        if self.sending
            || !self.queue.is_empty()
            || !query.settled()
            || query.error().is_some()
            || query.value_read() <= self.floor
        {
            return;
        }
        if let Some(b) = query.last() {
            self.confirmed = Some(b.settings.clone());
        }
    }

    /// What the tabs show: the server's copy with every pending change applied.
    pub fn view(&self) -> Option<AppSettings> {
        self.confirmed.clone().map(|settings| {
            self.queue.iter().fold(settings, |mut settings, op| {
                if let Op::Patch(patch, _) = op {
                    patch(&mut settings);
                }
                settings
            })
        })
    }

    pub fn last(&self, cx: &App) -> Option<BootstrapResult> {
        self.bootstrap.read(cx).last().cloned()
    }

    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        if self.error.take().is_some() {
            cx.notify();
        }
    }

    pub fn save(&mut self, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut Context<Self>) {
        self.enqueue(Rc::new(patch), None, cx);
    }

    pub fn save_then(
        &mut self,
        patch: impl Fn(&mut AppSettings) + 'static,
        saved: impl FnOnce(&mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.enqueue(Rc::new(patch), Some(Box::new(saved)), cx);
    }

    fn enqueue(&mut self, patch: Patch, saved: Option<Saved>, cx: &mut Context<Self>) {
        if self.confirmed.is_none() {
            return;
        }
        self.error = None;
        self.queue.push_back(Op::Patch(patch, saved));
        self.pump(cx);
        cx.notify();
    }

    /// Re-reads after an RPC that changed settings on the server's side.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.bootstrap.update(cx, |q, cx| q.invalidate(cx));
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        // An RPC needs no base, as Tauri's run before settings load; a patch waits for one.
        let (patch, base) = match (self.queue.front(), self.confirmed.clone()) {
            (Some(Op::Rpc(_)), _) => {
                if let Some(client) = self.connection.read(cx).client() {
                    if let Some(Op::Rpc(job)) = self.queue.pop_front() {
                        self.run(job, client, cx);
                    }
                }
                return;
            }
            (Some(Op::Patch(patch, _)), Some(base)) => (patch.clone(), base),
            _ => return,
        };
        let mut next = base.clone();
        patch(&mut next);
        let next = match prepared(next, &base) {
            Ok(next) => next,
            Err(error) => {
                self.queue.pop_front();
                self.error = Some(error);
                return self.pump(cx);
            }
        };
        let Some(client) = self.connection.read(cx).client() else {
            self.queue.clear();
            self.error = Some(disconnected());
            return;
        };
        self.sending = true;
        let landed = self
            .io
            .spawn(async move { client.set_app_settings(next).await });
        cx.spawn(async move |this, cx| {
            let result = landed.await;
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                this.floor = this.bootstrap.read(cx).fetches();
                let sent = this.queue.pop_front();
                match result {
                    Ok(Ok(stored)) => {
                        this.confirmed = Some(stored);
                        this.writes += 1;
                        if let Some(Op::Patch(_, Some(saved))) = sent {
                            cx.defer(saved);
                        }
                    }
                    Ok(Err(error)) => this.error = Some(error.into()),
                    Err(_) => this.error = Some(disconnected()),
                }
                this.pump(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run(&mut self, job: Job, client: Arc<RpcClient>, cx: &mut Context<Self>) {
        self.sending = true;
        let landed = self.io.spawn(async move {
            job(client.clone()).await;
            client.get_app_settings().await
        });
        cx.spawn(async move |this, cx| {
            let reread = landed.await;
            let _ = this.update(cx, |this, cx| {
                this.sending = false;
                this.floor = this.bootstrap.read(cx).fetches();
                match reread {
                    Ok(Ok(settings)) => this.confirmed = Some(settings),
                    // The next settled bootstrap read catches up.
                    _ => this.refresh(cx),
                }
                this.pump(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn dump(&self) -> Value {
        json!({
            "loaded": self.confirmed.is_some(),
            "pending": self.queue.len(),
            "sending": self.sending,
            "writes": self.writes,
            "error": self.error.as_ref().map(|e| &e.message),
        })
    }
}

/// The checks Tauri's `set_app_settings` makes before the RPC: trimmed prefixes, validated if changed.
fn prepared(next: AppSettings, current: &AppSettings) -> Result<AppSettings, UiError> {
    let next = AppSettings {
        git: GitSettings {
            branch_prefix: next.git.branch_prefix.map(|p| p.trim().to_string()),
            prefixes: next.git.prefixes.map(branch_prefix::normalize_prefixes),
            ..next.git
        },
        ..next
    };
    let invalid = |e| UiError::from(AppError::from(e));
    let prefix_changed = next.git.branch_prefix.as_deref().map(str::trim)
        != current.git.branch_prefix.as_deref().map(str::trim);
    if let Some(p) = next.git.branch_prefix.as_deref().filter(|_| prefix_changed) {
        branch_prefix::validate_prefix(p).map_err(invalid)?;
    }
    if next.git.prefixes != current.git.prefixes {
        branch_prefix::validate_prefixes(next.git.prefixes.as_deref().unwrap_or(&[]))
            .map_err(invalid)?;
    }
    Ok(next)
}

pub fn disconnected() -> UiError {
    UiError {
        code: "server_disconnected".into(),
        message: "Not connected to the Hyprlayer server.".into(),
        remedy: None,
    }
}

/// `call` for an RPC that changes settings on the server: it runs in the store's queue, after the
/// writes before it and before the ones after.
pub fn write<E, T, Fut>(
    settings: &Entity<Settings>,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    done: impl FnOnce(&mut E, Result<T, UiError>, &mut Context<E>) + 'static,
    cx: &mut Context<E>,
) where
    E: 'static,
    T: Send + 'static,
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let job: Job = Box::new(move |client| {
        Box::pin(async move {
            let _ = tx.send(call(client).await.map_err(UiError::from));
        })
    });
    settings.update(cx, |s, cx| {
        s.queue.push_back(Op::Rpc(job));
        s.pump(cx);
        cx.notify();
    });
    cx.spawn(async move |this, cx| {
        let result = rx.await.unwrap_or_else(|_| Err(disconnected()));
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
}

/// Runs `call` on the io thread with the live client, then `done` on `E`, for a tab's one-shot RPCs.
pub fn call<E, T, Fut>(
    connection: &Entity<Connection>,
    io: &Io,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    done: impl FnOnce(&mut E, Result<T, UiError>, &mut Context<E>) + 'static,
    cx: &mut Context<E>,
) where
    E: 'static,
    T: Send + 'static,
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    let Some(client) = connection.read(cx).client() else {
        // Deferred, so `done` never re-enters the entity that called.
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |this, cx| done(this, Err(disconnected()), cx));
        })
        .detach();
        return;
    };
    let landed = io.spawn(async move { call(client).await.map_err(UiError::from) });
    cx.spawn(async move |this, cx| {
        let result = landed.await.unwrap_or_else(|_| Err(disconnected()));
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
}
