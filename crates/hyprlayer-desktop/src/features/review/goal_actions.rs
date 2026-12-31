//! `goalActions.tsx`: the goal sheet opened on the validation's findings, or on the plan with
//! its Validation check, in the implement session.

use gpui::App;
use hyprlayer_models::GoalSource;
use hyprlayer_ui::icon::Key;

use super::flow::ValidateFlow;
use super::lifecycle::Act;
use super::widgets::Btn;
use crate::features::goals::{StartRequest, Target};

fn request(flow: &ValidateFlow, source: GoalSource, cx: &App) -> StartRequest {
    StartRequest {
        source,
        text: None,
        plan: flow.plan_path(cx).map(str::to_string),
        phases: Vec::new(),
        manual: None,
        spec: None,
        target: Target::Session {
            id: flow.implement_id().to_string(),
        },
        findings: Vec::new(),
        with_validation: false,
        from_tab: None,
    }
}

pub fn fix_until_met(flow: &ValidateFlow, cx: &App) -> Btn<Act> {
    let findings = flow.findings(cx);
    let enabled = flow.implement_row(cx).is_some() && flow.busy().is_none() && !findings.is_empty();
    let start = StartRequest {
        findings,
        ..request(flow, GoalSource::Validation, cx)
    };
    Btn::new(
        "goal-fix-until-met",
        "Fix until met",
        Act::Sheet(Box::new(start)),
    )
    .icon(Key::Goal)
    .enabled(enabled)
}

pub fn implement_until_validated(flow: &ValidateFlow, cx: &App) -> Btn<Act> {
    let enabled =
        flow.implement_row(cx).is_some() && flow.plan_path(cx).is_some() && flow.busy().is_none();
    let start = StartRequest {
        with_validation: true,
        ..request(flow, GoalSource::Plan, cx)
    };
    Btn::new(
        "goal-implement-until-validated",
        "Implement until validated",
        Act::Sheet(Box::new(start)),
    )
    .icon(Key::Goal)
    .enabled(enabled)
}
