//! The `goal` tab: `GoalSheet` as a tab rather than a dialog. Submit starts, saves or extends
//! the goal and closes the tab; Cancel closes it.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, AnyView, App, AppContext as _, Context, Entity, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Window,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::goals::{DeriveGoalRequest, GoalPatch, GoalTarget, StartGoalRequest};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{GoalCheck, GoalDetail, GoalSource, GoalSpec, Harness, Stage};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::checks::{check_phases, hit_limit, home_of, normalize_dir, phase_allows, LimitField};
use super::sheet::{
    check_kind_label, command_label, default_page, manual_items, model_choices, on_count,
    resolve_page, sheet_phases, CommandField, GoalForm, ManualItem, Page, RunIn, SheetPhase, Unit,
    COMMAND_TIMEOUT_SECS,
};
use super::{
    claude_flag, default_effort, harness_label, permission_label, stage_permission, GoalRequest,
    StartRequest, Target, HARNESSES, PERMISSIONS,
};
use crate::error::UiError;
use crate::events::Topic;
use crate::features::plan::doc::{self, PlanDoc};
use crate::features::plan::widgets::{error_note, segment, segmented, toggle};
use crate::query::{fetch, Query};
use crate::services::Services;
use crate::tabs::kinds::{self, Change, TabKind, TabPlace};
use crate::tabs::tree::{TabSpec, SESSION};

pub struct GoalKind(pub Services);

impl TabKind for GoalKind {
    fn open(&self, place: &TabPlace, _: &mut Window, cx: &mut App) -> AnyView {
        let (services, place) = (self.0.clone(), place.clone());
        cx.new(|cx| GoalView::new(services, place, cx)).into()
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<GoalView>()
            .map(|v| v.read(cx).dump(cx))
            .unwrap_or(Value::Null)
    }
}

