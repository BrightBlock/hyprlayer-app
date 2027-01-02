//! The `goal` tab: `GoalSheet` as a tab rather than a dialog. Submit starts, saves or extends
//! the goal and closes the tab; Cancel closes it.

mod cards;
mod form;
mod pages;

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::goals::DeriveGoalRequest;
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{GoalCheck, GoalDetail, GoalSource, GoalSpec, Stage};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use self::form::{Editor, Field};
use super::sheet::{
    GoalForm, ManualItem, Page, RunIn, SheetPhase, Unit, check_kind_label, default_page,
    manual_items, on_count, resolve_page, sheet_phases,
};
use super::{GoalRequest, StartRequest, Target};
use crate::error::{UiError, error_banner as error_note};
use crate::events::Topic;
use crate::features::session::drafts;
use crate::plan_doc::{self as doc, PlanDoc};
use crate::query::{Query, fetch};
use crate::services::Services;
use crate::tabs::kinds::{self, Change, Redraft, TabKind, TabPlace};

pub struct GoalKind(pub Services);

impl TabKind for GoalKind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let (services, place) = (self.0.clone(), place.clone());
        cx.new(|cx| GoalView::new(services, place, window, cx))
            .into()
    }

    fn focus(&self, view: &AnyView, window: &mut Window, cx: &mut App) -> bool {
        let Some(focus) = (view.clone().downcast::<GoalView>().ok())
            .and_then(|view| view.update(cx, |v, cx| v.keyboard(cx)))
        else {
            return false;
        };
        window.focus(&focus, cx);
        // WHY: a route change gives the shell the keyboard after this frame.
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
        true
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<GoalView>()
            .map(|v| v.read(cx).dump(cx))
            .unwrap_or(Value::Null)
    }

    fn close(&self, _: &TabPlace, view: Option<&AnyView>, _archived: bool, cx: &mut App) {
        if let Some(view) = view.and_then(|v| v.clone().downcast::<GoalView>().ok()) {
            view.update(cx, |v, cx| v.hand_back(cx));
        }
    }
}

/// Where the sheet's spec comes from.
enum Source {
    Given(GoalSpec),
    /// Created once the settings name the harness to derive for.
    Derive(Option<Entity<Query<DeriveGoalRequest, GoalSpec>>>),
    Goal(Entity<Query<String, GoalDetail>>),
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
    settled: bool,
    error: Option<UiError>,
    loading: FocusHandle,
    early: String,
    _subscriptions: Vec<Subscription>,
}

