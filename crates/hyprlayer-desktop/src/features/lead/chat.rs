//! The Lead's chat: one per Lead workstream, shown only in the board's panel and kept outside the
//! workstream's tabs. Every way in to a Lead ends in `Navigation::show_lead`.

use gpui::{AnyView, App, Context, Entity, Window};
use hyprlayer_models::LeadView;

use crate::features::session::drafts::{self, Drafts, SavedDrafts};
use crate::features::session::tab::SessionTab;
use crate::navigation::{Navigation, Route};
use crate::tabs::seed::running;
use crate::tabs::tree::{AttachedDoc, LEAD_CHAT, PAST_LEAD, SESSION, Tab, TabSpec};

const TITLE: &str = "Lead Engineer";

/// A past Lead's chat, read in the panel until the panel folds or the current one is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastLead {
    pub project: String,
    pub workstream: String,
    pub session: String,
}

// WHY: older versions kept the Lead's chat in a tab, which can outlive every row that names it.
pub(crate) fn is_lead_title(spec: &TabSpec) -> bool {
    spec.kind == SESSION && spec.title == TITLE
}

fn chat(session: Option<String>) -> TabSpec {
    TabSpec {
        kind: SESSION.into(),
        key: session,
        title: TITLE.into(),
        adopted: true,
        ..Default::default()
    }
}

impl Navigation {
    pub(crate) fn is_lead_workstream(&self, workstream: &str, cx: &App) -> bool {
        self.workstream(workstream, cx).is_some_and(|w| w.item.lead)
    }

    pub(crate) fn is_lead_chat(&self, workstream: &str, spec: &TabSpec, cx: &App) -> bool {
        let Some(id) = running(spec).filter(|_| spec.kind == SESSION) else {
            return false;
        };
        let leads = self.leads.read(cx).last().into_iter().flatten();
        let rows = self.sessions.read(cx).last().into_iter().flatten();
        leads
            .filter(|l| l.workstream_id.as_deref() == Some(workstream))
            .any(|l| l.session_id.as_deref() == Some(id) || l.replaced.iter().any(|r| r == id))
            || rows.filter(|a| a.session.id == id).any(|a| a.session.lead)
    }

    /// The Lead's chat is expanded over the board of `workstream`'s project.
    pub(crate) fn shows_lead(&self, workstream: &str, cx: &App) -> bool {
        self.lead_main_workstream(cx).as_deref() == Some(workstream)
    }

    /// The tabs open in the Lead's workstream, less an unstarted agent with nothing typed.
    pub(crate) fn ordinary_tabs(&self, workstream: &str, cx: &App) -> Vec<&Tab> {
        (self.state.tabs.get(workstream).into_iter())
            .flat_map(|t| &t.tabs)
            .filter(|t| !is_lead_title(&t.spec))
            .filter(|t| {
                let unstarted = t.spec.kind == SESSION && t.spec.key.is_none();
                let view = self.built_view(workstream, t.id);
                !unstarted
                    || !t.spec.docs.is_empty()
                    || self.drafted(&drafts::tab(workstream, t.id), cx)
                    || (view.and_then(|v| SessionTab::of(&v)))
                        .is_some_and(|tab| tab.read(cx).holds_typed(cx))
            })
            .collect()
    }

    pub(crate) fn holds_ordinary_tab(&self, workstream: &str, cx: &App) -> bool {
        !self.ordinary_tabs(workstream, cx).is_empty()
    }

    /// Opens the board of the Lead's project with its chat in the expanded panel: the current
    /// Lead's, or `session`'s when that is a past one. With no Lead and nothing unsent there is no
    /// chat to expand, so the board's ask bar takes the keyboard.
    pub(crate) fn show_lead(
        &mut self,
        workstream: &str,
        session: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.workstream(workstream, cx).map(|w| w.item.project_path) else {
            return;
        };
        let lead = self.lead_for(&project, cx);
        let seated = lead.as_ref().and_then(|l| l.session_id.as_deref());
        let past = session.filter(|id| Some(*id) != seated).map(|id| PastLead {
            project: project.clone(),
            workstream: workstream.to_string(),
            session: id.to_string(),
        });
        let opens = past.is_some()
            || seated.is_some()
            || lead.is_none()
            || self.keeps_lead_draft(&project, cx);
        self.read_past_lead(past, cx);
        self.state.lead.set_expanded(&project, opens);
        self.save();
        let board = Route::project(&project);
        self.go_page(board.clone(), cx);
        // WHY: the shell takes the keyboard after a route change, and here the panel takes it.
        self.refocus &= self.route != board;
        let props = self.lead_dock_props();
        self.lead_dock.update(cx, |d, cx| {
            d.sync(props, cx);
            d.attend(opens, cx);
        });
        cx.notify();
    }

