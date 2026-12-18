//! `ReadyForReviewCard.tsx`'s card after an implement session: Validate the plan, Validation found
//! N issues, Validating in a new agent, and Ready for review. A validate tab shows its implement
//! session's card. An inline plan, which can't be validated, keeps its own read of the review.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, FontWeight, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::Stage;
use hyprlayer_core::docs::vocab::DocStatus;
use hyprlayer_core::models::{Goal, ReviewStatus, RuntimeEvent, Workstream};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_proto::WireError;
use hyprlayer_ui::action_button::{self as widgets, Btn};
use hyprlayer_ui::button::{Variant, button, sm};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde::Serialize;

use super::Review;
use super::flow::{self, How, Phase as FlowPhase, ValidateFlow, open_session};
use super::goal_actions::{fix_until_met, implement_until_validated};
use super::handoff::goal_owns_next_step;
use super::lifecycle::Act;
use super::steps::ValidateStep;
use crate::connection::{Connection, Notice};
use crate::events::Topic;
use crate::features::changes;
use crate::features::goals::GoalRequest;
use crate::features::session::cards::ReadyCard;
use crate::features::session::model::SessionModel;
use crate::features::session::rows::{self, Plan};
use crate::features::session::{store, tools};
use crate::format::plural;
use crate::io::Io;
use crate::keymap;
use crate::query::{Query, fetch};
use crate::tabs::kinds::{self, Change, TabPlace};
use crate::tabs::tree::TabSpec;

/// `AfterImplement`'s variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Choosing,
    Issues,
    Validating,
    Review,
}

/// The issues card lists this many findings before its `N more issues` line.
const SHOWN_FINDINGS: usize = 3;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub phase: Phase,
    pub heading: String,
    pub title: String,
    pub branch: String,
    pub base: String,
    pub additions: u32,
    pub deletions: u32,
    pub files: usize,
    pub notes: usize,
    pub unresolved: usize,
    /// Validated: the card stays while the agent works again.
    pub passed: bool,
    pub findings: Vec<String>,
    pub more: Option<String>,
    pub in_validate_tab: bool,
    #[serde(skip)]
    pub actions: Vec<Btn<Act>>,
    pub buttons: Vec<String>,
    pub enabled: Vec<String>,
    pub busy: Vec<String>,
}

impl Card {
    fn with(self, phase: Phase, heading: String, actions: Vec<Btn<Act>>) -> Self {
        let ids = |keep: fn(&Btn<Act>) -> bool| {
            actions
                .iter()
                .filter(|b| keep(b))
                .map(|b| b.id.clone())
                .collect()
        };
        Self {
            phase,
            heading,
            buttons: ids(|_| true),
            enabled: ids(|b| b.enabled),
            busy: ids(|b| b.busy),
            actions,
            ..self
        }
    }
}

type ReviewQuery = Entity<Query<String, ReviewView>>;
type GoalsQuery = Entity<Query<String, Vec<Goal>>>;

pub struct Ready {
    model: Entity<SessionModel>,
    workstream: Workstream,
    connection: Entity<Connection>,
    io: Io,
    /// The plan the last review read was for.
    asked: Option<Plan>,
    checked: bool,
    busy: bool,
    card: Option<Card>,
    /// Only the newest read lands.
    reads: u64,
    review: Option<Review>,
    place: TabPlace,
    sessions: Option<flow::SessionsQuery>,
    /// The implement session whose card this is, and its validation.
    flow: Option<(String, Entity<ValidateFlow>, Subscription)>,
    /// `useReview(id, flow.built)`, made once the card may show, since a read creates the review.
    reviewed: Option<(ReviewQuery, Subscription)>,
    /// `useSessionGoalRow`'s source: the workstream's goals.
    goals: Option<GoalsQuery>,
    _subscriptions: Vec<Subscription>,
}

