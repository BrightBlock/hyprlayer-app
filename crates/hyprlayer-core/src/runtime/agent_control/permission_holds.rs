use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use hyprlayer_models::{PermissionDecision, PromptOption, ScreenAsk, ScreenPrompt};
use serde_json::Value;
use tokio::sync::oneshot;

// WHY: below the hook's own timeout in the engine's settings, so the server lets go first.
pub(crate) const HOLD_LIMIT: Duration = Duration::from_secs(590);

static NEXT_HOLD: AtomicU64 = AtomicU64::new(1);

// WHY: claude asks for these through its permission hook, but their dialogs are no allow-or-deny.
const NOT_PERMISSIONS: [&str; 2] = ["AskUserQuestion", "ExitPlanMode"];

pub(super) fn holds(tool: &str) -> bool {
    !NOT_PERMISSIONS.contains(&tool)
}

const ALLOW: (u32, &str) = (1, "Yes");
const DENY: (u32, &str) = (2, "No");

pub(super) struct Hold {
    id: String,
    ask: u64,
    call: Call,
    pub(super) ask_view: HeldAsk,
    reply: oneshot::Sender<PermissionDecision>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Call {
    pub tool: String,
    pub target: Option<String>,
}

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

    pub(super) fn live(&self) -> bool {
        !self.reply.is_closed()
    }

    pub(super) fn decide(self, decision: PermissionDecision) -> bool {
        self.reply.send(decision).is_ok()
    }
}

// WHY: opencode asks for parallel calls at once and reports a decided call finished twice.
pub(super) fn settle(holds: &mut Vec<Hold>, asking: Option<u64>, finished: Option<&Call>) {
    holds.retain(|h| asking == Some(h.ask) && h.live());
    if let Some(at) = finished.and_then(|call| holds.iter().position(|h| h.call == *call)) {
        holds.remove(at);
    }
}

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