/// Where the sheet's spec comes from.
enum Source {
    Given(GoalSpec),
    /// Created once the settings name the harness to derive for.
    Derive(Option<Entity<Query<DeriveGoalRequest, GoalSpec>>>),
    Goal(Entity<Query<String, GoalDetail>>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Field {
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

enum Editor {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

type DocQuery = Entity<Query<String, Document>>;

/// A sidebar entry; `count` reads "3/4" while some of its checks are off.
struct NavItem {
    id: String,
    label: String,
    icon: Option<Key>,
    count: Option<String>,
    done: bool,
    off: bool,
    page: Page,
}

pub struct GoalView {
    services: Services,
    place: TabPlace,
    request: Option<GoalRequest>,
    settings: Entity<Query<(), AppSettings>>,
    source: Source,
    plan_doc: Option<(String, DocQuery, Subscription)>,
    plan: Option<PlanDoc>,
    plan_parsed: Option<u64>,
    spec: Option<GoalSpec>,
    form: Option<GoalForm>,
    page: Option<Page>,
    editing: Option<u32>,
    editors: HashMap<Field, (Editor, Subscription)>,
    busy: bool,
    error: Option<UiError>,
    _subscriptions: Vec<Subscription>,
}

fn stage_label(stage: Stage) -> String {
    let s = stage.as_str();
    s[..1].to_uppercase() + &s[1..]
}

fn format_timeout(secs: u32) -> String {
    if secs.is_multiple_of(60) {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

impl GoalView {
    fn new(services: Services, place: TabPlace, cx: &mut Context<Self>) -> Self {
        let request = place.spec.key.as_deref().and_then(GoalRequest::parse);
        let settings = services.query(
            (),
            &[Topic::Bootstrap],
            fetch(|c: Arc<RpcClient>, ()| async move { c.get_app_settings().await }),
            cx,
        );
        let source = match &request {
            Some(GoalRequest::Start(start)) => match &start.spec {
                Some(spec) => Source::Given(spec.clone()),
                None => Source::Derive(None),
            },
            Some(GoalRequest::Edit(id) | GoalRequest::Extend(id)) => {
                Source::Goal(services.scoped_query(
                    id.clone(),
                    &[Topic::Goals],
                    crate::events::for_goal(id.clone()),
                    fetch(|c: Arc<RpcClient>, id: String| async move { c.get_goal(id).await }),
                    cx,
                ))
            }
            None => Source::Derive(None),
        };
        let mut subscriptions = vec![
            cx.observe(&settings, |this, _, cx| this.settle(cx)),
            cx.observe(&services.sessions, |this, _, cx| this.settle(cx)),
        ];
        if let Source::Goal(goal) = &source {
            subscriptions.push(cx.observe(goal, |this, _, cx| this.settle(cx)));
        }
        let mut this = Self {
            services,
            place,
            request,
            settings,
            source,
            plan_doc: None,
            plan: None,
            plan_parsed: None,
            spec: None,
            form: None,
            page: None,
            editing: None,
            editors: HashMap::new(),
            busy: false,
            error: None,
            _subscriptions: subscriptions,
        };
        this.settle(cx);
        this
    }

    fn start(&self) -> Option<&StartRequest> {
        match &self.request {
            Some(GoalRequest::Start(start)) => Some(start),
            _ => None,
        }
    }

    fn session<'a>(&self, cx: &'a App) -> Option<&'a ActiveSession> {
        let Target::Session { id } = &self.start()?.target else {
            return None;
        };
        self.services
            .sessions
            .read(cx)
            .last()?
            .iter()
            .find(|a| &a.session.id == id)
    }

    /// Moves the sheet along as its reads land: derive, then the form, then the source plan.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.read(cx).last().cloned();
        if let (Source::Derive(None), Some(start), Some(settings)) =
            (&self.source, self.start(), settings.as_ref())
        {
            let harness = match &start.target {
                Target::Session { .. } => self.session(cx).map(|a| a.session.harness),
                Target::NewSession { .. } => {
                    Some(super::Launch::from_settings(Some(settings)).harness)
                }
            };
            let request = DeriveGoalRequest {
                workstream_id: self.place.workstream.clone(),
                source: start.source,
                harness,
                text: start.text.clone(),
                plan_path: start.plan.clone(),
                phases: start.phases.clone(),
                research_path: None,
                findings: start.findings.clone(),
            };
            let query = self.services.query(
                request,
                &[],
                fetch(
                    |c: Arc<RpcClient>, r: DeriveGoalRequest| async move { c.derive_goal(r).await },
                ),
                cx,
            );
            self._subscriptions
                .push(cx.observe(&query, |this, _, cx| this.settle(cx)));
            self.source = Source::Derive(Some(query));
        }
        if self.spec.is_none() {
            self.spec = match &self.source {
                Source::Given(spec) => Some(spec.clone()),
                Source::Derive(Some(q)) => q.read(cx).last().cloned(),
                Source::Derive(None) => None,
                Source::Goal(q) => q.read(cx).last().map(|d| {
                    let g = &d.goal;
                    GoalSpec {
                        condition: g.condition.clone(),
                        work_prompt: g.work_prompt.clone(),
                        source: g.source,
                        source_ref: g.source_ref.clone(),
                        source_phase: g.source_phase.clone(),
                        checks: g.checks.clone(),
                        limits: g.limits.clone(),
                    }
                }),
            };
        }
        if let (None, Some(spec), Some(settings)) = (&self.form, &self.spec, settings.as_ref()) {
            let run_in = match self.start().map(|s| &s.target) {
                Some(Target::Session { .. }) => RunIn::This,
                _ => RunIn::New,
            };
            let validation = self
                .start()
                .filter(|s| s.with_validation)
                .and_then(|s| s.plan.clone());
            self.form = Some(GoalForm::new(
                spec,
                run_in,
                validation.as_deref(),
                Some(settings),
            ));
        }
        self.follow_plan(cx);
        cx.notify();
    }

    /// A goal from a plan reads it for phase names, finished phases and manual criteria.
    fn follow_plan(&mut self, cx: &mut Context<Self>) {
        let Some(spec) = &self.spec else {
            return;
        };
        let from_plan = matches!(
            spec.source,
            GoalSource::Plan | GoalSource::PlanPhase | GoalSource::Validation
        );
        let Some(path) = spec.source_ref.clone().filter(|_| from_plan) else {
            return;
        };
        if self.plan_doc.as_ref().is_some_and(|(p, _, _)| *p == path) {
            return;
        }
        let query = self.services.query(
            path.clone(),
            &[Topic::Docs],
            fetch(|c: Arc<RpcClient>, path: String| async move { c.get_doc(path).await }),
            cx,
        );
        let observed = cx.observe(&query, |this, _, cx| this.reparse(cx));
        self.plan_doc = Some((path, query, observed));
    }

    fn reparse(&mut self, cx: &mut Context<Self>) {
        let parsed = self.plan_doc.as_ref().and_then(|(path, query, _)| {
            let d = query.read(cx).last()?;
            let stamp = doc::stamp(&d.content);
            (self.plan_parsed != Some(stamp)).then(|| (stamp, doc::parse(&d.content, path)))
        });
        if let Some((stamp, plan)) = parsed {
            self.plan_parsed = Some(stamp);
            self.plan = Some(plan);
        }
        cx.notify();
    }

    fn goal_detail<'a>(&self, cx: &'a App) -> Option<&'a GoalDetail> {
        match &self.source {
            Source::Goal(q) => q.read(cx).last(),
            _ => None,
        }
    }

    fn load_error(&self, cx: &App) -> Option<UiError> {
        match &self.source {
            Source::Derive(Some(q)) => q.read(cx).error().cloned(),
            Source::Goal(q) => q.read(cx).error().cloned(),
            _ => None,
        }
    }

    fn new_session(&self) -> bool {
        self.start().is_some() && self.form.as_ref().is_some_and(|f| f.run_in == RunIn::New)
    }

    fn unit(&self, cx: &App) -> Unit {
        if let Some(detail) = self.goal_detail(cx) {
            return Unit::of_limits(&detail.goal.limits);
        }
        let harness = match &self.form {
            Some(form) if self.new_session() => Some(form.harness),
            _ => self.session(cx).map(|a| a.session.harness),
        };
        match (harness, &self.spec) {
            (Some(harness), _) => Unit::of_harness(harness),
            (None, Some(spec)) => Unit::of_limits(&spec.limits),
            (None, None) => Unit::Usd,
        }
    }

    fn stage(&self, cx: &App) -> Stage {
        match self.start().map(|s| &s.target) {
            Some(Target::NewSession { stage, .. }) => *stage,
            _ => self
                .session(cx)
                .map(|a| a.session.stage)
                .filter(|s| matches!(s, Stage::General | Stage::Research | Stage::Implement))
                .unwrap_or(Stage::General),
        }
    }

    fn blocked(&self, cx: &App) -> Option<&'static str> {
        self.form
            .as_ref()?
            .blocked(self.unit(cx), self.stage(cx), self.new_session())
    }

