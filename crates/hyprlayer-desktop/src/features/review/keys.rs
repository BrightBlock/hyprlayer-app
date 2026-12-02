//! `usePlanTracker(sessionId)`'s key: the plan a session builds, from a head read of its log. A
//! session's opening prompt never changes, so a key, once read, is kept for the run.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::Context;
use hyprlayer_client::session::transcript::ItemKind;
use hyprlayer_models::LogCursor;

use crate::features::session::ready;
use crate::features::session::rows;
use crate::features::session::store::{self, Read};
use crate::services::Services;

const HEAD: u32 = 50;
/// A read that named nothing yet waits this long before another, since renders ask for it.
const RETRY: Duration = Duration::from_secs(5);

pub struct PlanKeys {
    services: Services,
    /// `None`: the session names no plan.
    keys: HashMap<String, Option<String>>,
    /// When each unsettled session's read last started.
    reading: HashMap<String, Instant>,
}

impl PlanKeys {
    pub fn new(services: Services) -> Self {
        Self {
            services,
            keys: HashMap::new(),
            reading: HashMap::new(),
        }
    }

    /// `None` until read; the inner `None` is a session without a plan.
    pub fn get(&self, session: &str) -> Option<Option<&str>> {
        self.keys.get(session).map(Option::as_deref)
    }

    pub fn want(&mut self, session: &str, cx: &mut Context<Self>) {
        let recent = (self.reading.get(session)).is_some_and(|at| at.elapsed() < RETRY);
        if self.keys.contains_key(session) || recent {
            return;
        }
        self.reading.insert(session.to_string(), Instant::now());
        let id = session.to_string();
        self.services.call(
            {
                let id = id.clone();
                move |c| async move { c.list_session_turns(id, LogCursor::Empty, HEAD).await }
            },
            move |this: &mut Self, result, cx| {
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
                this.reading.remove(&id);
                let key = ready::referenced_plan(&items)
                    .or_else(|| rows::newest_plan(&items).map(|p| p.key));
                this.keys.insert(id, key);
                cx.notify();
            },
            cx,
        );
    }
}
