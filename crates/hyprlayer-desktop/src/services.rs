//! What a tab view reads and calls the server through, handed to its kind at registration:
//! a view never reaches into `Navigation`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, Global, WeakEntity, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::runtime::projects::{BootstrapResult, ProjectView};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::Session;
use hyprlayer_models::{PtyAgent, RuntimeEvent, WorkstreamStatus};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;

use crate::catalog;
use crate::connection::Connection;
use crate::error::UiError;
use crate::events::{self, Topic};
use crate::io::Io;
use crate::query::{fetch, sign_in_stale, Fetch, Query};
use crate::settings_store::Settings;

#[derive(Default)]
struct SharedCache {
    claude_probe: Option<Entity<Query<(), ClaudeProbe>>>,
    codex_probe: Option<Entity<Query<(), CodexProbe>>>,
    opencode_catalog: Option<Entity<Query<(), OpencodeCatalog>>>,
    workstream_sessions: HashMap<String, WeakEntity<Query<String, Vec<Session>>>>,
}

#[derive(Clone)]
pub struct Services {
    pub connection: Entity<Connection>,
    pub io: Io,
    pub bootstrap: Entity<Query<(), BootstrapResult>>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub ptys: Entity<Query<(), Vec<PtyAgent>>>,
    pub settings: Entity<Settings>,
    cache: Rc<RefCell<SharedCache>>,
}

impl Global for Services {}

/// `SessionGlance` sets its row's glance, so a turn's progress never re-reads the listing.
pub fn patch_glance(rows: &mut [ActiveSession], event: &RuntimeEvent) -> bool {
    let RuntimeEvent::SessionGlance {
        session_id, glance, ..
    } = event
    else {
        return false;
    };
    let Some(row) = rows.iter_mut().find(|row| row.session.id == *session_id) else {
        return false;
    };
    let changed = row.glance.as_ref() != Some(glance);
    row.glance = Some(glance.clone());
    changed
}

