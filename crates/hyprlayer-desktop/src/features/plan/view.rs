//! The `plan` tab: `PlanAside` and `PlanPanel` over one thoughts plan. Opening or reading it
//! never writes; approve, until-met and a manual check-off are the only writes, each a click.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, AnyElement, AnyView, App, AppContext as _, Context, Entity, FontWeight, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::frontmatter::{FmPatch, FmValue};
use hyprlayer_core::runtime::goals::{DeriveGoalRequest, GoalTarget, StartGoalRequest};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{
    Goal, GoalCheck, GoalDetail, GoalSource, GoalSpec, GoalStatus, SessionState, Stage,
};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::doc::{self, CheckGroup, PlanDoc, RowKind};
use super::stem;
use super::tracker::{
    self, approval, phase_line, phases_line, progress_label, Approval, Mode, PhaseState, Signal,
    TaskState, Tracked, TrackedPhase,
};
use super::widgets::{chip, error_note, segment, segmented, task_box};
use crate::error::UiError;
use crate::events::Topic;
use crate::features::goals::checks::{command_outcomes, criterion_outcome, CommandOutcome};
use crate::features::goals::sheet::Unit;
use crate::features::goals::{
    harness_label, permission_label, stage_permission, GoalRequest, Launch, StartRequest, Target,
};
use crate::features::library::DOC;
use crate::features::review::lifecycle::LifecycleSteps;
use crate::features::session::model::SessionModel;
use crate::features::session::ready;
use crate::features::session::rows::{self, Plan};
use crate::features::session::transcript::Transcript;
use crate::features::terminal::{launch_in_cli, runs_in_cli, ActionAgent};
use crate::query::{fetch, Query};
use crate::services::Services;
use crate::tabs::kinds::{self, Change, TabKind, TabPlace, TabUpdate};
use crate::tabs::tree::{TabSpec, SESSION};

pub struct PlanKind(pub Services);

/// The last few plan docs read, newest first: a rebuilt panel starts from its copy, as
/// react-query's cache gives `usePlan` the doc on the frame a tab switch remounts it.
#[derive(Default)]
struct ReadDocs(Vec<(String, Document)>);

impl Global for ReadDocs {}

const READ_DOCS: usize = 8;

fn remember(path: &str, doc: Document, cx: &mut App) {
    let docs = &mut cx.default_global::<ReadDocs>().0;
    docs.retain(|(p, _)| p != path);
    docs.insert(0, (path.to_string(), doc));
    docs.truncate(READ_DOCS);
}

fn recall(path: &str, cx: &App) -> Option<Document> {
    (cx.try_global::<ReadDocs>()?.0.iter())
        .find(|(p, _)| p == path)
        .map(|(_, doc)| doc.clone())
}

impl TabKind for PlanKind {
    fn open(&self, place: &TabPlace, _: &mut Window, cx: &mut App) -> AnyView {
        let (services, place) = (self.0.clone(), place.clone());
        // A `plan` tab always opens a doc; only the aside has an inline plan to show.
        cx.new(|cx| PlanView::new(services, place, None, cx)).into()
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<PlanView>()
            .map(|v| v.read(cx).dump(cx))
            .unwrap_or(Value::Null)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Build {
    Once,
    Until,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    All,
    Range,
    One,
}

impl Scope {
    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Range => "range",
            Self::One => "one",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Limit {
    Iterations,
    Budget,
    Minutes,
}

impl Limit {
    const ALL: [Limit; 3] = [Self::Iterations, Self::Budget, Self::Minutes];

    fn key(self) -> &'static str {
        match self {
            Self::Iterations => "iterations",
            Self::Budget => "budget",
            Self::Minutes => "minutes",
        }
    }
}

type Derive = (
    DeriveGoalRequest,
    Entity<Query<DeriveGoalRequest, GoalSpec>>,
    Subscription,
);

type LimitInputs = Vec<(Limit, Entity<InputState>, Subscription)>;

/// The draft footer's "Build until met": a derived goal, approved and started in one click.
struct Until {
    scope: Scope,
    from: String,
    to: String,
    one: String,
    edits: HashMap<Limit, String>,
    /// Built for the derived spec's budget unit.
    inputs: Option<(Unit, LimitInputs)>,
    derive: Option<Derive>,
}

type DocQuery = Entity<Query<String, Document>>;
type GoalQuery = Entity<Query<String, GoalDetail>>;

/// What `reparse` reads: a plan doc's query, or the session whose transcript holds the inline plan
/// it presented, which no `get_doc` can fetch. Both handles are weak, since the aside outlives a
/// closed tab.
enum Source {
    Doc(DocQuery),
    Inline {
        model: WeakEntity<SessionModel>,
        transcript: WeakEntity<Transcript>,
    },
}

impl Source {
    fn doc(&self) -> Option<&DocQuery> {
        match self {
            Self::Doc(query) => Some(query),
            Self::Inline { .. } => None,
        }
    }

    fn inline(&self) -> bool {
        matches!(self, Self::Inline { .. })
    }
}

pub struct PlanView {
    services: Services,
    place: TabPlace,
    /// A doc plan's path, and `""` for an inline plan, which `parsePlanDoc` takes as its path.
    path: String,
    source: Source,
    goals: Entity<Query<String, Vec<Goal>>>,
    settings: Entity<Query<(), AppSettings>>,
    plan: Option<PlanDoc>,
    parsed: Option<u64>,
    titled: Option<String>,
    build: Build,
    until: Option<Until>,
    /// The live goal's detail, for each check's last outcome.
    goal: Option<(String, GoalQuery, Subscription)>,
    /// Phases flipped from their default, reset when the current phase moves.
    flipped: BTreeSet<String>,
    epoch: Option<(Mode, Option<usize>)>,
    completed_flipped: bool,
    manual_collapsed: bool,
    approving: bool,
    starting: bool,
    /// The doc's mtime when a build launched: approval stays off until the doc changes.
    launched: Option<f64>,
    checking: BTreeSet<String>,
    error: Option<UiError>,
    /// Validate, review and ship once an implement session builds this plan.
    lifecycle: Entity<LifecycleSteps>,
    _subscriptions: Vec<Subscription>,
}

fn in_scope(labels: &[String], scope: Scope, from: &str, to: &str, one: &str) -> Vec<String> {
    match scope {
        Scope::All => Vec::new(),
        Scope::One => vec![one.to_string()],
        Scope::Range => {
            let at = |l: &str| labels.iter().position(|x| x == l);
            match (at(from), at(to)) {
                (Some(a), Some(b)) => labels[a.min(b)..=a.max(b)].to_vec(),
                _ => Vec::new(),
            }
        }
    }
}

/// The derived spec under the user's limit edits; `None` while an edit isn't a positive number.
fn with_limits(spec: &GoalSpec, edits: &HashMap<Limit, String>) -> Option<GoalSpec> {
    let mut spec = spec.clone();
    let usd = Unit::of_limits(&spec.limits) == Unit::Usd;
    for (limit, text) in edits {
        let n: f64 = text
            .trim()
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite() && *n > 0.0)?;
        match limit {
            Limit::Iterations if n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
                spec.limits.max_iterations = n as u32
            }
            Limit::Budget if usd => spec.limits.max_cost_usd = Some(n),
            Limit::Budget if n.fract() == 0.0 && n <= f64::from(u32::MAX) => {
                spec.limits.max_tokens = Some(n as u32)
            }
            Limit::Minutes if (n * 60.0).round() <= f64::from(u32::MAX) => {
                spec.limits.max_active_secs = (n * 60.0).round() as u32
            }
            _ => return None,
        }
    }
    Some(spec)
}

