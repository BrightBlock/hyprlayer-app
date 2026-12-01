//! The session models this client has open in a tab, by session id: `useSession(id)`'s entry,
//! for surfaces outside the tab. Observe the global to hear of a newly opened one.

use std::collections::HashMap;

use gpui::{App, Entity, Global, WeakEntity};

use super::model::SessionModel;

#[derive(Default)]
pub struct Live(HashMap<String, WeakEntity<SessionModel>>);

impl Global for Live {}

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