    fn phases(&self) -> Vec<SheetPhase> {
        self.form
            .as_ref()
            .map(|f| sheet_phases(&f.rows, self.plan.as_ref()))
            .unwrap_or_default()
    }

    fn manual(&self, phases: &[SheetPhase]) -> Vec<ManualItem> {
        let given = self.start().and_then(|s| s.manual.as_deref());
        manual_items(given, self.plan.as_ref(), phases)
    }

    fn current_page(&self, phases: &[SheetPhase], manual: &[ManualItem]) -> Page {
        let wanted = self
            .page
            .clone()
            .unwrap_or_else(|| default_page(self.start().is_some(), phases));
        resolve_page(wanted, phases, manual)
    }

    fn close(&self, cx: &mut App) {
        kinds::request(&self.place, Change::Close, cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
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
                        effort: default_effort(self.settings.read(cx).last(), form.harness),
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

    fn edit_form(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut GoalForm)) {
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
    fn field(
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

    fn focus(&self, field: &Field, window: &mut Window, cx: &mut App) {
        match self.editors.get(field).map(|(e, _)| e) {
            Some(Editor::Line(s)) => s.update(cx, |s, cx| s.focus(window, cx)),
            Some(Editor::Area(s)) => s.update(cx, |s, cx| s.focus(window, cx)),
            None => {}
        }
    }

    fn section(&self, label: &str, content: impl IntoElement, cx: &App) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(tokens(cx).ink_dim)
                    .child(label.to_uppercase()),
            )
            .child(content)
            .into_any_element()
    }

    fn render_goal_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let unit = self.unit(cx);
        let hit = match &self.request {
            Some(GoalRequest::Extend(_)) => {
                hit_limit(self.goal_detail(cx).and_then(|d| d.goal.end_reason))
            }
            _ => None,
        };
        let mut col = div().flex().flex_col().gap(zpx(16.0));
        if let Some(spec) = self.spec.as_ref().filter(|s| s.source_ref.is_some()) {
            let from = match spec.source {
                GoalSource::Research => "From research",
                GoalSource::Validation => "From validation findings",
                _ => "From plan",
            };
            let reference =
                doc::basename(spec.source_ref.as_deref().unwrap_or_default()).to_string();
            let phase = spec
                .source_phase
                .as_ref()
                .map(|p| format!(" · Phase {p}"))
                .unwrap_or_default();
            col = col.child(
                div()
                    .flex()
                    .gap(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(from)
                    .child(div().typed(Type::Meta).text_color(t.ink_2).child(reference))
                    .child(phase),
            );
        }
        let condition = self.field(Field::Condition, "", window, cx);
        col = col.child(self.section("Condition", condition, cx));
        let work = self.field(Field::WorkPrompt, "", window, cx);
        col = col.child(self.section("Work prompt", work, cx));
        let limit = |this: &mut Self,
                     label: &'static str,
                     field: Field,
                     which: LimitField,
                     suffix: Option<&'static str>,
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            let input = this.field(field, "", window, cx);
            let warn = hit == Some(which);
            div()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(label)
                .child(
                    div()
                        .w(zpx(96.0))
                        .rounded(zpx(3.0))
                        .when(warn, |el| {
                            el.border_1().border_color(t.warn).bg(t.warn.opacity(0.1))
                        })
                        .child(input),
                )
                .children(suffix)
        };
        let budget = match unit {
            Unit::Usd => limit(
                self,
                "Budget $",
                Field::Cost,
                LimitField::Budget,
                None,
                window,
                cx,
            ),
            Unit::Tokens => limit(
                self,
                "Tokens",
                Field::Tokens,
                LimitField::Budget,
                None,
                window,
                cx,
            ),
        };
        let limits = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(20.0))
            .child(limit(
                self,
                "Iterations",
                Field::Iterations,
                LimitField::Iterations,
                None,
                window,
                cx,
            ))
            .child(budget)
            .child(limit(
                self,
                "Active time",
                Field::Minutes,
                LimitField::Time,
                Some("min"),
                window,
                cx,
            ));
        col = col.child(self.section("Limits", limits, cx));
        if self.start().is_some() {
            col = col.child(self.render_run_in(cx));
        }
        col.child(
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("Permission and question asks pause the goal until you answer."),
        )
        .into_any_element()
    }

    fn render_run_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let choices = model_choices(self.settings.read(cx).last(), form.harness);
        let mut col = div().flex().flex_col().gap(zpx(8.0));
        let can_use_this = matches!(
            self.start().map(|s| &s.target),
            Some(Target::Session { .. })
        );
        if can_use_this {
            let run_in = form.run_in;
            let seg =
                |id: &'static str, label: &'static str, value: RunIn, cx: &mut Context<Self>| {
                    let on = run_in == value;
                    segment(id, label, on, cx)
                        .when(on, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_form(cx, |f| f.run_in = value)
                        }))
                };
            col = col.child(div().flex().child(segmented(
                [
                    seg("goal-runin:this", "This session", RunIn::This, cx),
                    seg("goal-runin:new", "New session", RunIn::New, cx),
                ],
                cx,
            )));
        }
        if form.run_in == RunIn::This {
            let line = self.session(cx).map_or_else(
                || "This session".to_string(),
                |a| {
                    [
                        Some(stage_label(a.session.stage)),
                        Some(harness_label(a.session.harness).to_string()),
                        a.session.model.clone(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ")
                },
            );
            col = col.child(div().typed(Type::Ui).text_color(t.ink_2).child(line));
        } else {
            let harness = form.harness;
            let harnesses = HARNESSES.map(|h| {
                segment(
                    format!("goal-harness:{}", h.as_str()),
                    harness_label(h),
                    harness == h,
                    cx,
                )
                .typed(Type::Body)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let settings = this.settings.read(cx).last().cloned();
                    this.edit_form(cx, |f| {
                        f.harness = h;
                        f.model = super::sheet::default_model(settings.as_ref(), h);
                    })
                }))
            });
            let model = form.model.clone();
            let mut models =
                vec![
                    segment("goal-model:default", "Default model", model.is_none(), cx)
                        .typed(Type::Body)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.edit_form(cx, |f| f.model = None)),
                        ),
                ];
            for id in choices {
                let on = model.as_deref() == Some(id.as_str());
                let pick = id.clone();
                models.push(
                    segment(format!("goal-model:{id}"), id, on, cx)
                        .typed(Type::Body)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let pick = pick.clone();
                            this.edit_form(cx, |f| f.model = Some(pick))
                        })),
                );
            }
            col = col
                .child(div().flex().child(segmented(harnesses, cx)))
                .child(div().flex().flex_wrap().child(segmented(models, cx)));
            if harness != Harness::Opencode {
                let shown = form
                    .permission
                    .unwrap_or_else(|| stage_permission(self.stage(cx)));
                let modes = PERMISSIONS.map(|m| {
                    segment(
                        format!("goal-permission:{}", m.as_str()),
                        permission_label(m),
                        shown == m,
                        cx,
                    )
                    .typed(Type::Body)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_form(cx, |f| f.permission = Some(m))
                    }))
                });
                col = col.child(div().flex().flex_wrap().child(segmented(modes, cx)));
            }
        }
        self.section("Run in", col, cx)
    }

    fn command_card(
        &mut self,
        id: u32,
        phase_dir: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let Some(row_data) = form.rows.iter().find(|r| r.id == id).cloned() else {
            return div().into_any_element();
        };
        let GoalCheck::Command {
            command,
            timeout_secs,
            cwd,
            ..
        } = &row_data.check
        else {
            return div().into_any_element();
        };
        let runs = phase_allows(&row_data.check, &form.phase_off);
        let lit = runs && row_data.on;
        let label = command_label(&row_data.check);
        let dir = normalize_dir(cwd.as_deref());
        let own_dir = dir.filter(|d| Some(d.as_str()) != phase_dir);
        let editing = self.editing == Some(id);
        let toggle_el = toggle(format!("goal-check:{id}"), lit, runs, cx).when(runs, |el| {
            el.on_click(cx.listener(move |this, _, _, cx| this.edit_form(cx, |f| f.toggle_row(id))))
        });
        let edit_id = format!("goal-edit:{id}");
        let edit = track::tracked(
            edit_id.clone(),
            div()
                .id(SharedString::from(edit_id))
                .relative()
                .size(zpx(24.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(if editing { t.ink } else { t.ink_dim })
                .when(editing, |el| el.bg(t.edge.opacity(0.6)))
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.editing = if this.editing == Some(id) {
                        None
                    } else {
                        Some(id)
                    };
                    cx.notify();
                }))
                .child(icon(Key::Edit, Size::Xs)),
        );
        let head = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(toggle_el)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .when(!lit, |el| el.opacity(0.5))
                    .child(label),
            )
            .children(own_dir.map(|d| {
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(format!("{d}/"))
            }))
            .when(*timeout_secs != COMMAND_TIMEOUT_SECS, |el| {
                el.child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(format_timeout(*timeout_secs)),
                )
            })
            .child(edit);
        let mut card = div()
            .px(zpx(12.0))
            .py(zpx(10.0))
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(head);
        if editing {
            let (command_text, added) = (command.clone(), row_data.added);
            let grid_row = |label: &'static str, el: AnyElement| {
                div()
                    .flex()
                    .items_start()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .w(zpx(72.0))
                            .flex_none()
                            .pt(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().child(el))
            };
            let placeholder = if command_text.trim().is_empty() {
                "Named after its command".to_string()
            } else {
                command_text.trim().to_string()
            };
            let label_el = self.field(
                Field::Command(id, CommandField::Label),
                &placeholder,
                window,
                cx,
            );
            let command_el = self.field(Field::Command(id, CommandField::Command), "", window, cx);
            let dir_el = self.field(
                Field::Command(id, CommandField::Dir),
                "Worktree root",
                window,
                cx,
            );
            let timeout_el = self.field(Field::Command(id, CommandField::Timeout), "", window, cx);
            let mut edit = div()
                .ml(zpx(44.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(grid_row("Label", label_el))
                .child(grid_row("Command", command_el))
                .child(grid_row(
                    "Runs in",
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(div().flex_1().min_w_0().child(dir_el))
                        .child(div().typed(Type::Ui).text_color(t.ink_dim).child("Timeout"))
                        .child(div().w(zpx(80.0)).child(timeout_el))
                        .child(div().typed(Type::Ui).text_color(t.ink_dim).child("s"))
                        .into_any_element(),
                ));
            if added {
                let remove_id = format!("goal-remove:{id}");
                edit = edit.child(div().pl(zpx(82.0)).flex().child(track::tracked(
                    remove_id.clone(),
                    button(SharedString::from(remove_id), "Remove", Variant::Danger, cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.editors
                                .retain(|f, _| !matches!(f, Field::Command(row, _) if *row == id));
                            this.editing = None;
                            this.edit_form(cx, |f| f.remove_row(id))
                        }),
                    ),
                )));
            }
            card = card.child(edit);
        } else if !command.trim().is_empty() {
            card = card.child(
                div()
                    .ml(zpx(44.0))
                    .px(zpx(10.0))
                    .py(zpx(6.0))
                    .rounded(zpx(3.0))
                    .bg(t.panel_2)
                    .typed(Type::Meta)
                    .text_color(t.ink)
                    .when(!lit, |el| el.opacity(0.5))
                    .child(command.clone()),
            );
        }
        card.into_any_element()
    }

    fn check_line(&self, id: u32, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let Some(row_data) = form.rows.iter().find(|r| r.id == id) else {
            return div().into_any_element();
        };
        let evaluator_model = self
            .settings
            .read(cx)
            .last()
            .and_then(|s| s.goals.evaluator_model.clone());
        let detail = match &row_data.check {
            GoalCheck::PlanBoxes { phase: Some(p), .. } => {
                format!("Phase {p}'s automated boxes ticked")
            }
            GoalCheck::PlanBoxes { phase: None, .. } => {
                "Every phase's automated boxes ticked".into()
            }
            GoalCheck::Evaluator { model } => model
                .clone()
                .or(evaluator_model)
                .unwrap_or_else(|| "Default model".into()),
            GoalCheck::Validation { .. } => "A fresh validate session once the rest pass".into(),
            GoalCheck::Command { .. } => String::new(),
        };
        let on = row_data.on;
        div()
            .min_h(zpx(32.0))
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(toggle(format!("goal-check:{id}"), on, true, cx).on_click(
                cx.listener(move |this, _, _, cx| this.edit_form(cx, |f| f.toggle_row(id))),
            ))
            .child(
                div()
                    .w(zpx(96.0))
                    .flex_none()
                    .typed(Type::Ui)
                    .text_color(t.ink)
                    .child(check_kind_label(&row_data.check)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(detail),
            )
            .into_any_element()
    }

    fn cards(
        &mut self,
        ids: Vec<(u32, bool)>,
        phase_dir: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        ids.into_iter()
            .map(|(id, command)| {
                if command {
                    self.command_card(id, phase_dir, window, cx)
                } else {
                    self.check_line(id, cx)
                }
            })
            .collect()
    }

    fn add_button(
        &self,
        phase: Option<String>,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        track::tracked(
            "goal-add",
            button("goal-add", "Add command", Variant::Subtle, cx)
                .child(icon(Key::Add, Size::Xs))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let Some(form) = &mut this.form else {
                        return;
                    };
                    let id = form.add_command(phase.as_deref(), cwd.clone());
                    this.editing = Some(id);
                    cx.notify();
                    // Focus lands once the card's command field exists on the next frame.
                    cx.on_next_frame(window, move |this, window, cx| {
                        this.focus(&Field::Command(id, CommandField::Command), window, cx);
                    });
                })),
        )
        .into_any_element()
    }

    fn render_phase_page(
        &mut self,
        phase: &SheetPhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let pid = phase.id.clone();
        let own: Vec<(u32, bool)> = form
            .own_rows(&pid)
            .iter()
            .map(|r| (r.id, matches!(r.check, GoalCheck::Command { .. })))
            .collect();
        let shared: Vec<(u32, String, String, bool)> = form
            .rows
            .iter()
            .filter(|r| {
                matches!(r.check, GoalCheck::Command { .. })
                    && home_of(&r.check) != Some(pid.as_str())
                    && check_phases(&r.check).contains(&pid.as_str())
            })
            .map(|r| {
                (
                    r.id,
                    command_label(&r.check),
                    home_of(&r.check).unwrap_or_default().to_string(),
                    form.included(r),
                )
            })
            .collect();
        let has_commands = own.iter().any(|(_, c)| *c);
        let common = form.common_dir(&pid);
        let on = !form.phase_off.contains(&pid);
        let toggle_pid = pid.clone();
        let header = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(
                div()
                    .flex_none()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(format!("Phase {pid}")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(phase.name.clone().unwrap_or_default()),
            )
            .child(
                toggle(format!("goal-phase-on:{pid}"), on, true, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let id = toggle_pid.clone();
                        this.edit_form(cx, |f| f.toggle_phase(&id))
                    },
                )),
            )
            .child(
                div()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Run these checks"),
            );
        let runs_in = has_commands.then(|| {
            let placeholder = if common.is_none() {
                "Each check sets its own"
            } else {
                "Worktree root"
            };
            let dir = self.field(Field::PhaseDir(pid.clone()), placeholder, window, cx);
            div()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .child(
                    div()
                        .flex_none()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Runs in"),
                )
                .child(div().flex_1().min_w_0().child(dir))
        });
        let phase_dir = common
            .as_deref()
            .map(|d| normalize_dir(Some(d)))
            .unwrap_or_default();
        let cards = self.cards(own, phase_dir.as_deref(), window, cx);
        let add = self.add_button(Some(pid.clone()), common.filter(|c| !c.is_empty()), cx);
        let shared_section = (!shared.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .child(
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child("SHARED WITH EARLIER PHASES"),
                )
                .children(shared.into_iter().map(|(id, label, home, included)| {
                    let row_id = format!("goal-shared:{id}");
                    let target = home.clone();
                    track::tracked(
                        row_id.clone(),
                        row(SharedString::from(row_id), Tier::Compact, cx)
                            .gap(zpx(8.0))
                            .typed(Type::Ui)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = Some(Page::Phase(target.clone()));
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(t.ink_2)
                                    .when(!included, |el| el.opacity(0.5))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .child(format!("Phase {home}")),
                            ),
                    )
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(header)
            .children(runs_in)
            .child(div().flex().flex_col().gap(zpx(8.0)).children(cards))
            .child(div().flex().child(add))
            .children(shared_section)
            .into_any_element()
    }

    fn render_other_page(
        &mut self,
        phases: &[SheetPhase],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let rows: Vec<(u32, bool)> = form
            .other_rows()
            .iter()
            .map(|r| (r.id, matches!(r.check, GoalCheck::Command { .. })))
            .collect();
        let commands: Vec<(u32, bool)> = rows.iter().copied().filter(|(_, c)| *c).collect();
        let others: Vec<(u32, bool)> = rows.iter().copied().filter(|(_, c)| !*c).collect();
        let heading = if phases.is_empty() {
            "Checks"
        } else {
            "Whole plan"
        };
        let others_el = self.cards(others, None, window, cx);
        let commands_el = self.cards(commands, None, window, cx);
        let others_block = div().flex().flex_col().gap(zpx(4.0)).children(others_el);
        let add = self.add_button(None, None, cx);
        // Phased plans list the other checks first; a plan without phases lists them last.
        let (before, after) = if phases.is_empty() {
            (None, Some(others_block))
        } else {
            (Some(others_block), None)
        };
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(heading),
            )
            .children(before)
            .child(div().flex().flex_col().gap(zpx(8.0)).children(commands_el))
            .child(div().flex().child(add))
            .children(after)
            .into_any_element()
    }

    fn render_manual_page(&self, manual: &[ManualItem], cx: &App) -> AnyElement {
        let t = tokens(cx);
        let sections = manual.chunk_by(|a, b| a.phase == b.phase).map(|group| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .children(group[0].phase.as_ref().map(|phase| {
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(format!("Phase {phase}").to_uppercase())
                }))
                .children(group.iter().map(|item| {
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_2)
                        .child(item.title.clone())
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Manual"),
            )
            .children(sections)
            .into_any_element()
    }

    fn nav_item(&self, item: NavItem, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let NavItem {
            id,
            label,
            icon: icon_key,
            count,
            done,
            off,
            page,
        } = item;
        let t = tokens(cx);
        track::tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .flex_none()
                .gap(zpx(8.0))
                .px(zpx(8.0))
                .typed(Type::Ui)
                .when(selected, |el| el.bg(t.accent.opacity(0.15)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.page = Some(page.clone());
                    cx.notify();
                }))
                .children(icon_key.map(|k| div().text_color(t.ink_dim).child(icon(k, Size::Xs))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(if selected { t.ink } else { t.ink_2 })
                        .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD))
                        .when(off, |el| el.opacity(0.5))
                        .child(label),
                )
                .when(off, |el| {
                    el.child(
                        div()
                            .px(zpx(4.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .typed(Type::Tag)
                            .text_color(t.ink_dim)
                            .child("OFF"),
                    )
                })
                .when(done && !off, |el| {
                    el.child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Check, Size::Xs)),
                    )
                })
                .children(count.map(|c| {
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .when(off, |el| el.opacity(0.5))
                        .child(c)
                })),
        )
        .into_any_element()
    }

    fn title(&self) -> String {
        let base = self
            .request
            .as_ref()
            .map_or("Start a goal", GoalRequest::title);
        match &self.plan {
            Some(plan) => format!("{base} · {}", plan.title),
            None => base.to_string(),
        }
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let blocked = self.blocked(cx);
        let ready = self.form.is_some();
        let busy = self.busy;
        let label = match &self.request {
            Some(GoalRequest::Edit(_)) => "Save",
            Some(GoalRequest::Extend(_)) => "Extend and resume",
            _ => "Start goal",
        };
        let cancel = button("goal-cancel", "Cancel", Variant::Subtle, cx)
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM);
        let cancel = if busy {
            cancel.opacity(0.5)
        } else {
            cancel.on_click(cx.listener(|this, _, _, cx| this.close(cx)))
        };
        let submit = button(
            "goal-submit",
            if busy { "Working…" } else { label },
            Variant::Primary,
            cx,
        )
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM);
        let submit = match (ready, blocked, busy) {
            (true, None, false) => submit.on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
            (_, Some(reason), _) => submit
                .opacity(0.5)
                .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx)),
            _ => submit.opacity(0.5),
        };
        div()
            .flex_none()
            .px(zpx(20.0))
            .py(zpx(10.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_t_1()
            .border_color(t.edge)
            .when(matches!(self.request, Some(GoalRequest::Edit(_))), |el| {
                el.child(
                    div()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("Applies after the current iteration"),
                )
            })
            .child(div().flex_1())
            .child(track::tracked("goal-cancel", cancel))
            .child(track::tracked("goal-submit", submit))
            .into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let mode = match &self.request {
            Some(GoalRequest::Start(_)) => "start",
            Some(GoalRequest::Edit(_)) => "edit",
            Some(GoalRequest::Extend(_)) => "extend",
            None => "invalid",
        };
        let Some(form) = &self.form else {
            return json!({
                "mode": mode,
                "title": self.title(),
                "ready": false,
                "error": self.load_error(cx).map(|e| e.message),
            });
        };
        let phases = self.phases();
        let manual = self.manual(&phases);
        let page = self.current_page(&phases, &manual);
        let unit = self.unit(cx);
        let other = form.other_rows();
        let mut nav = vec![json!({ "id": "goal", "label": "Goal" })];
        for p in &phases {
            let own = form.own_rows(&p.id);
            nav.push(json!({
                "id": format!("phase:{}", p.id),
                "label": format!("Phase {}", p.id),
                "count": (!own.is_empty()).then(|| on_count(form, &own)),
                "done": p.done,
                "off": form.phase_off.contains(&p.id),
            }));
        }
        nav.push(json!({
            "id": "other",
            "label": if phases.is_empty() { "Checks" } else { "Whole plan" },
            "count": (!other.is_empty()).then(|| on_count(form, &other)),
        }));
        if !manual.is_empty() {
            nav.push(
                json!({ "id": "manual", "label": "Manual", "count": manual.len().to_string() }),
            );
        }
        let checks = form.checks();
        let start = self.start();
        json!({
            "mode": mode,
            "title": self.title(),
            "ready": true,
            "source": self.spec.as_ref().map(|s| s.source).or(start.map(|s| s.source)),
            "findings": start.map(|s| s.findings.clone()).unwrap_or_default(),
            "withValidation": start.is_some_and(|s| s.with_validation),
            "page": match &page {
                Page::Goal => "goal".to_string(),
                Page::Phase(id) => format!("phase:{id}"),
                Page::Other => "other".to_string(),
                Page::Manual => "manual".to_string(),
            },
            "nav": nav,
            "checksOn": checks.len(),
            "checks": checks.iter().map(|c| match c {
                GoalCheck::Command { command, label, cwd, phases, timeout_secs } => json!({
                    "kind": "command", "command": command, "label": label, "cwd": cwd,
                    "phases": phases, "timeoutSecs": timeout_secs,
                }),
                GoalCheck::PlanBoxes { phase, .. } => json!({ "kind": "plan_boxes", "phase": phase }),
                GoalCheck::Evaluator { model } => json!({ "kind": "evaluator", "model": model }),
                GoalCheck::Validation { .. } => json!({ "kind": "validation" }),
            }).collect::<Vec<_>>(),
            "rows": form.rows.iter().map(|r| json!({
                "id": r.id,
                "kind": check_kind_label(&r.check),
                "on": r.on,
                "added": r.added,
                "included": form.included(r),
            })).collect::<Vec<_>>(),
            "blocked": self.blocked(cx),
            "fields": {
                "condition": form.condition,
                "workPrompt": form.work_prompt,
                "iterations": form.iterations,
                "budget": match unit { Unit::Usd => &form.cost_usd, Unit::Tokens => &form.tokens },
                "minutes": form.active_minutes,
                "unit": match unit { Unit::Usd => "usd", Unit::Tokens => "tokens" },
            },
            "phaseOff": form.phase_off,
            "editing": self.editing,
            "manual": manual.iter().map(|m| m.title.clone()).collect::<Vec<_>>(),
            "runIn": {
                "mode": match form.run_in { RunIn::This => "this", RunIn::New => "new" },
                "harness": form.harness.as_str(),
                "model": form.model,
                "permission": form.permission.map(|p| p.as_str()),
            },
            "file": self.spec.as_ref().and_then(|s| s.source_ref.as_deref()).map(doc::basename),
            "busy": self.busy,
            "error": self.error.as_ref().map(|e| e.message.clone()),
        })
    }
}

