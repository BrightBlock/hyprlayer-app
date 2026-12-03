//! `actionAgent.ts`: an app action (a prompt, review, Commit, Implement, Validate, Ship or Revise)
//! run in the default engine's agent tab.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{App, Context, Global, Window};
use hyprlayer_core::settings::{AppSettings, DEFAULT_ENGINE_ID};
use hyprlayer_core::{RuntimeEvent, Stage};
use hyprlayer_models::{PtyAgentState, PtyFirstPrompt, PtyLaunchSession};
use tokio::sync::oneshot;

use super::detect::AgentState;
use super::kind::agent_tab;
use super::view::TerminalView;
use crate::navigation::{Navigation, Route, Services};
use crate::tabs::tree::{Tab, TabSpec};

/// `PROMPT_WINDOW_MS`: the server waits this long for a TUI to take its first prompt.
const PROMPT_WINDOW: Duration = Duration::from_secs(60);

/// `ActionAgent`: what the action's first prompt carries, and its tab's title.
pub struct ActionAgent {
    pub stage: Stage,
    pub input: String,
    pub attached_docs: Vec<String>,
    pub title: String,
}

impl ActionAgent {
    pub fn new(stage: Stage, title: &str) -> Self {
        Self {
            stage,
            input: String::new(),
            attached_docs: Vec::new(),
            title: title.to_string(),
        }
    }

    pub fn input(self, input: String) -> Self {
        Self { input, ..self }
    }

    pub fn docs(self, attached_docs: Vec<String>) -> Self {
        Self {
            attached_docs,
            ..self
        }
    }
}

/// How many action agents' launches fail before they reach the server.
#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
pub static FAIL_ACTION_LAUNCHES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
pub(super) fn action_launch_fails() -> bool {
    use std::sync::atomic::Ordering;
    FAIL_ACTION_LAUNCHES
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

#[cfg(not(any(debug_assertions, feature = "drive-bridge", feature = "test-support")))]
pub(super) fn action_launch_fails() -> bool {
    false
}

/// `launchActionInCli`'s promise: whether the action's agent launched.
pub struct Launched(oneshot::Receiver<bool>);

impl Launched {
    fn now(launched: bool) -> Self {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(launched);
        Self(rx)
    }

    /// False too when the tab closed before its launch replied.
    pub async fn wait(self) -> bool {
        self.0.await.unwrap_or(false)
    }
}

/// `launchActionInCli` from outside the navigation; `None` leaves the action to a native chat.
pub fn launch_in_cli(workstream: &str, action: ActionAgent, cx: &mut App) -> Option<Launched> {
    let nav = cx.try_global::<Services>()?.nav.upgrade()?;
    nav.update(cx, |n, cx| n.launch_action_in_cli(workstream, action, cx))
}

/// Whether Settings send `stage`'s action to the default engine, as `launchActionInCli` decides.
pub fn runs_in_cli(stage: Stage, cx: &App) -> bool {
    let nav = cx.try_global::<Services>().and_then(|s| s.nav.upgrade());
    let settings = nav.and_then(|nav| nav.read(cx).services.settings.read(cx).view());
    settings.is_some_and(|s| action_engine(&s, stage).is_some())
}

/// By (workstream, tab): the launch its view starts with, and when the action launched.
#[derive(Default)]
struct Launches {
    pending: HashMap<(String, u32), (PtyLaunchSession, oneshot::Sender<bool>)>,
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

/// Whether an action tab still waits for its view to take its launch.
pub fn launches_pending(cx: &App) -> bool {
    cx.try_global::<Launches>()
        .is_some_and(|l| !l.pending.is_empty())
}

/// The first prompt a just-opened action tab launches with, and where its outcome goes; taken once.
pub(super) fn take_launch(
    workstream: &str,
    tab: u32,
    cx: &mut App,
) -> Option<(PtyLaunchSession, oneshot::Sender<bool>)> {
    let key = (workstream.to_string(), tab);
    cx.try_global::<Launches>()?;
    cx.global_mut::<Launches>().pending.remove(&key)
}

impl Navigation {
    /// `launchActionInCli`: `None` leaves the action to a native chat.
    pub fn launch_action_in_cli(
        &mut self,
        workstream: &str,
        action: ActionAgent,
        cx: &mut Context<Self>,
    ) -> Option<Launched> {
        let settings = self.services.settings.read(cx).view();
        let engine = settings.and_then(|s| action_engine(&s, action.stage))?;
        let project = self.workstream(workstream, cx)?.item.project_path;
        let stage = action.stage;
        // Prompts and reviews are one-offs; a stage action has one run at a time, as its native tab does.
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
            return Some(Launched::now(true));
        }
        let spec = TabSpec {
            action: keyed.then_some(stage),
            title_locked: true,
            ..agent_tab(&engine, action.title)
        };
        let tab = self.open_tab(workstream, spec, cx)?;
        // Never saved, so a relaunch can't send it again.
        let launch = PtyLaunchSession {
            first_prompt: Some(PtyFirstPrompt {
                stage,
                input: action.input,
                attached_docs: action.attached_docs,
            }),
            ..Default::default()
        };
        let (tx, rx) = oneshot::channel();
        let launches = cx.default_global::<Launches>();
        let key = (workstream.to_string(), tab);
        launches.pending.insert(key.clone(), (launch, tx));
        launches.at.insert(key, Instant::now());
        Some(Launched(rx))
    }

    /// `ensureAgent` launches mounted or not: an action tab the panes didn't paint (the review
    /// covers them) starts unseen.
    pub fn launch_unseen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending: Vec<(String, u32)> = (cx.try_global::<Launches>())
            .map(|l| l.pending.keys().cloned().collect())
            .unwrap_or_default();
        let tabs: Vec<(String, Tab)> = (pending.into_iter())
            .filter_map(|(ws, id)| {
                let tab = self.state.tabs.get(&ws)?.tabs.iter().find(|t| t.id == id)?;
                Some((ws, tab.clone()))
            })
            .collect();
        for (ws, tab) in tabs {
            if let Ok(view) = self
                .tab_view(&ws, &tab, window, cx)
                .downcast::<TerminalView>()
            {
                view.update(cx, |v, cx| v.start_unseen(cx));
            }
        }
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
