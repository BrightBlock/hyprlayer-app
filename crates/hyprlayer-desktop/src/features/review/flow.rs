//! `validateFlow.ts`: the validate step after an implement session, from the step this client
//! recorded or the validate session's link, the report it ended with, and the ship gate
//! (`useWorkstreamGitActions`) the steps after it read.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{App, AppContext as _, Context, Entity, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pipeline::fix_findings_prompt;
use hyprlayer_core::pr::{PrLookup, PrLookupFailure, PrState, PrStatus};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::providers::{CheckOutcome, ValidationCheck, ValidationSummary};
use hyprlayer_models::{Harness, Session, Stage, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};

use super::reads::SessionRead;
use super::report::{FoundReport, FIX_VALIDATION_PROMPT, VALIDATE_PROMPT};
use super::steps::{linked_step, ValidateStep};
use super::Review;
use crate::connection::Notice;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::plan::{doc, tracker};
use crate::features::session::{live, rows, store};
use crate::query::{fetch, Query};
use crate::services::Services;
use crate::tabs::kinds::{self, Change, TabPlace};
use crate::tabs::tree::{TabSpec, SESSION};

const POLL: Duration = Duration::from_millis(1500);
/// The send may land a beat before the turn shows as working, so idle right after it isn't the end.
const INLINE_GRACE_MS: f64 = 5_000.0;
const SEND_TICK: Duration = Duration::from_millis(200);
const SEND_TICKS: u32 = 75;
const DROPPED: &str = "The implementation chat couldn't be resumed.";

pub type SessionsQuery = Entity<Query<String, Vec<Session>>>;
pub type PrQuery = Entity<Query<String, PrLookup>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Agent,
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Agent,
    Inline,
    Fix,
}

impl Busy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Inline => "inline",
            Self::Fix => "fix",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Summarizing,
    Waiting,
    Unavailable,
    Choosing,
    Validating(How),
    Issues,
    Fixing,
    Skipped,
    Done,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Summarizing => "summarizing",
            Self::Waiting => "waiting",
            Self::Unavailable => "unavailable",
            Self::Choosing => "choosing",
            Self::Validating(_) => "validating",
            Self::Issues => "issues",
            Self::Fixing => "fixing",
            Self::Skipped => "skipped",
            Self::Done => "done",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub item_id: String,
    /// Read by the summarizer; `false` is the parse standing in.
    pub judged: bool,
    pub gate: Option<String>,
    pub checks: Vec<ValidationCheck>,
    pub issues: Vec<String>,
    pub notes: Vec<String>,
    pub manual: Vec<String>,
}

impl Report {
    fn of(found: &FoundReport, judged: Option<&ValidationSummary>) -> Self {
        let read = judged.unwrap_or(&found.parsed);
        Self {
            item_id: found.item_id.clone(),
            judged: judged.is_some(),
            gate: read.gate.clone(),
            checks: read.checks.clone(),
            issues: read.issues.clone(),
            notes: read.notes.clone(),
            manual: read.manual.clone(),
        }
    }

    /// The summarizer already sorted pre-existing failures into notes; the bare parse can't tell.
    pub fn findings(&self) -> Vec<String> {
        let failed = self
            .checks
            .iter()
            .filter(|c| !self.judged && c.outcome == Some(CheckOutcome::Fail))
            .map(|c| format!("Failed check: {}", c.text));
        self.issues.iter().cloned().chain(failed).collect()
    }
}

/// What `phase` decides on.
pub struct Inputs<'a> {
    pub step: Option<&'a ValidateStep>,
    pub built: bool,
    pub plan_path: bool,
    pub passed: bool,
    pub agent_running: bool,
    pub summary_pending: bool,
    pub findings: usize,
    pub accepted: bool,
}

