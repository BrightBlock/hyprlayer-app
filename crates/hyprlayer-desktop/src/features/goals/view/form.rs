//! Form fields, input editors and submit mutations for `GoalView`.

use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Styled as _, Window,
};
use hyprlayer_core::runtime::goals::{GoalPatch, GoalTarget, StartGoalRequest};
use hyprlayer_models::{GoalCheck, Harness, Stage};
use hyprlayer_ui::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::GoalView;
use crate::features::goals::checks::home_of;
use crate::features::goals::sheet::{CommandField, GoalForm, RunIn};
use crate::features::goals::{claude_flag, default_effort, GoalRequest, Target};
use crate::tabs::kinds::{self, Change};
use crate::tabs::tree::{TabSpec, SESSION};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Field {
    Condition,
    WorkPrompt,
    Iterations,
    Cost,
    Tokens,
    Minutes,
    PhaseDir(String),
    Command(u32, CommandField),
}

impl Field {
    fn id(&self) -> String {
        match self {
            Self::Condition => "goal-condition".into(),
            Self::WorkPrompt => "goal-work".into(),
            Self::Iterations => "goal-limit:iterations".into(),
            Self::Cost | Self::Tokens => "goal-limit:budget".into(),
            Self::Minutes => "goal-limit:time".into(),
            Self::PhaseDir(id) => format!("goal-phase-dir:{id}"),
            Self::Command(id, f) => {
                let name = match f {
                    CommandField::Label => "label",
                    CommandField::Command => "command",
                    CommandField::Dir => "dir",
                    CommandField::Timeout => "timeout",
                };
                format!("goal-{name}:{id}")
            }
        }
    }

    fn multi_line(&self) -> bool {
        matches!(
            self,
            Self::Condition | Self::WorkPrompt | Self::Command(_, CommandField::Command)
        )
    }

    fn token(&self) -> Type {
        match self {
            Self::Condition | Self::WorkPrompt => Type::Body,
            Self::Command(_, CommandField::Label) => Type::Ui,
            _ => Type::Meta,
        }
    }
}

pub(super) enum Editor {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

impl GoalView {
    pub(super) fn submit(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.blocked(cx).is_some() {
            return;
        }
        let (Some(form), Some(spec), Some(request)) = (&self.form, &self.spec, &self.request)
        else {
            return;
        };
        let unit = self.unit(cx);
        let built = form.spec(spec, unit);
        // Cleared only on failure, so no second click resends before the tab's close lands.
        self.busy = true;
        self.error = None;
        cx.notify();
        match request.clone() {
            GoalRequest::Start(start) => {
                let stage = self.stage(cx);
                let target = match (&start.target, form.run_in) {
                    (Target::Session { id }, RunIn::This) => GoalTarget::Session {
                        session_id: id.clone(),
                    },
                    (target, _) => GoalTarget::NewSession {
                        workstream_id: self.place.workstream.clone(),
                        stage,
                        harness: Some(form.harness),
                        model: match form.harness {
                            Harness::Claude => form.model.as_deref().and_then(claude_flag),
                            _ => form.model.clone(),
                        },
                        effort: default_effort(
                            self.services.app_settings(cx).as_ref(),
                            form.harness,
                        ),
                        permission_mode: form.permission,
                        attached_docs: match target {
                            Target::NewSession { attached, .. } => attached.clone(),
                            Target::Session { .. } => Vec::new(),
                        },
                    },
                };
                let planned = start.plan.clone().filter(|_| {
                    matches!(
                        &target,
                        GoalTarget::NewSession {
                            stage: Stage::Implement,
                            ..
                        }
                    )
                });
                self.services.call(
                    move |c| async move {
                        c.start_goal(StartGoalRequest {
                            target,
                            spec: built,
                        })
                        .await
                    },
                    move |this, result, cx| {
                        match result {
                            Ok(goal) => {
                                // `openGoalSession`: a planned implement run's tab carries its plan.
                                let session = goal.session_id;
                                let tab = match &planned {
                                    Some(plan) => TabSpec::keyed(SESSION, session, "Implement")
                                        .with_doc(plan, "plan"),
                                    None => TabSpec::keyed(SESSION, session, "Goal"),
                                };
                                kinds::request(&this.place, Change::Open(tab), cx);
                                this.close(cx);
                            }
                            Err(e) => {
                                this.busy = false;
                                this.error = Some(e);
                            }
                        }
                        cx.notify();
                    },
                    cx,
                );
            }
            GoalRequest::Edit(id) | GoalRequest::Extend(id) => {
                let extend = matches!(request, GoalRequest::Extend(_));
                let patch = GoalPatch {
                    condition: Some(built.condition),
                    work_prompt: Some(built.work_prompt),
                    checks: Some(built.checks),
                    limits: Some(built.limits),
                };
                self.services.call(
                    move |c| async move {
                        c.update_goal(id.clone(), patch).await?;
                        if extend {
                            c.resume_goal(id).await?;
                        }
                        Ok(())
                    },
                    |this, result, cx| {
                        match result {
                            Ok(()) => this.close(cx),
                            Err(e) => {
                                this.busy = false;
                                this.error = Some(e);
                            }
                        }
                        cx.notify();
                    },
                    cx,
                );
            }
        }
    }

