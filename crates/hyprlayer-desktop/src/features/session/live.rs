//! The session models this client has open, by session id: `useSession(id)`'s entry, for
//! surfaces outside the tab. A tab or a tab-less restore holds each; observe the global to hear
//! of a newly opened one.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{App, AppContext as _, AsyncApp, Entity, EntityId, Global, Subscription, WeakEntity};
use hyprlayer_core::models::Session;
use hyprlayer_core::Stage;
use tokio::sync::mpsc::unbounded_channel;

use super::drafts;
use super::kept::Kept;
use super::model::{Ack, PreOpenedStream, SessionModel, Watch};
use super::store;
use crate::connection::Connection;
use crate::io::Io;

#[derive(Default)]
pub struct Live(HashMap<String, WeakEntity<SessionModel>>);

impl Global for Live {}

/// What `restore` builds a model with, the same the tabs use.
pub struct Restorer {
    pub connection: Entity<Connection>,
    pub io: Io,
    pub watch: Entity<Watch>,
    pub kept: Entity<Kept>,
}

impl Global for Restorer {}

pub fn register(id: &str, model: &Entity<SessionModel>, cx: &mut App) {
    let live = &mut cx.default_global::<Live>().0;
    live.retain(|_, m| m.upgrade().is_some());
    live.insert(id.to_string(), model.downgrade());
}

pub fn get(id: &str, cx: &App) -> Option<Entity<SessionModel>> {
    cx.try_global::<Live>()?.0.get(id)?.upgrade()
}

pub fn all(cx: &App) -> Vec<Entity<SessionModel>> {
    cx.try_global::<Live>()
        .map(|l| l.0.values().filter_map(WeakEntity::upgrade).collect())
        .unwrap_or_default()
}

/// `restoreSessionIfNeeded`: the open model, else one read from the log with the sends saved
/// for it (`unsentFromLastLoad`). Each session has one model; it lives while a holder keeps it.
pub fn restore(session: &Session, cx: &mut App) -> Option<Entity<SessionModel>> {
    restore_with_stream(session, None, cx)
}

/// Like `restore`, adopting a freshly opened `StartStageSession` stream when one is handed in.
pub fn restore_with_stream(
    session: &Session,
    stream: Option<PreOpenedStream>,
    cx: &mut App,
) -> Option<Entity<SessionModel>> {
    // A model whose open failed is replaced, so the next want retries it.
    if let Some(model) = get(&session.id, cx)
        .filter(|m| m.read(cx).entry().is_some() || m.read(cx).error().is_none())
    {
        return Some(model);
    }
    let r = cx.try_global::<Restorer>()?;
    let (connection, io, watch, kept) = (
        r.connection.clone(),
        r.io.clone(),
        r.watch.clone(),
        r.kept.clone(),
    );
    let key = drafts::key(&connection.read(cx).target().name(), &session.id);
    let unsent = kept.read(cx).get(&key);
    let model = cx.new(|cx| {
        SessionModel::open_with_stream(
            session,
            unsent,
            stream,
            connection,
            io,
            watch.clone(),
            kept,
            cx,
        )
    });
    watch.update(cx, |w, _| w.track(&model));
    register(&session.id, &model, cx);
    Some(model)
}

/// After a holder lets a model go, the server stops counting this client a viewer of it.
pub fn released(cx: &mut App) {
    if cx.has_global::<Live>() {
        cx.global_mut::<Live>()
            .0
            .retain(|_, m| m.upgrade().is_some());
    }
    if let Some(watch) = cx.try_global::<Restorer>().map(|r| r.watch.clone()) {
        watch.update(cx, |w, _| w.schedule());
    }
}

/// The open sessions' ids, sorted.
pub fn ids(cx: &App) -> Vec<String> {
    let mut ids: Vec<String> = cx
        .try_global::<Live>()
        .map(|l| {
            (l.0.iter())
                .filter(|(_, m)| m.upgrade().is_some())
                .map(|(id, _)| id.clone())
                .collect()
        })
        .unwrap_or_default();
    ids.sort();
    ids
}

