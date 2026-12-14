//! `LifecycleSteps.tsx` for a plan tab: the stage a tracked plan is in, as the header's badge, and
//! what sits between the header and the phases. The webview keys the aside by session; a plan
//! tab is keyed by path, so the steps follow the newest implement session building this plan.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pr::PrState;
use hyprlayer_core::runtime::providers::CheckOutcome;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_models::review::ReviewStatus;
use hyprlayer_models::{Goal, GoalStatus, Session, Stage as SessionStage};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::Review;
use super::checklist::{self, review_status_label, summarize};
use super::flow::{
    self, How, Phase, Report, SessionsQuery, ValidateFlow, known_pr, open_session, sessions_query,
};
use super::goal_actions::{fix_until_met, implement_until_validated};
use super::seams;
use super::steps::ValidateStep;
use super::widgets::{self, Btn};
use crate::connection::Notice;
use crate::events::Topic;
use crate::features::changes::ship;
use crate::features::goals::{GoalRequest, StartRequest};
use crate::format::plural;
use crate::plan_doc::tracker::{Tracked, phase_line};
use crate::query::{Query, fetch};
use crate::services::Services;
use crate::tabs::kinds::{self, Change, TabPlace};

pub const SHOWN_CHECKS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Implement,
    Validate,
    Review,
    Ship,
    Shipped,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implement => "implement",
            Self::Validate => "validate",
            Self::Review => "review",
            Self::Ship => "ship",
            Self::Shipped => "shipped",
        }
    }
}

pub use crate::seams::PlanStageBadge as StageBadge;

#[derive(Clone, Debug)]
pub enum Act {
    Run(How),
    Skip,
    Accept,
    Fix(Option<String>),
    Sheet(Box<StartRequest>),
    Open {
        session: String,
        title: &'static str,
    },
    OpenPr(String),
    Ship,
    Review(Option<String>),
    /// The round, its message and comment count.
    Resend(u32, String, usize),
}

#[derive(Clone, Copy, Debug)]
enum Mark {
    Pass,
    Fail,
    Dot,
    Warn,
}

#[derive(Clone, Debug)]
struct ReportRow {
    text: String,
    mark: Mark,
    fix: Option<Btn<Act>>,
}

/// `ValidationSummary` with a report.
#[derive(Clone, Debug)]
struct Shown {
    judged: bool,
    gate: Option<String>,
    checks: Vec<(ReportRow, Option<CheckOutcome>)>,
    more: Option<String>,
    issues: Vec<ReportRow>,
    notes: Vec<String>,
    manual: Vec<String>,
    actions: Vec<Btn<Act>>,
}

#[derive(Clone, Debug)]
struct ResultRow {
    done: bool,
    label: String,
    action: Option<Btn<Act>>,
}

/// `ValidateActions`.
#[derive(Clone, Debug)]
struct Choose {
    agent: Btn<Act>,
    inline: Btn<Act>,
    skip: Btn<Act>,
    until: Btn<Act>,
}

#[derive(Clone, Debug)]
enum Block {
    Choose(Box<Choose>),
    /// `OpenValidateButton`, right-aligned; nothing until the validate row is read.
    Open(Option<Btn<Act>>),
    Summary(Box<Shown>),
    /// `ValidationLine`.
    Line(ResultRow),
    Result(ResultRow),
    Review(Box<checklist::Body>),
    Note(String),
}

impl Block {
    fn buttons(&self) -> Vec<&Btn<Act>> {
        match self {
            Self::Choose(c) => vec![&c.agent, &c.inline, &c.skip, &c.until],
            Self::Open(open) => open.iter().collect(),
            Self::Summary(s) => s
                .checks
                .iter()
                .filter_map(|(row, _)| row.fix.as_ref())
                .chain(s.issues.iter().filter_map(|row| row.fix.as_ref()))
                .chain(s.actions.iter())
                .collect(),
            Self::Line(row) | Self::Result(row) => row.action.iter().collect(),
            Self::Review(body) => body.buttons().collect(),
            Self::Note(_) => Vec::new(),
        }
    }
}