/// A settled step stays settled, so a later review round in the implement chat doesn't reopen it.
pub fn phase(i: Inputs) -> Phase {
    let ran = matches!(
        i.step,
        Some(ValidateStep::Agent { .. } | ValidateStep::Inline { .. })
    );
    let settled = if ran && i.summary_pending {
        Phase::Summarizing
    } else if i.findings > 0 && !i.accepted {
        Phase::Issues
    } else {
        Phase::Done
    };
    match i.step {
        Some(ValidateStep::Skipped) => Phase::Skipped,
        Some(ValidateStep::Fixing { finished, .. }) => match (*finished, i.plan_path) {
            (false, _) => Phase::Fixing,
            (true, true) => Phase::Choosing,
            (true, false) => Phase::Unavailable,
        },
        Some(ValidateStep::Inline { finished, .. }) => match finished {
            true => settled,
            false => Phase::Validating(How::Inline),
        },
        Some(ValidateStep::Agent { .. }) => match i.agent_running {
            true => Phase::Validating(How::Agent),
            false => settled,
        },
        None if i.passed => Phase::Done,
        None if !i.built => Phase::Waiting,
        None if !i.plan_path => Phase::Unavailable,
        None => Phase::Choosing,
    }
}

/// Item ids restart in every session (`i{counter}`), so a summary is keyed by its session too.
fn summary_key(session: &str, item: &str) -> String {
    format!("{session}/{item}")
}

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// `harnessLabel`.
pub fn harness_label(harness: Option<Harness>) -> &'static str {
    match harness {
        Some(Harness::Claude) => "Claude Code",
        Some(Harness::Codex) => "Codex",
        Some(Harness::Opencode) => "OpenCode",
        None => "the agent",
    }
}

/// `newestImplementSession`.
pub fn newest_implement(sessions: &[Session]) -> Option<&Session> {
    sessions
        .iter()
        .filter(|s| s.stage == Stage::Implement && s.archived_at.is_none())
        .fold(None, |newest: Option<&Session>, s| match newest {
            Some(n) if s.started_at <= n.started_at => Some(n),
            _ => Some(s),
        })
}

/// `useImplementWorking`: a row's `working` only refreshes on lifecycle events, so an open tab's
/// wins, and so does `read`, a session read's (id, working), since no event marks a turn's end.
pub fn implement_working(
    workstream: &str,
    sessions: &[Session],
    read: Option<(&str, bool)>,
    cx: &App,
) -> bool {
    let models = live::all(cx);
    let open_working = models.iter().any(|m| {
        m.read(cx).entry().is_some_and(|e| {
            e.workstream_id == workstream
                && e.stage == Stage::Implement
                && store::is_working(&e.view)
        })
    });
    let newest = newest_implement(sessions);
    let newest_open = newest.is_some_and(|n| {
        models
            .iter()
            .any(|m| m.read(cx).id() == n.id && m.read(cx).entry().is_some())
    });
    let newest_working = newest.is_some_and(|n| match read {
        Some((id, working)) if id == n.id => working,
        _ => n.working,
    });
    open_working || (!newest_open && newest_working)
}

/// `knownPr`.
pub fn known_pr(lookup: Option<&PrLookup>) -> Option<&PrStatus> {
    match lookup? {
        PrLookup::Found { pr } => Some(pr),
        PrLookup::Failed { last, .. } => last.as_ref(),
        _ => None,
    }
}

