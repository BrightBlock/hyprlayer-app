//! Notifications runtime events earn: a goal's transitions (`goalBridge.ts`) and an agent's own
//! `notify_user`, `request_attention` and asks (`agentControlBridge.ts`).

use std::collections::HashMap;

use gpui::{App, Context, Global};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{GoalStep, UiRequest};

use crate::features::goals::notice::{self, Change};
use crate::features::session::store;
use crate::features::session::tab::SessionTab;
use crate::features::terminal::TerminalView;
use crate::navigation::Navigation;
use crate::notifications::{self, Source};
use crate::tabs::tree::SESSION;

/// The last change per live goal, so a notice reads one transition.
#[derive(Default)]
struct Seen(HashMap<String, Change>);

impl Global for Seen {}

/// An ask is worded as the desktop streaming its session words its own; anything else is the agent's.
fn post(
    settings: Option<&AppSettings>,
    ws: Source,
    agent: Option<String>,
    title: &str,
    body: String,
    cx: &mut App,
) {
    match agent {
        Some(agent) => notifications::needs_attention(settings, ws, &agent, cx),
        None => notifications::from_workstream(settings, ws, title, body, cx),
    }
}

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
                        ..
                    },
            } => {
                // The desktop streaming the session, or bound to the terminal, notifies on its own.
                let own = session_id.as_deref().is_some_and(|s| self.streams(s, cx))
                    || terminal_id.as_deref().is_some_and(|t| self.binds(t, cx));
                if !own {
                    self.agent_notice(workstream_id, title, body, session_id.clone(), cx);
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
        let auto_allowed = change.step == Some(GoalStep::Waiting)
            && change.reason.as_deref().is_some_and(|tool| {
                (self.session_model(session, cx))
                    .and_then(|m| m.read(cx).entry().map(|e| store::is_auto_allowed(e, tool)))
                    .unwrap_or(false)
            });
        let Some((title, body)) = found.filter(|_| !auto_allowed) else {
            return;
        };
        if self.session_visible(session, workstream, cx) {
            return;
        }
        let Some(ws) = self.workstream(workstream, cx) else {
            return;
        };
        let settings = self.services.settings.read(cx).view();
        let from = Source {
            id: &ws.item.id,
            title: &ws.item.title,
        };
        notifications::from_workstream(settings.as_ref(), from, &title, body, cx);
    }

    /// `isSessionVisible`: the window has focus and a shown tab of the workstream holds it.
    fn session_visible(&self, session: &str, workstream: &str, cx: &App) -> bool {
        notifications::window_active(cx)
            && (self.state.tabs.get(workstream).is_some_and(|tabs| {
                tabs.tabs.iter().any(|tab| {
                    tab.spec.kind == SESSION
                        && tab.spec.key.as_deref() == Some(session)
                        && self.shows(workstream, tab.id, cx)
                })
            }) || (self.lead_main_view(cx).and_then(|v| SessionTab::of(&v)))
                .is_some_and(|chat| chat.read(cx).session_id() == Some(session)))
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

    /// `notify`: a session's ask names its agent, once its row is found.
    fn agent_notice(
        &mut self,
        workstream: &str,
        title: &str,
        body: &str,
        session: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(ws) = self.workstream(workstream, cx) else {
            return;
        };
        let settings = self.services.settings.read(cx).view();
        let (title, body) = (title.to_string(), body.to_string());
        let client = self.services.connection.read(cx).client();
        let (Some(session), Some(client)) = (session, client) else {
            let from = Source {
                id: &ws.item.id,
                title: &ws.item.title,
            };
            return post(settings.as_ref(), from, None, &title, body, cx);
        };
        let id = ws.item.id.clone();
        let listed = self
            .services
            .io
            .spawn(async move { client.list_sessions(id).await });
        cx.spawn(async move |_, cx| {
            let agent = (listed.await.ok())
                .and_then(Result::ok)
                .and_then(|rows| rows.into_iter().find(|s| s.id == session))
                .map(|s| crate::format::agent_name(&s));
            cx.update(|cx| {
                let from = Source {
                    id: &ws.item.id,
                    title: &ws.item.title,
                };
                post(settings.as_ref(), from, agent, &title, body, cx);
            });
        })
        .detach();
    }
}