impl Services {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
        sessions: Entity<Query<(), Vec<ActiveSession>>>,
        ptys: Entity<Query<(), Vec<PtyAgent>>>,
        settings: Entity<Settings>,
    ) -> Self {
        Self {
            connection,
            io,
            bootstrap,
            workstreams,
            sessions,
            ptys,
            settings,
            cache: Rc::new(RefCell::new(SharedCache::default())),
        }
    }

    pub fn app_settings(&self, cx: &App) -> Option<AppSettings> {
        self.settings.read(cx).view()
    }

    pub fn projects<'a>(&self, cx: &'a App) -> Option<&'a [ProjectView]> {
        self.bootstrap
            .read(cx)
            .last()
            .map(|b| b.projects.as_slice())
    }

    pub fn workstream(&self, id: &str, cx: &App) -> Option<WorkstreamView> {
        self.workstreams
            .read(cx)
            .last()
            .and_then(|list| list.iter().find(|w| w.item.id == id).cloned())
    }

    /// Active workstreams for `project`, newest updated first.
    pub fn project_workstreams(&self, project: &str, cx: &App) -> Vec<WorkstreamView> {
        let mut list: Vec<WorkstreamView> = self
            .workstreams
            .read(cx)
            .last()
            .map(|l| {
                l.iter()
                    .filter(|w| {
                        w.item.project_path == project && w.item.status == WorkstreamStatus::Active
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        list.sort_by(|a, b| b.item.updated_at.total_cmp(&a.item.updated_at));
        list
    }

    pub fn pty_agent(&self, workstream: &str, terminal: &str, cx: &App) -> Option<PtyAgent> {
        self.ptys
            .read(cx)
            .last()?
            .iter()
            .find(|a| a.workstream_id == workstream && a.terminal_id == terminal)
            .cloned()
    }

    /// One shared `claude_probe` across status bar, Settings, and Agents; created lazily on first read.
    /// Re-reads when another view opens after it settled, while deduplicating concurrent opens onto
    /// the single in-flight request.
    pub fn claude_probe(&self, cx: &mut App) -> Entity<Query<(), ClaudeProbe>> {
        if let Some(existing) = self.cache.borrow().claude_probe.clone() {
            existing.update(cx, |q, cx| {
                if q.settled() {
                    q.invalidate(cx);
                }
            });
            return existing;
        }
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let read = fetch(|c: Arc<RpcClient>, ()| async move { c.claude_probe().await });
        let query = cx.new(|cx| {
            let mut q = Query::new((), &[Topic::Binaries], read, connection, io, cx);
            q.reread_on_focus(|p: &ClaudeProbe| sign_in_stale(!p.models.is_empty()), cx);
            q
        });
        self.cache.borrow_mut().claude_probe = Some(query.clone());
        query
    }

    /// One shared `codex_probe` across status bar and Settings; created lazily on first read.
    /// Re-reads on view open when already settled, deduplicating concurrent opens.
    pub fn codex_probe(&self, cx: &mut App) -> Entity<Query<(), CodexProbe>> {
        if let Some(existing) = self.cache.borrow().codex_probe.clone() {
            existing.update(cx, |q, cx| {
                if q.settled() {
                    q.invalidate(cx);
                }
            });
            return existing;
        }
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let read = fetch(|c: Arc<RpcClient>, ()| async move { c.codex_probe().await });
        let query = cx.new(|cx| {
            let mut q = Query::new((), &[], read, connection, io, cx);
            q.reread_on_focus(catalog::codex_stale, cx);
            q
        });
        self.cache.borrow_mut().codex_probe = Some(query.clone());
        query
    }

    /// One shared `opencode_catalog(false)` across status bar and Settings; created lazily on first read.
    /// Re-reads on view open when already settled, deduplicating concurrent opens.
    pub fn opencode_catalog(&self, cx: &mut App) -> Entity<Query<(), OpencodeCatalog>> {
        if let Some(existing) = self.cache.borrow().opencode_catalog.clone() {
            existing.update(cx, |q, cx| {
                if q.settled() {
                    q.invalidate(cx);
                }
            });
            return existing;
        }
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let read = fetch(|c: Arc<RpcClient>, ()| async move { c.opencode_catalog(false).await });
        let query = cx.new(|cx| Query::new((), &[], read, connection, io, cx));
        self.cache.borrow_mut().opencode_catalog = Some(query.clone());
        query
    }

    /// WeakEntity-keyed cache for `list_sessions(ws)`: every consumer viewing `ws` shares one
    /// scoped query, which drops (and aborts any in-flight fetch) once the last viewer closes.
    pub fn workstream_sessions(
        &self,
        ws: &str,
        cx: &mut App,
    ) -> Entity<Query<String, Vec<Session>>> {
        if let Some(existing) = self
            .cache
            .borrow()
            .workstream_sessions
            .get(ws)
            .and_then(WeakEntity::upgrade)
        {
            return existing;
        }
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let read = fetch(|c: Arc<RpcClient>, ws: String| async move { c.list_sessions(ws).await });
        let ws_key = ws.to_string();
        let scope_ws = ws_key.clone();
        let query = cx.new(|cx| {
            Query::new(
                ws_key.clone(),
                &[Topic::Sessions, Topic::ActiveSessions],
                read,
                connection,
                io,
                cx,
            )
            .with_scope(events::for_workstream(scope_ws))
        });
        let mut cache = self.cache.borrow_mut();
        cache
            .workstream_sessions
            .retain(|_, weak| weak.upgrade().is_some());
        cache.workstream_sessions.insert(ws_key, query.downgrade());
        query
    }

    pub fn query<V: 'static, K: Clone + Send + 'static, T: Send + 'static>(
        &self,
        key: K,
        topics: &'static [Topic],
        fetch: Fetch<K, T>,
        cx: &mut Context<V>,
    ) -> Entity<Query<K, T>> {
        let (connection, io) = (self.connection.clone(), self.io.clone());
        cx.new(|cx| Query::new(key, topics, fetch, connection, io, cx))
    }

    pub fn scoped_query<V: 'static, K: Clone + Send + 'static, T: Send + 'static>(
        &self,
        key: K,
        topics: &'static [Topic],
        scope: impl Fn(&hyprlayer_core::models::RuntimeEvent) -> bool + 'static,
        fetch: Fetch<K, T>,
        cx: &mut Context<V>,
    ) -> Entity<Query<K, T>> {
        let (connection, io) = (self.connection.clone(), self.io.clone());
        cx.new(|cx| Query::new(key, topics, fetch, connection, io, cx).with_scope(scope))
    }

    /// Runs `call` on the io thread with the live client, then `done` on the view, never inline.
    pub fn call<V: 'static, T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut V, Result<T, UiError>, &mut Context<V>) + 'static,
        cx: &mut Context<V>,
    ) where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        call_on(&self.connection, &self.io, call, done, cx);
    }

    /// `call` for a `done` that must run even after the view that asked is gone.
    pub fn call_app<T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(Result<T, UiError>, &mut App) + 'static,
        cx: &App,
    ) where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let landed = land_on(&self.connection, &self.io, call, cx);
        cx.spawn(async move |cx| {
            let result = landed.await;
            cx.update(|cx| done(result, cx));
        })
        .detach();
    }

    /// `call` for a `done` that needs the window, to close a dialog or move focus.
    pub fn call_in<V: 'static, T: Send + 'static, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut V, Result<T, UiError>, &mut Window, &mut Context<V>) + 'static,
        window: &Window,
        cx: &mut Context<V>,
    ) where
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        call_in_on(&self.connection, &self.io, call, done, window, cx);
    }
}

