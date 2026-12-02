//! `usePlanTracker(sessionId)`'s key: the plan a session builds, from a head read of its log. A
//! session's opening prompt never changes, so a key, once read, is kept for the run.

use std::collections::{HashMap, HashSet};

use gpui::Context;
use hyprlayer_client::session::transcript::ItemKind;
use hyprlayer_models::LogCursor;

use crate::features::session::ready;
use crate::features::session::rows;
use crate::features::session::store::{self, Read};
use crate::services::Services;

const HEAD: u32 = 50;

pub struct PlanKeys {
    services: Services,
    /// `None`: the session names no plan.
    keys: HashMap<String, Option<String>>,
    reading: HashSet<String>,
}

impl PlanKeys {
    pub fn new(services: Services) -> Self {
        Self {
            services,
            keys: HashMap::new(),
            reading: HashSet::new(),
        }
    }

    /// `None` until read; the inner `None` is a session without a plan.
    pub fn get(&self, session: &str) -> Option<Option<&str>> {
        self.keys.get(session).map(Option::as_deref)
    }

    pub fn want(&mut self, session: &str, cx: &mut Context<Self>) {
        if self.keys.contains_key(session) || !self.reading.insert(session.to_string()) {
            return;
        }
        let id = session.to_string();
        self.services.call(
            {
                let id = id.clone();
                move |c| async move { c.list_session_turns(id, LogCursor::Empty, HEAD).await }
            },
            move |this: &mut Self, result, cx| {
                this.reading.remove(&id);
                let turns = match result {
                    Ok(turns) => turns,
                    Err(e) => {
                        return log::warn!("reading session {id}'s plan failed: {}", e.message)
                    }
                };
                let read = Read {
                    entries: turns.entries,
                    cursor: turns.next_cursor,
                    revs: None,
                    open: None,
                };
                let items = store::fold_log(&read, &[], 0, None).view.items;
                // Before its first prompt lands a session names nothing yet; a later want reads again.
                if !items
                    .iter()
                    .any(|it| matches!(it.kind, ItemKind::User { .. }))
                {
                    return;
                }
                let key = ready::referenced_plan(&items)
                    .or_else(|| rows::newest_plan(&items).map(|p| p.key));
                this.keys.insert(id, key);
                cx.notify();
            },
            cx,
        );
    }
}
