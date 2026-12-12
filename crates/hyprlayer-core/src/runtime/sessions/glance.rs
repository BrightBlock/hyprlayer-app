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
            fold.apply(event);
            fold
        })
    }

    /// The transcript's own rules: a new model forgets the window, a new harness session and a
    /// compaction forget the fill until the next usage report. A turn's end clears its activity.
    pub(super) fn apply(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::Init {
                provider_session_id,
                model,
                ..
            } => {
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
                self.activity = None;
            }
            SessionEvent::CompactBoundary { .. } => self.tokens = None,
            SessionEvent::UserMessage { .. } | SessionEvent::Exited { .. } => self.activity = None,
            SessionEvent::ToolUse {
                name,
                input,
                parent_id: None,
                ..
            } => self.activity = Some(activity(name, input)),
            _ => {}
        }
        self.tasks.apply(event);
    }

    pub(crate) fn glance(&self, turn_started_at: Option<f64>) -> SessionGlance {
        SessionGlance {
            turn_started_at,
            activity: self.activity.clone().filter(|_| turn_started_at.is_some()),
            context: self.tokens.map(|tokens| SessionContext {
                tokens,
                window: self.window,
            }),
            tasks: self.tasks.tasks().progress(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init(provider: &str, model: Option<&str>) -> SessionEvent {
        SessionEvent::Init {
            provider_session_id: provider.into(),
            model: model.map(str::to_string),
            mcp_servers: None,
        }
    }

    fn usage(tokens: u32) -> SessionEvent {
        SessionEvent::Usage {
            context_tokens: tokens,
            thread_tokens: None,
        }
    }

    fn context(fold: &GlanceFold) -> Option<(u32, Option<u32>)> {
        fold.glance(None).context.map(|c| (c.tokens, c.window))
    }

    #[test]
    fn context_follows_usage_and_window_and_resets_as_the_transcript_does() {
        let mut fold = GlanceFold::from_log(&[
            init("p1", Some("opus")),
            usage(259_000),
            SessionEvent::ContextWindow { tokens: 1_000_000 },
        ]);
        assert_eq!(context(&fold), Some((259_000, Some(1_000_000))));
        fold.apply(&init("p1", Some("sonnet")));
        assert_eq!(
            context(&fold),
            Some((259_000, None)),
            "a new model forgets the window"
        );
        fold.apply(&SessionEvent::CompactBoundary {
            trigger: "auto".into(),
            pre_tokens: Some(259_000),
        });
        assert_eq!(context(&fold), None, "a compaction forgets the fill");
        fold.apply(&usage(40_000));
        fold.apply(&init("p2", None));
        assert_eq!(
            context(&fold),
            None,
            "a new harness session forgets the fill"
        );
    }

    #[test]
    fn the_glance_carries_the_turn_clock_and_task_progress() {
        let fold = GlanceFold::from_log(&[SessionEvent::ToolUse {
            id: "t1".into(),
            name: "TodoWrite".into(),
            input: r#"{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"pending"}]}"#.into(),
            parent_id: None,
        }]);
        let glance = fold.glance(Some(5.0));
        assert_eq!(glance.turn_started_at, Some(5.0));
        assert_eq!(glance.activity.as_deref(), Some("TodoWrite"));
        assert_eq!(glance.tasks.map(|t| (t.done, t.total)), Some((1, 2)));
        assert_eq!(
            fold.glance(None).activity,
            None,
            "no activity between turns"
        );
        assert_eq!(GlanceFold::default().glance(None), SessionGlance::default());
    }

    #[test]
    fn activity_names_the_tool_and_its_target_until_the_turn_ends() {
        let tool = |name: &str, input: &str, parent: Option<&str>| SessionEvent::ToolUse {
            id: "t".into(),
            name: name.into(),
            input: input.into(),
            parent_id: parent.map(str::to_string),
        };
        let mut fold = GlanceFold::from_log(&[tool("Bash", r#"{"command":"cargo test"}"#, None)]);
        assert_eq!(
            fold.glance(Some(1.0)).activity.as_deref(),
            Some("Bash cargo test")
        );
        fold.apply(&tool(
            "Read",
            r#"{"file_path":"src/lib.rs"}"#,
            Some("agent-1"),
        ));
        assert_eq!(
            fold.glance(Some(1.0)).activity.as_deref(),
            Some("Bash cargo test"),
            "a subagent's call is its own"
        );
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(200));
        fold.apply(&tool("Bash", &long, None));
        let shown = fold.glance(Some(1.0)).activity.unwrap_or_default();
        assert_eq!(shown.chars().count(), "Bash ".len() + TOOL_TARGET_CHARS);
        fold.apply(&SessionEvent::TurnDone {
            cost_usd: None,
            num_turns: None,
            context_tokens: None,
            turn_status: None,
            thread_tokens: None,
        });
        assert_eq!(fold.glance(Some(1.0)).activity, None);
    }
}
