//! Notifications runtime events earn: a goal's transitions (`goalBridge.ts`) and an agent's own
//! `notify_user`, `request_attention` and asks (`agentControlBridge.ts`).

use std::collections::HashMap;

use gpui::{App, Context, Global};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::{NoticeAbout, UiRequest};

use crate::features::goals::notice::{self, Change};
use crate::features::session::ask;
use crate::features::session::tab::SessionTab;
use crate::features::session::tools::{self, Naming};
use crate::features::terminal::TerminalView;
use crate::navigation::{Navigation, Route};
use crate::notifications::{self, By, Source};
use crate::notify::{About, Target};
use crate::tabs::seed::{pty_tab, running};
use crate::tabs::tree::{LEAD_CHAT, SESSION, TabSpec};

/// The last change per live goal, so a notice reads one transition.
#[derive(Default)]
struct Seen(HashMap<String, Change>);

impl Global for Seen {}

impl Navigation {
    pub(crate) fn notify_runtime(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        match event {
            RuntimeEvent::GoalChanged {
                goal_id,
                session_id,
                workstream_id,
                status,
                step,
                pause_reason,
                end_reason,
                reason,
                ..
            } => {
                let change = Change {
                    status: *status,
                    step: *step,
                    pause_reason: *pause_reason,
                    end_reason: *end_reason,
                    reason: reason.clone(),
                };
                self.goal_changed(goal_id, session_id, workstream_id, change, cx);
            }
            RuntimeEvent::UiRequested {
                request:
                    UiRequest::Notify {
                        workstream_id,
                        title,
                        body,
                        session_id,
                        terminal_id,
                        about,
                        asking,
                        ..
                    },
            } => {
                // WHY: a view posts its own asks, and one on screen may still be attaching.
                let own = session_id.as_deref().is_some_and(|s| self.streams(s, cx))
                    || terminal_id.as_deref().is_some_and(|t| self.binds(t, cx))
                    || (session_id.as_deref().or(terminal_id.as_deref()))
                        .is_some_and(|id| self.on_screen(id, workstream_id, cx));
                let settings = self.services.settings.read(cx).view();
                let muted = asking.is_some()
                    && terminal_id.is_some()
                    && settings.is_some_and(|s| !s.multiplexer.notify_on_blocked);
                let seen = matches!(about, Some(NoticeAbout::MergeQueue { project_path })
                    if self.board_in_view(project_path, cx));
                if !own && !muted && !seen {
                    let about = (session_id
                        .clone()
                        .map(|session_id| About::Session { session_id }))
                    .or(terminal_id
                        .clone()
                        .map(|terminal_id| About::Terminal { terminal_id }))
                    .or(about.clone().map(About::from))
                    .unwrap_or(About::Workstream);
                    let tool = asking.as_ref().and_then(|a| a.tool.as_deref());
                    let named = tool.and_then(|t| Some((t, body.strip_prefix(t)?.trim())));
                    let body = named.map_or(body.clone(), |(tool, target)| {
                        tools::asked_line(tool, target, Naming::default())
                    });
                    self.agent_notice(workstream_id, title, &body, about, cx);
                }
            }
            _ => {}
        }
    }

    /// `onGoalChanged`: goal notices fire on every device, unless the session is in view.
    fn goal_changed(
        &mut self,
        goal: &str,
        session: &str,
        workstream: &str,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        let seen = &mut cx.default_global::<Seen>().0;
        let found = notice::notice(seen.get(goal), &change);
        if notice::ended(change.status) {
            seen.remove(goal);
        } else {
            seen.insert(goal.to_string(), change.clone());
        }
        let Some((title, body)) = found else {
            return;
        };
        if self.on_screen(session, workstream, cx) {
            return;
        }
        if change.asks() {
            // WHY: a server that announces asks sent this one, and an open chat posts its own.
            if self.server_announces_asks(cx) || self.streams(session, cx) {
                return;
            }
            let tool = !body.is_empty() && !body.contains(char::is_whitespace);
            let body = match tool {
                true => tools::asked_line(&body, "", Naming::default()),
                false => body,
            };
            let about = About::Session {
                session_id: session.to_string(),
            };
            return self.agent_notice(workstream, &title, &body, about, cx);
        }
        let about = About::Goal {
            session_id: session.to_string(),
        };
        self.agent_notice(workstream, &title, &body, about, cx);
    }

