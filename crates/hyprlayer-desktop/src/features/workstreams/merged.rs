//! Root.tsx's archive on merge: with Settings › Git › Archive on merge on, the shown workstream
//! archives once its pull request merges.

use std::collections::HashSet;

use gpui::{Context, Subscription, Window};
use hyprlayer_core::pr::{PrLookup, PrState};

use crate::features::review::flow::{pr_query, PrQuery};
use crate::navigation::Navigation;

pub struct MergeWatch {
    workstream: String,
    pr: PrQuery,
    /// `autoArchivedRef`: each workstream archives once per run, whatever the archive's answer.
    archived: HashSet<String>,
    _subscriptions: [Subscription; 3],
}

impl Navigation {
    /// Watches the shown workstream's PR and archives it once merged. Another client archiving
    /// the same workstream is harmless: the server's archive returns an archived row as it is.
    pub(crate) fn follow_merge(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.merge_watch.as_ref().is_none_or(|w| w.workstream != id) {
            let (pr, changed) = pr_query(&self.services, id, cx);
            let archived = self
                .merge_watch
                .take()
                .map(|w| w.archived)
                .unwrap_or_default();
            self.merge_watch = Some(MergeWatch {
                workstream: id.to_string(),
                _subscriptions: [
                    changed,
                    cx.observe(&pr, |_, _, cx| cx.notify()),
                    cx.observe(&self.settings, |_, _, cx| cx.notify()),
                ],
                pr,
                archived,
            });
        }
        if self.merged_and_wanted(id, cx)
            && self
                .merge_watch
                .as_mut()
                .is_some_and(|w| w.archived.insert(id.to_string()))
        {
            self.archive_workstream(id, false, window, cx);
        }
    }

    fn merged_and_wanted(&self, id: &str, cx: &Context<Self>) -> bool {
        let wanted = (self.settings.read(cx).current(cx)).is_some_and(|s| s.git.archive_on_merge);
        let worktree = self.workstream(id, cx).is_some_and(|w| !w.item.is_folder());
        let merged = (self.merge_watch.as_ref())
            .and_then(|w| w.pr.read(cx).current(cx).and_then(PrLookup::known))
            .is_some_and(|pr| pr.state == PrState::Merged);
        wanted && worktree && merged
    }
}