impl Render for GoalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let title = self.title();
        // Tauri's " · {plan}" suffix is font-normal.
        let plan_title = title.find(" · ").map(|at| {
            let normal = HighlightStyle {
                font_weight: Some(FontWeight::NORMAL),
                ..Default::default()
            };
            (at..title.len(), normal)
        });
        let header = div()
            .h(zpx(38.0))
            .flex_none()
            .px(zpx(20.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(div().text_color(t.ink_4).child(icon(Key::Goal, Size::Sm)))
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(StyledText::new(title).with_highlights(plan_title)),
            );
        let error = self.error.as_ref().map(|e| {
            error_note(
                "goal-error",
                e,
                cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                }),
                cx,
            )
        });
        let footer = self.render_footer(cx);
        if self.form.is_none() {
            let (message, token) = match (&self.request, self.load_error(cx)) {
                (None, _) => (
                    "This goal tab's request could not be read.".to_string(),
                    Type::Ui,
                ),
                (_, Some(e)) => (e.message, Type::Body),
                (_, None) => ("Loading…".to_string(), Type::Ui),
            };
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(t.surface)
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .typed(token)
                        .text_color(t.ink_4)
                        .child(message),
                )
                .child(footer)
                .into_any_element();
        }
        let phases = self.phases();
        let manual = self.manual(&phases);
        let page = self.current_page(&phases, &manual);
        let checks_on = self.form.as_ref().map_or(0, |f| f.checks().len());

        let mut nav = div()
            .id("goal-nav")
            .w(zpx(208.0))
            .flex_none()
            .p(zpx(8.0))
            .flex()
            .flex_col()
            .gap(zpx(1.0))
            .overflow_y_scroll()
            .border_r_1()
            .border_color(t.edge)
            .child(self.nav_item(
                NavItem {
                    id: "goal-nav:goal".into(),
                    label: "Goal".into(),
                    icon: Some(Key::Goal),
                    count: None,
                    done: false,
                    off: false,
                    page: Page::Goal,
                },
                page == Page::Goal,
                cx,
            ))
            .child(
                div()
                    .mx(zpx(8.0))
                    .mt(zpx(14.0))
                    .mb(zpx(6.0))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(format!("CHECKS · {checks_on} ON")),
            );
        for p in &phases {
            let (count, off) = match &self.form {
                Some(form) => {
                    let own = form.own_rows(&p.id);
                    (
                        (!own.is_empty()).then(|| on_count(form, &own)),
                        form.phase_off.contains(&p.id),
                    )
                }
                None => (None, false),
            };
            let page_of = Page::Phase(p.id.clone());
            let selected = page == page_of;
            nav = nav.child(self.nav_item(
                NavItem {
                    id: format!("goal-nav:phase:{}", p.id),
                    label: format!("Phase {}", p.id),
                    icon: None,
                    count,
                    done: p.done,
                    off,
                    page: page_of,
                },
                selected,
                cx,
            ));
        }
        let other_count = self.form.as_ref().and_then(|f| {
            let other = f.other_rows();
            (!other.is_empty()).then(|| on_count(f, &other))
        });
        let other_label = if phases.is_empty() {
            "Checks"
        } else {
            "Whole plan"
        };
        nav = nav.child(self.nav_item(
            NavItem {
                id: "goal-nav:other".into(),
                label: other_label.into(),
                icon: None,
                count: other_count,
                done: false,
                off: false,
                page: Page::Other,
            },
            page == Page::Other,
            cx,
        ));
        if !manual.is_empty() {
            nav = nav.child(self.nav_item(
                NavItem {
                    id: "goal-nav:manual".into(),
                    label: "Manual".into(),
                    icon: None,
                    count: Some(manual.len().to_string()),
                    done: false,
                    off: false,
                    page: Page::Manual,
                },
                page == Page::Manual,
                cx,
            ));
        }

        let content = match &page {
            Page::Goal => self.render_goal_page(window, cx),
            Page::Phase(id) => match phases.iter().find(|p| &p.id == id) {
                Some(phase) => self.render_phase_page(phase, window, cx),
                None => div().into_any_element(),
            },
            Page::Other => self.render_other_page(&phases, window, cx),
            Page::Manual => self.render_manual_page(&manual, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.surface)
            .child(header)
            .child(
                div().flex_1().min_h_0().flex().child(nav).child(
                    div()
                        .id("goal-page")
                        .flex_1()
                        .min_w_0()
                        .px(zpx(20.0))
                        .py(zpx(16.0))
                        .overflow_y_scroll()
                        .child(content)
                        .children(error),
                ),
            )
            .child(footer)
            .into_any_element()
    }
}