/// Waits for `session_id` to register in `Live` and load its initial entry by observing `Live`
/// and the `SessionModel` instead of polling. Returns `None` if `timeout` elapses first.
pub async fn wait_ready(
    session_id: &str,
    timeout: Duration,
    cx: &mut AsyncApp,
) -> Option<Entity<SessionModel>> {
    enum Wake {
        Changed,
        Timeout,
    }

    let (tx, mut rx) = unbounded_channel::<Wake>();
    let live_tx = tx.clone();
    let _live_sub = cx.update(|cx| {
        cx.observe_global::<Live>(move |_| {
            let _ = live_tx.send(Wake::Changed);
        })
    });
    let timeout_tx = tx.clone();
    let timer = cx.background_executor().timer(timeout);
    let _timeout = cx.background_executor().spawn(async move {
        timer.await;
        let _ = timeout_tx.send(Wake::Timeout);
    });
    let mut watched: Option<(EntityId, Subscription, Subscription)> = None;

    loop {
        let ready = cx.update(|cx| {
            let model = get(session_id, cx)?;
            if model.read(cx).entry().is_some() {
                return Some(model);
            }
            let id = model.entity_id();
            if watched.as_ref().is_none_or(|(wid, ..)| *wid != id) {
                let notify_tx = tx.clone();
                let obs = cx.observe(&model, move |_, _| {
                    let _ = notify_tx.send(Wake::Changed);
                });
                let release_tx = tx.clone();
                let rel = cx.observe_release(&model, move |_, _| {
                    let _ = release_tx.send(Wake::Changed);
                });
                watched = Some((id, obs, rel));
            }
            None
        });
        if ready.is_some() {
            return ready;
        }
        match rx.recv().await {
            Some(Wake::Changed) => continue,
            Some(Wake::Timeout) | None => return None,
        }
    }
}

/// `useImplementWorking` for `newest`, the newest implement row: a row's `working` only
/// refreshes on lifecycle events, so an open tab's wins, and so does `read`, a session read's
/// (id, working), since no event marks a turn's end.
pub fn implement_working(
    workstream: &str,
    newest: Option<&Session>,
    read: Option<(&str, bool)>,
    cx: &App,
) -> bool {
    let models = all(cx);
    let open_working = models.iter().any(|m| {
        m.read(cx).entry().is_some_and(|e| {
            e.workstream_id == workstream
                && e.stage == Stage::Implement
                && store::is_working(&e.view)
        })
    });
    let newest_open = newest.is_some_and(|n| {
        models
            .iter()
            .any(|m| m.read(cx).id() == n.id && m.read(cx).entry().is_some())
    });
    let newest_working = newest.is_some_and(|n| match read {
        Some((id, working)) if id == n.id => working,
        _ => n.working,
    });
    open_working || (!newest_open && newest_working)
}

/// Waits for a tracked send's `Ack` to settle by observing `SessionModel` instead of polling.
pub async fn wait_ack(model: Entity<SessionModel>, ticket: u64, cx: &mut AsyncApp) -> Ack {
    let (tx, mut rx) = unbounded_channel::<()>();
    let (obs_tx, rel_tx) = (tx.clone(), tx);
    let (_obs, _rel) = cx.update(|cx| {
        let obs = cx.observe(&model, move |_, _| {
            let _ = obs_tx.send(());
        });
        let rel = cx.observe_release(&model, move |_, _| {
            let _ = rel_tx.send(());
        });
        (obs, rel)
    });
    let weak = model.downgrade();
    drop(model);
    loop {
        let ack = cx.update(|cx| match weak.upgrade() {
            Some(model) => model.update(cx, |m, _| m.take_ack(ticket)),
            None => Ack::Dropped,
        });
        if !matches!(ack, Ack::Pending) {
            return ack;
        }
        if rx.recv().await.is_none() {
            return Ack::Dropped;
        }
    }
}
