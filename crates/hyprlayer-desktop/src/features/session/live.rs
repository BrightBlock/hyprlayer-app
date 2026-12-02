//! The session models this client has open, by session id: `useSession(id)`'s entry, for
//! surfaces outside the tab. A tab or a tab-less restore holds each; observe the global to hear
//! of a newly opened one.

use std::collections::HashMap;

use gpui::{App, AppContext as _, Entity, Global, WeakEntity};
use hyprlayer_core::models::Session;

use super::drafts;
use super::kept::Kept;
use super::model::{SessionModel, Watch};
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
    let model =
        cx.new(|cx| SessionModel::open(session, unsent, connection, io, watch.clone(), kept, cx));
    watch.update(cx, |w, _| w.track(&model));
    register(&session.id, &model, cx);
    Some(model)
}

/// After a holder lets a model go, the server stops counting this client a viewer of it.
pub fn released(cx: &mut App) {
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