struct Model {
    stage: Stage,
    phase: Phase,
    badge: StageBadge,
    /// `None` at the Implement stage, which has no body.
    body: Option<Vec<Block>>,
    /// The Changes panel's Ship gate; `None` hides nothing but disables Ship.
    gate: Option<ship::Gate>,
}

type ReviewQuery = Entity<Query<String, ReviewView>>;

pub struct LifecycleSteps {
    services: Services,
    review: Review,
    place: TabPlace,
    path: String,
    sessions: SessionsQuery,
    goals: Entity<Query<String, Vec<Goal>>>,
    flow: Option<(String, Entity<ValidateFlow>, Subscription)>,
    /// Read only once the tasks are done, since a read creates the review.
    reviewed: Option<(ReviewQuery, Subscription)>,
    /// The Changes panel's Ship gate.
    ship: Option<Subscription>,
    /// Rereads `reviewed` as a delivery settles.
    delivered: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
}

/// The implement session building `path`: the newest live one whose plan is this one.
fn implement_for<'a>(
    rows: &'a [Session],
    path: &str,
    key: impl Fn(&str) -> Option<&'a str>,
) -> Option<&'a Session> {
    rows.iter()
        .filter(|s| s.stage == SessionStage::Implement && s.archived_at.is_none())
        .filter(|s| key(&s.id) == Some(path))
        .fold(None, |newest: Option<&Session>, s| match newest {
            Some(n) if s.started_at <= n.started_at => Some(n),
            _ => Some(s),
        })
}

impl LifecycleSteps {
    pub fn new(services: Services, place: TabPlace, path: String, cx: &mut Context<Self>) -> Self {
        let review = cx.global::<Review>().clone();
        let ws = place.workstream.clone();
        let sessions = sessions_query(&services, &ws, cx);
        let goals = services.scoped_query(
            ws.clone(),
            &[Topic::Goals],
            crate::events::for_workstream(ws.clone()),
            fetch(
                |c: Arc<RpcClient>, ws: String| async move { c.list_goals(Some(ws), true).await },
            ),
            cx,
        );
        let subscriptions = vec![
            cx.observe(&sessions, |this, _, cx| this.remap(cx)),
            cx.observe(&review.keys, |this, _, cx| this.remap(cx)),
            cx.observe(&goals, |_, _, cx| cx.notify()),
            // TS refetches the review on `reviewChanged` and with the worktree.
            cx.subscribe(&services.connection, |this, _, notice: &Notice, cx| {
                let ours = match notice {
                    Notice::Runtime(event) => match &**event {
                        RuntimeEvent::ReviewChanged { workstream_id }
                        | RuntimeEvent::WorktreeChanged { workstream_id } => {
                            *workstream_id == this.place.workstream
                        }
                        _ => false,
                    },
                    _ => false,
                };
                if let Some((query, _)) = this.reviewed.as_ref().filter(|_| ours) {
                    query.update(cx, |q, cx| q.invalidate(cx));
                }
            }),
        ];
        let mut this = Self {
            services,
            review,
            place,
            path,
            sessions,
            goals,
            flow: None,
            reviewed: None,
            ship: None,
            delivered: None,
            _subscriptions: subscriptions,
        };
        this.remap(cx);
        this
    }

    /// The steps attach to an implement session; without one the plan panel stays as it was.
    pub fn mounted(&self) -> bool {
        self.flow.is_some()
    }

    pub fn flow(&self) -> Option<&Entity<ValidateFlow>> {
        self.flow.as_ref().map(|(_, f, _)| f)
    }

