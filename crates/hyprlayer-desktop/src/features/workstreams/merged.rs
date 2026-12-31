//! Root.tsx's archive on merge: with Settings › Git › Archive on merge on, the shown workstream
//! archives once its pull request merges.

use std::collections::HashMap;

use gpui::{Context, Subscription, Window};
use hyprlayer_core::pr::{PrLookup, PrState};

use crate::features::review::flow::{PrQuery, pr_query};
use crate::navigation::Navigation;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Running,
    Archived,
    /// Failed on the PR read `read` (`Query::value_read`).
    Failed {
        read: u64,
    },
}

pub struct MergeWatch {
    workstream: String,
    pr: PrQuery,
    attempts: HashMap<String, Attempt>,
    _subscriptions: [Subscription; 3],
}

impl Navigation {
    /// Watches the shown workstream's PR and archives it once merged. Another client archiving
    /// the same workstream is harmless: the server's archive returns an archived row as it is.
    pub(crate) fn follow_merge(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .connection
            .read(cx)
            .client()
            .is_some_and(|c| c.server_features().archive_on_merge)
        {
            return;
        }
        if self.merge_watch.as_ref().is_none_or(|w| w.workstream != id) {
            let (pr, changed) = pr_query(&self.services, id, cx);
            // A new query counts its reads from zero, so a failure recorded against the old one
            // would hold off a retry for good; showing the workstream again retries it.
            let attempts = (self.merge_watch.take())
                .map(|w| w.attempts)
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, a)| !matches!(a, Attempt::Failed { .. }))
                .collect();
            self.merge_watch = Some(MergeWatch {
                workstream: id.to_string(),
                _subscriptions: [
                    changed,
                    cx.observe(&pr, |_, _, cx| cx.notify()),
                    cx.observe(&self.services.settings, |_, _, cx| cx.notify()),
                ],
                pr,
                attempts,
            });
        }
        let Some(read) = self.merged_read(id, cx) else {
            return;
        };
        let due = (self.merge_watch.as_ref()).is_some_and(|w| match w.attempts.get(id) {
            None => true,
            Some(Attempt::Failed { read: failed_on }) => read > *failed_on,
            Some(Attempt::Running | Attempt::Archived) => false,
        });
        if due {
            self.archive_on_merge(id, read, window, cx);
        }
    }

    fn archive_on_merge(
        &mut self,
        id: &str,
        read: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.note_attempt(id, Attempt::Running);
        let (target, id) = (id.to_string(), id.to_string());
        self.rpc(
            move |c| async move { c.archive_workstream(target, false).await },
            move |this, result, _, cx| match result {
                Ok(()) => {
                    this.note_attempt(&id, Attempt::Archived);
                    this.after_archive(&[id], cx);
                }
                Err(e) => {
                    this.note_attempt(&id, Attempt::Failed { read });
                    this.fail(&e, cx);
                }
            },
            window,
            cx,
        );
    }

    fn note_attempt(&mut self, id: &str, attempt: Attempt) {
        if let Some(watch) = self.merge_watch.as_mut() {
            watch.attempts.insert(id.to_string(), attempt);
        }
    }

    /// The PR read that found the shown workstream merged, while Archive on merge is on and the
    /// workstream has a worktree to archive.
    fn merged_read(&self, id: &str, cx: &Context<Self>) -> Option<u64> {
        let wanted = self.services.bootstrap.read(cx).current(cx).is_some()
            && self
                .app_settings(cx)
                .is_some_and(|s| s.git.archive_on_merge);
        let worktree = self.workstream(id, cx).is_some_and(|w| !w.item.is_folder());
        let pr = self.merge_watch.as_ref()?.pr.read(cx);
        let merged = (pr.current(cx).and_then(PrLookup::known))
            .is_some_and(|pr| pr.state == PrState::Merged);
        (wanted && worktree && merged).then(|| pr.value_read())
    }
}