    fn server_announces_asks(&self, cx: &App) -> bool {
        (self.services.connection.read(cx).client())
            .is_some_and(|client| client.server_features().ask_notices)
    }

    fn board_in_view(&self, project: &str, cx: &App) -> bool {
        notifications::window_active(cx)
            && self.route == Route::project(project)
            && self.lead_main_workstream(cx).is_none()
            && !self.in_practice(cx)
    }

    fn on_screen(&self, id: &str, workstream: &str, cx: &App) -> bool {
        let in_tab = || {
            (self.state.tabs.get(workstream).into_iter())
                .flat_map(|t| &t.tabs)
                .any(|t| running(&t.spec) == Some(id) && self.shows(workstream, t.id, cx))
        };
        let in_panel = || {
            self.shows(workstream, LEAD_CHAT, cx)
                && (self.leads.read(cx).last().into_iter().flatten()).any(|l| {
                    l.workstream_id.as_deref() == Some(workstream)
                        && l.session_id.as_deref() == Some(id)
                })
        };
        let in_past = || {
            (self.lead_main_view(cx).and_then(|v| SessionTab::of(&v)))
                .is_some_and(|chat| chat.read(cx).session_id() == Some(id))
        };
        notifications::window_active(cx) && (in_tab() || in_panel() || in_past())
    }

    /// `isStreamingSession`: an open model of it, in a tab or the Lead's dock.
    fn streams(&self, session: &str, cx: &App) -> bool {
        self.session_model(session, cx).is_some()
            || self
                .lead_model(cx)
                .is_some_and(|m| m.read(cx).id() == session)
    }

    /// `isTerminalBound`: a built terminal view holds it.
    fn binds(&self, terminal: &str, cx: &App) -> bool {
        self.tab_views().into_iter().any(|view| {
            view.clone()
                .downcast::<TerminalView>()
                .is_ok_and(|v| v.read(cx).terminal_id() == Some(terminal))
        })
    }

    fn agent_notice(
        &mut self,
        workstream: &str,
        title: &str,
        body: &str,
        about: About,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.workstream(workstream, cx) else {
            return;
        };
        let settings = self.services.settings.read(cx).view();
        let from_lead = ws.item.lead
            && match &about {
                About::Session { session_id } | About::Goal { session_id } => {
                    let chat = TabSpec::keyed(SESSION, session_id.clone(), "");
                    self.is_lead_chat(workstream, &chat, cx)
                }
                About::Terminal { .. } => false,
                _ => true,
            };
        let project = self.project_name(&ws.item.project_path, cx);
        let by = match about {
            About::MergeQueue { .. } | About::Review { .. } => By::TitleItself,
            _ if from_lead => By::Lead { project: &project },
            _ => By::Workstream(&ws.item.title),
        };
        let from = Source {
            id: &ws.item.id,
            by,
            about,
        };
        let body = notifications::brief(body).unwrap_or_default();
        notifications::post(settings.as_ref(), from, title, body, cx);
    }

    pub(crate) fn open_returned(&mut self, ws: &str, cx: &mut Context<Self>) {
        if self.route.item() != Some(ws) && !self.shows_lead(ws, cx) {
            self.open_workstream(ws, cx);
        }
    }

    pub(crate) fn open_early_target(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.early_target.take() {
            self.open_target(target, cx);
        }
    }