fn pr_failure_text(cause: &PrLookupFailure) -> String {
    match cause {
        PrLookupFailure::GhMissing => "gh is not installed".into(),
        PrLookupFailure::SignedOut => "gh is not signed in".into(),
        PrLookupFailure::RateLimited { resumes_at: None } => "GitHub quota low".into(),
        PrLookupFailure::RateLimited {
            resumes_at: Some(at),
        } => chrono::DateTime::from_timestamp_millis(*at as i64).map_or_else(
            || "GitHub quota low".into(),
            |d| {
                let local = d.with_timezone(&chrono::Local);
                format!("GitHub quota low, refreshing at {}", local.format("%H:%M"))
            },
        ),
        PrLookupFailure::Other => "gh failed".into(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShipGate {
    pub can_ship: bool,
    pub blocked: Option<String>,
    pub implement_working: bool,
}

/// `useWorkstreamGitActions`'s `canShip` and `shipBlocked`.
pub fn ship_gate(
    view: Option<&WorkstreamView>,
    lookup: Option<&PrLookup>,
    sessions: &[Session],
    read: Option<(&str, bool)>,
    cx: &App,
) -> ShipGate {
    let Some(view) = view.filter(|v| v.item.worktree_mode != WorktreeMode::Folder) else {
        return ShipGate {
            can_ship: false,
            blocked: None,
            implement_working: false,
        };
    };
    let working = implement_working(&view.item.id, sessions, read, cx);
    let label = harness_label(newest_implement(sessions).map(|s| s.harness));
    let changed = view.git.dirty + view.git.untracked;
    let live_pr =
        known_pr(lookup).is_some_and(|p| matches!(p.state, PrState::Open | PrState::Merged));
    let pr_blocked = match lookup {
        Some(PrLookup::Failed { cause, .. }) => {
            Some(format!("PR status unknown: {}", pr_failure_text(cause)))
        }
        None | Some(PrLookup::Unknown) => Some("Checking GitHub for this branch's PR".to_string()),
        Some(_) => None,
    };
    let has_work = !live_pr && (changed > 0 || view.git.base.ahead > 0);
    ShipGate {
        can_ship: has_work && pr_blocked.is_none() && !working,
        blocked: has_work
            .then(|| {
                pr_blocked
                    .or_else(|| working.then(|| format!("Ship unlocks when {label} finishes")))
            })
            .flatten(),
        implement_working: working,
    }
}

pub fn sessions_query<V: 'static>(
    services: &Services,
    workstream: &str,
    cx: &mut Context<V>,
) -> SessionsQuery {
    services.query(
        workstream.to_string(),
        &[Topic::ActiveSessions],
        fetch(|c: Arc<RpcClient>, ws: String| async move { c.list_sessions(ws).await }),
        cx,
    )
}

/// `useWorkstreamPr`: re-read on any PR status change for the workstream (`invalidateWorkstreamPr`)
/// and with the workstream lists.
pub fn pr_query<V: 'static>(
    services: &Services,
    workstream: &str,
    cx: &mut Context<V>,
) -> (PrQuery, Subscription) {
    let pr = services.query(
        workstream.to_string(),
        &[Topic::Workstreams],
        fetch(|c: Arc<RpcClient>, ws: String| async move { c.workstream_pr_status(ws).await }),
        cx,
    );
    let (watched, ws) = (pr.clone(), workstream.to_string());
    let changed = cx.subscribe(&services.connection, move |_, _, notice: &Notice, cx| {
        let ours = matches!(notice, Notice::Runtime(event)
            if matches!(&**event, RuntimeEvent::PrStatusChanged { workstream_id, .. } if *workstream_id == ws));
        if ours {
            watched.update(cx, |q, cx| q.invalidate(cx));
        }
    });
    (pr, changed)
}

/// What a validate session launches with: the implement session's harness and model, not its
/// permission mode, which validate's policy owns.
#[derive(Clone, Debug)]
pub struct LaunchAs {
    pub harness: Harness,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl LaunchAs {
    pub fn of(session: &Session) -> Self {
        Self {
            harness: session.harness,
            model: session.model.clone(),
            effort: session.effort.clone(),
        }
    }
}

/// `validatePlanInNewSession`: linked to `parent` on the row, so a desktop that never saw the click
/// still pairs them.
pub async fn start_validate(
    c: Arc<RpcClient>,
    workstream: String,
    plan: String,
    from: LaunchAs,
    parent: String,
) -> Result<String, WireError> {
    let request = StreamRequest::StartStageSession {
        workstream_id: workstream,
        stage: Stage::Validate,
        input: String::new(),
        attached_docs: vec![plan],
        opts: StreamStartOpts {
            harness: Some(from.harness),
            model: from.model,
            effort: from.effort,
            permission_mode: None,
            parent_session_id: Some(parent),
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
    Ok(session.id)
}

pub fn open_session(place: &TabPlace, session: &str, title: &str, cx: &mut App) {
    kinds::request(
        place,
        Change::Open(TabSpec::keyed(SESSION, session, title)),
        cx,
    );
}

/// `openPlanStageTab`: the stage session's tab, carrying the plan it was started for.
pub fn open_plan_session(place: &TabPlace, session: &str, title: &str, plan: &str, cx: &mut App) {
    let spec = TabSpec::keyed(SESSION, session, title).with_doc(plan, "plan");
    kinds::request(place, Change::Open(spec), cx);
}

#[derive(Clone, Copy, Debug, Default)]
struct Facts {
    tasks_done: bool,
    implemented: bool,
}

type DocQuery = Entity<Query<String, Document>>;

pub struct ValidateFlow {
    services: Services,
    review: Review,
    workstream: String,
    implement: String,
    sessions: SessionsQuery,
    pr: PrQuery,
    doc: Option<(String, DocQuery, Subscription)>,
    /// Parsed once per content stamp.
    facts: Option<(u64, Facts)>,
    implement_read: Entity<SessionRead>,
    validate_read: Option<(Entity<SessionRead>, Subscription)>,
    busy: Option<Busy>,
    error: Option<UiError>,
    polling: bool,
    _subscriptions: Vec<Subscription>,
}

impl ValidateFlow {
    pub fn new(
        services: Services,
        workstream: String,
        implement: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let sessions = sessions_query(&services, &workstream, cx);
        Self::build(services, sessions, workstream, implement, cx)
    }

    /// `new` over a sessions read the caller already holds.
    pub fn build(
        services: Services,
        sessions: SessionsQuery,
        workstream: String,
        implement: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let review = cx.global::<Review>().clone();
        let (pr, pr_changed) = pr_query(&services, &workstream, cx);
        let implement_read = {
            let (services, id) = (services.clone(), implement.clone());
            cx.new(|cx| SessionRead::new(services, id, true, cx))
        };
        let subscriptions = vec![
            cx.observe(&review.steps, |this, _, cx| this.follow(cx)),
            cx.observe(&review.keys, |this, _, cx| this.follow(cx)),
            cx.observe(&sessions, |this, _, cx| this.follow(cx)),
            cx.observe(&pr, |_, _, cx| cx.notify()),
            pr_changed,
            cx.observe(&implement_read, |this, _, cx| this.follow(cx)),
            cx.observe(&services.workstreams, |_, _, cx| cx.notify()),
            // A surface closed mid-start must not hold the next one off.
            cx.on_release(|this, cx| {
                if this.busy.is_some() {
                    let implement = this.implement.clone();
                    this.review.steps.update(cx, |s, _| s.finish(&implement));
                }
            }),
        ];
        let mut this = Self {
            services,
            review,
            workstream,
            implement,
            sessions,
            pr,
            doc: None,
            facts: None,
            implement_read,
            validate_read: None,
            busy: None,
            error: None,
            polling: false,
            _subscriptions: subscriptions,
        };
        this.follow(cx);
        this
    }

    pub fn implement_id(&self) -> &str {
        &self.implement
    }

    pub fn workstream_id(&self) -> &str {
        &self.workstream
    }

    pub fn sessions<'a>(&self, cx: &'a App) -> &'a [Session] {
        self.sessions.read(cx).last().map_or(&[], Vec::as_slice)
    }

    fn row<'a>(&self, id: &str, cx: &'a App) -> Option<&'a Session> {
        self.sessions(cx).iter().find(|s| s.id == id)
    }

    pub fn implement_row<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.row(&self.implement, cx)
    }

    pub fn validate_row<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        match self.step(cx)? {
            ValidateStep::Agent { session_id, .. } => self.row(&session_id, cx),
            _ => None,
        }
    }

    /// `usePlanTracker`'s key; `None` until read or when the session names no plan.
    pub fn plan_key<'a>(&self, cx: &'a App) -> Option<&'a str> {
        self.review.keys.read(cx).get(&self.implement).flatten()
    }

    /// A plan doc's path; an inline plan can't be validated.
    pub fn plan_path<'a>(&self, cx: &'a App) -> Option<&'a str> {
        self.plan_key(cx).filter(|k| *k != rows::INLINE_PLAN_KEY)
    }

    pub fn tasks_done(&self) -> bool {
        self.facts.is_some_and(|(_, f)| f.tasks_done)
    }

    /// The plan doc's status is `implemented`.
    pub fn passed(&self) -> bool {
        self.facts.is_some_and(|(_, f)| f.implemented)
    }

    /// Busy, not just working: a turn held on a permission prompt hasn't ended. The row stands in
    /// until the read lands, and `unseen` while neither has.
    fn session_busy(
        &self,
        read: Option<&Entity<SessionRead>>,
        id: &str,
        unseen: bool,
        cx: &App,
    ) -> bool {
        read.and_then(|r| r.read(cx).digest().map(|d| d.working))
            .or_else(|| self.row(id, cx).map(|s| s.working))
            .unwrap_or(unseen)
    }

    pub fn implement_busy(&self, cx: &App) -> bool {
        self.session_busy(Some(&self.implement_read), &self.implement, false, cx)
    }

    pub fn step(&self, cx: &App) -> Option<ValidateStep> {
        if let Some(step) = self.review.steps.read(cx).step(&self.implement) {
            return Some(step.clone());
        }
        let users = self
            .implement_read
            .read(cx)
            .digest()
            .map(|d| d.users.as_slice());
        linked_step(
            self.sessions(cx),
            &self.implement,
            users,
            self.implement_busy(cx),
        )
    }

    fn validate_read(&self, step: &ValidateStep, cx: &App) -> Option<&Entity<SessionRead>> {
        let ValidateStep::Agent { session_id, .. } = step else {
            return None;
        };
        self.validate_read
            .as_ref()
            .map(|(r, _)| r)
            .filter(|r| r.read(cx).id() == session_id)
    }

    pub fn agent_running(&self, cx: &App) -> bool {
        let Some(step) = self.step(cx) else {
            return false;
        };
        match &step {
            // A validation just started that nothing has read yet is starting, not done.
            ValidateStep::Agent { session_id, .. } => {
                let read = self.validate_read(&step, cx);
                let unseen = read.is_none_or(|r| !r.read(cx).tried());
                self.session_busy(read, session_id, unseen, cx)
            }
            _ => false,
        }
    }

    fn implement_digest<'a>(&'a self, cx: &'a App) -> Option<(&'a str, bool)> {
        let digest = self.implement_read.read(cx).digest()?;
        Some((self.implement.as_str(), digest.working))
    }

    pub fn built(&self, cx: &App) -> bool {
        let sessions = self.sessions(cx);
        self.tasks_done()
            && !implement_working(&self.workstream, sessions, self.implement_digest(cx), cx)
            && !self.implement_busy(cx)
    }

    /// The report the validation ended with, its summary key, and whether its summary is still out.
    fn snapshot(&self, cx: &App) -> (Option<(String, FoundReport)>, bool) {
        let Some(step) = self.step(cx) else {
            return (None, false);
        };
        let read = match &step {
            ValidateStep::Agent { .. } => self.validate_read(&step, cx),
            ValidateStep::Inline { .. } => Some(&self.implement_read),
            _ => None,
        };
        let found = read.and_then(|r| {
            let r = r.read(cx);
            let report = r.digest()?.report.clone()?;
            Some((summary_key(r.id(), &report.item_id), report))
        });
        let steps = self.review.steps.read(cx);
        let pending = found
            .as_ref()
            .is_some_and(|(key, _)| !steps.summary_settled(key));
        (found, pending)
    }

    pub fn report(&self, cx: &App) -> Option<Report> {
        let (found, _) = self.snapshot(cx);
        let (key, found) = found?;
        Some(Report::of(&found, self.review.steps.read(cx).summary(&key)))
    }

    pub fn findings(&self, cx: &App) -> Vec<String> {
        self.report(cx).map(|r| r.findings()).unwrap_or_default()
    }

    pub fn accepted(&self, cx: &App) -> bool {
        matches!(
            self.step(cx),
            Some(
                ValidateStep::Agent { accepted: true, .. }
                    | ValidateStep::Inline { accepted: true, .. }
            )
        )
    }

    pub fn phase(&self, cx: &App) -> Phase {
        let step = self.step(cx);
        let (_, pending) = self.snapshot(cx);
        phase(Inputs {
            step: step.as_ref(),
            built: self.built(cx),
            plan_path: self.plan_path(cx).is_some(),
            passed: self.passed(),
            agent_running: self.agent_running(cx),
            summary_pending: pending,
            findings: self.findings(cx).len(),
            accepted: self.accepted(cx),
        })
    }

    /// The session whose transcript holds the report: the validate session, else the implement one.
    pub fn report_session(&self, cx: &App) -> String {
        match self.step(cx) {
            Some(ValidateStep::Agent { session_id, .. }) => session_id,
            _ => self.implement.clone(),
        }
    }

    pub fn busy(&self) -> Option<Busy> {
        self.busy
    }

    pub fn can_start(&self, cx: &App) -> bool {
        self.implement_row(cx).is_some() && self.busy.is_none()
    }

    pub fn error(&self) -> Option<&UiError> {
        self.error.as_ref()
    }

    pub fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    pub fn pr_lookup<'a>(&self, cx: &'a App) -> Option<&'a PrLookup> {
        self.pr.read(cx).last()
    }

    pub fn ship(&self, cx: &App) -> ShipGate {
        let view = self
            .services
            .workstreams
            .read(cx)
            .last()
            .and_then(|l| l.iter().find(|w| w.item.id == self.workstream));
        ship_gate(
            view,
            self.pr_lookup(cx),
            self.sessions(cx),
            self.implement_digest(cx),
            cx,
        )
    }

    /// Something the flow waits on that no event announces: a turn ending in a session no tab
    /// watches, the implement one's included, or the inline grace running out.
    fn pending(&self, cx: &App) -> bool {
        let unfinished = matches!(
            self.step(cx),
            Some(
                ValidateStep::Inline {
                    finished: false,
                    ..
                } | ValidateStep::Fixing {
                    finished: false,
                    ..
                }
            )
        );
        unfinished || self.implement_busy(cx) || self.agent_running(cx) || self.snapshot(cx).1
    }

    /// Brings the reads in line with the step, then repaints.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let implement = self.implement.clone();
        self.review.keys.update(cx, |k, cx| k.want(&implement, cx));
        self.follow_doc(cx);
        self.follow_validate(cx);
        if let (Some((key, found)), _) = self.snapshot(cx) {
            let services = self.services.clone();
            self.review
                .steps
                .update(cx, |s, cx| s.summarize(&key, &found.text, &services, cx));
        }
        self.settle(cx);
        self.follow_poll(cx);
        cx.notify();
    }

    fn follow_doc(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.plan_path(cx).map(str::to_string) else {
            return;
        };
        if self.doc.as_ref().is_some_and(|(p, _, _)| *p == path) {
            return;
        }
        let query = self.services.query(
            path.clone(),
            &[Topic::Docs],
            fetch(|c: Arc<RpcClient>, path: String| async move { c.get_doc(path).await }),
            cx,
        );
        let observed = cx.observe(&query, |this, _, cx| this.reparse(cx));
        self.doc = Some((path, query, observed));
        self.facts = None;
    }

    fn reparse(&mut self, cx: &mut Context<Self>) {
        let Some((path, query, _)) = &self.doc else {
            return;
        };
        let Some(document) = query.read(cx).last() else {
            return;
        };
        let stamp = doc::stamp(&document.content);
        if self.facts.is_some_and(|(s, _)| s == stamp) {
            return;
        }
        let plan = doc::parse(&document.content, path);
        let tracked = tracker::track(&plan, tracker::Signal::default());
        let facts = Facts {
            tasks_done: tracker::tasks_done(&tracked),
            implemented: plan.status.as_deref() == Some("implemented"),
        };
        self.facts = Some((stamp, facts));
        self.follow(cx);
    }

    fn follow_validate(&mut self, cx: &mut Context<Self>) {
        let wanted = match self.step(cx) {
            Some(ValidateStep::Agent { session_id, .. }) => Some(session_id),
            _ => None,
        };
        let held = self
            .validate_read
            .as_ref()
            .map(|(r, _)| r.read(cx).id().to_string());
        if wanted == held {
            return;
        }
        self.validate_read = wanted.map(|id| {
            let services = self.services.clone();
            let read = cx.new(|cx| SessionRead::new(services, id, false, cx));
            let observed = cx.observe(&read, |this, _, cx| this.follow(cx));
            (read, observed)
        });
    }

    /// `turnSettled`: an inline or fixing turn is over once the implement session idles, built.
    fn settle(&mut self, cx: &mut Context<Self>) {
        let step = match self.step(cx) {
            Some(ValidateStep::Inline {
                sent_at,
                finished: false,
                accepted,
            }) => (
                sent_at,
                ValidateStep::Inline {
                    sent_at,
                    finished: true,
                    accepted,
                },
            ),
            Some(ValidateStep::Fixing {
                sent_at,
                finished: false,
            }) => (
                Some(sent_at),
                ValidateStep::Fixing {
                    sent_at,
                    finished: true,
                },
            ),
            _ => return,
        };
        let (sent_at, finished) = step;
        if self.built(cx) && now_ms() - sent_at.unwrap_or(0.0) > INLINE_GRACE_MS {
            let implement = self.implement.clone();
            self.review
                .steps
                .update(cx, |s, cx| s.set_step(&implement, finished, cx));
        }
    }

    fn follow_poll(&mut self, cx: &mut Context<Self>) {
        if self.polling || !self.pending(cx) {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL).await;
            let going = this.update(cx, |this, cx| this.tick(cx));
            if !matches!(going, Ok(true)) {
                return;
            }
        })
        .detach();
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.pending(cx) {
            self.polling = false;
            return false;
        }
        self.implement_read.update(cx, |r, cx| r.probe(cx));
        if let Some((read, _)) = &self.validate_read {
            read.update(cx, |r, cx| r.probe(cx));
        }
        self.settle(cx);
        true
    }

    fn set_step(&mut self, step: ValidateStep, cx: &mut Context<Self>) {
        let implement = self.implement.clone();
        self.review
            .steps
            .update(cx, |s, cx| s.set_step(&implement, step, cx));
    }

    /// `guarded`'s entry: false when another surface's run for this session is starting.
    fn begin(&mut self, busy: Busy, cx: &mut Context<Self>) -> bool {
        let implement = self.implement.clone();
        if !self.review.steps.update(cx, |s, _| s.start(&implement)) {
            return false;
        }
        self.busy = Some(busy);
        self.error = None;
        cx.notify();
        true
    }

    fn end(&mut self, failed: Option<(&str, UiError)>, cx: &mut Context<Self>) {
        let implement = self.implement.clone();
        self.review.steps.update(cx, |s, _| s.finish(&implement));
        self.busy = None;
        self.error = failed.map(|(title, e)| UiError {
            message: format!("{title}: {}", e.message),
            ..e
        });
        cx.notify();
    }

    pub fn run(&mut self, how: How, place: &TabPlace, cx: &mut Context<Self>) {
        let (Some(plan), Some(row)) = (
            self.plan_path(cx).map(str::to_string),
            self.implement_row(cx).cloned(),
        ) else {
            return;
        };
        match how {
            How::Inline => self.send(
                Busy::Inline,
                format!("/validate_plan {plan}"),
                VALIDATE_PROMPT,
                place,
                cx,
            ),
            How::Agent => {
                if !self.begin(Busy::Agent, cx) {
                    return;
                }
                let (ws, parent, place) = (self.workstream.clone(), row.id.clone(), place.clone());
                let from = LaunchAs::of(&row);
                let carried = plan.clone();
                self.services.call(
                    move |c| start_validate(c, ws, plan, from, parent),
                    move |this: &mut Self, result, cx| match result {
                        Ok(session) => {
                            this.set_step(
                                ValidateStep::Agent {
                                    session_id: session.clone(),
                                    accepted: false,
                                },
                                cx,
                            );
                            open_plan_session(&place, &session, "Validate", &carried, cx);
                            this.end(None, cx);
                        }
                        Err(e) => this.end(Some(("Validation didn't start", e)), cx),
                    },
                    cx,
                );
            }
        }
    }

    /// Sends `only`, or every finding, back to the implement chat.
    pub fn fix(&mut self, only: Option<String>, place: &TabPlace, cx: &mut Context<Self>) {
        if self.implement_row(cx).is_none() {
            return;
        }
        let findings = only.map_or_else(|| self.findings(cx), |f| vec![f]);
        self.send(
            Busy::Fix,
            fix_findings_prompt(&findings),
            FIX_VALIDATION_PROMPT,
            place,
            cx,
        );
    }

    /// `sendToImplementSession` through the implement tab's own model, which resumes a detached
    /// session itself. Without a tab, it opens one and sends once its first read lands.
    fn send(
        &mut self,
        busy: Busy,
        text: String,
        prompt: &'static str,
        place: &TabPlace,
        cx: &mut Context<Self>,
    ) {
        if !self.begin(busy, cx) {
            return;
        }
        if live::get(&self.implement, cx).is_none() {
            open_session(place, &self.implement, "Implement", cx);
        }
        let title = match busy {
            Busy::Fix => "Fix didn't start",
            Busy::Agent | Busy::Inline => "Validation didn't start",
        };
        cx.spawn(async move |this, cx| {
            for _ in 0..SEND_TICKS {
                let sent = this.update(cx, |this, cx| this.try_send(busy, &text, prompt, cx));
                match sent {
                    Ok(true) | Err(_) => return,
                    Ok(false) => cx.background_executor().timer(SEND_TICK).await,
                }
            }
            let dropped = UiError {
                code: "dropped".into(),
                message: DROPPED.into(),
                remedy: None,
            };
            let _ = this.update(cx, |this, cx| this.end(Some((title, dropped)), cx));
        })
        .detach();
    }

    fn try_send(&mut self, busy: Busy, text: &str, prompt: &str, cx: &mut Context<Self>) -> bool {
        let Some(model) = live::get(&self.implement, cx).filter(|m| m.read(cx).entry().is_some())
        else {
            return false;
        };
        model.update(cx, |m, cx| {
            m.send_message(
                text.to_string(),
                Vec::new(),
                Some(prompt.to_string()),
                false,
                cx,
            )
        });
        let sent_at = now_ms();
        let step = match busy {
            Busy::Fix => ValidateStep::Fixing {
                sent_at,
                finished: false,
            },
            Busy::Agent | Busy::Inline => ValidateStep::Inline {
                sent_at: Some(sent_at),
                finished: false,
                accepted: false,
            },
        };
        self.set_step(step, cx);
        self.end(None, cx);
        true
    }

    pub fn accept(&mut self, cx: &mut Context<Self>) {
        let accepted = match self.step(cx) {
            Some(ValidateStep::Agent { session_id, .. }) => ValidateStep::Agent {
                session_id,
                accepted: true,
            },
            Some(ValidateStep::Inline {
                sent_at, finished, ..
            }) => ValidateStep::Inline {
                sent_at,
                finished,
                accepted: true,
            },
            _ => return,
        };
        self.set_step(accepted, cx);
    }

    pub fn skip(&mut self, cx: &mut Context<Self>) {
        self.set_step(ValidateStep::Skipped, cx);
    }
}
