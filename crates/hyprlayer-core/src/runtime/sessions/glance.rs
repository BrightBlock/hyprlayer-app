//! A session's glance: its context use and task progress, folded from its events the way a
//! client's transcript folds them, so a listing can show them without the transcript.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use hyprlayer_models::{SessionContext, SessionEvent, SessionGlance, TOOL_TARGET_CHARS};
use serde_json::Value;

use crate::task_list::EventFold;

/// Each session's last published glance. Outside the actors, so a retired actor's stays listed.
pub(super) type Glances = Arc<Mutex<HashMap<String, SessionGlance>>>;

/// The input keys a tool call's target is read from, as the hook face reads a PTY agent's.
const TARGET_KEYS: [&str; 6] = ["command", "file_path", "pattern", "url", "path", "query"];

/// `Tool target`, as a PTY agent's `activity` reads.
fn activity(name: &str, input: &str) -> String {
    let input: Option<Value> = serde_json::from_str(input).ok();
    let target = input.as_ref().and_then(|input| {
        TARGET_KEYS
            .iter()
            .find_map(|key| input.get(key)?.as_str())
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
    tasks: EventFold,
    activity: Option<String>,
    tokens: Option<u32>,
    window: Option<u32>,
    model: Option<String>,
    provider_session_id: Option<String>,
}

impl GlanceFold {
    pub(crate) fn from_log<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Self {
        events.into_iter().fold(Self::default(), |mut fold, event| {
            let _ = fold.apply(event);
            fold
        })
    }

    /// The transcript's own rules: a new model forgets the window, a new harness session and a
    /// compaction forget the fill until the next usage report. A turn's end clears its activity.
    #[must_use]
    pub(super) fn apply(&mut self, event: &SessionEvent) -> ContextFate {
        self.tasks.apply(event);
        match event {
            SessionEvent::Init {
                provider_session_id,
                model,
                ..
            } => {
                let new_model =
                    model.as_deref().is_some_and(|m| !m.is_empty()) && *model != self.model;
                if new_model {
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
                if new_model || fresh {
                    return ContextFate::Forgotten;
                }
            }
            SessionEvent::Usage { context_tokens, .. } => self.tokens = Some(*context_tokens),
            SessionEvent::ContextWindow { tokens } => self.window = Some(*tokens),
            SessionEvent::TurnDone { context_tokens, .. } => {
                self.tokens = context_tokens.or(self.tokens);
                self.activity = None;
            }
            SessionEvent::CompactBoundary { .. } => {
                self.tokens = None;
                return ContextFate::Forgotten;
            }
            SessionEvent::UserMessage { .. } | SessionEvent::Exited { .. } => self.activity = None,
            SessionEvent::ToolUse {
                name,
                input,
                parent_id: None,
                ..
            } => self.activity = Some(activity(name, input)),
            _ => {}
        }
        ContextFate::Kept
    }

    pub(crate) fn glance(
        &self,
        turn_started_at: Option<f64>,
        measured: Option<SessionContext>,
    ) -> SessionGlance {
        SessionGlance {
            turn_started_at,
            activity: self.activity.clone().filter(|_| turn_started_at.is_some()),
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