    pub(crate) fn open_target(&mut self, target: Target, cx: &mut Context<Self>) {
        if self.workstreams.read(cx).last().is_none() {
            self.early_target = Some(target);
            return;
        }
        let ws = target.workstream_id;
        if let About::MergeQueue { project_path } = target.about {
            return self.open_queue_item(&project_path, &ws, cx);
        }
        if self.workstream(&ws, cx).is_none() {
            return;
        }
        self.uncover();
        match target.about {
            About::Session { session_id } => self.open_asking_session(&ws, session_id, cx),
            About::Terminal { terminal_id } => self.open_asking_terminal(&ws, &terminal_id, cx),
            About::Goal { session_id } => {
                self.open_asking_session(&ws, session_id, cx);
                if !self.is_lead_workstream(&ws, cx) {
                    self.show_goal(cx);
                }
            }
            About::Review { message_id } => {
                self.open_workstream(&ws, cx);
                (self.lead_reviews).update(cx, |r, cx| r.open_at(message_id, cx));
            }
            About::Workstream | About::MergeQueue { .. } => {
                self.open_workstream(&ws, cx);
                (self.lead_reviews).update(cx, |r, cx| r.open_for(&ws, cx));
            }
        }
        cx.notify();
    }

    fn open_queue_item(&mut self, project: &str, workstream: &str, cx: &mut Context<Self>) {
        if self.project(project, cx).is_none() {
            return;
        }
        self.uncover();
        self.fold_lead(project, cx);
        self.go(Route::project(project), cx);
        (self.board).update(cx, |b, cx| b.show_item(workstream.to_string(), cx));
        cx.notify();
    }

    fn uncover(&mut self) {
        self.set_overlay(None);
        self.reviewing = None;
        self.shown = None;
    }

    fn open_asking_session(&mut self, ws: &str, session: String, cx: &mut Context<Self>) {
        let spec = TabSpec::keyed(SESSION, &session, "");
        if self.is_lead_chat(ws, &spec, cx) {
            ask::want(&session, cx);
            return self.open_workstream(ws, cx);
        }
        let open = (self.state.tabs.get(ws))
            .and_then(|tabs| (tabs.tabs.iter()).find(|t| running(&t.spec) == Some(&session)))
            .map(|tab| tab.id);
        if let Some(tab) = open {
            ask::want(&session, cx);
            return self.show_tab(ws, tab, cx);
        }
        let listed = (self.sessions.read(cx).last().into_iter().flatten())
            .find(|a| a.session.id == session)
            .map(|a| (a.session.clone(), a.workstream.project_path.clone()));
        if let Some((row, project)) = listed {
            ask::want(&session, cx);
            return self.open_listed_session(&row, &project, cx);
        }
        self.open_workstream(ws, cx);
        self.open_ended_session(ws.to_string(), session, cx);
    }

    fn open_ended_session(&mut self, ws: String, session: String, cx: &mut Context<Self>) {
        let Some(client) = self.services.connection.read(cx).client() else {
            return;
        };
        let of = ws.clone();
        let read = (self.services.io).spawn(async move { client.list_sessions(of).await });
        cx.spawn(async move |this, cx| {
            let row = (read.await.ok())
                .and_then(Result::ok)
                .and_then(|rows| rows.into_iter().find(|s| s.id == session))
                .filter(|s| s.archived_at.is_none());
            let _ = this.update(cx, |this, cx| {
                let project = (this.workstream(&ws, cx))
                    .filter(|_| this.route.item() == Some(&ws))
                    .map(|w| w.item.project_path);
                if let Some((row, project)) = row.zip(project) {
                    ask::want(&row.id, cx);
                    this.shown = None;
                    this.open_session(&row, &project, cx);
                }
            });
        })
        .detach();
    }

    fn open_asking_terminal(&mut self, ws: &str, terminal: &str, cx: &mut Context<Self>) {
        let holds = |spec: &TabSpec| running(spec) == Some(terminal);
        let tabs = self.state.tabs.get(ws);
        let open = tabs.and_then(|t| t.tabs.iter().find(|t| holds(&t.spec)).map(|t| t.id));
        if let Some(tab) = open {
            return self.show_tab(ws, tab, cx);
        }
        let closed = tabs.and_then(|t| t.archived.iter().find(|a| holds(&a.spec)).map(|a| a.id));
        match (self.pty_agent(ws, terminal, cx), closed) {
            (Some(_), Some(tab)) => {
                self.tabs(ws).unarchive(tab);
                self.show_tab(ws, tab, cx);
            }
            (Some(agent), None) => self.reveal_tab(ws, pty_tab(agent), cx),
            (None, _) => self.open_workstream(ws, cx),
        }
    }
}