    fn remap(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<Session> = self.sessions.read(cx).last().cloned().unwrap_or_default();
        for row in rows.iter().filter(|s| s.stage == SessionStage::Implement) {
            self.review.keys.update(cx, |k, cx| k.want(&row.id, cx));
        }
        let keys = self.review.keys.read(cx);
        let found =
            implement_for(&rows, &self.path, |id| keys.get(id).flatten()).map(|s| s.id.clone());
        if self.flow.as_ref().map(|(id, _, _)| id) != found.as_ref() {
            self.flow = found.map(|id| {
                let (services, sessions) = (self.services.clone(), self.sessions.clone());
                let ws = self.place.workstream.clone();
                let implement = id.clone();
                let flow = cx.new(|cx| ValidateFlow::build(services, sessions, ws, implement, cx));
                let observed = cx.observe(&flow, |this, _, cx| {
                    this.follow_review(cx);
                    cx.notify();
                });
                (id, flow, observed)
            });
            self.follow_review(cx);
        }
        if self.ship.is_none() {
            self.ship = Some(crate::features::changes::observe_ship(cx));
        }
        cx.notify();
    }

    fn follow_review(&mut self, cx: &mut Context<Self>) {
        let done = self.flow().is_some_and(|f| f.read(cx).tasks_done());
        if self.reviewed.is_some() || !done {
            return;
        }
        let query = self.services.query(
            self.place.workstream.clone(),
            &[],
            fetch(|c: Arc<RpcClient>, ws: String| async move { c.get_review(ws).await }),
            cx,
        );
        let observed = cx.observe(&query, |_, _, cx| cx.notify());
        self.reviewed = Some((query, observed));
        self.delivered = Some(super::deliver::observe_settled(
            |this: &mut Self, cx| {
                if let Some((q, _)) = &this.reviewed {
                    q.update(cx, |q, cx| q.invalidate(cx));
                }
            },
            cx,
        ));
    }