    pub(crate) fn read_past_lead(&mut self, past: Option<PastLead>, cx: &mut Context<Self>) {
        if self.lead_past == past {
            return;
        }
        if let Some(old) = std::mem::replace(&mut self.lead_past, past) {
            self.forget_view(&old.workstream, PAST_LEAD);
            cx.defer(crate::features::session::live::released);
        }
    }

    pub(crate) fn fold_lead(&mut self, project: &str, cx: &mut Context<Self>) {
        self.state.lead.set_expanded(project, false);
        self.read_past_lead(None, cx);
        self.save();
        cx.notify();
    }

    pub(crate) fn past_lead_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyView> {
        let PastLead {
            workstream,
            session,
            ..
        } = self.lead_past.clone()?;
        Some(self.lead_view(&workstream, PAST_LEAD, chat(Some(session)), window, cx))
    }

    fn lead_view(
        &mut self,
        workstream: &str,
        id: u32,
        spec: TabSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyView {
        self.tab_view(workstream, &Tab { id, pane: 0, spec }, window, cx)
    }

    /// The panel's chat for `lead`, built on demand; none while there is no Lead and nothing
    /// unsent. Once built it follows the seat itself.
    pub(super) fn lead_chat(
        &mut self,
        lead: &LeadView,
        can_build: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyView> {
        let ws = lead.workstream_id.as_deref()?;
        if let Some(view) = self.built_view(ws, LEAD_CHAT) {
            let shown = SessionTab::of(&view)?;
            let tab = shown.read(cx);
            let stays = lead.session_id.is_some() || tab.emptied_lead() || tab.is_clearing(lead);
            return stays.then_some(view);
        }
        let held = self.state.lead_chats.get(ws).cloned();
        let gone = (held.as_ref().and_then(|c| c.key.clone()))
            .filter(|id| lead.session_id.as_ref() != Some(id));
        if gone
            .as_ref()
            .is_some_and(|id| lead.session_id.is_none() && !lead.replaced.contains(id))
        {
            return None;
        }
        if let Some(id) = &gone {
            self.carry_draft(id, &drafts::tab(ws, LEAD_CHAT), cx);
        }
        let mut spec = held.unwrap_or_else(|| chat(None));
        if gone.is_some() {
            spec.unbind();
        }
        // WHY: an unstarted chat with something unsent takes the Lead itself, and brings that along.
        if spec.key.is_none() && !self.holds_lead_draft(ws, &spec, cx) {
            spec = chat(Some(lead.session_id.clone()?));
        }
        if !can_build {
            return None;
        }
        self.state.lead_chats.insert(ws.to_string(), spec.clone());
        self.save();
        Some(self.lead_view(ws, LEAD_CHAT, spec, window, cx))
    }

    fn drafts(&self, cx: &App) -> Option<Entity<Drafts>> {
        cx.try_global::<SavedDrafts>().map(|d| d.0.clone())
    }

    fn draft_key(&self, of: &str, cx: &App) -> String {
        drafts::key(&self.connection.read(cx).target().name(), of)
    }

    fn drafted(&self, of: &str, cx: &App) -> bool {
        let key = self.draft_key(of, cx);
        self.drafts(cx)
            .is_some_and(|d| !d.read(cx).get(&key).is_empty())
    }

    fn carry_draft(&self, from: &str, to: &str, cx: &mut App) {
        let (from, to) = (self.draft_key(from, cx), self.draft_key(to, cx));
        if let Some(drafts) = self.drafts(cx) {
            drafts.update(cx, |d, _| {
                d.carry(&from, &to);
                d.flush();
            });
        }
    }

    fn holds_lead_draft(&self, workstream: &str, spec: &TabSpec, cx: &App) -> bool {
        !spec.docs.is_empty() || self.drafted(&drafts::tab(workstream, LEAD_CHAT), cx)
    }

    /// Something unsent waits in the panel for the project's next Lead.
    pub(crate) fn keeps_lead_draft(&self, project: &str, cx: &App) -> bool {
        let Some(lead) = self
            .lead_for(project, cx)
            .filter(|lead| lead.session_id.is_none())
        else {
            return false;
        };
        let Some(ws) = lead.workstream_id.as_deref() else {
            return false;
        };
        let held = self.state.lead_chats.get(ws);
        let view = self.built_view(ws, LEAD_CHAT);
        if let Some(tab) = view.and_then(|v| SessionTab::of(&v)) {
            return tab.read(cx).holds_typed(cx) || held.is_some_and(|c| !c.docs.is_empty());
        }
        let cleared = (held.and_then(|c| c.key.as_ref())).filter(|id| lead.replaced.contains(id));
        self.holds_lead_draft(ws, held.unwrap_or(&TabSpec::default()), cx)
            || cleared.is_some_and(|id| self.drafted(id, cx))
    }

    /// Takes a Lead's chat out of the tabs an older version kept it in, with what was unsent there.
    pub(crate) fn take_lead_tabs(&mut self, cx: &mut Context<Self>) {
        let leads: Vec<LeadView> = self.leads.read(cx).last().cloned().unwrap_or_default();
        for (ws, lead) in (leads.iter()).filter_map(|l| Some((l.workstream_id.as_deref()?, l))) {
            let chats: Vec<String> = (self.state.tabs.get(ws).into_iter())
                .flat_map(|t| {
                    let open = t.tabs.iter().map(|t| &t.spec);
                    open.chain(t.archived.iter().map(|a| &a.spec))
                })
                .filter(|s| self.is_lead_chat(ws, s, cx))
                .filter_map(|s| s.key.clone())
                .collect();
            let Some(tabs) = self.state.tabs.get_mut(ws) else {
                continue;
            };
            // WHY: while the Lead is off the server names no replaced Leads, and only their title tells.
            let moved = tabs.remove_chats(|s| {
                is_lead_title(s) || s.key.as_ref().is_some_and(|id| chats.contains(id))
            });
            if moved.is_empty() {
                continue;
            }
            self.keep_moved(ws, lead, moved, cx);
        }
    }

    fn keep_moved(
        &mut self,
        ws: &str,
        lead: &LeadView,
        moved: Vec<(u32, TabSpec)>,
        cx: &mut Context<Self>,
    ) {
        for (id, _) in &moved {
            self.forget_view(ws, *id);
        }
        let (sitting, emptied): (Vec<_>, Vec<_>) =
            moved.into_iter().partition(|(_, spec)| spec.key.is_some());
        let mut unsent: Vec<(u32, TabSpec)> = (emptied.into_iter())
            .filter(|(id, s)| !s.docs.is_empty() || self.drafted(&drafts::tab(ws, *id), cx))
            .collect();
        unsent.sort_by_key(|(id, _)| *id);
        for (id, _) in &unsent {
            self.carry_draft(&drafts::tab(ws, *id), &drafts::tab(ws, LEAD_CHAT), cx);
        }
        let seated = (sitting.iter())
            .find(|(_, s)| s.key == lead.session_id)
            .or_else(|| {
                (sitting.iter())
                    .filter(|(_, s)| s.key.as_ref().is_some_and(|id| self.drafted(id, cx)))
                    .max_by_key(|(id, _)| *id)
            })
            .map(|(_, spec)| spec.clone());
        let docs: Vec<AttachedDoc> = (unsent.iter().map(|(_, s)| s).chain(&seated))
            .flat_map(|s| s.docs.clone())
            .collect();
        let held = self.state.lead_chats.remove(ws);
        let mut kept = match unsent.last() {
            Some((_, newest)) => {
                let mut spec = held.unwrap_or_else(|| TabSpec {
                    picks: newest.picks.clone(),
                    dismissed_docs: newest.dismissed_docs.clone(),
                    ..chat(None)
                });
                spec.unbind();
                Some(spec)
            }
            None => held.or(seated.map(|s| TabSpec {
                adopted: true,
                mode: None,
                ..s
            })),
        };
        if let Some(spec) = &mut kept {
            docs.iter().for_each(|d| spec.attach_doc(d.clone()));
        }
        if let Some(spec) = kept {
            self.state.lead_chats.insert(ws.to_string(), spec);
        }
        self.tabs_rev += 1;
        self.tab_activity_rev += 1;
        self.save();
        cx.notify();
    }
}
