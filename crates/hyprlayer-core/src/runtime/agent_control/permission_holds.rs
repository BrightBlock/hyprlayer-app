//! A hooked PTY agent's permission hook, held open until a spawner decides it. The engine keeps
//! its dialog up while the hook runs and closes it on the hook's decision, so an ask is read from
//! the hook's own payload and answered through it, never by reading the screen or typing keys. A
//! person answering on screen first moves the agent on, and the fold drops the hold.
//!
//! Engine-neutral: an engine's hook face opens a hold with `hold_agent_permission` and prints the
//! decision in that engine's format.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use hyprlayer_models::{PermissionDecision, PromptOption, ScreenAsk, ScreenPrompt};
use serde_json::Value;
use tokio::sync::oneshot;

/// Below the hook's own timeout in the engine's settings, so the server lets go first.
pub(crate) const HOLD_LIMIT: Duration = Duration::from_secs(590);

static NEXT_HOLD: AtomicU64 = AtomicU64::new(1);

/// Tools whose dialog is no allow-or-deny, though claude asks for them through its permission hook:
/// a question's options, and a plan's approval that also picks the mode it goes on in. A hold
/// would show them as Yes and No, so their hook goes back at once and the screen's prompt answers.
const NOT_PERMISSIONS: [&str; 2] = ["AskUserQuestion", "ExitPlanMode"];

/// Whether a hook's ask for `tool` is one a hold can decide.
pub(super) fn holds(tool: &str) -> bool {
    !NOT_PERMISSIONS.contains(&tool)
}

const ALLOW: (u32, &str) = (1, "Yes");
const DENY: (u32, &str) = (2, "No");

/// One permission hook waiting on a decision.
pub(super) struct Hold {
    id: String,
    /// The ask it opened in; a later ask means the agent moved past it.
    ask: u64,
    /// The call it asks for, as its hook signal names it: a finish takes only its own call's hold.
    call: Call,
    pub(super) ask_view: HeldAsk,
    reply: oneshot::Sender<PermissionDecision>,
}

/// A tool call as a hook signal names it: its tool and its target (a command, a path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Call {
    pub tool: String,
    pub target: Option<String>,
}

/// What the hook says the agent asks.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HeldAsk {
    pub id: String,
    pub tool: String,
    pub input: Value,
}

impl Hold {
    pub(super) fn open(
        ask: u64,
        call: Call,
        input: Value,
    ) -> (Self, oneshot::Receiver<PermissionDecision>) {
        let id = format!("hook-{}", NEXT_HOLD.fetch_add(1, Ordering::Relaxed));
        let (reply, decided) = oneshot::channel();
        let ask_view = HeldAsk {
            id: id.clone(),
            tool: call.tool.clone(),
            input,
        };
        (
            Self {
                id,
                ask,
                call,
                ask_view,
                reply,
            },
            decided,
        )
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    /// Whether the hook still waits: its connection drops when the engine gives up on it.
    pub(super) fn live(&self) -> bool {
        !self.reply.is_closed()
    }

    pub(super) fn decide(self, decision: PermissionDecision) -> bool {
        self.reply.send(decision).is_ok()
    }
}

/// The holds still open once the fold settled: only the current ask's, and none once the agent
/// stopped asking. A finished call, answered on screen, takes its own call's hold with it, never
/// another call's: opencode asks for parallel calls at once, and reports a call a spawner decided
/// as finished twice (its reply, then its result).
pub(super) fn settle(holds: &mut Vec<Hold>, asking: Option<u64>, finished: Option<&Call>) {
    holds.retain(|h| asking == Some(h.ask) && h.live());
    if let Some(at) = finished.and_then(|call| holds.iter().position(|h| h.call == *call)) {
        holds.remove(at);
    }
}

/// The option an answer picks: one approval of this call, or a refusal; nothing standing.
pub(crate) fn decision(option: u32, by: &str) -> Option<PermissionDecision> {
    match option {
        n if n == ALLOW.0 => Some(PermissionDecision {
            allow: true,
            message: None,
        }),
        n if n == DENY.0 => Some(PermissionDecision {
            allow: false,
            message: Some(format!("{by} denied this call through hyprlayer")),
        }),
        _ => None,
    }
}

/// The held ask as `read_prompt` shows it: the tool and its input as the hook gave them.
pub(crate) fn prompt(held: &HeldAsk) -> ScreenPrompt {
    let input = match &held.input {
        Value::Object(fields) if fields.is_empty() => String::new(),
        Value::Null => String::new(),
        input => serde_json::to_string_pretty(input).unwrap_or_default(),
    };
    let text = match input.is_empty() {
        true => format!("{} wants permission to run", held.tool),
        false => format!("{} wants permission to run with:\n{input}", held.tool),
    };
    ScreenPrompt {
        kind: ScreenAsk::Permission,
        prompt_id: held.id.clone(),
        tool: Some(held.tool.clone()),
        text,
        options: [ALLOW, DENY]
            .into_iter()
            .map(|(number, label)| PromptOption {
                number,
                label: label.to_string(),
            })
            .collect(),
    }
}
