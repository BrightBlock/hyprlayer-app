//! `actionAgent.ts`: an app action (Commit, Ship) run in the default engine's agent tab.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, Context, Global};
use hyprlayer_core::settings::{AppSettings, DEFAULT_ENGINE_ID};
use hyprlayer_core::{RuntimeEvent, Stage};
use hyprlayer_models::{PtyAgentState, PtyFirstPrompt, PtyLaunchSession};

use super::detect::AgentState;
use super::kind::agent_tab;
use crate::navigation::{Navigation, Route};
use crate::tabs::tree::{Tab, TabSpec};

/// `PROMPT_WINDOW_MS`: the server waits this long for a TUI to take its first prompt.
const PROMPT_WINDOW: Duration = Duration::from_secs(60);

/// By (workstream, tab): the launch its view starts with, and when the action launched.
#[derive(Default)]
struct Launches {
    pending: HashMap<(String, u32), PtyLaunchSession>,
    at: HashMap<(String, u32), Instant>,
    /// Terminals a hooked agent reported working in: `ptyAgent.started`, which never unsets.
    started: HashSet<String>,
}

impl Global for Launches {}

/// `actionEngine`: only claude's launch applies a stage's guardrails.
pub fn action_engine(settings: &AppSettings, stage: Stage) -> Option<String> {
    (settings.multiplexer.action_engine())
        .filter(|engine| stage == Stage::General || engine == DEFAULT_ENGINE_ID)
}

/// A closed tab's id is reused, so its launch must not reach the next tab given it.
pub(super) fn forget(workstream: &str, tab: u32, cx: &mut App) {
    if cx.has_global::<Launches>() {
        let (launches, key) = (cx.global_mut::<Launches>(), (workstream.to_string(), tab));
        launches.pending.remove(&key);
        launches.at.remove(&key);
    }
}

/// `setPtyTabStarted`: a hooked agent's working report starts its tab, keystroke or not.
pub fn follow_started(event: &RuntimeEvent, cx: &mut App) {
    if let RuntimeEvent::PtyAgentChanged {
        terminal_id,
        state: PtyAgentState::Working,
        ..
    } = event
    {
        cx.default_global::<Launches>()
            .started
            .insert(terminal_id.clone());
    }
}

/// The first prompt a just-opened action tab launches with; taken once.
pub(super) fn take_launch(workstream: &str, tab: u32, cx: &mut App) -> Option<PtyLaunchSession> {
    let key = (workstream.to_string(), tab);
    cx.try_global::<Launches>()?;
    cx.global_mut::<Launches>().pending.remove(&key)
}

impl Navigation {
    /// `launchActionInCli`: false leaves the action to a native chat.
    pub fn launch_action_in_cli(
        &mut self,
        workstream: &str,
        stage: Stage,
        title: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = self.services.settings.read(cx).view();
        let Some(engine) = settings.and_then(|s| action_engine(&s, stage)) else {
            return false;
        };
        let Some(project) = self.workstream(workstream, cx).map(|w| w.item.project_path) else {
            return false;
        };
        // Prompts are one-offs; a stage action has one run at a time, as its native tab does.
        let keyed = stage != Stage::General;
        let running = (self.state.tabs.get(workstream))
            .and_then(|t| {
                t.tabs
                    .iter()
                    .find(|t| keyed && t.spec.action == Some(stage) && self.busy(workstream, t, cx))
            })
            .map(|t| t.id);
        if let Some(id) = running {
            self.tabs(workstream).focus_tab(id);
            self.go(Route::workstream(&project, workstream), cx);
            self.save();
            cx.notify();
            return true;
        }
        let spec = TabSpec {
            action: keyed.then_some(stage),
            ..agent_tab(&engine, title.to_string())
        };
        let Some(tab) = self.open_tab(workstream, spec, cx) else {
            return false;
        };
        // Never saved, so a relaunch can't send it again.
        let launch = PtyLaunchSession {
            first_prompt: Some(PtyFirstPrompt {
                stage,
                input: String::new(),
                attached_docs: Vec::new(),
            }),
            ..Default::default()
        };
        let launches = cx.default_global::<Launches>();
        let key = (workstream.to_string(), tab);
        launches.pending.insert(key.clone(), launch);
        launches.at.insert(key, Instant::now());
        true
    }

    /// `busy`: working or blocked, or not yet started within the prompt window.
    fn busy(&self, workstream: &str, tab: &Tab, cx: &App) -> bool {
        let reported = self.tab_pty_agent(workstream, tab, cx);
        let live = matches!(
            reported.as_ref().map(|a| a.state),
            Some(
                PtyAgentState::Working
                    | PtyAgentState::AwaitingPermission
                    | PtyAgentState::AwaitingQuestion
            )
        ) || matches!(
            self.tab_detected(workstream, tab.id, cx),
            Some(AgentState::Working | AgentState::Blocked)
        );
        let launches = cx.try_global::<Launches>();
        // A reply also counts, for a working report sent before this client listened.
        let started = reported.is_some_and(|a| {
            a.last_reply.is_some() || launches.is_some_and(|l| l.started.contains(&a.terminal_id))
        });
        let fresh = (launches.and_then(|l| l.at.get(&(workstream.to_string(), tab.id))))
            .is_some_and(|at| at.elapsed() < PROMPT_WINDOW);
        live || (!started && fresh)
    }
}