/// Runs `call` on `io` with `connection`'s live client, then `done` on `V`, never inline.
pub fn call_on<V: 'static, T: Send + 'static, Err, Fut>(
    connection: &Entity<Connection>,
    io: &Io,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    done: impl FnOnce(&mut V, Result<T, UiError>, &mut Context<V>) + 'static,
    cx: &mut Context<V>,
) where
    Err: Into<UiError> + Send + 'static,
    Fut: Future<Output = Result<T, Err>> + Send + 'static,
{
    let landed = land_on(connection, io, call, cx);
    cx.spawn(async move |this, cx| {
        let result = landed.await;
        let _ = this.update(cx, |this, cx| done(this, result, cx));
    })
    .detach();
}

/// Window-aware counterpart to [`call_on`].
pub fn call_in_on<V: 'static, T: Send + 'static, Err, Fut>(
    connection: &Entity<Connection>,
    io: &Io,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    done: impl FnOnce(&mut V, Result<T, UiError>, &mut Window, &mut Context<V>) + 'static,
    window: &Window,
    cx: &mut Context<V>,
) where
    Err: Into<UiError> + Send + 'static,
    Fut: Future<Output = Result<T, Err>> + Send + 'static,
{
    let landed = land_on(connection, io, call, cx);
    cx.spawn_in(window, async move |this, cx| {
        let result = landed.await;
        let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
    })
    .detach();
}