fn limit_text(spec: &GoalSpec, limit: Limit) -> String {
    let l = &spec.limits;
    match limit {
        Limit::Iterations => l.max_iterations.to_string(),
        Limit::Budget => match (l.max_cost_usd, l.max_tokens) {
            (Some(usd), _) => usd.to_string(),
            (None, Some(tokens)) => tokens.to_string(),
            (None, None) => String::new(),
        },
        Limit::Minutes => {
            ((f64::from(l.max_active_secs) / 60.0 * 100.0).round() / 100.0).to_string()
        }
    }
}

fn commands(spec: &GoalSpec) -> Vec<String> {
    spec.checks
        .iter()
        .filter_map(|c| match c {
            GoalCheck::Command { command, .. } => Some(command.clone()),
            _ => None,
        })
        .collect()
}

fn manual_titles<'a>(phases: impl Iterator<Item = &'a TrackedPhase>) -> Vec<String> {
    phases
        .flat_map(|p| {
            p.rows
                .iter()
                .filter(|r| r.kind == RowKind::Check(Some(CheckGroup::Manual)))
                .map(|r| r.title.clone())
        })
        .collect()
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn status_patch() -> FmPatch {
    FmPatch {
        set: vec![("status".into(), FmValue::Str("active".into()))],
        remove: Vec::new(),
    }
}

/// The agent may be editing the same file, so a stale mtime gets one retry on a fresh read.
async fn retry_conflict<T, F, Fut>(mut attempt: F) -> Result<T, WireError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, WireError>>,
{
    match attempt().await {
        Err(e) if e.code == "doc_conflict" => attempt().await,
        other => other,
    }
}

/// `activatePlan`: a draft becomes active once something builds from it.
async fn activate(c: &RpcClient, path: &str) -> Result<(), WireError> {
    retry_conflict(move || async move {
        let doc = c.get_doc(path.to_string()).await?;
        if doc::is_draft(doc::parse(&doc.content, path).status.as_deref()) {
            c.patch_doc_frontmatter(path.to_string(), status_patch(), doc.mtime_ms)
                .await?;
        }
        Ok(())
    })
    .await
}

/// `checkOffTasks` for one manual check; an unchanged doc is not saved.
async fn check_off(c: &RpcClient, path: &str, key: &str, title: &str) -> Result<(), WireError> {
    retry_conflict(move || async move {
        let doc = c.get_doc(path.to_string()).await?;
        match doc::toggle(&doc.content, key, title, true) {
            Some(next) if next != doc.content => {
                c.save_doc(path.to_string(), next, doc.mtime_ms).await?;
                Ok(())
            }
            _ => Ok(()),
        }
    })
    .await
}

impl PlanView {
    pub(super) fn new(
        services: Services,
        place: TabPlace,
        inline: Option<Entity<Transcript>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // An inline plan is parsed with no path, as `usePlan` parses it.
        let path = match inline {
            Some(_) => String::new(),
            None => place.spec.key.clone().unwrap_or_default(),
        };
        // Reparse follows the session model, not its transcript, which notifies on every scroll.
        let (source, reparse) = match inline {
            Some(transcript) => {
                let model = transcript.read(cx).model().clone();
                let reparse = cx.observe(&model, |this, _, cx| this.reparse(cx));
                let source = Source::Inline {
                    model: model.downgrade(),
                    transcript: transcript.downgrade(),
                };
                (source, reparse)
            }
            None => {
                let doc = services.query(
                    path.clone(),
                    &[Topic::Docs],
                    fetch(|c: Arc<RpcClient>, path: String| async move { c.get_doc(path).await }),
                    cx,
                );
                if let Some(read) = recall(&path, cx) {
                    doc.update(cx, |q, cx| q.set(read, cx));
                }
                let reparse = cx.observe(&doc, |this, _, cx| this.reparse(cx));
                (Source::Doc(doc), reparse)
            }
        };
        let goals = services.query(
            place.workstream.clone(),
            &[Topic::Goals],
            fetch(
                |c: Arc<RpcClient>, ws: String| async move { c.list_goals(Some(ws), true).await },
            ),
            cx,
        );
        let settings = services.query(
            (),
            &[Topic::Bootstrap],
            fetch(|c: Arc<RpcClient>, ()| async move { c.get_app_settings().await }),
            cx,
        );
        let lifecycle = {
            let (services, place) = (services.clone(), place.clone());
            cx.new(|cx| LifecycleSteps::new(services, place, cx))
        };
        let subscriptions = vec![
            cx.observe(&lifecycle, |_, _, cx| cx.notify()),
            reparse,
            // Not from render: a plan tab behind another still follows its goal.
            cx.observe(&goals, |this, _, cx| {
                this.follow_goal(cx);
                cx.notify();
            }),
            cx.observe(&settings, |_, _, cx| cx.notify()),
            cx.observe(&services.workstreams, |_, _, cx| cx.notify()),
            cx.observe(&services.sessions, |_, _, cx| cx.notify()),
        ];
        let mut view = Self {
            services,
            place,
            path,
            source,
            goals,
            settings,
            plan: None,
            parsed: None,
            titled: None,
            build: Build::Once,
            until: None,
            goal: None,
            flipped: BTreeSet::new(),
            epoch: None,
            completed_flipped: false,
            manual_collapsed: false,
            approving: false,
            starting: false,
            launched: None,
            checking: BTreeSet::new(),
            error: None,
            lifecycle,
            _subscriptions: subscriptions,
        };
        // A quiet session's model may never notify again; `usePlan` parses at render.
        view.reparse(cx);
        view
    }

    /// The inline plan's newest revision, which carries both its text and the card to jump to.
    fn inline_plan(&self, cx: &App) -> Option<Plan> {
        let Source::Inline { model, .. } = &self.source else {
            return None;
        };
        (model.upgrade()?.read(cx).entry())
            .and_then(|e| ready::session_plan(&e.view.items, e.stage))
            .filter(|plan| plan.key == rows::INLINE_PLAN_KEY)
    }

    /// Once per distinct content, so a render never parses.
    fn reparse(&mut self, cx: &mut Context<Self>) {
        let content = match &self.source {
            Source::Doc(doc) => (doc.read(cx).last().cloned()).map(|d| {
                let content = d.content.clone();
                remember(&self.path, d, cx);
                content
            }),
            Source::Inline { .. } => self.inline_plan(cx).and_then(|plan| plan.text),
        };
        let parsed = content.and_then(|content| {
            let stamp = doc::stamp(&content);
            (self.parsed != Some(stamp)).then(|| (stamp, doc::parse(&content, &self.path)))
        });
        if let Some((stamp, plan)) = parsed {
            self.parsed = Some(stamp);
            if self.titled.as_deref() != Some(plan.title.as_str()) {
                self.titled = Some(plan.title.clone());
                let update = TabUpdate {
                    title: Some(plan.title.clone()),
                    ..Default::default()
                };
                kinds::update(&self.place, update, cx);
            }
            self.plan = Some(plan);
        }
        cx.notify();
    }

    /// The doc read's failure; an inline plan reads nothing, so it has none.
    fn doc_error(&self, cx: &App) -> Option<String> {
        (self.source.doc()?.read(cx).error()).map(|e| e.message.clone())
    }

    /// Only an indexed thoughts doc may be written; an inline plan is not ours to edit.
    fn indexed(&self, cx: &App) -> bool {
        self.source
            .doc()
            .and_then(|doc| doc.read(cx).last())
            .is_some_and(|d| !d.meta.backend.is_empty())
    }

    fn signal(&self, cx: &App) -> Signal {
        let ws = &self.place.workstream;
        let stage = self
            .services
            .workstreams
            .read(cx)
            .last()
            .and_then(|l| l.iter().find(|w| &w.item.id == ws).map(|w| w.item.stage));
        // The plan's own session is G7's; until then only a plan-stage session can be writing it.
        let busy = self.services.sessions.read(cx).last().is_some_and(|l| {
            l.iter().any(|a| {
                &a.workstream.id == ws
                    && a.session.stage == Stage::Plan
                    && (a.session.working
                        || matches!(
                            a.session.state,
                            SessionState::Starting
                                | SessionState::AwaitingPermission
                                | SessionState::AwaitingQuestion
                        ))
            })
        });
        Signal { stage, busy }
    }

    fn tracked(&self, cx: &App) -> Option<Tracked> {
        self.plan
            .as_ref()
            .map(|p| tracker::track(p, self.signal(cx)))
    }

    /// One build at a time, whichever button started it.
    fn building(&self) -> bool {
        self.approving || self.starting
    }

    fn doc_mtime(&self, cx: &App) -> Option<f64> {
        (self.source.doc()?.read(cx).last()).map(|d| d.mtime_ms)
    }

    fn latched(&self, cx: &App) -> bool {
        self.launched.is_some() && self.launched == self.doc_mtime(cx)
    }

    /// Hidden while latched, so no second click builds before the activation re-reads. An inline
    /// plan's own approval, `approvalFor`'s message branch, is G7's.
    fn approve_state(&self, tracked: &Tracked, cx: &App) -> Approval {
        match tracked.mode {
            Mode::Draft if !self.latched(cx) && !self.source.inline() => {
                let status = self.plan.as_ref().and_then(|p| p.status.as_deref());
                approval(self.indexed(cx), status, self.signal(cx))
            }
            _ => Approval::Hidden,
        }
    }

    fn latch(&mut self, cx: &App) {
        self.launched = self.doc_mtime(cx);
    }

    fn launch(&self, cx: &App) -> Launch {
        Launch::from_settings(self.settings.read(cx).last())
    }

    fn live_goal<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goals.read(cx).last()?.iter().find(|g| {
            matches!(g.status, GoalStatus::Running | GoalStatus::Paused)
                && g.source_ref.as_deref() == Some(self.path.as_str())
        })
    }

    /// The detail follows the plan's live goal, and goes with it.
    fn follow_goal(&mut self, cx: &mut Context<Self>) {
        let live = self.live_goal(cx).map(|g| g.id.clone());
        if self.goal.as_ref().map(|(id, _, _)| id) == live.as_ref() {
            return;
        }
        self.goal = live.map(|id| {
            let query = self.services.query(
                id.clone(),
                &[Topic::Goals],
                fetch(|c: Arc<RpcClient>, id: String| async move { c.get_goal(id).await }),
                cx,
            );
            let observed = cx.observe(&query, |_, _, cx| cx.notify());
            (id, query, observed)
        });
    }

    fn outcomes(&self, cx: &App) -> Vec<CommandOutcome> {
        self.goal
            .as_ref()
            .and_then(|(_, q, _)| q.read(cx).last())
            .map(command_outcomes)
            .unwrap_or_default()
    }

    fn open_tab(&self, spec: TabSpec, cx: &mut App) {
        kinds::request(&self.place, Change::Open(spec), cx);
    }

    /// `headerAction`: a thoughts doc opens in the Library with its project to go back to, any
    /// other file in a doc tab.
    fn open_doc(&self, window: &mut Window, cx: &mut App) {
        let indexed = self.indexed(cx);
        let id = (self.source.doc())
            .and_then(|doc| doc.read(cx).last())
            .map(|d| d.meta.id.clone());
        match id.filter(|_| indexed) {
            Some(id) => {
                let from = self.services.workstreams.read(cx).last().and_then(|l| {
                    l.iter()
                        .find(|w| w.item.id == self.place.workstream)
                        .map(|w| w.item.project_path.clone())
                });
                if let Some(nav) = cx.global::<crate::navigation::Services>().nav.upgrade() {
                    nav.update(cx, |n, cx| n.show_doc(id, from, window, cx));
                }
            }
            None => {
                let spec = TabSpec::keyed(DOC, self.path.clone(), stem(&self.path));
                self.open_tab(spec, cx);
            }
        }
    }

    /// `HEADER_BUTTON`: "Open in Library" for an indexed doc, else "Open file".
    fn header_action(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let label = if self.indexed(cx) {
            "Open in Library"
        } else {
            "Open file"
        };
        tracked_div(
            "plan-open-doc",
            div()
                .id("plan-open-doc")
                .relative()
                .flex_none()
                .h(zpx(26.0))
                .px(zpx(8.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.edge)
                .cursor_pointer()
                .typed(Type::UiSm)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink_2)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(cx.listener(|this, _, window, cx| this.open_doc(window, cx)))
                .child(label)
                .child(icon(Key::External, Size::Xs)),
        )
    }

    /// `openPlanStageTab`: the implement tab carries the plan it was approved from.
    fn open_session(&self, session: String, cx: &mut App) {
        let spec = TabSpec::keyed(SESSION, session, "Implement").with_doc(&self.path, "plan");
        self.open_tab(spec, cx);
    }

    fn reread(&self, cx: &mut Context<Self>) {
        if let Some(doc) = self.source.doc().cloned() {
            doc.update(cx, |q, cx| q.invalidate(cx));
        }
    }

    /// `requestTranscriptJump`: the inline plan's card in the chat beside the aside.
    fn show_in_chat(&self, cx: &mut App) {
        let Source::Inline { transcript, .. } = &self.source else {
            return;
        };
        let Some((transcript, plan)) = transcript.upgrade().zip(self.inline_plan(cx)) else {
            return;
        };
        transcript.update(cx, |t, cx| t.scroll_to_tool(&plan.tool_use_id, cx));
    }

    /// `approvePlan` for a thoughts doc: starts the implement session with the plan attached,
    /// and only once it launched marks a draft active.
    fn approve(&mut self, cx: &mut Context<Self>) {
        if self.building() || self.latched(cx) || self.settings.read(cx).last().is_none() {
            return;
        }
        self.approving = true;
        self.error = None;
        cx.notify();
        match runs_in_cli(Stage::Implement, cx) {
            true => self.approve_in_cli(cx),
            false => self.build(cx),
        }
    }

    /// `approvePlan` with Settings' CLI default: the plan goes active, then an agent tab builds it.
    fn approve_in_cli(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        self.services.call(
            move |c| async move { activate(&c, &path).await },
            |this, result, cx| match result {
                Ok(()) => this.build_in_cli(cx),
                Err(e) => {
                    this.approving = false;
                    this.error = Some(e);
                    cx.notify();
                }
            },
            cx,
        );
    }

    fn build_in_cli(&mut self, cx: &mut Context<Self>) {
        let action = ActionAgent::new(Stage::Implement, "Implement").docs(vec![self.path.clone()]);
        let Some(launched) = launch_in_cli(&self.place.workstream, action, cx) else {
            return self.build(cx);
        };
        cx.spawn(async move |this, cx| {
            let started = launched.wait().await;
            let _ = this.update(cx, |this, cx| {
                this.approving = false;
                if started {
                    this.latch(cx);
                }
                this.reread(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// `approvePlanAndBuild`'s native start: an implement session on the plan, which then goes active.
    fn build(&mut self, cx: &mut Context<Self>) {
        let launch = self.launch(cx);
        let (ws, path) = (self.place.workstream.clone(), self.path.clone());
        self.services.call(
            move |c| async move {
                let request = StreamRequest::StartStageSession {
                    workstream_id: ws,
                    stage: Stage::Implement,
                    input: String::new(),
                    attached_docs: vec![path.clone()],
                    opts: StreamStartOpts {
                        harness: Some(launch.harness),
                        model: launch.model,
                        effort: launch.effort,
                        permission_mode: launch.permission,
                        ..StreamStartOpts::default()
                    },
                    echo_user_messages: false,
                    with_meta: false,
                    all_partials: false,
                };
                let (response, stream_id, events) = c.open_session_stream(request).await?;
                let StreamResponse::StartStageSession { session, .. } = response else {
                    let _ = c.cancel_stream(stream_id).await;
                    return Err(WireError::protocol(
                        "start_stage_session was answered with another command's response",
                    ));
                };
                // The session lives on in the server; this client never reads its stream.
                let launched = c.launch_and_converse(session.id.clone()).await;
                let _ = c.cancel_stream(stream_id).await;
                drop(events);
                launched?;
                let activated = activate(&c, &path).await.err();
                Ok((session.id, activated))
            },
            |this, result, cx| {
                this.approving = false;
                match result {
                    Ok((session, activated)) => {
                        this.latch(cx);
                        this.error = activated.map(UiError::from);
                        this.open_session(session, cx);
                        this.reread(cx);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    /// `approvePlanUntilMet`: the derived goal starts its own implement session.
    fn approve_until(&mut self, spec: GoalSpec, cx: &mut Context<Self>) {
        if self.building() || self.latched(cx) {
            return;
        }
        self.starting = true;
        self.error = None;
        cx.notify();
        let launch = self.launch(cx);
        let (ws, path) = (self.place.workstream.clone(), self.path.clone());
        self.services.call(
            move |c| async move {
                let target = GoalTarget::NewSession {
                    workstream_id: ws,
                    stage: Stage::Implement,
                    harness: Some(launch.harness),
                    model: launch.model,
                    effort: launch.effort,
                    permission_mode: launch.permission,
                    attached_docs: vec![path.clone()],
                };
                let goal = c.start_goal(StartGoalRequest { target, spec }).await?;
                let activated = activate(&c, &path).await.err();
                Ok((goal.session_id, activated))
            },
            |this, result, cx| {
                this.starting = false;
                match result {
                    Ok((session, activated)) => {
                        this.latch(cx);
                        this.error = activated.map(UiError::from);
                        this.open_session(session, cx);
                        this.reread(cx);
                        this.goals.update(cx, |q, cx| q.invalidate(cx));
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    fn check_off(&mut self, key: String, title: String, cx: &mut Context<Self>) {
        if !self.indexed(cx) || !self.checking.insert(key.clone()) {
            return;
        }
        self.error = None;
        cx.notify();
        let path = self.path.clone();
        let done_key = key.clone();
        self.services.call(
            move |c| async move { check_off(&c, &path, &key, &title).await },
            move |this, result, cx| {
                this.checking.remove(&done_key);
                match result {
                    Ok(()) => this.reread(cx),
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    fn open_sheet(&self, start: StartRequest, cx: &mut App) {
        self.open_tab(GoalRequest::Start(Box::new(start)).tab(), cx);
    }

    fn sheet_request(
        &self,
        phases: Vec<String>,
        manual: Vec<String>,
        spec: Option<GoalSpec>,
    ) -> StartRequest {
        let source = match (&spec, phases.len()) {
            (Some(spec), _) => spec.source,
            (None, 0) => GoalSource::Plan,
            (None, _) => GoalSource::PlanPhase,
        };
        StartRequest {
            text: None,
            source,
            plan: Some(self.path.clone()),
            phases,
            manual: Some(manual),
            spec,
            target: Target::NewSession {
                stage: Stage::Implement,
                attached: vec![self.path.clone()],
            },
            findings: Vec::new(),
            with_validation: false,
        }
    }

    fn set_build(&mut self, build: Build, cx: &mut Context<Self>) {
        self.build = build;
        let Some(tracked) = self.tracked(cx) else {
            return;
        };
        if build == Build::Until && self.until.is_none() {
            let labels: Vec<String> = tracked
                .phases
                .iter()
                .map(|p| p.label.clone())
                .filter(|l| !l.is_empty())
                .collect();
            let first = tracked
                .phases
                .iter()
                .find(|p| p.state != PhaseState::Done)
                .map(|p| p.label.clone())
                .filter(|l| !l.is_empty())
                .or_else(|| labels.first().cloned())
                .unwrap_or_default();
            self.until = Some(Until {
                scope: Scope::All,
                from: first.clone(),
                to: labels.last().cloned().unwrap_or_default(),
                one: first,
                edits: HashMap::new(),
                inputs: None,
                derive: None,
            });
        }
        cx.notify();
    }

    fn scope_phases(&self, tracked: &Tracked) -> Vec<String> {
        let Some(until) = &self.until else {
            return Vec::new();
        };
        let labels: Vec<String> = tracked
            .phases
            .iter()
            .map(|p| p.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        in_scope(&labels, until.scope, &until.from, &until.to, &until.one)
    }

    /// The derive follows the scope: a new request replaces the query and its subscription.
    fn follow_derive(&mut self, tracked: &Tracked, cx: &mut Context<Self>) {
        if self.build != Build::Until {
            return;
        }
        let Some(settings) = self.settings.read(cx).last() else {
            return;
        };
        let request = DeriveGoalRequest {
            workstream_id: self.place.workstream.clone(),
            source: GoalSource::Plan,
            harness: Some(Launch::from_settings(Some(settings)).harness),
            text: None,
            plan_path: Some(self.path.clone()),
            phases: self.scope_phases(tracked),
            research_path: None,
            findings: Vec::new(),
        };
        let Some(until) = &self.until else {
            return;
        };
        let same = until
            .derive
            .as_ref()
            .is_some_and(|(r, _, _)| r.phases == request.phases && r.harness == request.harness);
        if same {
            return;
        }
        let query = self.services.query(
            request.clone(),
            &[],
            fetch(|c: Arc<RpcClient>, r: DeriveGoalRequest| async move { c.derive_goal(r).await }),
            cx,
        );
        let observed = cx.observe(&query, |_, _, cx| cx.notify());
        if let Some(until) = &mut self.until {
            until.derive = Some((request, query, observed));
        }
    }

    fn derived(&self, cx: &App) -> Option<(Option<GoalSpec>, Option<UiError>)> {
        let (_, query, _) = self.until.as_ref()?.derive.as_ref()?;
        let query = query.read(cx);
        Some((query.last().cloned(), query.error().cloned()))
    }

    fn until_spec(&self, cx: &App) -> Option<GoalSpec> {
        let until = self.until.as_ref()?;
        let (derived, _) = self.derived(cx)?;
        with_limits(&derived?, &until.edits)
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spec) = self.derived(cx).and_then(|(s, _)| s) else {
            return;
        };
        let Some(until) = &mut self.until else {
            return;
        };
        let unit = Unit::of_limits(&spec.limits);
        match &until.inputs {
            Some((built, _)) if *built == unit => return,
            // A re-derive for another harness changed the unit, so a budget edit no longer applies.
            Some(_) => {
                until.edits.remove(&Limit::Budget);
            }
            None => {}
        }
        let inputs = Limit::ALL
            .into_iter()
            .map(|limit| {
                let value = until
                    .edits
                    .get(&limit)
                    .cloned()
                    .unwrap_or_else(|| limit_text(&spec, limit));
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                let sub = cx.subscribe_in(
                    &input,
                    window,
                    move |this, input, event: &InputEvent, _, cx| {
                        if !matches!(event, InputEvent::Change) {
                            return;
                        }
                        let text = input.read(cx).value().to_string();
                        if let Some(until) = &mut this.until {
                            until.edits.insert(limit, text);
                        }
                        cx.notify();
                    },
                );
                (limit, input, sub)
            })
            .collect();
        until.inputs = Some((unit, inputs));
    }

    fn phase_collapsed(&self, index: usize, phase: &TrackedPhase, tracked: &Tracked) -> bool {
        let default = match tracked.mode {
            Mode::Draft => false,
            Mode::Tracking => tracked.all_done || Some(index + 1) != tracked.current_phase,
        };
        default != self.flipped.contains(&phase.label)
    }

    fn render_phase(
        &self,
        index: usize,
        phase: &TrackedPhase,
        tracked: &Tracked,
        action: Option<AnyElement>,
        outcomes: &[CommandOutcome],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let collapsed = self.phase_collapsed(index, phase, tracked);
        let tracking = tracked.mode == Mode::Tracking;
        let title = if phase.label.is_empty() {
            phase.name.clone()
        } else {
            format!("Phase {} — {}", phase.label, phase.name)
        };
        let color = match (tracking, phase.state) {
            (false, _) => t.ink_2,
            (true, PhaseState::Done) => t.ok,
            (true, PhaseState::InProgress) => t.ink,
            (true, PhaseState::Pending) => t.ink_4,
        };
        let label = phase.label.clone();
        let toggle_id = format!("plan-phase:{}", phase.label);
        let header = div()
            .flex()
            .items_start()
            .gap(zpx(8.0))
            .child(tracked_div(
                &toggle_id,
                div()
                    .id(SharedString::from(toggle_id.clone()))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(zpx(6.0))
                    .cursor_pointer()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.flipped.remove(&label) {
                            this.flipped.insert(label.clone());
                        }
                        cx.notify();
                    }))
                    .child(div().mt(zpx(3.0)).child(icon(
                        if collapsed {
                            Key::ChevronRight
                        } else {
                            Key::ChevronDown
                        },
                        Size::Xs,
                    )))
                    .child(div().min_w_0().child(title))
                    .when(tracking && phase.state == PhaseState::InProgress, |el| {
                        el.child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .child("· in progress"),
                        )
                    }),
            ))
            .children(action);
        let mut body = div().pl(zpx(18.0)).flex().flex_col().gap(zpx(12.0));
        if !collapsed {
            for (label, rows) in row_groups(phase) {
                let mut group = div().flex().flex_col().gap(zpx(8.0));
                if let Some(label) = label {
                    group = group.child(div().typed(Type::Meta).text_color(t.ink_4).child(label));
                }
                for row in rows {
                    let done = row.state == TaskState::Done;
                    let outcome = match row.kind {
                        RowKind::Check(group) => criterion_outcome(
                            &row.title,
                            group == Some(CheckGroup::Manual),
                            outcomes,
                        ),
                        RowKind::Task => None,
                    };
                    group = group.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(zpx(9.0))
                            .typed(Type::Body)
                            .child(task_box(done, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(if done { t.ink_4 } else { t.ink_2 })
                                    .when(done && tracking, |el| el.line_through())
                                    .child(row.title.clone()),
                            )
                            .children(outcome.map(|o| outcome_tag(o, cx))),
                    );
                }
                body = body.child(group);
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn render_draft(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(plan) = &self.plan else {
            return div().into_any_element();
        };
        let status = plan.status.clone().unwrap_or_else(|| "draft".into());
        let attention = matches!(
            status.to_lowercase().as_str(),
            "draft" | "awaiting approval"
        );
        let status_text = {
            let mut chars = status.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        };
        let mut chips = div()
            .flex()
            .flex_wrap()
            .gap(zpx(6.0))
            .child(chip("Plan", t.panel_2, t.ink))
            .child(if attention {
                chip(status_text, t.warn.opacity(0.18), t.warn_ink)
            } else {
                chip(status_text, t.panel_2, t.ink_2)
            });
        if let Some(author) = &plan.author {
            chips = chips
                .child(chip(author.clone(), t.panel_2, t.ink_dim).font_weight(FontWeight::NORMAL));
        }
        let mut col = div()
            .px(zpx(18.0))
            .py(zpx(20.0))
            .flex()
            .flex_col()
            .gap(zpx(18.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .typed(Type::H3)
                            .text_color(t.ink)
                            .child(plan.title.clone()),
                    )
                    .child(chips),
            );
        if tracked.phases.is_empty() {
            return col
                .child(
                    div()
                        .typed(Type::BodyLg)
                        .text_color(t.ink_2)
                        .child(plan.body.clone()),
                )
                .into_any_element();
        }
        if !plan.overview.is_empty() {
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("OVERVIEW"),
                    )
                    .child(
                        div()
                            .typed(Type::BodyLg)
                            .text_color(t.ink_2)
                            .child(plan.overview.clone()),
                    ),
            );
        }
        for (i, phase) in tracked.phases.iter().enumerate() {
            col = col.child(self.render_phase(i, phase, tracked, None, &[], cx));
        }
        col.into_any_element()
    }

    fn goal_action(&self, tracked: &Tracked, cx: &App) -> Option<(String, GoalRequest)> {
        if tracked.mode != Mode::Tracking || !self.indexed(cx) {
            return None;
        }
        if let Some(goal) = self.live_goal(cx) {
            let label = format!("Goal {}/{}", goal.iteration, goal.limits.max_iterations);
            return Some((label, GoalRequest::Edit(goal.id.clone())));
        }
        if tracked.phases.is_empty() {
            return None;
        }
        let start = self.sheet_request(Vec::new(), manual_titles(tracked.phases.iter()), None);
        Some((
            "Run plan until met".into(),
            GoalRequest::Start(Box::new(start)),
        ))
    }

    /// Per-phase "Run phase until met", offered only while no goal builds this plan.
    fn phase_actions(&self, tracked: &Tracked, cx: &App) -> bool {
        tracked.mode == Mode::Tracking && self.indexed(cx) && self.live_goal(cx).is_none()
    }

    fn render_tracking(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(plan) = &self.plan else {
            return div().into_any_element();
        };
        // `PlanAside`'s lifecycle slot: its badge replaces Build/Done and its body sits above the phases.
        let lifecycle = self.lifecycle.read(cx).mounted().then(|| {
            let badge = self.lifecycle.read(cx).badge(tracked, cx);
            let body = self
                .lifecycle
                .update(cx, |l, cx| l.render_body(tracked, cx));
            (badge, body)
        });
        let (badge, badge_bg, detail) = match lifecycle.as_ref().and_then(|(b, _)| b.clone()) {
            Some(b) => (b.label, b.color, b.detail),
            None if tracked.all_done => ("Done", t.ok, phase_line(tracked)),
            None => ("Build", t.info, phase_line(tracked)),
        };
        let steps = lifecycle.map(|(_, body)| body).unwrap_or_default();
        let (num, den) = tracked.progress;
        let fraction = if den == 0 {
            0.0
        } else {
            num as f32 / den as f32
        };
        let mut header = div()
            .px(zpx(18.0))
            .pt(zpx(16.0))
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .child(
                div()
                    .typed(Type::H3)
                    .text_color(t.ink)
                    .child(plan.title.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(tracked_div(
                        "plan-badge",
                        chip(badge, badge_bg, t.accent_ink).relative(),
                    ))
                    .children(detail.map(|l| {
                        tracked_div(
                            "plan-badge-detail",
                            div()
                                .relative()
                                .typed(Type::Meta)
                                .text_color(t.ink_4)
                                .child(l),
                        )
                    })),
            )
            .child(
                div()
                    .mt(zpx(4.0))
                    .h(zpx(5.0))
                    .w_full()
                    .rounded(zpx(3.0))
                    .bg(t.panel_2)
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction))
                            .rounded(zpx(3.0))
                            .bg(t.ink),
                    ),
            );
        if tracked.total > 0 {
            header = header.child(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_4)
                    .child(progress_label(tracked)),
            );
        }
        if !tracked.open_manual.is_empty() {
            header = header.child(self.render_open_manual(tracked, cx));
        }

        let actions = self.phase_actions(tracked, cx);
        let outcomes = self.outcomes(cx);
        let current = tracked.current_phase.unwrap_or(1) - 1;
        let open: Vec<usize> = (0..tracked.phases.len())
            .filter(|i| tracked.phases[*i].state != PhaseState::Done)
            .collect();
        let remaining: Vec<usize> = open
            .iter()
            .copied()
            .filter(|i| *i >= current)
            .chain(open.iter().copied().filter(|i| *i < current))
            .collect();
        let completed: Vec<usize> = (0..tracked.phases.len())
            .filter(|i| tracked.phases[*i].state == PhaseState::Done)
            .collect();
        let mut phases = div()
            .px(zpx(18.0))
            .pt(zpx(20.0))
            .pb(zpx(18.0))
            .flex()
            .flex_col()
            .gap(zpx(18.0));
        for i in remaining.iter().copied() {
            let phase = &tracked.phases[i];
            let action = actions.then(|| self.phase_action(phase, tracked, cx));
            phases = phases.child(self.render_phase(i, phase, tracked, action, &outcomes, cx));
        }
        if !completed.is_empty() {
            let collapsed = !remaining.is_empty() != self.completed_flipped;
            let mut section = div()
                .flex()
                .flex_col()
                .gap(zpx(18.0))
                .when(!remaining.is_empty(), |el| {
                    el.border_t_1().border_color(t.edge).pt(zpx(16.0))
                })
                .child(tracked_div(
                    "plan-completed",
                    div()
                        .id("plan-completed")
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .cursor_pointer()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink_4)
                        .hover(move |s| s.text_color(t.ink_2))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.completed_flipped = !this.completed_flipped;
                            cx.notify();
                        }))
                        .child(icon(
                            if collapsed {
                                Key::ChevronRight
                            } else {
                                Key::ChevronDown
                            },
                            Size::Xs,
                        ))
                        .child("Completed")
                        .child(
                            div()
                                .font_weight(FontWeight::NORMAL)
                                .tabular()
                                .child(format!("· {}", plural(completed.len(), "phase"))),
                        ),
                ));
            if !collapsed {
                for i in completed {
                    section = section.child(self.render_phase(
                        i,
                        &tracked.phases[i],
                        tracked,
                        None,
                        &outcomes,
                        cx,
                    ));
                }
            }
            phases = phases.child(section);
        }
        if tracked.phases.is_empty() {
            phases = phases.child(
                div()
                    .typed(Type::BodyLg)
                    .text_color(t.ink_2)
                    .child(plan.body.clone()),
            );
        }
        div()
            .flex()
            .flex_col()
            .child(tracked_div("plan-header", header.relative()))
            .children(steps)
            .child(phases)
            .into_any_element()
    }

    fn phase_action(
        &self,
        phase: &TrackedPhase,
        tracked: &Tracked,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("plan-phase-goal:{}", phase.label);
        let start = self.sheet_request(
            vec![phase.label.clone()],
            manual_titles(tracked.phases.iter().filter(|p| p.label == phase.label)),
            None,
        );
        tracked_div(
            &id,
            header_button(&id, "Run phase until met", cx)
                .on_click(cx.listener(move |this, _, _, cx| this.open_sheet(start.clone(), cx))),
        )
        .into_any_element()
    }

    fn render_open_manual(&self, tracked: &Tracked, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let writable = self.indexed(cx);
        let collapsed = self.manual_collapsed;
        let mut list = div().mt(zpx(8.0)).flex().flex_col().gap(zpx(8.0));
        if !collapsed {
            for open in &tracked.open_manual {
                let id = format!("plan-check:{}", open.key);
                let (key, title) = (open.key.clone(), open.title.clone());
                let busy = self.checking.contains(&open.key);
                let row = div()
                    .id(SharedString::from(id.clone()))
                    .relative()
                    .flex()
                    .items_start()
                    .gap(zpx(9.0))
                    .typed(Type::Body)
                    .child(task_box(false, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(t.ink_2)
                            .child(open.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(zpx(4.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(format!("Phase {}", open.phase)),
                    )
                    .when(busy, |el| el.opacity(0.5))
                    .when(writable && !busy, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.check_off(key.clone(), title.clone(), cx)
                            }))
                    });
                list = list.child(tracked_div(&id, row));
            }
        }
        div()
            .mt(zpx(4.0))
            .px(zpx(12.0))
            .py(zpx(10.0))
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .child(tracked_div(
                "plan-manual",
                div()
                    .id("plan-manual")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .cursor_pointer()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.manual_collapsed = !this.manual_collapsed;
                        cx.notify();
                    }))
                    .child(icon(
                        if collapsed {
                            Key::ChevronRight
                        } else {
                            Key::ChevronDown
                        },
                        Size::Xs,
                    ))
                    .child(format!(
                        "OPEN MANUAL CHECKS · {}",
                        tracked.open_manual.len()
                    )),
            ))
            .child(list)
            .into_any_element()
    }

    fn approve_button(&self, approve: Approval, cx: &mut Context<Self>) -> Option<AnyElement> {
        let blocked = match approve {
            Approval::Hidden => return None,
            Approval::Ready => None,
            Approval::Blocked(reason) => Some(reason),
        };
        // Settings name the harness; until they land, a launch would fall back to Claude.
        let busy = self.building() || self.settings.read(cx).last().is_none();
        let label = if self.approving {
            "Approving…"
        } else {
            "Approve & build"
        };
        // `size="sm"` with `h-[26px]`.
        let el = button("plan-approve", label, Variant::Primary, cx)
            .h(zpx(26.0))
            .px(zpx(8.0))
            .typed(Type::UiSm)
            .font_weight(FontWeight::SEMIBOLD);
        let el = match blocked {
            Some(reason) => el
                .opacity(0.5)
                .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx)),
            None if busy => el.opacity(0.7),
            None => el.on_click(cx.listener(|this, _, _, cx| this.approve(cx))),
        };
        Some(track::tracked("plan-approve", el).into_any_element())
    }

    fn render_footer(
        &mut self,
        tracked: &Tracked,
        approve: Approval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let draft_row = div()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .when(!tracked.phases.is_empty(), |el| {
                // Shrinks and wraps so the button keeps its width in a narrow aside.
                el.child(
                    div()
                        .min_w_0()
                        .typed(Type::Meta)
                        .tabular()
                        .text_color(t.ink_4)
                        .child(phases_line(tracked)),
                )
            })
            .child(div().flex_1())
            .children(self.approve_button(approve, cx));
        let footer = div()
            .flex_none()
            .px(zpx(18.0))
            .py(zpx(10.0))
            .border_t_1()
            .border_color(t.edge_2);
        // Only a plan the user could approve can be built under a goal.
        if approve != Approval::Ready {
            return footer.child(draft_row).into_any_element();
        }
        let build = self.build;
        let picker = segmented(
            [
                segment(
                    "plan-build-mode:once",
                    "Build once",
                    build == Build::Once,
                    cx,
                )
                .when(build == Build::Once, |el| {
                    el.font_weight(FontWeight::SEMIBOLD)
                })
                .on_click(cx.listener(|this, _, _, cx| this.set_build(Build::Once, cx))),
                segment(
                    "plan-build-mode:until",
                    "Build until met",
                    build == Build::Until,
                    cx,
                )
                .when(build == Build::Until, |el| {
                    el.font_weight(FontWeight::SEMIBOLD)
                })
                .on_click(cx.listener(|this, _, _, cx| this.set_build(Build::Until, cx))),
            ],
            cx,
        );
        let body = match build {
            Build::Once => draft_row.into_any_element(),
            Build::Until => self.render_until(tracked, window, cx),
        };
        footer
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(div().flex().child(picker))
            .child(body)
            .into_any_element()
    }

    fn render_until(
        &mut self,
        tracked: &Tracked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.follow_derive(tracked, cx);
        self.ensure_inputs(window, cx);
        let t = tokens(cx);
        let Some(until) = &self.until else {
            return div().into_any_element();
        };
        let labels: Vec<String> = tracked
            .phases
            .iter()
            .map(|p| p.label.clone())
            .filter(|l| !l.is_empty())
            .collect();
        let phases = self.scope_phases(tracked);
        let derived = self.derived(cx);
        let spec = self.until_spec(cx);
        let usd = derived
            .as_ref()
            .and_then(|(s, _)| s.as_ref())
            .is_none_or(|s| Unit::of_limits(&s.limits) == Unit::Usd);
        let launch = self.launch(cx);
        let manual = manual_titles(
            tracked
                .phases
                .iter()
                .filter(|p| phases.is_empty() || phases.contains(&p.label)),
        );
        let row = |label: &'static str, content: AnyElement| {
            div()
                .flex()
                .gap(zpx(12.0))
                .child(
                    div()
                        .w(zpx(72.0))
                        .flex_none()
                        .pt(zpx(3.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(content))
        };

        let scope = until.scope;
        let scope_seg =
            |id: &'static str, label: &'static str, s: Scope, cx: &mut Context<Self>| {
                segment(id, label, scope == s, cx)
                    .when(scope == s, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(u) = &mut this.until {
                            u.scope = s;
                        }
                        cx.notify();
                    }))
            };
        let pick = |prefix: &'static str, current: &str, cx: &mut Context<Self>| {
            segmented(
                labels.iter().map(|l| {
                    let (l2, which) = (l.clone(), prefix);
                    segment(
                        format!("plan-{prefix}:{l}"),
                        format!("Phase {l}"),
                        current == l,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(u) = &mut this.until {
                            match which {
                                "from" => u.from = l2.clone(),
                                "to" => u.to = l2.clone(),
                                _ => u.one = l2.clone(),
                            }
                        }
                        cx.notify();
                    }))
                }),
                cx,
            )
        };
        let mut scope_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(8.0))
            .child(segmented(
                [
                    scope_seg("plan-scope:all", "All phases", Scope::All, cx),
                    scope_seg("plan-scope:range", "Phases", Scope::Range, cx),
                    scope_seg("plan-scope:one", "Phase", Scope::One, cx),
                ],
                cx,
            ));
        let (from, to, one) = (until.from.clone(), until.to.clone(), until.one.clone());
        match scope {
            Scope::Range => {
                scope_row = scope_row
                    .child(pick("from", &from, cx))
                    .child(div().typed(Type::Ui).text_color(t.ink_dim).child("–"))
                    .child(pick("to", &to, cx));
            }
            Scope::One => scope_row = scope_row.child(pick("one", &one, cx)),
            Scope::All => {}
        }

        let listed = spec.as_ref().map(commands).unwrap_or_default();
        let mut met = div().flex().flex_col().gap(zpx(4.0)).child(
            div().typed(Type::Ui).text_color(t.ink_2).child(format!(
                "Every in-scope automated command passes and every non-manual box is ticked{}",
                if listed.is_empty() { "." } else { ":" }
            )),
        );
        match (&derived, &spec) {
            (Some((_, Some(error))), _) => {
                met = met.child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.bad_ink)
                        .child(error.message.clone()),
                )
            }
            (_, None) => {
                met = met.child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child("Deriving…"),
                )
            }
            (_, Some(spec)) => {
                for command in &listed {
                    met = met.child(
                        div()
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .child(command.clone()),
                    );
                }
                let start = self.sheet_request(phases.clone(), manual.clone(), Some(spec.clone()));
                let label = format!("Review {}", plural(listed.len(), "command"));
                met = met.child(div().mt(zpx(6.0)).flex().child(track::tracked(
                    "plan-review",
                    button("plan-review", label, Variant::Subtle, cx).on_click(
                        cx.listener(move |this, _, _, cx| this.open_sheet(start.clone(), cx)),
                    ),
                )));
            }
        }

        let mut limits = div().flex().flex_wrap().items_center().gap(zpx(16.0));
        if let Some((_, inputs)) = &until.inputs {
            for (limit, input, _) in inputs {
                let label = match limit {
                    Limit::Iterations => "Iterations",
                    Limit::Budget if usd => "Budget $",
                    Limit::Budget => "Tokens",
                    Limit::Minutes => "Active time",
                };
                let id = format!("plan-limit:{}", limit.key());
                limits = limits.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(label)
                        .child(track::tracked(
                            id,
                            div()
                                .relative()
                                .w(zpx(72.0))
                                .child(Input::new(input).typed(Type::Meta)),
                        ))
                        .when(*limit == Limit::Minutes, |el| el.child("min")),
                );
            }
        }

        let agent = [
            Some(harness_label(launch.harness).to_string()),
            launch.model.clone(),
            (launch.harness != hyprlayer_models::Harness::Opencode).then(|| {
                let mode = launch
                    .permission
                    .unwrap_or_else(|| stage_permission(Stage::Implement));
                permission_label(mode).to_string()
            }),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let change_start = spec
            .as_ref()
            .map(|s| self.sheet_request(phases.clone(), manual.clone(), Some(s.clone())));
        let change = button("plan-change", "Change", Variant::Subtle, cx);
        let change = match change_start {
            Some(start) => change
                .on_click(cx.listener(move |this, _, _, cx| this.open_sheet(start.clone(), cx))),
            None => change.opacity(0.5),
        };

        let go = button(
            "plan-approve-until",
            if self.starting {
                "Starting…"
            } else {
                "Approve & build until met"
            },
            Variant::Primary,
            cx,
        )
        .typed(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD);
        let go = match (&spec, self.building()) {
            (Some(spec), false) => {
                let spec = spec.clone();
                go.on_click(cx.listener(move |this, _, _, cx| this.approve_until(spec.clone(), cx)))
            }
            _ => go.opacity(0.5),
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .child(row("Scope", scope_row.into_any_element()))
            .child(row("Met when", met.into_any_element()));
        if !manual.is_empty() {
            let quoted: Vec<String> = manual.iter().map(|m| format!("\"{m}\"")).collect();
            col = col.child(div().typed(Type::Ui).text_color(t.ink_dim).child(format!(
                "Manual checks stay with you: {}",
                quoted.join(", ")
            )));
        }
        col.child(row("Limits", limits.into_any_element()))
            .child(row(
                "Agent",
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Ui)
                            .text_color(t.ink_2)
                            .child(agent),
                    )
                    .child(track::tracked("plan-change", change))
                    .into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .child(track::tracked("plan-approve-until", go)),
            )
            .into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        // An inline plan has no file, and so none of the affordances that name one.
        let file = match self.source.inline() {
            true => Value::Null,
            false => json!(doc::basename(&self.path)),
        };
        let Some(plan) = &self.plan else {
            return json!({
                "file": file,
                "mode": null,
                "error": self.doc_error(cx),
            });
        };
        let tracked = tracker::track(plan, self.signal(cx));
        let approve = self.approve_state(&tracked, cx);
        let outcomes = self.outcomes(cx);
        let lifecycle = self.lifecycle.read(cx);
        let mounted = tracked.mode == Mode::Tracking && lifecycle.mounted();
        let stage_badge = mounted
            .then(|| lifecycle.badge(&tracked, cx))
            .flatten()
            .map(|b| b.label);
        let phases: Vec<Value> = tracked
            .phases
            .iter()
            .enumerate()
            .map(|(i, p)| {
                json!({
                    "label": p.label,
                    "name": p.name,
                    "state": p.state.as_str(),
                    "collapsed": self.phase_collapsed(i, p, &tracked),
                    "rows": p.rows.iter().map(|r| json!({
                        "outcome": match r.kind {
                            RowKind::Check(group) => criterion_outcome(&r.title, group == Some(CheckGroup::Manual), &outcomes)
                                .map(|o| o.outcome.as_str()),
                            RowKind::Task => None,
                        },
                        "key": r.key,
                        "title": r.title,
                        "state": r.state.as_str(),
                        "check": match r.kind {
                            RowKind::Task => Value::Null,
                            RowKind::Check(group) => json!(group.map_or("none", CheckGroup::as_str)),
                        },
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let until = self
            .until
            .as_ref()
            .filter(|_| self.build == Build::Until)
            .map(|u| {
                let derived = self.derived(cx);
                let spec = self.until_spec(cx);
                json!({
                    "scope": u.scope.as_str(),
                    "phases": self.scope_phases(&tracked),
                    "derived": derived.as_ref().is_some_and(|(s, _)| s.is_some()),
                    "commands": spec.as_ref().map(commands),
                    "limits": spec.as_ref().map(|s| json!({
                        "iterations": s.limits.max_iterations,
                        "costUsd": s.limits.max_cost_usd,
                        "tokens": s.limits.max_tokens,
                        "activeSecs": s.limits.max_active_secs,
                    })),
                    "error": derived.and_then(|(_, e)| e).map(|e| e.message),
                })
            });
        json!({
            "file": file,
            "mode": match tracked.mode { Mode::Draft => "draft", Mode::Tracking => "tracking" },
            "title": plan.title,
            "status": plan.status,
            "indexed": self.indexed(cx),
            "phases": phases,
            "progress": [tracked.progress.0, tracked.progress.1],
            "progressLabel": progress_label(&tracked),
            "phaseLine": phase_line(&tracked),
            "badge": (tracked.mode == Mode::Tracking).then_some(stage_badge.unwrap_or(if tracked.all_done { "Done" } else { "Build" })),
            "lifecycle": if mounted { lifecycle.dump(&tracked, cx) } else { Value::Null },
            "openManual": tracked.open_manual.iter().map(|o| o.key.clone()).collect::<Vec<_>>(),
            "approve": match approve {
                Approval::Hidden => Value::Null,
                Approval::Ready => json!({ "shown": true, "blocked": null }),
                Approval::Blocked(reason) => json!({ "shown": true, "blocked": reason }),
            },
            "buildMode": match self.build { Build::Once => "once", Build::Until => "until" },
            "until": until,
            "goalAction": self.goal_action(&tracked, cx).map(|(label, _)| label),
            "phaseActions": if self.phase_actions(&tracked, cx) {
                tracked.phases.iter().filter(|p| p.state != PhaseState::Done).map(|p| p.label.clone()).collect::<Vec<_>>()
            } else {
                Vec::new()
            },
            "busy": {
                "approving": self.approving,
                "starting": self.starting,
                "checking": self.checking.iter().collect::<Vec<_>>(),
            },
            "error": self.error.as_ref().map(|e| e.message.clone()),
        })
    }
}

fn outcome_tag(outcome: &CommandOutcome, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let pass = outcome.outcome == hyprlayer_models::GoalCheckOutcome::Pass;
    let text = match (pass, outcome.exit_code) {
        (true, _) => "passed".to_string(),
        (false, Some(code)) => format!("exit {code}"),
        (false, None) => outcome.outcome.as_str().to_string(),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .typed(Type::Meta)
        .text_color(if pass { t.ok } else { t.bad_ink })
        .child(icon(if pass { Key::Check } else { Key::Warning }, Size::Xs))
        .child(text)
        .into_any_element()
}

/// Tasks first and unlabeled, then each run of checks under its group's label.
fn row_groups(phase: &TrackedPhase) -> Vec<(Option<&'static str>, Vec<&tracker::TrackedRow>)> {
    let mut groups: Vec<(Option<&'static str>, Vec<&tracker::TrackedRow>)> = Vec::new();
    let work: Vec<_> = phase
        .rows
        .iter()
        .filter(|r| r.kind == RowKind::Task)
        .collect();
    if !work.is_empty() {
        groups.push((None, work));
    }
    for row in phase.rows.iter() {
        let RowKind::Check(group) = row.kind else {
            continue;
        };
        let label = match group {
            Some(CheckGroup::Automated) => "Automated checks",
            Some(CheckGroup::Manual) => "Manual checks",
            None => "Checks",
        };
        match groups.last_mut() {
            Some((Some(last), rows)) if *last == label => rows.push(row),
            _ => groups.push((Some(label), vec![row])),
        }
    }
    groups
}

fn tracked_div<E: gpui::ParentElement + gpui::Styled>(id: &str, el: E) -> E {
    track::tracked(SharedString::from(id.to_string()), el)
}

fn header_button(id: &str, label: impl Into<SharedString>, cx: &App) -> gpui::Stateful<gpui::Div> {
    header_icon_button(id, Key::Goal, label, cx)
}

fn header_icon_button(
    id: &str,
    key: Key,
    label: impl Into<SharedString>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    let t = tokens(cx);
    div()
        .id(SharedString::from(id.to_string()))
        .relative()
        .flex_none()
        .h(zpx(24.0))
        .px(zpx(8.0))
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .cursor_pointer()
        .typed(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_2)
        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
        .child(icon(key, Size::Xs))
        .child(label.into())
}

impl Render for PlanView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let Some(tracked) = self.tracked(cx) else {
            let error = self.doc_error(cx);
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(t.panel)
                .typed(if error.is_some() {
                    Type::Body
                } else {
                    Type::Ui
                })
                .text_color(t.ink_4)
                .child(error.unwrap_or_else(|| "Loading the plan…".to_string()))
                .into_any_element();
        };
        let epoch = (tracked.mode, tracked.current_phase);
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.flipped.clear();
            self.completed_flipped = false;
        }
        let approve = self.approve_state(&tracked, cx);
        let goal_action = self.goal_action(&tracked, cx).map(|(label, request)| {
            let tab = request.tab();
            tracked_div(
                "plan-goal-action",
                header_button("plan-goal-action", label, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(tab.clone(), cx))),
            )
        });
        // `PlanAside`'s header action: an inline plan has no file to open, so it points at the
        // card in the chat instead.
        // The source alone, since a parsed plan is what got us past the early return: reading the
        // revision here would walk the transcript again on every streaming delta.
        let show_in_chat = self.source.inline().then(|| {
            tracked_div(
                "plan-show-in-chat",
                header_icon_button("plan-show-in-chat", Key::Chat, "Show in chat", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.show_in_chat(cx))),
            )
        });
        let header = div()
            .h(zpx(38.0))
            .flex_none()
            .px(zpx(14.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(div().text_color(t.ink_4).child(icon(Key::Doc, Size::Sm)))
            .child(
                div()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Plan"),
            )
            .child(div().flex_1())
            .children(goal_action)
            // `headerAction`: an inline plan's is "Show in chat", any other's opens the doc.
            .map(|el| match show_in_chat {
                Some(show) => el.child(show),
                None => el.child(self.header_action(cx)),
            });
        let error = self.error.as_ref().map(|e| {
            error_note(
                "plan-error",
                e,
                cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                }),
                cx,
            )
        });
        let content = match tracked.mode {
            Mode::Draft => self.render_draft(&tracked, cx),
            Mode::Tracking => self.render_tracking(&tracked, cx),
        };
        let footer = (tracked.mode == Mode::Draft)
            .then(|| self.render_footer(&tracked, approve, window, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .child(header)
            .children(error)
            .child(
                div()
                    .id("plan-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            )
            .children(footer)
            .into_any_element()
    }
}
