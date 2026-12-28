use std::collections::HashMap;

use gpui::{App, Context, Entity, Subscription};
use hyprlayer_models::{LeadMessage, LeadMessageReceipt, LeadThread};

use super::super::rows;
use super::Transcript;
use crate::events::{self, Topic};
use crate::features::lead::threads::read_thread;
use crate::query::{Query, fetch};
use crate::services::Services;

type Thread = Entity<Query<String, Option<LeadThread>>>;

#[derive(Default)]
pub(super) struct LettersSent(HashMap<String, (Thread, Subscription)>);

impl LettersSent {
    pub(super) fn find(&self, receipt: &LeadMessageReceipt, cx: &App) -> Option<LeadMessage> {
        let (thread, _) = self.0.get(&receipt.thread_id)?;
        (thread.read(cx).last()?.as_ref()?.messages.iter())
            .find(|message| message.id == receipt.id)
            .cloned()
    }
}

impl Transcript {
    pub(super) fn follow_letters(&mut self, cx: &mut Context<Self>) {
        let Some(services) = cx.try_global::<Services>().cloned() else {
            return;
        };
        let threads = (self.model.read(cx).entry())
            .map(|entry| rows::letter_threads(&entry.view.items))
            .unwrap_or_default();
        for id in threads {
            if self.letters.0.contains_key(&id) {
                continue;
            }
            let thread = services.scoped_query(
                id.clone(),
                &[Topic::LeadThreads],
                events::for_lead_thread(id.clone()),
                fetch(read_thread),
                cx,
            );
            let observe = cx.observe(&thread, |this, _, cx| this.rebuild(cx));
            self.letters.0.insert(id, (thread, observe));
        }
    }
}