impl GoalView {
    fn new(
        services: Services,
        place: TabPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = place.spec.key.as_deref().and_then(GoalRequest::parse);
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
            cx.observe_in(&services.settings, window, |this, _, window, cx| {
                this.settle(window, cx)
            }),
            cx.observe_in(&services.sessions, window, |this, _, window, cx| {
                this.settle(window, cx)
            }),
        ];
        if let Source::Goal(goal) = &source {
            subscriptions
                .push(cx.observe_in(goal, window, |this, _, window, cx| this.settle(window, cx)));
        }
        let mut this = Self {
            services,
            place,
            request,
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
            settled: false,
            error: None,
            loading: cx.focus_handle(),
            early: String::new(),
            _subscriptions: subscriptions,
        };
        this.settle(window, cx);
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
    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = self.services.app_settings(cx);
        let features = self
            .services
            .connection
            .read(cx)
            .server_features()
            .unwrap_or_default();
        if let (Source::Derive(None), Some(start), Some(settings)) =
            (&self.source, self.start(), settings.as_ref())
        {
            let harness = match &start.target {
                Target::Session { .. } => self.session(cx).map(|a| a.session.harness),
                Target::NewSession { .. } => {
                    Some(super::Launch::from_settings(Some(settings), &features).harness)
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
                .push(cx.observe_in(&query, window, |this, _, window, cx| {
                    this.settle(window, cx)
                }));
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
                &features,
            ));
        }
        self.follow_plan(window, cx);
        let opens = self.form.is_some() && self.editors.is_empty();
        if let (true, Some(form)) = (opens && self.on_goal_page(), self.form.as_mut()) {
            form.condition.push_str(&std::mem::take(&mut self.early));
        }
        self.sync_editors(window, cx);
        if opens {
            self.caret_to_end(cx);
            if self.loading.is_focused(window) {
                match self.keyboard(cx) {
                    Some(focus) => window.focus(&focus, cx),
                    None => window.blur(cx),
                }
            }
        }
        cx.notify();
    }

    fn keyboard(&self, cx: &App) -> Option<FocusHandle> {
        if self.form.is_none() {
            return Some(self.loading.clone());
        }
        self.on_goal_page().then(|| self.condition_focus(cx))?
    }

    fn on_goal_page(&self) -> bool {
        let phases = self.phases();
        self.current_page(&phases, &self.manual(&phases)) == Page::Goal
    }

    fn typed_early(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let held = e.keystroke.modifiers;
        if self.form.is_some() || held.control || held.platform {
            return;
        }
        match (e.keystroke.key.as_str(), &e.keystroke.key_char) {
            ("backspace", _) => _ = self.early.pop(),
            ("enter" | "tab" | "escape", _) | (_, None) => return,
            (_, Some(typed)) => self.early.push_str(typed),
        }
        cx.stop_propagation();
    }

    /// A goal from a plan reads it for phase names, finished phases and manual criteria.
    fn follow_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let observed = cx.observe_in(&query, window, |this, _, window, cx| {
            this.reparse(window, cx)
        });
        self.plan_doc = Some((path, query, observed));
    }

    fn reparse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parsed = self.plan_doc.as_ref().and_then(|(path, query, _)| {
            let d = query.read(cx).last()?;
            let stamp = doc::stamp(&d.content);
            (self.plan_parsed != Some(stamp)).then(|| (stamp, doc::parse(&d.content, path)))
        });
        if let Some((stamp, plan)) = parsed {
            self.plan_parsed = Some(stamp);
            self.plan = Some(plan);
            self.sync_editors(window, cx);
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

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.hand_back(cx);
        self.close(cx);
        if let Some(tab) = self.start().and_then(|s| s.from_tab) {
            kinds::request(&self.place, Change::Show(tab), cx);
        }
    }

    fn hand_back(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.edited() {
            self.redraft(text, cx);
        }
    }

    fn redraft(&mut self, text: String, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.settled, true) {
            return;
        }
        let redraft = self.start().and_then(|start| {
            Some(Redraft {
                tab: start.from_tab?,
                session: match &start.target {
                    Target::Session { id } => Some(id.clone()),
                    Target::NewSession { .. } => None,
                },
                was: start.text.clone().unwrap_or_default(),
                text,
            })
        });
        if let Some(redraft) = redraft {
            kinds::request(&self.place, Change::Redraft(redraft), cx);
        }
    }

    fn edited(&self) -> Option<String> {
        let (form, spec) = self.form.as_ref().zip(self.spec.as_ref())?;
        let [goal, work] = [&form.condition, &form.work_prompt].map(|t| t.trim());
        let reworked = work != spec.work_prompt.trim() && work != goal;
        let edited = reworked || goal != spec.condition.trim();
        let text = drafts::ahead_of([goal], if reworked { work } else { "" });
        (edited && !text.is_empty()).then_some(text)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let title = self.title();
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
                .track_focus(&self.loading)
                .on_key_down(cx.listener(Self::typed_early))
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
                        .px(zpx(20.0))
                        .typed(token)
                        .text_color(t.ink_4)
                        .child(div().min_w_0().text_center().child(message)),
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
            Page::Goal => self.render_goal_page(cx),
            Page::Phase(id) => match phases.iter().find(|p| &p.id == id) {
                Some(phase) => self.render_phase_page(phase, cx),
                None => div().into_any_element(),
            },
            Page::Other => self.render_other_page(&phases, cx),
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