    pub(super) fn edit_form(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut GoalForm)) {
        if let Some(form) = &mut self.form {
            f(form);
        }
        cx.notify();
    }

    fn apply(&mut self, field: &Field, value: String, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        match field {
            Field::Condition => form.condition = value,
            Field::WorkPrompt => form.work_prompt = value,
            Field::Iterations => form.iterations = value,
            Field::Cost => form.cost_usd = value,
            Field::Tokens => form.tokens = value,
            Field::Minutes => form.active_minutes = value,
            Field::PhaseDir(phase) => {
                form.set_phase_dir(phase, &value);
                // The cards' own directory fields now show a stale value; they rebuild.
                let owned: Vec<u32> = form.own_rows(phase).iter().map(|r| r.id).collect();
                self.editors
                    .retain(|f, _| !matches!(f, Field::Command(id, CommandField::Dir) if owned.contains(id)));
            }
            Field::Command(id, f) => {
                let home = form
                    .rows
                    .iter()
                    .find(|r| r.id == *id)
                    .and_then(|r| home_of(&r.check).map(str::to_string));
                form.set_command(*id, *f, &value);
                if let (CommandField::Dir, Some(home)) = (f, home) {
                    self.editors.remove(&Field::PhaseDir(home));
                }
            }
        }
        cx.notify();
    }

    fn value_of(&self, field: &Field) -> String {
        let Some(form) = &self.form else {
            return String::new();
        };
        match field {
            Field::Condition => form.condition.clone(),
            Field::WorkPrompt => form.work_prompt.clone(),
            Field::Iterations => form.iterations.clone(),
            Field::Cost => form.cost_usd.clone(),
            Field::Tokens => form.tokens.clone(),
            Field::Minutes => form.active_minutes.clone(),
            Field::PhaseDir(phase) => form.common_dir(phase).unwrap_or_default(),
            Field::Command(id, f) => {
                let Some(GoalCheck::Command {
                    command,
                    timeout_secs,
                    label,
                    cwd,
                    ..
                }) = form.rows.iter().find(|r| r.id == *id).map(|r| &r.check)
                else {
                    return String::new();
                };
                match f {
                    CommandField::Label => label.clone().unwrap_or_default(),
                    CommandField::Command => command.clone(),
                    CommandField::Dir => cwd.clone().unwrap_or_default(),
                    CommandField::Timeout => timeout_secs.to_string(),
                }
            }
        }
    }

    /// The field's editor, made on first sight from the form's value; typing writes it back.
    pub(super) fn field(
        &mut self,
        field: Field,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.editors.contains_key(&field) {
            let value = self.value_of(&field);
            let placeholder = placeholder.to_string();
            let key = field.clone();
            let editor = if field.multi_line() {
                let state = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(2, 8)
                        .placeholder(placeholder)
                        .default_value(value)
                });
                let sub =
                    cx.subscribe_in(&state, window, move |this, state, e: &InputEvent, _, cx| {
                        if matches!(e, InputEvent::Change) {
                            let value = state.read(cx).value().to_string();
                            this.apply(&key, value, cx);
                        }
                    });
                (Editor::Area(state), sub)
            } else {
                let state = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(value)
                });
                let sub =
                    cx.subscribe_in(&state, window, move |this, state, e: &InputEvent, _, cx| {
                        if matches!(e, InputEvent::Change) {
                            let value = state.read(cx).value().to_string();
                            this.apply(&key, value, cx);
                        }
                    });
                (Editor::Line(state), sub)
            };
            self.editors.insert(field.clone(), editor);
        }
        let token = field.token();
        let el = match &self.editors[&field].0 {
            Editor::Line(state) => Input::new(state).typed(token).into_any_element(),
            Editor::Area(state) => Textarea::new(state).typed(token).into_any_element(),
        };
        track::tracked(field.id(), div().relative().w_full().child(el)).into_any_element()
    }

    pub(super) fn focus(&self, field: &Field, window: &mut Window, cx: &mut App) {
        match self.editors.get(field).map(|(e, _)| e) {
            Some(Editor::Line(s)) => s.update(cx, |s, cx| s.focus(window, cx)),
            Some(Editor::Area(s)) => s.update(cx, |s, cx| s.focus(window, cx)),
            None => {}
        }
    }
}
