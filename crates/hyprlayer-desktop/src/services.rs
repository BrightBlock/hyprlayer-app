//! What a tab view reads and calls the server through, handed to its kind at registration:
//! a view never reaches into `Navigation`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, AppContext as _, Context, Entity, Global, WeakEntity, Window};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::Session;
use hyprlayer_core::antigravity::AntigravityProbe;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::runtime::projects::{BootstrapResult, ProjectView};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::setup::SetupStatus;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{PtyAgent, RuntimeEvent, WorkstreamStatus};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};

use crate::catalog;
use crate::connection::Connection;
use crate::error::UiError;
use crate::events::{self, Topic};
use crate::io::Io;
use crate::query::{Fetch, Query, fetch, sign_in_stale};
use crate::settings_store::Settings;
use crate::state::merge_line::MergeLines;

#[derive(Default)]
struct SharedCache {
    claude_probe: Option<Entity<Query<(), ClaudeProbe>>>,
    codex_probe: Option<Entity<Query<(), CodexProbe>>>,
    antigravity_probe: Option<Entity<Query<(), AntigravityProbe>>>,
    opencode_catalog: Option<Entity<Query<(), OpencodeCatalog>>>,
    workstream_sessions: HashMap<String, WeakEntity<Query<String, Vec<Session>>>>,
}

#[derive(Clone)]
pub struct Services {
    pub connection: Entity<Connection>,
    pub io: Io,
    pub bootstrap: Entity<Query<(), BootstrapResult>>,
    pub setup_status: Entity<Query<(), Option<SetupStatus>>>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub ptys: Entity<Query<(), Vec<PtyAgent>>>,
    pub settings: Entity<Settings>,
    pub merge_lines: Entity<MergeLines>,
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

pub fn agent_title(id: &str, cx: &App) -> Option<String> {
    let services = cx.try_global::<Services>()?;
    let sessions = services.sessions.read(cx).last().into_iter().flatten();
    let ptys = services.ptys.read(cx).last().into_iter().flatten();
    crate::format::title_in(sessions, ptys, id)
}

impl Services {
    // WHY: Services holds the app's top-level Entity handles; Desktop::new wires them once.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        connection: Entity<Connection>,
        io: Io,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        setup_status: Entity<Query<(), Option<SetupStatus>>>,
        workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
        archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
        sessions: Entity<Query<(), Vec<ActiveSession>>>,
        ptys: Entity<Query<(), Vec<PtyAgent>>>,
        settings: Entity<Settings>,
        merge_lines: Entity<MergeLines>,
    ) -> Self {
        Self {
            connection,
            io,
            bootstrap,
            setup_status,
            workstreams,
            archived,
            sessions,
            ptys,
            settings,
            merge_lines,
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

    pub fn antigravity_probe(&self, cx: &mut App) -> Entity<Query<(), AntigravityProbe>> {
        if let Some(existing) = self.cache.borrow().antigravity_probe.clone() {
            existing.update(cx, |q, cx| {
                if q.settled() {
                    q.invalidate(cx);
                }
            });
            return existing;
        }
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let read = fetch(|c: Arc<RpcClient>, ()| async move {
            if !c.server_features().antigravity_harness {
                return Ok(AntigravityProbe::default());
            }
            // server-compat: gated on antigravity_harness
            c.antigravity_probe().await
        });
        let query = cx.new(|cx| {
            let mut q = Query::new((), &[], read, connection, io, cx);
            q.reread_on_focus(catalog::antigravity_stale, cx);
            q
        });
        self.cache.borrow_mut().antigravity_probe = Some(query.clone());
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