impl Ready {
    pub fn new(
        model: Entity<SessionModel>,
        workstream: Workstream,
        connection: Entity<Connection>,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let review = cx.try_global::<Review>().cloned();
        let sessions = review
            .as_ref()
            .map(|r| flow::sessions_query(&r.services, &workstream.id, cx));
        let goals = review.as_ref().map(|r| {
            r.services.scoped_query(
                workstream.id.clone(),
                &[Topic::Goals],
                crate::events::for_workstream(workstream.id.clone()),
                fetch(|c: Arc<RpcClient>, ws: String| async move {
                    c.list_goals(Some(ws), false).await
                }),
                cx,
            )
        });
        let mut last_rev = model.read(cx).structural_rev();
        let mut subscriptions = vec![
            cx.observe(&model, move |this, model, cx| {
                let rev = model.read(cx).structural_rev();
                if rev != last_rev {
                    last_rev = rev;
                    this.check(cx);
                    this.follow(cx);
                }
            }),
            // TS refetches the review on `reviewChanged` and with the worktree.
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
                let ours = match notice {
                    Notice::Connected => true,
                    Notice::Runtime(event) => match &**event {
                        RuntimeEvent::ReviewChanged { workstream_id }
                        | RuntimeEvent::WorktreeChanged { workstream_id } => {
                            *workstream_id == this.workstream.id
                        }
                        _ => false,
                    },
                    Notice::Lost | Notice::EventsMissed => false,
                };
                if !ours {
                    return;
                }
                if let Some((query, _)) = &this.reviewed {
                    query.update(cx, |q, cx| q.invalidate(cx));
                }
                if !this.busy
                    && let Some(plan) = this.asked.clone()
                {
                    this.read(plan, cx);
                }
            }),
            crate::features::changes::observe_ship(cx),
        ];
        subscriptions.extend(
            sessions
                .iter()
                .map(|s| cx.observe(s, |this, _, cx| this.follow(cx))),
        );
        subscriptions.extend(
            review
                .iter()
                .map(|r| cx.observe(&r.steps, |this, _, cx| this.follow(cx))),
        );
        subscriptions.extend(goals.iter().map(|g| cx.observe(g, |_, _, cx| cx.notify())));
        let place = TabPlace {
            workstream: workstream.id.clone(),
            project: workstream.project_path.clone(),
            tab: 0,
            spec: TabSpec::default(),
        };
        let mut this = Self {
            model,
            workstream,
            connection,
            io,
            asked: None,
            checked: false,
            busy: false,
            card: None,
            reads: 0,
            review,
            place,
            sessions,
            flow: None,
            reviewed: None,
            goals,
            _subscriptions: subscriptions,
        };
        this.check(cx);
        this.follow(cx);
        this
    }

    pub fn workstream(&self) -> &Workstream {
        &self.workstream
    }

    fn validates(&self, cx: &App) -> bool {
        self.model
            .read(cx)
            .entry()
            .is_some_and(|e| e.stage == Stage::Validate)
    }

    /// `ReadyCard`: an implement tab's own card, or a validate tab's implement session's.
    fn implement_id(&self, cx: &App) -> Option<String> {
        let model = self.model.read(cx);
        match model.entry()?.stage {
            Stage::Implement => Some(model.id().to_string()),
            Stage::Validate => {
                let rows = self.sessions.as_ref()?.read(cx).last()?;
                let steps = self.review.as_ref()?.steps.read(cx);
                steps.implement_for(model.id(), rows)
            }
            _ => None,
        }
    }

    /// Builds the flow for the implement session the card is for. A validate tab needs no restore
    /// (`useRestoreImplement`): the flow reads the implement session's log itself.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let (Some(review), Some(sessions)) = (self.review.clone(), self.sessions.clone()) else {
            return;
        };
        let implement = self.implement_id(cx);
        if self.flow.as_ref().map(|(id, _, _)| id) != implement.as_ref() {
            self.flow = implement.map(|id| {
                let (services, ws) = (review.services.clone(), self.workstream.id.clone());
                let implement = id.clone();
                let flow = cx.new(|cx| ValidateFlow::build(services, sessions, ws, implement, cx));
                let observed = cx.observe(&flow, |this, _, cx| {
                    this.follow_review(cx);
                    cx.notify();
                });
                (id, flow, observed)
            });
            cx.notify();
        }
        self.follow_review(cx);
    }

    fn follow_review(&mut self, cx: &mut Context<Self>) {
        let (Some(review), Some((_, flow, _))) = (&self.review, &self.flow) else {
            return;
        };
        let flow = flow.read(cx);
        let reviewing = matches!(flow.phase(cx), FlowPhase::Done | FlowPhase::Skipped);
        if self.reviewed.is_some() || flow.plan_path(cx).is_none() || !(flow.built(cx) || reviewing)
        {
            return;
        }
        let query = review.services.query(
            self.workstream.id.clone(),
            &[],
            fetch(|c: Arc<RpcClient>, ws: String| async move { c.get_review(ws).await }),
            cx,
        );
        let observed = cx.observe(&query, |_, _, cx| cx.notify());
        self.reviewed = Some((query, observed));
    }

    /// Whether a card shows; its place in the transcript is the transcript's.
    pub fn shows(&self, cx: &App) -> bool {
        self.card(cx).is_some()
    }

    /// The validate step's phase, which a hidden card still has.
    pub fn phase(&self, cx: &App) -> Option<&'static str> {
        let (_, flow, _) = self.flow.as_ref()?;
        let flow = flow.read(cx);
        flow.plan_path(cx)?;
        Some(flow.phase(cx).as_str())
    }

    /// `goalOwnsNextStep`: a met goal on the implement session offers the next step instead.
    pub fn held(&self, cx: &App) -> bool {
        let Some((implement, flow, _)) = self.flow.as_ref() else {
            return false;
        };
        let goal = self
            .goals
            .as_ref()
            .and_then(|g| g.read(cx).last())
            .and_then(|goals| goals.iter().find(|g| g.session_id == *implement));
        goal_owns_next_step(goal, flow.read(cx).step(cx).as_ref())
    }

    /// `AfterImplement`; an inline plan's card is the turn-ended read's, `None` while a turn runs
    /// unless the plan already passed validation.
    pub fn card(&self, cx: &App) -> Option<Card> {
        let flow = self.flow.as_ref().map(|(_, f, _)| f.read(cx));
        let Some((flow, path)) = flow.and_then(|f| f.plan_path(cx).map(|p| (f, p))) else {
            return self.card.clone().filter(|c| c.passed || !self.busy);
        };
        let doc = flow.plan_document(cx)?;
        let phase = flow.phase(cx);
        let reviewing = matches!(phase, FlowPhase::Done | FlowPhase::Skipped);
        if !(flow.built(cx) || reviewing) {
            return None;
        }
        let review = self.reviewed.as_ref()?.0.read(cx).last()?;
        if review.files.files.is_empty() || review.status == ReviewStatus::Approved {
            return None;
        }
        if self.held(cx) {
            return None;
        }
        let base = Card {
            in_validate_tab: self.validates(cx),
            passed: flow.passed(),
            ..review_card(doc_title(path, doc), &self.workstream.branch, review)
        };
        let busy = flow.busy();
        match phase {
            FlowPhase::Choosing => {
                let agent = Btn::new(
                    "ready-validate-agent",
                    "Validate in new agent",
                    Act::Run(How::Agent),
                )
                .primary()
                .enabled(flow.can_start(cx))
                .busy(busy == Some(flow::Busy::Agent));
                let inline = Btn::new(
                    "ready-validate-inline",
                    "Validate as subagent",
                    Act::Run(How::Inline),
                )
                .enabled(flow.can_start(cx))
                .busy(busy == Some(flow::Busy::Inline));
                let skip =
                    Btn::new("ready-validate-skip", "Skip", Act::Skip).enabled(busy.is_none());
                let until = Btn {
                    id: "ready-implement-until-validated".into(),
                    ..implement_until_validated(flow, cx)
                };
                let actions = vec![agent, inline, skip, until];
                Some(base.with(Phase::Choosing, "Validate the plan".into(), actions))
            }
            FlowPhase::Summarizing | FlowPhase::Fixing => None,
            FlowPhase::Issues => {
                let findings = flow.findings(cx);
                let fix = Btn::new("ready-fix-all", "Fix all", Act::Fix(None))
                    .primary()
                    .icon(Key::Agents)
                    .enabled(flow.implement_row(cx).is_some() && busy.is_none())
                    .busy(busy == Some(flow::Busy::Fix));
                let until = Btn {
                    id: "ready-fix-until-met".into(),
                    ..fix_until_met(flow, cx)
                };
                let accept =
                    Btn::new("ready-accept", "Accept", Act::Accept).enabled(busy.is_none());
                let heading = format!("Validation found {}", plural(findings.len(), "issue"));
                let more = findings
                    .len()
                    .checked_sub(SHOWN_FINDINGS)
                    .filter(|n| *n > 0);
                let card = Card {
                    more: more.map(|n| plural(n, "more issue")),
                    findings: findings.into_iter().take(SHOWN_FINDINGS).collect(),
                    ..base
                };
                Some(card.with(Phase::Issues, heading, vec![fix, until, accept]))
            }
            FlowPhase::Validating(_) => {
                let agent = matches!(flow.step(cx), Some(ValidateStep::Agent { .. }));
                if base.in_validate_tab || !agent {
                    return None;
                }
                // `OpenValidateButton`: nothing until the validate row is read.
                let open = flow.validate_row(cx).map(|row| {
                    Btn::new(
                        "ready-validate-open",
                        "Open",
                        Act::Open {
                            session: row.id.clone(),
                            title: "Validate",
                        },
                    )
                });
                let heading = "Validating in a new agent".into();
                Some(base.with(Phase::Validating, heading, open.into_iter().collect()))
            }
            _ => Some(base),
        }
    }

    fn act(&mut self, act: &Act, _: &mut Window, cx: &mut Context<Self>) {
        let place = self.place.clone();
        let Some(flow) = self.flow.as_ref().map(|(_, f, _)| f.clone()) else {
            return;
        };
        match act {
            Act::Run(how) => flow.update(cx, |f, cx| f.run(*how, &place, cx)),
            Act::Skip => flow.update(cx, |f, cx| f.skip(cx)),
            Act::Accept => flow.update(cx, |f, cx| f.accept(cx)),
            Act::Fix(only) => flow.update(cx, |f, cx| f.fix(only.clone(), &place, cx)),
            Act::Sheet(start) => {
                let tab = GoalRequest::Start(start.clone()).tab();
                kinds::request(&place, Change::Open(tab), cx);
            }
            Act::Open { session, title } => open_session(&place, session, title, cx),
            Act::OpenPr(_) | Act::Ship | Act::Review(_) | Act::Resend(..) => {}
        }
    }

    /// `ValidateActions` and the issues card's row: the buttons, `Skip` pushed right.
    fn buttons(&self, card: &Card, cx: &mut Context<Self>) -> Vec<AnyElement> {
        card.actions
            .iter()
            .map(|b| widgets::render(b, Self::act, cx).into_any_element())
            .collect()
    }

    // `useReview(id, flow.built)`: a read creates the review, so it waits for a turn to end, and
    // the plan only moves with a turn.
    fn check(&mut self, cx: &mut Context<Self>) {
        let Some(busy) = self
            .model
            .read(cx)
            .entry()
            .and_then(|e| (e.stage == Stage::Implement).then(|| store::is_busy(&e.view)))
        else {
            return;
        };
        let ended = self.busy && !busy;
        if busy != self.busy {
            self.busy = busy;
            cx.notify();
        }
        if busy || (self.checked && !ended) {
            return;
        }
        self.checked = true;
        let plan = self
            .model
            .read(cx)
            .entry()
            .and_then(|e| rows::session_plan(&e.view.items, e.stage));
        match plan {
            // A plan doc's card is the flow's.
            Some(plan) if plan.key == rows::INLINE_PLAN_KEY || self.review.is_none() => {
                self.read(plan, cx)
            }
            _ => {
                self.asked = None;
                self.card = None;
            }
        }
    }

    fn read(&mut self, plan: Plan, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        self.asked = Some(plan.clone());
        self.reads += 1;
        let read = self.reads;
        let (id, key) = (self.workstream.id.clone(), plan.key.clone());
        let inline = key == rows::INLINE_PLAN_KEY;
        let landed = self.io.spawn(fetch_review(client, id, key, inline));
        cx.spawn(async move |this, cx| {
            let fetched = landed
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| {
                if this.reads != read {
                    return;
                }
                this.card = match fetched {
                    Ok((review, doc)) => turn_card(&plan, &this.workstream.branch, &review, doc),
                    Err(e) => {
                        log::warn!(
                            "reading the review for the ready card failed: {}",
                            e.message
                        );
                        None
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Ready {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(card) = self.card(cx) else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let frame = || {
            tracked("ready", div().relative())
                .max_w(zpx(520.))
                .rounded(zpx(5.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .px(zpx(12.))
                .py(zpx(10.))
        };
        let head = |key: Key, color, text: String| {
            div()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .child(icon(key, Size::Sm).text_color(color))
                .child(
                    div()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .child(text),
                )
        };
        match card.phase {
            Phase::Review => render_review_card(&card, &self.workstream, cx),
            Phase::Choosing => {
                let mut buttons = self.buttons(&card, cx).into_iter();
                let row: Vec<AnyElement> = buttons.by_ref().take(2).collect();
                let skip = buttons.next();
                let until = buttons.next();
                frame()
                    .flex()
                    .flex_col()
                    .gap(zpx(10.))
                    .child(head(Key::Validate, t.stages.validate, card.heading.clone()))
                    .child(
                        div()
                            .truncate()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(zpx(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(zpx(8.))
                                    .children(row)
                                    .child(div().flex_1())
                                    .children(skip),
                            )
                            .child(div().flex().children(until)),
                    )
                    .into_any_element()
            }
            Phase::Issues => {
                let findings = card.findings.iter().enumerate().map(|(i, f)| {
                    tracked_with(|| format!("ready-issue:{i}"), div().relative())
                        .line_clamp(2)
                        .typed(Type::Ui)
                        .text_color(t.ink_2)
                        .child(f.clone())
                });
                let more = card.more.clone().map(|more| {
                    tracked("ready-issues-more", div().relative())
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(more)
                });
                frame()
                    .flex()
                    .flex_col()
                    .gap(zpx(10.))
                    .child(head(Key::Warning, t.warn_ink, card.heading.clone()))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(zpx(4.))
                            .children(findings)
                            .children(more),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.))
                            .children(self.buttons(&card, cx)),
                    )
                    .into_any_element()
            }
            Phase::Validating => frame()
                .flex()
                .items_center()
                .gap(zpx(6.))
                .child(icon(Key::Validate, Size::Sm).text_color(t.stages.validate))
                .child(
                    div()
                        .flex_1()
                        .typed(Type::Ui)
                        .text_color(t.ink)
                        .child(card.heading.clone()),
                )
                .children(self.buttons(&card, cx))
                .into_any_element(),
        }
    }
}

async fn fetch_review(
    client: Arc<RpcClient>,
    workstream_id: String,
    key: String,
    inline: bool,
) -> Result<(ReviewView, Option<Document>), WireError> {
    let review = client.get_review(workstream_id).await?;
    let doc = match inline {
        true => None,
        false => Some(client.get_doc(key).await?),
    };
    Ok((review, doc))
}

/// `ReviewCard`'s numbers for `title`.
fn review_card(title: String, branch: &str, review: &ReviewView) -> Card {
    Card {
        phase: Phase::Review,
        heading: "Ready for review".into(),
        title,
        branch: branch.to_string(),
        base: review.files.base.clone(),
        additions: review.files.additions,
        deletions: review.files.deletions,
        files: review.files.files.len(),
        notes: review.notes.len(),
        unresolved: review.notes.iter().filter(|n| !n.resolved).count(),
        passed: false,
        findings: Vec::new(),
        more: None,
        in_validate_tab: false,
        actions: Vec::new(),
        buttons: Vec::new(),
        enabled: Vec::new(),
        busy: Vec::new(),
    }
}

/// The turn-ended card: an inline plan (`unavailable`), or an implemented doc where no flow runs.
fn turn_card(
    plan: &Plan,
    branch: &str,
    review: &ReviewView,
    doc: Option<Document>,
) -> Option<Card> {
    if review.files.files.is_empty() || review.status == ReviewStatus::Approved {
        return None;
    }
    let (title, passed) = match doc {
        None => (plan.title.clone(), false),
        Some(doc) => {
            let status = doc.meta.fm.status.as_deref().and_then(DocStatus::try_parse);
            if status != Some(DocStatus::Implemented) {
                return None;
            }
            (doc_title(&plan.key, &doc), true)
        }
    };
    Some(Card {
        passed,
        ..review_card(title, branch, review)
    })
}

/// `PlanDoc.title`: its H1, else the frontmatter's, else the file name.
fn doc_title(path: &str, doc: &Document) -> String {
    let h1 = doc
        .body
        .lines()
        .find_map(|l| l.strip_prefix("# ").map(|h| h.trim().to_string()));
    h1.or_else(|| doc.meta.fm.title.clone()).unwrap_or_else(|| {
        let file = tools::base_name(path);
        let stem = file.trim_suffix(".md");
        if stem.is_empty() { "Plan" } else { stem }.to_string()
    })
}

/// `ReviewCard`: the diff and notes the review holds, `Review changes` and Ship.
fn render_review_card(card: &Card, workstream: &Workstream, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let stat = |label: &'static str, value: String| {
        div()
            .flex()
            .items_baseline()
            .gap(zpx(6.))
            .child(div().text_color(t.ink_dim).child(label))
            .child(div().text_color(t.ink).child(value))
    };
    tracked(
        "ready",
        div()
            .relative()
            .max_w(zpx(520.))
            .flex()
            .flex_col()
            .gap(zpx(10.))
            .rounded(zpx(5.))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .px(zpx(12.))
            .py(zpx(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .child(icon(Key::Review, Size::Sm).text_color(t.accent))
                    .child(
                        div()
                            .flex_1()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child("Ready for review"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(zpx(4.))
                            .typed(Type::Meta)
                            .tabular()
                            .child(
                                div()
                                    .text_color(t.diff_add)
                                    .child(format!("+{}", card.additions)),
                            )
                            .child(
                                div()
                                    .text_color(t.diff_del)
                                    .child(format!("−{}", card.deletions)),
                            ),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(2.))
                    .child(
                        div()
                            .truncate()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(fonts::mono().family)
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(format!("{} → {}", card.branch, card.base)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(zpx(20.))
                    .typed(Type::Ui)
                    .child(stat("Files", format!("{} changed", card.files)))
                    .child(stat(
                        "Notes",
                        format!("{} · {} unresolved", card.notes, card.unresolved),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .child(tracked(
                        "ready-review",
                        sm(button(
                            "ready-review",
                            "Review changes",
                            Variant::Primary,
                            Ground::Panel,
                            cx,
                        ))
                        .children(
                            keymap::shown_chord("ws.review", cx).map(|chord| {
                                hyprlayer_ui::type_scale::chord_hint(&chord).opacity(0.7)
                            }),
                        )
                        .on_click({
                            let workstream = workstream.clone();
                            move |_, _, cx| {
                                super::request_open_at(&workstream, Default::default(), cx)
                            }
                        }),
                    ))
                    .children(changes::ship::ship_button(
                        "ready-ship",
                        &workstream.id,
                        Variant::Subtle,
                        cx,
                    )),
            ),
    )
    .into_any_element()
}

impl ReadyCard for Entity<Ready> {
    fn shows(&self, cx: &App) -> bool {
        self.read(cx).shows(cx)
    }

    fn card_json(&self, cx: &App) -> serde_json::Value {
        serde_json::to_value(self.read(cx).card(cx)).unwrap_or(serde_json::Value::Null)
    }

    fn phase_json(&self, cx: &App) -> serde_json::Value {
        serde_json::to_value(self.read(cx).phase(cx)).unwrap_or(serde_json::Value::Null)
    }

    fn held(&self, cx: &App) -> bool {
        self.read(cx).held(cx)
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn observe(&self, on_change: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Subscription {
        cx.observe(self, move |_, cx| on_change(cx))
    }
}
