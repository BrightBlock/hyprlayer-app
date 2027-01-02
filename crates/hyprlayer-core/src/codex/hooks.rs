use hyprlayer_models::{AgentSignal, Harness, PlanStep};
use serde_json::Value;

use crate::contract::hooks::{
    HOOK_REPORT_BUDGET, HookSupport, MAX_PLAN_STEPS, PLAN_STEP_CHARS, default_hook_route,
    trim_standard_hook,
};

pub const HOOKS: HookSupport = HookSupport {
    empty_ack: Some("{}"),
    report_budget: HOOK_REPORT_BUDGET,
    exit_nonzero_to_retry: false,
    route: default_hook_route,
    trim,
    permission_hold: None,
    statusline: None,
};

pub fn trim(raw: &[u8], event: Option<String>) -> Option<AgentSignal> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let payload = payload.as_object()?;
    let signal = trim_standard_hook(payload, event, Harness::Codex)?;
    let plan = (signal.event == "PostToolUse")
        .then(|| codex_plan(signal.tool_name.as_deref(), payload))
        .flatten();
    Some(AgentSignal { plan, ..signal })
}

fn codex_plan(
    tool_name: Option<&str>,
    payload: &serde_json::Map<String, Value>,
) -> Option<Vec<PlanStep>> {
    (tool_name == Some("update_plan")).then_some(())?;
    let steps = payload.get("tool_input")?.get("plan")?.as_array()?;
    (steps.len() <= MAX_PLAN_STEPS).then_some(())?;
    let text = |step: &Value, key: &str| -> Option<String> {
        Some(
            step.get(key)?
                .as_str()?
                .chars()
                .take(PLAN_STEP_CHARS)
                .collect(),
        )
    };
    steps
        .iter()
        .map(|step| {
            Some(PlanStep {
                step: text(step, "step")?,
                status: text(step, "status")?,
            })
        })
        .collect()
}
