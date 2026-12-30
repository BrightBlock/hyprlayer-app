//! A session's glance: its context use and task progress, folded from its events the way a
//! client's transcript folds them, so a listing can show them without the transcript.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use hyprlayer_models::{
    ActionKind, Harness, SessionContext, SessionEvent, SessionGlance, TOOL_TARGET_CHARS,
};
use serde_json::{Map, Value};

use crate::task_list::EventFold;
use crate::tool_actions::{ActionRun, Call, Naming, classify, parse_input};

/// Each session's last published glance. Outside the actors, so a retired actor's stays listed.
pub(super) type Glances = Arc<Mutex<HashMap<String, SessionGlance>>>;

/// The input keys a tool call's target is read from, as the hook face reads a PTY agent's.
const TARGET_KEYS: [&str; 6] = ["command", "file_path", "pattern", "url", "path", "query"];

/// `Tool target`, as a PTY agent's `activity` reads.
pub(super) fn activity(name: &str, input: Option<&Map<String, Value>>) -> String {
    let target = input.and_then(|input| {
        TARGET_KEYS
            .iter()
            .find_map(|key| input.get(*key)?.as_str())
            .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect::<String>())
    });
    match target {
        Some(target) => format!("{name} {target}"),
        None => name.to_string(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContextFate {
    Kept,
    Forgotten,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct GlanceFold {
    harness: Option<Harness>,
    mcp_servers: Vec<String>,
    tasks: EventFold,
    activity: Option<String>,
    run: ActionRun,
    backgrounded: HashSet<String>,
    text_open: bool,
    tokens: Option<u32>,
    window: Option<u32>,
    model: Option<String>,
    provider_session_id: Option<String>,
}

impl GlanceFold {
    pub(crate) fn from_log<'a>(
        harness: Option<Harness>,
        events: impl IntoIterator<Item = &'a SessionEvent>,
    ) -> Self {
        let empty = Self {
            harness,
            ..Self::default()
        };
        events.into_iter().fold(empty, |mut fold, event| {
            let _ = fold.apply(event);
            fold
        })
    }

    fn no_turn(&mut self) {
        self.activity = None;
        self.run.clear();
        self.backgrounded.clear();
        self.text_open = false;
    }

    fn tool_use(&mut self, id: &str, name: &str, input: &str) {
        let input = parse_input(input);
        let naming = Naming {
            harness: self.harness,
            mcp_servers: &self.mcp_servers,
            ..Naming::default()
        };
        match classify(name, input.as_ref(), naming) {
            Call::Hidden => {}
            Call::Ask => self.run.end(),
            Call::Action(action) if action.kind == ActionKind::Agent => {
                let waits = input
                    .as_ref()
                    .is_some_and(|i| i.get("run_in_background") == Some(&Value::Bool(false)));
                if !waits {
                    self.backgrounded.insert(id.to_string());
                }
                self.run.spawn(id, action);
            }
            Call::Action(action) => self.run.call(action),
        }
        self.activity = Some(activity(name, input.as_ref()));
    }

    // WHY: a run ends where the chat's row does: at whatever it draws between two calls.
    fn end_run(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::PartialText {
                text,
                parent_id: None,
            } if !text.is_empty() => {
                self.text_open = true;
                self.run.end();
            }
            // WHY: this commits text already shown, which a call may have followed.
            SessionEvent::AssistantText {
                parent_id: None,
                injected: false,
                ..
            } if std::mem::take(&mut self.text_open) => {}
            SessionEvent::AssistantText {
                text,
                parent_id: None,
                injected: false,
                ..
            } if !text.is_empty() => self.run.end(),
            SessionEvent::PermissionResolved {
                allow: false,
                withdrawn: false,
                ..
            }
            | SessionEvent::CompactBoundary { .. }
            | SessionEvent::ProtocolError { .. }
            | SessionEvent::Relaunched { quiet: false, .. }
            | SessionEvent::Rewound { .. } => self.run.end(),
            SessionEvent::CommandLifecycle { state, .. } if state == "started" => self.run.end(),
            SessionEvent::ToolResult {
                tool_use_id,
                parent_id: None,
                is_error,
                ..
            } if *is_error || !self.backgrounded.contains(tool_use_id) => {
                self.run.spawn_done(tool_use_id)
            }
            SessionEvent::BackgroundTaskUpdate {
                tool_use_id: Some(id),
                status,
                ..
            } => match status.as_str() {
                "running" => {
                    self.backgrounded.insert(id.clone());
                }
                _ => self.run.spawn_done(id),
            },
            _ => {}
        }
    }

    fn fate(&self, event: &SessionEvent) -> ContextFate {
        let forgotten = match event {
            SessionEvent::Init {
                provider_session_id,
                model,
                ..
            } => {
                let new_model = model.as_deref().is_some_and(|m| !m.is_empty());
                let held = self.provider_session_id.as_deref();
                new_model && *model != self.model
                    || !provider_session_id.is_empty()
                        && held.is_some_and(|held| !held.is_empty() && held != provider_session_id)
            }
            SessionEvent::CompactBoundary { .. } => true,
            _ => false,
        };
        match forgotten {
            true => ContextFate::Forgotten,
            false => ContextFate::Kept,
        }
    }

    /// The transcript's own rules: a new model forgets the window, a new harness session and a
    /// compaction forget the fill until the next usage report. A turn's end clears its activity.
    #[must_use]
    pub(super) fn apply(&mut self, event: &SessionEvent) -> ContextFate {
        let fate = self.fate(event);
        match event {
            SessionEvent::Init {
                provider_session_id,
                model,
                mcp_servers,
            } => {
                if let Some(servers) = mcp_servers {
                    self.mcp_servers = servers.clone();
                }
                let new_model = model.as_deref().filter(|m| !m.is_empty());
                if new_model.is_some() && *model != self.model {
                    self.window = None;
                }
                if model.is_some() {
                    self.model = model.clone();
                }
                let fresh = !provider_session_id.is_empty()
                    && self
                        .provider_session_id
                        .as_deref()
                        .is_some_and(|prev| !prev.is_empty() && prev != provider_session_id);
                if fresh {
                    self.tokens = None;
                }
                if !provider_session_id.is_empty() {
                    self.provider_session_id = Some(provider_session_id.clone());
                }
            }
            SessionEvent::Usage { context_tokens, .. } => self.tokens = Some(*context_tokens),
            SessionEvent::ContextWindow { tokens } => self.window = Some(*tokens),
            SessionEvent::TurnDone { context_tokens, .. } => {
                self.tokens = context_tokens.or(self.tokens);
                self.no_turn();
            }
            SessionEvent::CompactBoundary { .. } => self.tokens = None,
            SessionEvent::UserMessage { .. } | SessionEvent::Exited { .. } => self.no_turn(),
            SessionEvent::ToolUse {
                id,
                name,
                input,
                parent_id: None,
            } => self.tool_use(id, name, input),
            _ => {}
        }
        self.end_run(event);
        self.tasks.apply(event);
        fate
    }

    pub(crate) fn glance(
        &self,
        turn_started_at: Option<f64>,
        measured: Option<SessionContext>,
    ) -> SessionGlance {
        SessionGlance {
            turn_started_at,
            activity: self.activity.clone().filter(|_| turn_started_at.is_some()),
            actions: (self.activity.is_some() && turn_started_at.is_some())
                .then(|| self.run.counts()),
            context: measured.or_else(|| {
                self.tokens.map(|tokens| SessionContext {
                    tokens,
                    window: self.window,
                    percent: None,
                })
            }),
            tasks: self.tasks.tasks().progress(),
        }
    }
}
