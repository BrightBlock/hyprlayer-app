//! Agent PTY state detection (unhooked regex screen foot + hooked runtime reports) and notifications.

use gpui::{App, Context};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::{PtyAgent, PtyAgentState};

use super::{Detected, Kind, TerminalView};
use crate::features::session::tools::{Naming, asked_line};
use crate::features::system::notices::{tell, told, untell};
use crate::features::terminal::detect::{self, AgentState};
use crate::features::terminal::kind;
use crate::navigation::{ShellServices, Toast, Tone};
use crate::notifications::{self, Need};
use crate::notify::{About, Ask};
use crate::tabs::kinds::{self, Change, TabUpdate};

/// An agent PTY, whose state its output tells while no hooks report it.
pub(super) fn watches(kind: &Kind) -> bool {
    matches!(kind, Kind::Agent { .. } | Kind::Attach { .. })
}

impl TerminalView {
    /// `onDetectEvent`: updates state and resets the quiet timer once per batch.
    pub(super) fn flush_state(&mut self, cx: &mut Context<Self>) {
        if self.detected.is_none() {
            return;
        }
        self.settle(false, cx);
        self.quiet = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(detect::QUIET).await;
            let _ = this.update(cx, |this, cx| this.settle(true, cx));
        }));
    }

    /// `recompute`: a change repaints the dot, and a block notifies.
    fn settle(&mut self, quiet: bool, cx: &mut Context<Self>) {
        let Some(prev) = self.detected else {
            return;
        };
        let engine = self.detect_engine(cx);
        // The screen as painted: frames repaint changed rows in place, so output appended
        // since a redraw would still hold the lines it erased.
        let screen = self.screen.active_text().unwrap_or_default().join("\n");
        let next = detect::detect(&engine, &screen, quiet, prev);
        self.detected = Some(next);
        if next == prev {
            return;
        }
        let blocked = next == AgentState::Blocked;
        cx.emit(Detected);
        if blocked {
            let asked = detect::asked(&screen);
            self.notify_blocked(&engine, Need::Answer, &asked, cx);
        } else if let (AgentState::Blocked, false, Some(terminal)) = (
            prev,
            self.listed(cx).is_some_and(|a| a.hooked),
            &self.terminal,
        ) {
            untell(terminal, cx);
        }
    }

    fn listed(&self, cx: &App) -> Option<PtyAgent> {
        let (place, terminal) = self.place.as_ref().zip(self.terminal.as_ref())?;
        cx.try_global::<crate::services::Services>()?
            .pty_agent(&place.workstream, terminal, cx)
    }

    /// `rt.engine.id`: an attached PTY's engine is its listing's.
    fn detect_engine(&self, cx: &App) -> String {
        match &self.kind {
            Kind::Attach { terminal } => (self.place.as_ref())
                .zip(cx.try_global::<crate::services::Services>())
                .and_then(|(place, services)| services.pty_agent(&place.workstream, terminal, cx))
                .map(|a| a.engine_id)
                .unwrap_or_default(),
            kind => kind.engine().to_string(),
        }
    }

    /// The server reports only hooked agents, so its first report for this PTY retires the regex.
    pub(super) fn follow_agent(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        if !watches(&self.kind) {
            return;
        }
        if let RuntimeEvent::PtyAgentChanged {
            terminal_id,
            engine_id,
            state,
            provider_session_id,
            activity,
            ..
        } = event
            && self.terminal.as_deref() == Some(terminal_id.as_str())
        {
            if let Some(session) = provider_session_id {
                self.follow_session(session, cx);
                self.conversed |= past_start(*state);
            }
            if *state != PtyAgentState::Exited {
                self.come_back(cx);
            }
            self.reported_state(engine_id, *state, activity.as_deref(), cx);
        }
    }

    /// `reconcilePtyAgents`: a report missed while the link was down still gets its blocked edge.
    pub(super) fn reconcile_agent(&mut self, cx: &mut Context<Self>) {
        if !watches(&self.kind) {
            return;
        }
        let (Some(terminal), Some(client)) = (self.terminal.clone(), self.client(cx)) else {
            return;
        };
        let listed = self
            .io
            .spawn(async move { client.list_pty_agents(None).await });
        cx.spawn(async move |this, cx| {
            let agent = (listed.await.ok().and_then(Result::ok).into_iter().flatten())
                .find(|a| a.terminal_id == terminal && a.state != PtyAgentState::Exited);
            if let Some(a) = agent {
                let _ = this.update(cx, |this, cx| {
                    if let Some(session) = &a.provider_session_id {
                        this.follow_session(session, cx);
                        this.conversed |= past_start(a.state);
                    }
                    this.come_back(cx);
                    if a.hooked {
                        this.reported_state(&a.engine_id, a.state, a.activity.as_deref(), cx)
                    }
                });
            }
        })
        .detach();
    }

    /// `/clear` and codex's `/new` move the agent to another conversation, which a Restart
    /// resumes; once its agent stops, the server lists it nowhere to say so.
    /// The tab keeps it too, so a Restart after this client restarts still resumes it.
    pub(super) fn follow_session(&mut self, session: &str, cx: &mut Context<Self>) {
        if self.session.as_deref() == Some(session) {
            return;
        }
        self.session = Some(session.to_string());
        self.conversed = false;
        if let Some(place) = self.place.as_mut() {
            place.spec.session = self.session.clone();
            kinds::update(
                place,
                TabUpdate {
                    session: self.session.clone(),
                    ..Default::default()
                },
                cx,
            );
        }
    }

    fn reported_state(
        &mut self,
        engine: &str,
        state: PtyAgentState,
        activity: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.detected.take().is_some() {
            self.quiet = None;
            cx.emit(Detected);
        }
        let blocked = |s: PtyAgentState| {
            matches!(
                s,
                PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
            )
        };
        let was = self.reported.replace(state);
        if blocked(state) && !was.is_some_and(blocked) {
            let activity = activity.unwrap_or_default();
            let question = activity.strip_prefix("AskUserQuestion").map(str::trim);
            match state {
                PtyAgentState::AwaitingQuestion => {
                    self.notify_blocked(engine, Need::Question, question.unwrap_or_default(), cx)
                }
                _ if question.is_some() => {
                    self.notify_blocked(engine, Need::Question, question.unwrap_or_default(), cx)
                }
                _ => {
                    let asked = match activity.split_once(' ') {
                        _ if activity.is_empty() => String::new(),
                        Some((tool, target)) => asked_line(tool, target, Naming::default()),
                        None => asked_line(activity, "", Naming::default()),
                    };
                    self.notify_blocked(engine, Need::Permission, &asked, cx)
                }
            }
        }
    }

    /// Left open, an action's tab would relaunch a bare CLI without its prompt.
    pub(super) fn action_failed(&self, cx: &mut App) {
        let Some(place) = &self.place else {
            return;
        };
        let Some(nav) = cx
            .try_global::<ShellServices>()
            .and_then(|s| s.nav.upgrade())
        else {
            return;
        };
        let settings = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.app_settings(cx));
        let label = kind::engine_label(self.kind.engine(), settings.as_ref());
        let toast = Toast::new(format!("{} didn't start", place.spec.title), Tone::Bad).body(
            format!("{label} failed to launch. Check that it is installed."),
        );
        nav.update(cx, |n, cx| n.show_toast(toast, cx));
        kinds::request(place, Change::Close, cx);
    }

    fn notify_blocked(&self, engine: &str, need: Need, what: &str, cx: &mut App) {
        let Some(place) = &self.place else {
            return;
        };
        let Some(services) = cx.try_global::<crate::services::Services>() else {
            return;
        };
        let shown = (cx.try_global::<ShellServices>())
            .and_then(|s| s.nav.upgrade())
            .is_some_and(|n| n.read(cx).shows(&place.workstream, place.tab, cx));
        if notifications::window_active(cx) && shown {
            return;
        }
        let settings = services.app_settings(cx);
        let Some(ws) = (settings.as_ref())
            .is_none_or(|s| s.multiplexer.notify_on_blocked)
            .then(|| services.workstream(&place.workstream, cx))
            .flatten()
        else {
            return;
        };
        if let Some(terminal) = &self.terminal {
            if told(terminal, cx) {
                return;
            }
            tell(terminal, cx);
        }
        let label = (self.listed(cx).and_then(|a| a.title))
            .unwrap_or_else(|| kind::engine_label(engine, settings.as_ref()));
        let from = notifications::Source {
            id: &ws.item.id,
            by: notifications::By::Workstream(&ws.item.title),
            about: (self.terminal.clone()).map_or(About::Workstream, |terminal_id| {
                About::Terminal { terminal_id }
            }),
            ask: Some(Ask { request: None }),
        };
        notifications::needs_attention(settings.as_ref(), from, &label, need, what, cx);
    }

    pub(crate) fn asks(&self) -> Option<bool> {
        match self.detected {
            _ if self.exited.is_some() => Some(false),
            Some(state) if self.quiet.is_some() => Some(state == AgentState::Blocked),
            _ => None,
        }
    }

    /// An unhooked agent's state as its screen reads; `None` while hooks report it.
    pub fn detected(&self) -> Option<AgentState> {
        self.detected
    }
}

/// A state after the agent's start and before its exit: it is running its conversation.
fn past_start(state: PtyAgentState) -> bool {
    !matches!(state, PtyAgentState::Starting | PtyAgentState::Exited)
}