fn land_on<T: Send + 'static, Err, Fut>(
    connection: &Entity<Connection>,
    io: &Io,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    cx: &App,
) -> impl Future<Output = Result<T, UiError>> + 'static
where
    Err: Into<UiError> + Send + 'static,
    Fut: Future<Output = Result<T, Err>> + Send + 'static,
{
    let client = connection.read(cx).client();
    let landed = io.spawn(async move {
        match client {
            Some(client) => call(client).await.map_err(Into::into),
            None => Err(UiError::disconnected()),
        }
    });
    async move { landed.await.unwrap_or_else(|_| Err(UiError::cancelled())) }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::TestAppContext;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::claude::ClaudeModel;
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

    fn wait_until(cx: &mut TestAppContext, mut pred: impl FnMut(&mut TestAppContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred(cx) {
            assert!(Instant::now() < deadline, "timed out waiting for condition");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn shared_probe_dedups_in_flight_and_refetches_on_later_view_open() {
        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-services-probe-test-{}",
            uuid::Uuid::new_v4()
        ));
        let server_dir = dir.join("server");
        std::fs::create_dir_all(&server_dir).unwrap();

        let io = Io::start();
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let first_started = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());

        let srv_dir = server_dir.clone();
        let srv_calls = probe_calls.clone();
        let srv_started = first_started.clone();
        let srv_release = release_first.clone();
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

            while let Ok(Some(frame)) = reader.next_frame().await {
                if let Frame::Control(payload) = frame {
                    let Ok(Control::Request { id, body }) = parse_control(&payload) else {
                        continue;
                    };
                    let writer = writer.clone();
                    let srv_calls = srv_calls.clone();
                    let srv_started = srv_started.clone();
                    let srv_release = srv_release.clone();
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
                                Outcome::Ok(Response::GetBootstrap(BootstrapResult {
                                    config: ConfigSummary::Ready {
                                        path: "/tmp/config.json".into(),
                                        user: "tester".into(),
                                        backend_kind: "git".into(),
                                        configured: true,
                                    },
                                    projects: vec![],
                                    binaries: vec![],
                                    settings: AppSettings::default(),
                                    default_repos_root: "/tmp".into(),
                                }))
                            }
                            Request::ListAllWorkstreams {} => {
                                Outcome::Ok(Response::ListAllWorkstreams(vec![]))
                            }
                            Request::ListActiveSessions {} => {
                                Outcome::Ok(Response::ListActiveSessions(vec![]))
                            }
                            Request::ListPtyAgents { .. } => {
                                Outcome::Ok(Response::ListPtyAgents(vec![]))
                            }
                            Request::ClaudeProbe {} => {
                                let call = srv_calls.fetch_add(1, Ordering::SeqCst) + 1;
                                if call == 1 {
                                    srv_started.notify_one();
                                    srv_release.notified().await;
                                    // Initially not signed in (empty models).
                                    Outcome::Ok(Response::ClaudeProbe(ClaudeProbe {
                                        models: vec![],
                                    }))
                                } else {
                                    // Signed in after `claude login` in terminal.
                                    Outcome::Ok(Response::ClaudeProbe(ClaudeProbe {
                                        models: vec![ClaudeModel {
                                            flag: Some("sonnet".into()),
                                            resolved_model: Some("claude-sonnet".into()),
                                            display_name: "Sonnet".into(),
                                            description: None,
                                            supported_effort_levels: vec![],
                                            supports_fast_mode: false,
                                            disabled: false,
                                        }],
                                    }))
                                }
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
        let services = cx.update(|cx| {
            let bootstrap = cx.new(|cx| {
                Query::new(
                    (),
                    &[Topic::Bootstrap, Topic::Settings],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                    conn.clone(),
                    io.clone(),
                    cx,
                )
            });
            let workstreams = cx.new(|cx| {
                Query::new(
                    (),
                    &[Topic::Workstreams],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_all_workstreams().await }),
                    conn.clone(),
                    io.clone(),
                    cx,
                )
            });
            let sessions = cx.new(|cx| {
                Query::new(
                    (),
                    &[Topic::ActiveSessions],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_active_sessions().await }),
                    conn.clone(),
                    io.clone(),
                    cx,
                )
            });
            let ptys = cx.new(|cx| {
                Query::new(
                    (),
                    &[Topic::PtyAgents, Topic::Workstreams],
                    fetch(|c: Arc<RpcClient>, ()| async move { c.list_pty_agents(None).await }),
                    conn.clone(),
                    io.clone(),
                    cx,
                )
            });
            let settings =
                cx.new(|cx| Settings::new(bootstrap.clone(), conn.clone(), io.clone(), cx));
            Services::new(
                conn.clone(),
                io.clone(),
                bootstrap,
                workstreams,
                sessions,
                ptys,
                settings,
            )
        });

        conn.update(&mut cx, |c, cx| c.connect(cx));
        wait_until(&mut cx, |cx| cx.read(|cx| conn.read(cx).client().is_some()));

        // First view opens -> starts call #1.
        let p1 = cx.update(|cx| services.claude_probe(cx));
        io.handle().block_on(first_started.notified());

        // Second view opens while call #1 is in flight -> shares the single in-flight RPC.
        let p2 = cx.update(|cx| services.claude_probe(cx));
        assert_eq!(p1, p2);

        release_first.notify_one();
        wait_until(&mut cx, |cx| {
            cx.read(|cx| p1.read(cx).settled() && p1.read(cx).value_read() == 1)
        });
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
        assert!(cx.read(|cx| p1.read(cx).last().unwrap().models.is_empty()));

        // Later, Settings > Claude opens after `claude login` -> refetches and sees the signed-in model.
        let p3 = cx.update(|cx| services.claude_probe(cx));
        assert_eq!(p1, p3);
        wait_until(&mut cx, |cx| {
            cx.read(|cx| p3.read(cx).settled() && p3.read(cx).value_read() == 2)
        });
        assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
        assert_eq!(cx.read(|cx| p3.read(cx).last().unwrap().models.len()), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