    fn review_view<'a>(&self, cx: &'a App) -> Option<&'a ReviewView> {
        self.reviewed.as_ref()?.0.read(cx).last()
    }

    /// `liveGoalForPlan`.
    fn live_goal<'a>(&self, cx: &'a App) -> Option<&'a Goal> {
        self.goals.read(cx).last()?.iter().find(|g| {
            matches!(g.status, GoalStatus::Running | GoalStatus::Paused)
                && g.source_ref.as_deref() == Some(self.path.as_str())
        })
    }

    fn model(&self, tracked: &Tracked, cx: &App) -> Option<Model> {
        let flow = self.flow()?.read(cx);
        let t = tokens(cx);
        let seams = seams::get(cx);
        let phase = flow.phase(cx);
        let step = flow.step(cx);
        let review = self.review_view(cx);
        let s = review.filter(|r| !r.files.files.is_empty()).map(summarize);
        let approved = review.is_some_and(|r| r.status == ReviewStatus::Approved);
        let live_pr = known_pr(flow.pr_lookup(cx)).filter(|p| p.state != PrState::Closed);
        let stage = match phase {
            Phase::Waiting => Stage::Implement,
            Phase::Choosing
            | Phase::Validating(_)
            | Phase::Summarizing
            | Phase::Issues
            | Phase::Fixing => Stage::Validate,
            _ if live_pr.is_some_and(|p| p.state == PrState::Merged) => Stage::Shipped,
            _ if live_pr.is_some() || approved => Stage::Ship,
            _ => Stage::Review,
        };
        let open_manual = tracked.open_manual.len();
        let manual_open = format!("{} open", plural(open_manual, "manual check"));
        let findings = flow.findings(cx);
        let badge = match stage {
            Stage::Implement => StageBadge {
                label: "Implement",
                color: t.info,
                detail: phase_line(tracked),
            },
            Stage::Validate => StageBadge {
                label: "Validate",
                color: t.stages.validate,
                detail: match phase {
                    Phase::Validating(How::Agent) => Some("Running in a new agent".into()),
                    Phase::Validating(How::Inline) => Some("Running in this chat".into()),
                    Phase::Summarizing => Some("Summarizing".into()),
                    Phase::Issues => Some(plural(findings.len(), "issue")),
                    Phase::Fixing => Some("Fixing".into()),
                    _ => None,
                },
            },
            Stage::Review => StageBadge {
                label: "Review",
                color: t.accent,
                detail: review
                    .zip(s.as_ref())
                    .map(|(r, s)| review_status_label(r, s)),
            },
            Stage::Ship => StageBadge {
                label: "Ship",
                color: t.stages.commit,
                detail: match live_pr {
                    Some(pr) => Some(format!("PR #{} open", pr.number)),
                    None => (open_manual > 0).then(|| manual_open.clone()),
                },
            },
            Stage::Shipped => StageBadge {
                label: "Shipped",
                color: t.ok,
                detail: live_pr.map(|pr| format!("PR #{} merged", pr.number)),
            },
        };
        let badge = match self.live_goal(cx) {
            Some(goal) => StageBadge {
                detail: Some(format!(
                    "goal {}/{}",
                    goal.iteration, goal.limits.max_iterations
                )),
                ..badge
            },
            None => badge,
        };
        let gate = flow.ship(cx);
        let report_open = |report_id: &str| {
            let (session, title) = match flow.validate_row(cx) {
                Some(row) => (row.id.clone(), "Validate"),
                None => (flow.implement_id().to_string(), "Implement"),
            };
            Btn::new(report_id, "", Act::Open { session, title })
        };
        let open_validate = || {
            flow.validate_row(cx).map(|row| {
                Btn::new(
                    "validate-open",
                    "Open",
                    Act::Open {
                        session: row.id.clone(),
                        title: "Validate",
                    },
                )
            })
        };
        let report = flow.report(cx);
        let line = || {
            let label = match phase {
                Phase::Skipped => "Validation skipped",
                Phase::Done if flow.accepted(cx) => "Validation accepted with findings",
                Phase::Done if flow.passed() => "Validation passed",
                Phase::Done => "Validation finished, plan not promoted",
                _ => return None,
            };
            Some(Block::Line(ResultRow {
                done: phase == Phase::Done,
                label: label.into(),
                action: report.as_ref().map(|_| Btn {
                    label: "Report".into(),
                    ..report_open("validation-report")
                }),
            }))
        };
        let busy = flow.busy();
        let body = match stage {
            Stage::Implement => None,
            Stage::Validate => Some(match phase {
                Phase::Choosing => vec![Block::Choose(Box::new(Choose {
                    agent: Btn::new(
                        "validate-agent",
                        "Validate in new agent",
                        Act::Run(How::Agent),
                    )
                    .primary()
                    .enabled(flow.can_start(cx))
                    .busy(busy == Some(flow::Busy::Agent)),
                    inline: Btn::new(
                        "validate-inline",
                        "Validate as subagent",
                        Act::Run(How::Inline),
                    )
                    .enabled(flow.can_start(cx))
                    .busy(busy == Some(flow::Busy::Inline)),
                    skip: Btn::new("validate-skip", "Skip", Act::Skip).enabled(busy.is_none()),
                    until: implement_until_validated(flow, cx),
                }))],
                Phase::Validating(How::Agent)
                    if matches!(step, Some(ValidateStep::Agent { .. })) =>
                {
                    vec![Block::Open(open_validate())]
                }
                Phase::Issues => match &report {
                    Some(report) => vec![Block::Summary(Box::new(self.shown(
                        flow,
                        report,
                        Btn {
                            label: "Full report".into(),
                            ..report_open("validation-full-report")
                        },
                        cx,
                    )))],
                    None => vec![Block::Open(open_validate())],
                },
                _ => Vec::new(),
            }),
            Stage::Review => Some(
                line()
                    .into_iter()
                    .chain([match review.zip(s.as_ref()) {
                        Some((review, s)) => {
                            let implement =
                                flow::newest_implement(flow.sessions(cx)).map(|s| s.harness);
                            let delivering = super::deliver::delivering(&self.place.workstream, cx);
                            Block::Review(Box::new(checklist::body(
                                review, s, implement, delivering, &seams,
                            )))
                        }
                        None => Block::Note("No changes to review".into()),
                    }])
                    .collect(),
            ),
            Stage::Ship | Stage::Shipped => {
                let manual =
                    (stage == Stage::Ship && open_manual > 0).then_some(Block::Result(ResultRow {
                        done: false,
                        label: manual_open,
                        action: None,
                    }));
                let pr_rows: Vec<Block> = match live_pr {
                    Some(pr) => {
                        let reviewed = approved.then(|| {
                            Block::Result(ResultRow {
                                done: true,
                                label: "Review approved".into(),
                                action: None,
                            })
                        });
                        let open = Block::Result(ResultRow {
                            done: pr.state == PrState::Merged,
                            label: format!("PR #{} {}", pr.number, pr.state.as_str()),
                            action: Some(
                                Btn::new(
                                    "lifecycle-open-pr",
                                    "Open PR",
                                    Act::OpenPr(pr.url.clone()),
                                )
                                .trailing(Key::External),
                            ),
                        });
                        reviewed.into_iter().chain([open]).collect()
                    }
                    None => {
                        let ship = Block::Result(ResultRow {
                            done: approved,
                            label: if approved {
                                "Review approved"
                            } else {
                                "Not reviewed"
                            }
                            .into(),
                            action: Some(
                                Btn::new("lifecycle-ship", "Ship", Act::Ship)
                                    .icon(Key::Ship)
                                    .enabled(
                                        gate.as_ref().is_some_and(|g| g.ready)
                                            && seams.ship.is_some(),
                                    )
                                    .busy(gate.as_ref().is_some_and(|g| g.shipping)),
                            ),
                        });
                        let blocked =
                            (gate.as_ref().and_then(|g| g.blocked.clone())).map(Block::Note);
                        [ship].into_iter().chain(blocked).collect()
                    }
                };
                Some(line().into_iter().chain(manual).chain(pr_rows).collect())
            }
        };
        Some(Model {
            stage,
            phase,
            badge,
            body,
            gate,
        })
    }

    fn shown(&self, flow: &ValidateFlow, report: &Report, full: Btn<Act>, cx: &App) -> Shown {
        let blocking = flow.phase(cx) == Phase::Issues;
        let busy = flow.busy();
        let fixing = busy == Some(flow::Busy::Fix);
        let fix = |id: String, finding: String| {
            Btn::new(id, "Fix with agent", Act::Fix(Some(finding)))
                .only_icon(Key::Agents)
                .enabled(!fixing)
        };
        let checks = report
            .checks
            .iter()
            .take(SHOWN_CHECKS)
            .enumerate()
            .map(|(i, c)| {
                let failed = c.outcome == Some(CheckOutcome::Fail);
                let row = ReportRow {
                    text: c.text.clone(),
                    mark: match c.outcome {
                        Some(CheckOutcome::Pass) => Mark::Pass,
                        Some(CheckOutcome::Fail) => Mark::Fail,
                        None => Mark::Dot,
                    },
                    fix: (blocking && failed && !report.judged).then(|| {
                        fix(
                            format!("validation-fix:check:{i}"),
                            format!("Failed check: {}", c.text),
                        )
                    }),
                };
                (row, c.outcome)
            })
            .collect();
        let hidden = report.checks.len().saturating_sub(SHOWN_CHECKS);
        let issues = report
            .issues
            .iter()
            .enumerate()
            .map(|(i, text)| ReportRow {
                text: text.clone(),
                mark: Mark::Warn,
                fix: blocking.then(|| fix(format!("validation-fix:issue:{i}"), text.clone())),
            })
            .collect();
        let resolve = blocking.then(|| {
            [
                Btn::new("validation-accept", "Accept", Act::Accept).enabled(busy.is_none()),
                fix_until_met(flow, cx),
                Btn::new("validation-fix-all", "Fix all", Act::Fix(None))
                    .primary()
                    .icon(Key::Agents)
                    .enabled(flow.implement_row(cx).is_some() && busy.is_none())
                    .busy(fixing),
            ]
        });
        let actions = [full]
            .into_iter()
            .chain(resolve.into_iter().flatten())
            .collect();
        Shown {
            judged: report.judged,
            gate: report.gate.clone(),
            checks,
            more: (hidden > 0).then(|| plural(hidden, "more check")),
            issues,
            notes: report.notes.clone(),
            manual: report.manual.clone(),
            actions,
        }
    }

    pub fn badge(&self, tracked: &Tracked, cx: &App) -> Option<StageBadge> {
        self.model(tracked, cx).map(|m| m.badge)
    }

    pub fn act(&mut self, act: &Act, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.place.clone();
        let flow = self.flow().cloned();
        let on_flow =
            |cx: &mut Context<Self>, f: &dyn Fn(&mut ValidateFlow, &mut Context<ValidateFlow>)| {
                if let Some(flow) = &flow {
                    flow.update(cx, |flow, cx| f(flow, cx));
                }
            };
        let seams = seams::get(cx);
        match act {
            Act::Run(how) => on_flow(cx, &|f, cx| f.run(*how, &place, cx)),
            Act::Skip => on_flow(cx, &|f, cx| f.skip(cx)),
            Act::Accept => on_flow(cx, &|f, cx| f.accept(cx)),
            Act::Fix(only) => on_flow(cx, &|f, cx| f.fix(only.clone(), &place, cx)),
            Act::Sheet(start) => {
                let tab = GoalRequest::Start(start.clone()).tab();
                kinds::request(&place, Change::Open(tab), cx);
            }
            // The webview also jumps to the report; GPUI's transcript has no jump yet.
            Act::Open { session, title } => open_session(&place, session, title, cx),
            Act::OpenPr(url) => crate::effects::open_link(url.clone(), cx),
            Act::Ship => {
                if let Some(ship) = seams.ship {
                    ship(&place, window, cx);
                }
            }
            Act::Review(file) => {
                if let Some(open) = seams.open_review {
                    open(&place, file.clone(), cx);
                }
            }
            Act::Resend(round, message, comments) => {
                if let Some(resend) = seams.resend {
                    resend(&place, *round, message.clone(), *comments, cx);
                }
                // The delivery's busy state shows from the next render on.
                cx.notify();
            }
        }
    }

    /// The block between the progress header and the phases.
    pub fn render_body(&self, tracked: &Tracked, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(model) = self.model(tracked, cx) else {
            return Vec::new();
        };
        let t = tokens(cx);
        let body = model.body.map(|blocks| {
            let children: Vec<AnyElement> = blocks
                .iter()
                .enumerate()
                .flat_map(|(n, block)| self.render_block(block, n, cx))
                .collect();
            // Focusable but no tab stop: a click in it starts Tab at its first button.
            let body = div()
                .id("lifecycle-body")
                .tab_index(0)
                .tab_stop(false)
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(10.0))
                .border_b_1()
                .border_color(t.edge)
                .px(zpx(18.0))
                .py(zpx(16.0))
                .children(children);
            track::tracked("lifecycle-body", body).into_any_element()
        });
        body.into_iter().collect()
    }

    fn button(&self, b: &Btn<Act>, cx: &mut Context<Self>) -> AnyElement {
        widgets::render(b, Self::act, cx).into_any_element()
    }

    fn render_block(&self, block: &Block, n: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        match block {
            Block::Choose(c) => vec![
                track::tracked(
                    "lifecycle-choose",
                    div().relative().flex().flex_col().gap(zpx(8.0)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(self.button(&c.agent, cx))
                        .child(self.button(&c.inline, cx))
                        .child(div().flex_1())
                        .child(self.button(&c.skip, cx)),
                )
                .child(div().flex().child(self.button(&c.until, cx)))
                .into_any_element(),
            ],
            Block::Open(open) => {
                let open = open.as_ref().map(|b| self.button(b, cx));
                vec![
                    track::tracked("lifecycle-open", div().relative().flex().justify_end())
                        .children(open)
                        .into_any_element(),
                ]
            }
            Block::Summary(s) => self.render_summary(s, cx),
            Block::Line(row) => vec![self.render_result(row, "lifecycle-line".into(), cx)],
            Block::Result(row) => {
                vec![self.render_result(row, format!("lifecycle-result:{n}"), cx)]
            }
            Block::Review(body) => checklist::render(body, cx),
            Block::Note(text) => vec![
                track::tracked("lifecycle-text", div().relative())
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(text.clone())
                    .into_any_element(),
            ],
        }
    }

    /// `ResultRow`: a fixed height, so rows with and without a button line up.
    fn render_result(&self, row: &ResultRow, id: String, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let action = row.action.as_ref().map(|b| {
            widgets::render(b, Self::act, cx)
                .min_w(zpx(72.0))
                .into_any_element()
        });
        track::tracked(id, div().relative())
            .h(zpx(24.0))
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .child(
                div()
                    .flex_none()
                    .text_color(if row.done { t.ok } else { t.ink_4 })
                    .child(icon(
                        if row.done { Key::Check } else { Key::Validate },
                        Size::Xs,
                    )),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_color(t.ink_2)
                    .child(row.label.clone()),
            )
            .when_some(action, |el, a| el.child(div().flex_none().child(a)))
            .into_any_element()
    }

    fn render_row(&self, row: &ReportRow, id: String, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let mark = match row.mark {
            Mark::Pass => icon(Key::Check, Size::Xs)
                .text_color(t.ok)
                .into_any_element(),
            Mark::Fail => icon(Key::Close, Size::Xs)
                .text_color(t.bad_ink)
                .into_any_element(),
            Mark::Warn => icon(Key::Warning, Size::Xs)
                .text_color(t.warn_ink)
                .into_any_element(),
            Mark::Dot => div()
                .size(zpx(4.0))
                .rounded_full()
                .bg(t.ink_4)
                .into_any_element(),
        };
        let fix = row.fix.as_ref().map(|b| self.button(b, cx));
        let text = format!("{id}:text");
        track::tracked(id, div().relative())
            .flex()
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .child(
                div()
                    .flex_none()
                    .h(zpx(16.0))
                    .w(zpx(12.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(mark),
            )
            .child(
                track::tracked(text, div().relative())
                    .min_w_0()
                    .flex_1()
                    .line_clamp(2)
                    .text_color(t.ink_2)
                    .child(row.text.clone()),
            )
            .children(fix)
            .into_any_element()
    }

    fn render_section(
        &self,
        key: &str,
        label: String,
        rows: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(4.0))
            .child(
                track::tracked_with(|| format!("lifecycle-label:{key}"), div().relative())
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(label),
            )
            .child(div().flex().flex_col().gap(zpx(4.0)).children(rows))
            .into_any_element()
    }

    fn render_summary(&self, s: &Shown, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let dot = |text: &String| ReportRow {
            text: text.clone(),
            mark: Mark::Dot,
            fix: None,
        };
        let gate = s.gate.as_ref().map(|gate| {
            track::tracked("lifecycle-gate", div().relative())
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(gate.clone())
                .into_any_element()
        });
        let checks = (!s.checks.is_empty()).then(|| {
            let rows: Vec<AnyElement> = s
                .checks
                .iter()
                .enumerate()
                .map(|(i, (r, _))| self.render_row(r, format!("lifecycle-row:check:{i}"), cx))
                .collect();
            let more = s.more.clone().map(|more| {
                track::tracked("lifecycle-more", div().relative())
                    .pl(zpx(18.0))
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(more)
            });
            div()
                .flex()
                .flex_col()
                .gap(zpx(4.0))
                .children(rows)
                .children(more)
                .into_any_element()
        });
        // `text-label` uppercases in the webview.
        let sections = [
            ("issue", "ISSUES", s.issues.clone()),
            ("note", "NOTES", s.notes.iter().map(dot).collect()),
            (
                "manual",
                "MANUAL CHECKS",
                s.manual.iter().map(dot).collect(),
            ),
        ];
        let sections: Vec<AnyElement> = (sections.into_iter())
            .filter(|(_, _, rows)| !rows.is_empty())
            .map(|(key, label, rows)| {
                let label = format!("{label} · {}", rows.len());
                let rows = rows
                    .iter()
                    .enumerate()
                    .map(|(i, r)| self.render_row(r, format!("lifecycle-row:{key}:{i}"), cx))
                    .collect();
                self.render_section(key, label, rows, cx)
            })
            .collect();
        let actions: Vec<AnyElement> = s.actions.iter().map(|b| self.button(b, cx)).collect();
        let actions = track::tracked("lifecycle-actions", div().relative())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(zpx(8.0))
            .children(actions)
            .into_any_element();
        (gate.into_iter().chain(checks))
            .chain(sections)
            .chain([actions])
            .collect()
    }

    pub fn dump(&self, tracked: &Tracked, cx: &App) -> Value {
        let (Some((implement, flow, _)), Some(model)) = (&self.flow, self.model(tracked, cx))
        else {
            return Value::Null;
        };
        let flow = flow.read(cx);
        let blocks = model.body.as_deref().unwrap_or_default();
        let buttons: Vec<&str> = blocks
            .iter()
            .flat_map(Block::buttons)
            .map(|b| b.id.as_str())
            .collect();
        let report = blocks.iter().find_map(|b| match b {
            Block::Summary(s) => Some(json!({
                "judged": s.judged,
                "gate": s.gate,
                "checks": s.checks.iter().map(|(r, outcome)| json!({
                    "text": r.text,
                    "outcome": outcome.map(|o| match o { CheckOutcome::Pass => "pass", CheckOutcome::Fail => "fail" }),
                    "fix": r.fix.is_some(),
                })).collect::<Vec<_>>(),
                "shown": s.checks.len(),
                "more": s.more,
                "issues": s.issues.iter().map(|r| json!({ "text": r.text, "fix": r.fix.is_some() })).collect::<Vec<_>>(),
                "notes": s.notes,
                "manual": s.manual,
            })),
            _ => None,
        });
        let line = blocks.iter().find_map(|b| match b {
            Block::Line(row) => Some(row.label.clone()),
            _ => None,
        });
        let rows: Vec<Value> = blocks
            .iter()
            .filter_map(|b| match b {
                Block::Result(row) => Some(json!({ "label": row.label, "done": row.done })),
                _ => None,
            })
            .collect();
        json!({
            "implement": implement,
            "stage": model.stage.as_str(),
            "badge": { "label": model.badge.label, "detail": model.badge.detail },
            "phase": model.phase.as_str(),
            "step": flow.step(cx).and_then(|s| serde_json::to_value(s).ok()),
            "busy": flow.busy().map(flow::Busy::as_str),
            "findings": flow.findings(cx),
            "report": report,
            "validationLine": line,
            "rows": rows,
            "buttons": buttons,
            "canShip": model.gate.as_ref().is_some_and(ship::Gate::open),
            "shipBlocked": model.gate.as_ref().and_then(|g| g.blocked.clone()),
        })
    }
}

impl crate::seams::PlanLifecycle for Entity<LifecycleSteps> {
    fn mounted(&self, cx: &App) -> bool {
        self.read(cx).mounted()
    }

    fn badge(
        &self,
        tracked: &crate::plan_doc::tracker::Tracked,
        cx: &App,
    ) -> Option<crate::seams::PlanStageBadge> {
        self.read(cx).badge(tracked, cx)
    }

    fn render_body(
        &self,
        tracked: &crate::plan_doc::tracker::Tracked,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        self.update(cx, |l, cx| l.render_body(tracked, cx))
    }

    fn dump(&self, tracked: &crate::plan_doc::tracker::Tracked, cx: &App) -> Value {
        self.read(cx).dump(tracked, cx)
    }

    fn observe(&self, on_change: std::rc::Rc<dyn Fn(&mut App)>, cx: &mut App) -> Subscription {
        cx.observe(self, move |_, cx| on_change(cx))
    }
}
