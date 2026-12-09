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

use crate::connection::Connection;
use crate::error::UiError;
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
    _subscriptions: [Subscription; 2],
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, TestAppContext};
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::models::RuntimeEvent;
    use hyprlayer_core::runtime::projects::ConfigSummary;
    use hyprlayer_proto::frame::Frame;
    use hyprlayer_proto::{Features, Outcome, PROTOCOL_VERSION};
    use hyprlayer_server::rpc::{AnnouncedClient, Request, Response};
    use hyprlayer_server::socket::Listener;
    use hyprlayer_server::transport::{parse_control, Control, FrameReader, FrameWriter};
    use hyprlayer_ui::theme::Mode;
    use tokio::sync::Notify;

    use super::*;
    use crate::appearance::{self, ThemeMode};
    use crate::config::Config;
    use crate::events::Topic;
    use crate::query::fetch;

    fn wait_until(cx: &mut TestAppContext, mut pred: impl FnMut(&mut TestAppContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred(cx) {
            assert!(Instant::now() < deadline, "timed out waiting for condition");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn settings_changed_refreshes_bootstrap_and_stale_bootstrap_cannot_overwrite_write() {
        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-settings-store-test-{}",
            uuid::Uuid::new_v4()
        ));
        let server_dir = dir.join("server");
        std::fs::create_dir_all(&server_dir).unwrap();

        let io = Io::start();
        let release_stale_bootstrap = Arc::new(Notify::new());
        let stale_bootstrap_started = Arc::new(Notify::new());
        let send_settings_changed = Arc::new(Notify::new());
        let state = Arc::new(Mutex::new((
            AppSettings::default(),
            "/initial/repos".to_string(),
            0usize,
        )));

        let srv_dir = server_dir.clone();
        let srv_release = release_stale_bootstrap.clone();
        let srv_started = stale_bootstrap_started.clone();
        let srv_changed = send_settings_changed.clone();
        let srv_state = state.clone();
        let _server = io.handle().spawn(async move {
            let mut listener = Listener::bind(&srv_dir).expect("bind mock socket");
            let Ok(stream) = listener.accept().await else {
                return;
            };
            let (rd, wr) = tokio::io::split(stream);
            let mut reader = FrameReader::new(rd);
            let writer = Arc::new(tokio::sync::Mutex::new(FrameWriter::new(wr)));
            let _ = reader.next_control().await;
            let _ = writer
                .lock()
                .await
                .write_control(&Control::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    build: Some("test".into()),
                    version: Some(hyprlayer_client::server_version::SERVER_VERSION.into()),
                    features: Features::ALL.names(),
                    stream_window: None,
                })
                .await;

            let event_writer = writer.clone();
            let event_state = srv_state.clone();
            tokio::spawn(async move {
                srv_changed.notified().await;
                {
                    let mut guard = event_state.lock().unwrap();
                    guard.1 = "/updated/repos".to_string();
                    guard.0.repos_root = Some("/updated/repos".to_string());
                }
                let _ = event_writer
                    .lock()
                    .await
                    .write_control(&Control::Event {
                        seq: Some(1),
                        event: RuntimeEvent::SettingsChanged,
                    })
                    .await;
            });

            while let Ok(Some(frame)) = reader.next_frame().await {
                if let Frame::Control(payload) = frame {
                    let Ok(Control::Request { id, body }) = parse_control(&payload) else {
                        continue;
                    };
                    let writer = writer.clone();
                    let srv_release = srv_release.clone();
                    let srv_started = srv_started.clone();
                    let srv_state = srv_state.clone();
                    tokio::spawn(async move {
                        let outcome = match body {
                            Request::WorktreeRoot {} => {
                                Outcome::Ok(Response::WorktreeRoot("/tmp".into()))
                            }
                            Request::SetEnvOverlay { .. } => {
                                Outcome::Ok(Response::SetEnvOverlay(()))
                            }
                            Request::TerminalTheme { .. } => {
                                Outcome::Ok(Response::TerminalTheme(()))
                            }
                            Request::AnnounceClient { .. } => {
                                Outcome::Ok(Response::AnnounceClient(AnnouncedClient {
                                    features: Vec::new(),
                                }))
                            }
                            Request::GetBootstrap {} => {
                                let (settings, default_root, call_num) = {
                                    let mut guard = srv_state.lock().unwrap();
                                    guard.2 += 1;
                                    (guard.0.clone(), guard.1.clone(), guard.2)
                                };
                                if call_num == 2 {
                                    // Hold the second bootstrap (started before the write) so it
                                    // settles with stale settings after set_app_settings returns.
                                    srv_started.notify_one();
                                    srv_release.notified().await;
                                }
                                Outcome::Ok(Response::GetBootstrap(BootstrapResult {
                                    config: ConfigSummary::Ready {
                                        path: "/tmp/config.json".into(),
                                        user: "tester".into(),
                                        backend_kind: "git".into(),
                                        configured: true,
                                    },
                                    projects: Vec::new(),
                                    binaries: Vec::new(),
                                    settings,
                                    default_repos_root: default_root,
                                }))
                            }
                            Request::SetAppSettings { settings } => {
                                let mut guard = srv_state.lock().unwrap();
                                guard.0 = settings.clone();
                                Outcome::Ok(Response::SetAppSettings(settings))
                            }
                            _ => Outcome::Err(WireError::protocol("unhandled in mock")),
                        };
                        let _ = writer
                            .lock()
                            .await
                            .write_control(&Control::Response { id, outcome })
                            .await;
                    });
                }
            }
        });
        std::thread::sleep(Duration::from_millis(50));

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
        .expect("prepare config");
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let terminal = appearance::look(ThemeMode::Dark, Mode::Dark, None).terminal;
        let conn = cx.new(|cx| Connection::new(config, io.clone(), terminal, cx));
        let bootstrap = {
            let (conn, io) = (conn.clone(), io.clone());
            cx.new(|cx| {
                Query::new(
                    (),
                    &[Topic::Bootstrap, Topic::Settings],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    conn,
                    io,
                    cx,
                )
            })
        };
        let settings = {
            let (bootstrap, conn, io) = (bootstrap.clone(), conn.clone(), io.clone());
            cx.new(|cx| Settings::new(bootstrap, conn, io, cx))
        };

        conn.update(&mut cx, |c, cx| c.connect(cx));

        // 1. Initial bootstrap settles.
        wait_until(&mut cx, |cx| {
            cx.read(|cx| {
                settings
                    .read(cx)
                    .last(cx)
                    .is_some_and(|b| b.default_repos_root == "/initial/repos")
            })
        });

        // 2. Start a slow bootstrap read (call #2) that captures the old settings, then write newer
        //    settings while it is still in flight. When call #2 lands, adopt() must NOT overwrite.
        bootstrap.update(&mut cx, |q, cx| q.invalidate(cx));
        io.handle().block_on(stale_bootstrap_started.notified());

        settings.update(&mut cx, |s, cx| {
            s.save(
                |app| {
                    app.repos_root = Some("/written/by/user".to_string());
                },
                cx,
            );
        });
        wait_until(&mut cx, |cx| cx.read(|cx| settings.read(cx).writes == 1));
        assert_eq!(
            cx.read(|cx| settings.read(cx).view().and_then(|s| s.repos_root)),
            Some("/written/by/user".to_string())
        );

        // Release the stale bootstrap read (call #2) and let it settle.
        release_stale_bootstrap.notify_one();
        wait_until(&mut cx, |cx| {
            cx.read(|cx| bootstrap.read(cx).value_read() == 2 && bootstrap.read(cx).settled())
        });
        assert_eq!(
            cx.read(|cx| settings.read(cx).view().and_then(|s| s.repos_root)),
            Some("/written/by/user".to_string()),
            "stale bootstrap read must not overwrite newer confirmed settings"
        );

        // 3. RuntimeEvent::SettingsChanged invalidates the shared bootstrap query, updating
        //    both bootstrap-derived fields (`default_repos_root`) and `settings.view()`.
        send_settings_changed.notify_one();
        wait_until(&mut cx, |cx| {
            cx.read(|cx| {
                settings
                    .read(cx)
                    .last(cx)
                    .is_some_and(|b| b.default_repos_root == "/updated/repos")
            })
        });
        assert_eq!(
            cx.read(|cx| settings.read(cx).view().and_then(|s| s.repos_root)),
            Some("/updated/repos".to_string())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
