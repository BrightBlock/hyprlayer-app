//! `ReviewWorkspace`: the branch's changed files, a diff with the comment gutter and threads, and a
//! submitted round delivered to the implement agent. It takes the place of the panes and the aside.
//! Also the plan's lifecycle after it is built: validation, review and ship, read by the plan panel
//! and the transcript; the `Review` global holds what those surfaces share.

mod attribution;
mod checklist;
mod coverage;
mod deliver;
mod drafts;
pub mod flow;
mod goal_actions;
mod handoff;
mod keyboard;
mod keys;
mod lifecycle;
mod model;
pub mod reads;
pub(crate) mod ready;
mod report;
mod seams;
mod shortcuts;
mod slots;
mod steps;
mod submit;
mod view;
mod widgets;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EntityId, FocusHandle, Global, Subscription,
    Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::{TranscriptItem, is_terminal};
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::pr::{PrLookup, PrState};
use hyprlayer_core::review::anchor::reanchor;
use hyprlayer_core::review::diff::{ReviewFile, ReviewFileSides};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::reviews::{
    AddReviewCommentRequest, ReviewComment, ReviewView, SetReviewFileViewedRequest,
};
use hyprlayer_models::review::{ReviewSide, ReviewVerdict};
use hyprlayer_models::{Session, Stage, Workstream, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_ui::diff::{DiffView, Side};
use hyprlayer_ui::theme::Ground;
use serde_json::{Value, json};

use crate::connection::Notice;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::open_in::OpenIn;
use crate::features::session::model::SessionModel;
use crate::features::session::store::SessionEntry;
use crate::features::session::{live, rows};
use crate::format::harness_label;
use crate::io::Io;
use crate::navigation::{Navigation, ShellServices, Toast, Tone};
use crate::plan_doc::tracker;
use crate::plan_doc::{self, PlanDoc};
use crate::query::{Query, fetch};
use crate::state::DiffMode;

use drafts::{Draft, Drafts, SavedReview};
use keyboard::{Area, Did, Keyboard};
use model::{Compose, Group, GroupBy, GroupKind, Item, Placement, Thread};
use slots::Slot;
use submit::Submit;

#[derive(Clone)]
pub struct Review {
    pub services: crate::services::Services,
    pub steps: Entity<steps::Steps>,
    pub keys: Entity<keys::PlanKeys>,
    drafts: Entity<Drafts>,
}

impl Global for Review {}

pub fn register_lifecycle(
    services: crate::services::Services,
    config_dir: &Path,
    host: &str,
    io: &Io,
    cx: &mut App,
) {
    let steps = cx.new(|_| steps::Steps::load(config_dir, host, io));
    let keys = {
        let services = services.clone();
        cx.new(|_| keys::PlanKeys::new(services))
    };
    let drafts = cx.new(|cx| {
        let mut drafts = Drafts::load(config_dir, host, io.clone());
        drafts.watch(
            services.workstreams.clone(),
            services.archived.clone(),
            services.connection.clone(),
            cx,
        );
        drafts
    });
    let quitting = drafts.clone();
    cx.on_app_quit(move |cx| {
        quitting.read(cx).flush();
        async {}
    })
    .detach();
    cx.set_global(Review {
        services,
        steps,
        keys,
        drafts,
    });
}

pub fn register(cx: &mut App) {
    seams::register_open_review(
        Rc::new(|place, file, cx| {
            let goto = Goto {
                file,
                ..Goto::default()
            };
            request_open(&place.workstream, goto, cx)
        }),
        cx,
    );
    seams::register_resend(
        Rc::new(|place, round, message, comments, cx| {
            deliver::deliver(&place.workstream, round, comments, message, true, cx)
        }),
        cx,
    );
    seams::register_ship(
        Rc::new(|place, window, cx| {
            if let Some((panel, _)) = crate::features::changes::ship_for(&place.workstream, cx) {
                panel.update(cx, |p, cx| p.ship_check(window, cx));
            }
        }),
        cx,
    );
    crate::seams::register_open_review_tab(Rc::new(open), cx);
    crate::seams::register_request_open_review(Rc::new(request_open_at), cx);
    crate::seams::register_plan_lifecycle(
        Rc::new(|services, place, key, cx| {
            Box::new(cx.new(|cx| lifecycle::LifecycleSteps::new(services, place, key, cx)))
        }),
        cx,
    );
    crate::features::session::cards::register_ready(
        Rc::new(|model, workstream, connection, io, cx| {
            Box::new(cx.new(|cx| ready::Ready::new(model, workstream, connection, io, cx)))
        }),
        cx,
    );
    crate::features::session::cards::register_goal_card(
        Rc::new(|row, on_event, window, cx| {
            let review = cx.try_global::<Review>()?.clone();
            let card = cx.new(|cx| handoff::GoalCard::new(review, row, cx));
            let handle = window.window_handle();
            let sub = cx.subscribe(&card, move |_, event, cx| {
                let event = event.clone();
                let _ = handle.update(cx, |_, window, cx| on_event(&event, window, cx));
            });
            Some((Box::new(card), sub))
        }),
        cx,
    );
}

/// Whether `workstream` shows its review; a folder workstream has none.
fn reviewable(nav: &Navigation, workstream: &str, cx: &App) -> bool {
    nav.workstream(workstream, cx)
        .is_some_and(|w| w.item.worktree_mode != WorktreeMode::Folder)
}

/// `openReview`: the shown workstream's review.
pub fn open(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    let Some(id) = nav.route.item().map(str::to_string) else {
        return;
    };
    if reviewable(nav, &id, cx) {
        nav.reviewing = Some(id);
        nav.refocus = true;
        cx.notify();
    }
}

/// `closeReview`: back to the panes.
pub fn close(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    nav.reviewing = None;
    nav.refocus = true;
    cx.notify();
}

/// `ws.review`, as `toggleReview`.
pub fn toggle(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    match shown(nav) {
        true => close(nav, cx),
        false => open(nav, cx),
    }
}

/// Whether the shown workstream's review is open.
pub fn shown(nav: &Navigation) -> bool {
    nav.reviewing.is_some() && nav.reviewing.as_deref() == nav.route.item()
}

pub fn focus(nav: &Navigation, cx: &App) -> Option<FocusHandle> {
    let review = nav.review.as_ref().filter(|_| shown(nav))?.read(cx);
    (Some(review.ws.as_str()) == nav.reviewing.as_deref()).then(|| review.keys.home())
}

/// The review in the panes' and aside's place, built on its first show.
pub fn workspace(
    nav: &mut Navigation,
    workstream: &str,
    window: &mut Window,
    cx: &mut Context<Navigation>,
) -> Option<AnyView> {
    if !shown(nav) || !reviewable(nav, workstream, cx) {
        return None;
    }
    if nav
        .review
        .as_ref()
        .is_none_or(|r| r.read(cx).ws != workstream)
    {
        let (services, ws) = (cx.global::<ShellServices>().clone(), workstream.to_string());
        let open_in = nav.open_in.clone();
        nav.review = Some(cx.new(|cx| ReviewTab::new(ws, services, open_in, window, cx)));
    }
    nav.review.clone().map(Into::into)
}

pub use crate::seams::ReviewGoto as Goto;

/// Each workstream's Group by for the app's run, as `reviewStore` keeps it.
#[derive(Default)]
struct GroupChoices(HashMap<String, GroupBy>);

impl Global for GroupChoices {}

/// Each workstream's `Goto` until its review tab takes it.
#[derive(Default)]
struct Gotos(HashMap<String, Goto>);

impl Global for Gotos {}

/// Opens or focuses `workstream`'s review from inside a tab or dialog, then goes to `goto`.
pub fn request_open_at(workstream: &Workstream, goto: Goto, cx: &mut App) {
    request_open(&workstream.id, goto, cx);
}

fn request_open(workstream: &str, goto: Goto, cx: &mut App) {
    let workstream = workstream.to_string();
    cx.default_global::<Gotos>()
        .0
        .insert(workstream.clone(), goto);
    let nav = cx.global::<ShellServices>().nav.clone();
    // A click inside a view the shell renders: Navigation may be updating.
    cx.defer(move |cx| {
        let _ = nav.update(cx, |nav, cx| show(nav, &workstream, cx));
    });
}

/// The asker may not be on `workstream`, so go there before opening its review.
fn show(nav: &mut Navigation, workstream: &str, cx: &mut Context<Navigation>) {
    nav.open_workstream(workstream, cx);
    if nav.route.item() == Some(workstream) {
        open(nav, cx);
    }
}

/// The file the diff pane shows, and the sides read for its `content_oid`.
struct Pane {
    path: String,
    oid: String,
    /// The latest read; a diff built for older sides is dropped.
    sides: Option<Result<Arc<ReviewFileSides>, UiError>>,
    diff: Option<Entity<DiffView>>,
    /// One stable view per (side, line) with blocks: the diff remeasures a row whose view changes.
    slots: BTreeMap<(Side, u32), Entity<Slot>>,
    /// The diff that last took the slots as blocks; a new one starts with none.
    blocked: Option<EntityId>,
}

fn same_sides(a: &ReviewFileSides, b: &ReviewFileSides) -> bool {
    a.original == b.original
        && a.modified == b.modified
        && a.original_exists == b.original_exists
        && a.modified_exists == b.modified_exists
        && a.binary == b.binary
        && a.too_large == b.too_large
}

/// An open text box; it clears only once its send lands.
struct Composer {
    input: Entity<TextareaState>,
    /// A new thread's line text, as the server re-anchors by it.
    anchor: String,
    initial: String,
    sent_as: Option<Compose>,
    sending: bool,
    queued: bool,
    maybe_posted: Option<Compose>,
    outdated: bool,
    error: Option<UiError>,
    _events: Subscription,
}

impl Composer {
    fn unposted(&self, cx: &App) -> bool {
        self.sent_as.is_some() && (self.sending || !self.untouched(cx))
    }

    fn untouched(&self, cx: &App) -> bool {
        let text = self.input.read(cx).value();
        text.trim().is_empty() || *text == *self.initial
    }
}

type DocQuery = Query<String, Document>;

pub struct ReviewTab {
    ws: String,
    services: ShellServices,
    /// Detects the apps a file's Open button uses.
    open_in: Entity<OpenIn>,
    review: Entity<Query<String, ReviewView>>,
    sessions: Entity<Query<String, Vec<Session>>>,
    pr: Entity<Query<String, PrLookup>>,
    selected: Option<String>,
    filter: Entity<InputState>,
    pane: Option<Pane>,
    placed: Placement,
    composers: BTreeMap<Compose, Composer>,
    /// Folded threads and notes the user opened, by root comment or note id.
    shown: HashSet<String>,
    /// Comment and note ids with a resolve or delete in flight.
    busy: HashSet<String>,
    submit: Option<Submit>,
    kept: Option<Submit>,
    keys: Keyboard,
    marking_all: bool,
    mode: DiffMode,
    goto: Option<Goto>,
    /// A `Goto`'s line, scrolled to once its file's diff is built.
    line: Option<u32>,
    showing: Showing,
    /// The implement session's plan doc, by path.
    plan_doc: Option<(String, Entity<DocQuery>, Subscription)>,
    /// The implement session's model, restored without a tab or shared with its tab; its
    /// transcript attributes the files. Held while this review is the shell's.
    implement_model: Option<(Entity<SessionModel>, Subscription)>,
    memo: RefCell<Memo>,
    tree_list: gpui::ListState,
    tree_keys: RefCell<Vec<String>>,
    _subscriptions: Vec<Subscription>,
}

/// `ReviewTab`: the strip's Files and Plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Showing {
    Files,
    Plan,
}

fn phases(plan: Option<&PlanRead>) -> &[plan_doc::Phase] {
    plan.and_then(|p| p.doc.as_ref())
        .map_or(&[], |d| d.phases.as_slice())
}

/// What the Plan tab reads: the plan, its key, and the transcript that built it.
struct PlanRead {
    doc: Option<Rc<PlanDoc>>,
    error: Option<UiError>,
    since: Option<String>,
    stamp: Option<PlanStamp>,
}

/// A plan revision: the doc as read, or the inline plan a presentation carries.
#[derive(Clone, PartialEq)]
enum PlanStamp {
    Doc {
        path: String,
        mtime: u64,
        len: usize,
    },
    Inline {
        key: String,
        tool_use_id: String,
    },
}

/// The implement log's length, by model, so a rewind or a new model moves it.
type LogStamp = (Option<EntityId>, usize, i64);

/// A cached tree group, storing indices into `ReviewView::files.files`.
#[derive(Clone)]
struct CachedGroup {
    key: String,
    kind: GroupKind,
    title: Option<String>,
    detail: Option<String>,
    files: Vec<usize>,
}

/// Cached grouped comment threads, storing indices into `ReviewView::comments`.
struct CachedThreads {
    threads: Vec<(usize, Vec<usize>)>,
    by_root: HashMap<String, usize>,
}

type ReviewStamp = (u64, usize, usize, usize, usize);
type LayoutStamp = (ReviewStamp, GroupBy, Option<PlanStamp>, LogStamp, String);

struct CachedLayout {
    stamp: LayoutStamp,
    groups: Rc<Vec<CachedGroup>>,
    toggle: Option<GroupBy>,
    ordered: Rc<Vec<usize>>,
}

/// The plan's parse, once per revision, and the files' attribution, layout and threads once per revision.
#[derive(Default)]
struct Memo {
    presented: Option<(LogStamp, Option<rows::Plan>)>,
    parsed: Option<(PlanStamp, Option<Rc<PlanDoc>>)>,
    attributed: Option<(AttributionStamp, Rc<attribution::Attribution>)>,
    layout: Option<CachedLayout>,
    threads: Option<(ReviewStamp, Rc<CachedThreads>)>,
}

type AttributionStamp = (Option<PlanStamp>, LogStamp, String);

impl ReviewTab {
    pub fn workstream_id(&self) -> &str {
        &self.ws
    }

    fn new(
        ws: String,
        services: ShellServices,
        open_in: Entity<OpenIn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (connection, io) = (services.connection.clone(), services.io.clone());
        // Created on this explicit open: the first read makes the review row and its git exclude.
        let review = cx.new(|cx| {
            let read = fetch(|c: Arc<RpcClient>, ws: String| async move { c.get_review(ws).await });
            Query::new(ws.clone(), &[], read, connection.clone(), io.clone(), cx)
        });
        let sessions = cx
            .try_global::<crate::services::Services>()
            .cloned()
            .map(|s| s.workstream_sessions(&ws, cx))
            .unwrap_or_else(|| {
                let scope_ws = ws.clone();
                cx.new(|cx| {
                    let read = fetch(|c: Arc<RpcClient>, ws: String| async move {
                        c.list_sessions(ws).await
                    });
                    Query::new(
                        ws.clone(),
                        &[Topic::Sessions, Topic::ActiveSessions],
                        read,
                        connection.clone(),
                        io.clone(),
                        cx,
                    )
                    .with_scope(crate::events::for_workstream(scope_ws))
                })
            });
        let pr = cx.new(|cx| {
            let read =
                fetch(
                    |c: Arc<RpcClient>, ws: String| async move { c.workstream_pr_status(ws).await },
                );
            Query::new(ws.clone(), &[], read, connection.clone(), io.clone(), cx)
        });
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        let mut subscriptions = vec![
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
                let Notice::Runtime(event) = notice else {
                    return;
                };
                match &**event {
                    RuntimeEvent::ReviewChanged { workstream_id }
                    | RuntimeEvent::WorktreeChanged { workstream_id }
                        if *workstream_id == this.ws =>
                    {
                        this.review.update(cx, |q, cx| q.invalidate(cx));
                    }
                    RuntimeEvent::PrStatusChanged { workstream_id, .. }
                        if *workstream_id == this.ws =>
                    {
                        this.pr.update(cx, |q, cx| q.invalidate(cx));
                    }
                    _ => {}
                }
            }),
            cx.observe(&review, |this, _, cx| this.follow(cx)),
            cx.observe(&sessions, |this, _, cx| this.follow_plan(cx)),
            cx.observe(&pr, |_, _, cx| cx.notify()),
            cx.observe(&open_in, |_, _, cx| cx.notify()),
            deliver::observe_settled(Self::reread, cx),
            cx.observe_global::<Gotos>(|this, cx| {
                this.goto = this.take_goto(cx).or(this.goto.take());
                cx.notify();
            }),
            cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        if let Some(review) = cx.try_global::<Review>().cloned() {
            subscriptions.push(cx.observe(&review.keys, |this, _, cx| this.follow_plan(cx)));
        }
        subscriptions.push(cx.on_focus_lost(window, Self::regain));
        subscriptions.push(cx.on_release(|_, cx| live::released(cx)));
        if let Some(nav) = services.nav.upgrade() {
            subscriptions.push(cx.observe(&nav, |this, nav, cx| {
                let mode = nav.read(cx).state.diff_mode;
                this.set_mode(mode, cx);
            }));
        }
        let mut this = Self {
            ws,
            services,
            open_in,
            review,
            sessions,
            pr,
            selected: None,
            filter,
            pane: None,
            placed: Placement::default(),
            composers: BTreeMap::new(),
            shown: HashSet::new(),
            busy: HashSet::new(),
            submit: None,
            kept: None,
            keys: Keyboard::new(window, cx),
            marking_all: false,
            mode: DiffMode::default(),
            goto: None,
            line: None,
            showing: Showing::Files,
            plan_doc: None,
            implement_model: None,
            memo: RefCell::default(),
            tree_list: gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(200.)),
            tree_keys: RefCell::new(Vec::new()),
            _subscriptions: subscriptions,
        }
        .with_goto(cx);
        this.restore_drafts(window, cx);
        // The shared workstream sessions query may already be settled on open.
        this.follow_plan(cx);
        this
    }

    fn with_goto(mut self, cx: &mut App) -> Self {
        self.goto = self.take_goto(cx);
        self
    }

    /// Reads before it writes: a write would wake this observer again.
    fn take_goto(&self, cx: &mut App) -> Option<Goto> {
        let ours = cx
            .try_global::<Gotos>()
            .is_some_and(|g| g.0.contains_key(&self.ws));
        ours.then(|| cx.default_global::<Gotos>().0.remove(&self.ws))
            .flatten()
    }

    /// Applies a `Goto` once the review is read.
    fn arrive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.data(cx).is_none() {
            return;
        }
        let Some(goto) = self.goto.take() else {
            return;
        };
        if let Some(file) = goto.file {
            self.line = goto.line;
            self.keys.area = match goto.line {
                Some(_) => Area::Diff,
                None => Area::Files,
            };
            self.showing = Showing::Files;
            self.select(&file, cx);
            self.scroll_to_line(cx);
        }
        if goto.submit && self.submit.is_none() {
            let _ = self.open_submit(window, cx);
        }
    }

    fn scroll_to_line(&mut self, cx: &mut Context<Self>) {
        let Some(diff) = self.pane.as_ref().and_then(|p| p.diff.clone()) else {
            return;
        };
        if let Some(line) = self.line.take() {
            diff.update(cx, |d, cx| {
                d.scroll_to(Side::Modified, line, cx);
                d.set_cursor_at(Side::Modified, line, cx);
            });
        }
    }

    /// Runs `call` on the io thread with the live client, then `done` here.
    fn call<T, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, UiError>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        crate::services::call_on(&self.services.connection, &self.services.io, call, done, cx);
    }

    fn reread(&mut self, cx: &mut Context<Self>) {
        self.review.update(cx, |q, cx| q.invalidate(cx));
    }

    fn fail(&self, error: &UiError, cx: &mut App) {
        let _ = self.services.nav.update(cx, |n, cx| n.fail(error, cx));
    }

    fn note(&self, message: String, cx: &mut App) {
        let _ = self.services.nav.update(cx, |n, cx| n.note(message, cx));
    }

    fn warn(&self, message: String, cx: &mut App) {
        let _ = self.services.nav.update(cx, |n, cx| {
            n.show_toast(Toast::new(message, Tone::Warn), cx)
        });
    }

    fn data<'a>(&self, cx: &'a App) -> Option<&'a ReviewView> {
        self.review.read(cx).last()
    }

    /// The newest implement session that isn't archived (`newestImplementSession`).
    fn implement<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.sessions
            .read(cx)
            .last()?
            .iter()
            .filter(|s| s.stage == Stage::Implement && s.archived_at.is_none())
            .max_by(|a, b| {
                a.started_at
                    .total_cmp(&b.started_at)
                    .then_with(|| a.id.cmp(&b.id))
            })
    }

    /// `usePlanTracker`'s key for the implement session; `None` until read or without a plan.
    fn plan_key<'a>(&self, cx: &'a App) -> Option<&'a str> {
        let id = self.implement(cx)?.id.as_str();
        cx.try_global::<Review>()?.keys.read(cx).get(id).flatten()
    }

    fn implement_entry<'a>(&self, cx: &'a App) -> Option<&'a SessionEntry> {
        let id = self.implement(cx)?.id.as_str();
        let (model, _) = self.implement_model.as_ref()?;
        model.read(cx).entry().filter(|e| e.id == id)
    }

    fn implement_items<'a>(&self, cx: &'a App) -> &'a [TranscriptItem] {
        self.implement_entry(cx)
            .map_or(&[], |e| e.view.items.as_slice())
    }

    fn log_stamp(&self, cx: &App) -> LogStamp {
        let entry = self.implement_entry(cx);
        (
            self.implement_model.as_ref().map(|(m, _)| m.entity_id()),
            entry.map_or(0, |e| e.view.items.len()),
            entry.map_or(0, |e| e.applied_seq),
        )
    }

    /// Reads the implement session's plan key and doc, and watches its open tab.
    fn follow_plan(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.implement(cx).map(|s| s.id.clone()) else {
            return cx.notify();
        };
        if let Some(review) = cx.try_global::<Review>().cloned() {
            review.keys.update(cx, |k, cx| k.want(&id, cx));
        }
        let path = self
            .plan_key(cx)
            .filter(|k| *k != rows::INLINE_PLAN_KEY)
            .map(str::to_string);
        if self.plan_doc.as_ref().map(|(p, _, _)| p) != path.as_ref() {
            self.plan_doc = path.map(|path| {
                let (connection, io) = (self.services.connection.clone(), self.services.io.clone());
                let read =
                    fetch(|c: Arc<RpcClient>, path: String| async move { c.get_doc(path).await });
                let query =
                    cx.new(|cx| Query::new(path.clone(), &[Topic::Docs], read, connection, io, cx));
                let observed = cx.observe(&query, |_, _, cx| cx.notify());
                (path, query, observed)
            });
        }
        self.hold_implement(cx);
        cx.notify();
    }

    /// `useImplementSession`'s restore: the implement session's model without its tab, or the
    /// tab's own; a failed one is retried.
    fn hold_implement(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.implement(cx).cloned() else {
            if self.implement_model.take().is_some() {
                live::released(cx);
            }
            return;
        };
        let current = self.implement_model.as_ref().is_some_and(|(m, _)| {
            let m = m.read(cx);
            m.id() == session.id && (m.entry().is_some() || m.error().is_none())
        });
        if current {
            return;
        }
        let model = live::restore(&session, cx);
        let replaced = self.implement_model.take().is_some();
        self.implement_model = model.map(|m| {
            let observed = cx.observe(&m, |_, _, cx| cx.notify());
            (m, observed)
        });
        if replaced {
            live::released(cx);
        }
    }

    /// The plan the Plan tab covers: the doc, else the inline plan the transcript holds.
    fn plan_read(&self, cx: &App) -> Option<PlanRead> {
        let key = self.plan_key(cx)?.to_string();
        let presented = self.presented(cx).filter(|p| p.key == key);
        let since = presented
            .as_ref()
            .map(|p| p.tool_use_id.clone())
            .filter(|id| !id.is_empty());
        let (stamp, error) = match &self.plan_doc {
            Some((path, query, _)) => {
                let q = query.read(cx);
                let stamp = q.last().map(|d| PlanStamp::Doc {
                    path: path.clone(),
                    mtime: d.mtime_ms.to_bits(),
                    len: d.content.len(),
                });
                (stamp, q.error().cloned())
            }
            None => {
                let stamp =
                    (presented.as_ref())
                        .filter(|p| p.text.is_some())
                        .map(|p| PlanStamp::Inline {
                            key: key.clone(),
                            tool_use_id: p.tool_use_id.clone(),
                        });
                (stamp, None)
            }
        };
        let doc = stamp
            .as_ref()
            .and_then(|stamp| self.parsed(stamp, presented.as_ref(), cx));
        Some(PlanRead {
            doc,
            error,
            since,
            stamp,
        })
    }

    /// `newestPlan` over the implement log, once per log length.
    fn presented(&self, cx: &App) -> Option<rows::Plan> {
        let stamp = self.log_stamp(cx);
        if let Some((at, plan)) = &self.memo.borrow().presented
            && *at == stamp
        {
            return plan.clone();
        }
        let plan = rows::newest_plan(self.implement_items(cx));
        self.memo.borrow_mut().presented = Some((stamp, plan.clone()));
        plan
    }

    fn parsed(
        &self,
        stamp: &PlanStamp,
        presented: Option<&rows::Plan>,
        cx: &App,
    ) -> Option<Rc<PlanDoc>> {
        if let Some((at, doc)) = &self.memo.borrow().parsed
            && at == stamp
        {
            return doc.clone();
        }
        let doc = match stamp {
            PlanStamp::Doc { path, .. } => (self.plan_doc.as_ref())
                .and_then(|(_, q, _)| q.read(cx).last())
                .map(|d| plan_doc::parse(&d.content, path)),
            PlanStamp::Inline { key, .. } => presented
                .and_then(|p| p.text.as_deref())
                .map(|text| plan_doc::parse(text, key)),
        }
        .map(Rc::new);
        self.memo.borrow_mut().parsed = Some((stamp.clone(), doc.clone()));
        doc
    }

    /// `Plan done/total`, as the strip labels it.
    fn plan_label(plan: &PlanRead) -> String {
        plan.doc.as_ref().map_or_else(
            || "Plan".to_string(),
            |doc| {
                let t = tracker::track(doc, tracker::Signal::default());
                format!("Plan {}/{}", t.done, t.total)
            },
        )
    }

    /// `attributeFiles` over the plan's phases, or none without a plan; once per plan revision
    /// and log length.
    fn attribution(&self, plan: Option<&PlanRead>, cx: &App) -> Rc<attribution::Attribution> {
        let worktree = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.workstream(&self.ws, cx))
            .map(|w| w.item.worktree_path.clone())
            .unwrap_or_default();
        let stamp = (
            plan.and_then(|p| p.stamp.clone()),
            self.log_stamp(cx),
            worktree,
        );
        if let Some((at, attribution)) = &self.memo.borrow().attributed
            && *at == stamp
        {
            return attribution.clone();
        }
        let attribution = Rc::new(attribution::attribute_files(
            self.implement_items(cx),
            phases(plan),
            &stamp.2,
            plan.and_then(|p| p.since.as_deref()),
        ));
        self.memo.borrow_mut().attributed = Some((stamp, attribution.clone()));
        attribution
    }

    fn coverage(&self, plan: &PlanRead, cx: &App) -> Option<Vec<coverage::PhaseCard>> {
        let (doc, review) = (plan.doc.as_ref()?, self.data(cx)?);
        Some(coverage::coverage(
            doc,
            &review.files.files,
            &self.attribution(Some(plan), cx),
            &self.viewed(cx),
        ))
    }

    fn group_by(&self, cx: &App) -> GroupBy {
        cx.try_global::<GroupChoices>()
            .and_then(|c| c.0.get(&self.ws).copied())
            .unwrap_or_default()
    }

    /// `setReviewGroupBy`.
    fn choose_group_by(&mut self, by: GroupBy, cx: &mut Context<Self>) {
        cx.default_global::<GroupChoices>()
            .0
            .insert(self.ws.clone(), by);
        self.follow(cx);
    }

    fn review_stamp(&self, review: &ReviewView, cx: &App) -> ReviewStamp {
        (
            self.review.read(cx).value_read(),
            std::ptr::from_ref(review) as usize,
            review.files.files.len(),
            review.comments.len(),
            review.rounds.len(),
        )
    }

    fn cached_threads(&self, review: &ReviewView, cx: &App) -> Rc<CachedThreads> {
        let stamp = self.review_stamp(review, cx);
        if let Some((at, cached)) = &self.memo.borrow().threads
            && *at == stamp
        {
            return cached.clone();
        }
        let comments = &review.comments;
        let by_ptr: HashMap<*const ReviewComment, usize> = comments
            .iter()
            .enumerate()
            .map(|(i, c)| (std::ptr::from_ref(c), i))
            .collect();
        let grouped = model::group_threads(comments);
        let mut by_root = HashMap::with_capacity(grouped.len());
        let threads: Vec<(usize, Vec<usize>)> = grouped
            .into_iter()
            .enumerate()
            .map(|(ix, thread)| {
                by_root.insert(thread.root.id.clone(), ix);
                let root = by_ptr[&std::ptr::from_ref(thread.root)];
                let replies = thread
                    .replies
                    .into_iter()
                    .map(|r| by_ptr[&std::ptr::from_ref(r)])
                    .collect();
                (root, replies)
            })
            .collect();
        let cached = Rc::new(CachedThreads { threads, by_root });
        let mut memo = self.memo.borrow_mut();
        memo.threads = Some((stamp, cached.clone()));
        cached
    }

    pub(super) fn threads<'a>(&self, review: &'a ReviewView, cx: &App) -> Vec<Thread<'a>> {
        let cached = self.cached_threads(review, cx);
        cached
            .threads
            .iter()
            .map(|(root, replies)| Thread {
                root: &review.comments[*root],
                replies: replies.iter().map(|&i| &review.comments[i]).collect(),
            })
            .collect()
    }

    pub(super) fn thread_by_root<'a>(
        &self,
        review: &'a ReviewView,
        root_id: &str,
        cx: &App,
    ) -> Option<Thread<'a>> {
        let cached = self.cached_threads(review, cx);
        let &ix = cached.by_root.get(root_id)?;
        let (root, replies) = &cached.threads[ix];
        Some(Thread {
            root: &review.comments[*root],
            replies: replies.iter().map(|&i| &review.comments[i]).collect(),
        })
    }

    fn cached_layout(
        &self,
        review: &ReviewView,
        cx: &App,
    ) -> (Rc<Vec<CachedGroup>>, Option<GroupBy>, Rc<Vec<usize>>) {
        let by = self.group_by(cx);
        let plan = self.plan_read(cx);
        let worktree = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.workstream(&self.ws, cx))
            .map(|w| w.item.worktree_path.clone())
            .unwrap_or_default();
        let stamp = (
            self.review_stamp(review, cx),
            by,
            plan.as_ref().and_then(|p| p.stamp.clone()),
            self.log_stamp(cx),
            worktree,
        );
        if let Some(cached) = &self.memo.borrow().layout
            && cached.stamp == stamp
        {
            return (cached.groups.clone(), cached.toggle, cached.ordered.clone());
        }
        let files = review.files.files.as_slice();
        let attribution = self.attribution(plan.as_ref(), cx);
        let built = match by == GroupBy::Task && attribution.tracked {
            true => model::task_groups(files, &attribution, phases(plan.as_ref())),
            false => model::folder_groups(files),
        };
        let by_ptr: HashMap<*const ReviewFile, usize> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (std::ptr::from_ref(f), i))
            .collect();
        let groups: Vec<CachedGroup> = built
            .into_iter()
            .map(|g| CachedGroup {
                key: g.key,
                kind: g.kind,
                title: g.title,
                detail: g.detail,
                files: g
                    .files
                    .into_iter()
                    .map(|f| by_ptr[&std::ptr::from_ref(f)])
                    .collect(),
            })
            .collect();
        let ordered: Vec<usize> = groups
            .iter()
            .flat_map(|g| g.files.iter().copied())
            .collect();
        let toggle = attribution.tracked.then_some(by);
        let groups = Rc::new(groups);
        let ordered = Rc::new(ordered);
        let mut memo = self.memo.borrow_mut();
        memo.layout = Some(CachedLayout {
            stamp,
            groups: groups.clone(),
            toggle,
            ordered: ordered.clone(),
        });
        (groups, toggle, ordered)
    }

    /// The tree's groups and its toggle, from one attribution; a `None` toggle is hidden, as
    /// untracked work has no tasks to group by.
    fn layout<'a>(&self, cx: &'a App) -> (Vec<Group<'a>>, Option<GroupBy>) {
        let Some(review) = self.data(cx) else {
            return (Vec::new(), None);
        };
        let files = review.files.files.as_slice();
        let (cached, toggle, _) = self.cached_layout(review, cx);
        let groups = cached
            .iter()
            .map(|g| Group {
                key: g.key.clone(),
                kind: g.kind,
                title: g.title.clone(),
                detail: g.detail.clone(),
                files: g.files.iter().map(|&i| &files[i]).collect(),
            })
            .collect();
        (groups, toggle)
    }

    /// `byTask`'s groups when chosen and tracked, else folders; their files are the walk order.
    fn groups<'a>(&self, cx: &'a App) -> Vec<Group<'a>> {
        self.layout(cx).0
    }

    fn show(&mut self, showing: Showing, cx: &mut Context<Self>) {
        self.showing = showing;
        cx.notify();
    }

    /// A Plan tab chip: its file, in Files.
    fn select_from_plan(&mut self, path: &str, cx: &mut Context<Self>) {
        self.showing = Showing::Files;
        self.select(path, cx);
    }

    /// `knownPr`'s number while that PR is open or merged.
    fn shipped(&self, cx: &App) -> Option<u32> {
        match self.pr.read(cx).last()? {
            PrLookup::Found { pr } | PrLookup::Failed { last: Some(pr), .. } => {
                matches!(pr.state, PrState::Open | PrState::Merged).then_some(pr.number)
            }
            _ => None,
        }
    }

    fn agent_label(&self, cx: &App) -> &'static str {
        self.implement(cx)
            .map_or("the agent", |s| harness_label(Some(s.harness)))
    }

    fn agent_working(&self, cx: &App) -> bool {
        self.implement(cx)
            .is_some_and(|s| s.working && !is_terminal(s.state))
    }

    /// The tree's walk order.
    fn ordered<'a>(&self, cx: &'a App) -> Vec<&'a ReviewFile> {
        let Some(review) = self.data(cx) else {
            return Vec::new();
        };
        let files = review.files.files.as_slice();
        let (_, _, ordered) = self.cached_layout(review, cx);
        ordered.iter().map(|&i| &files[i]).collect()
    }

    /// The selected file, falling back to the first.
    fn current<'a>(&self, cx: &'a App) -> Option<(usize, &'a ReviewFile)> {
        let ordered = self.ordered(cx);
        let ix = self
            .selected
            .as_deref()
            .and_then(|p| ordered.iter().position(|f| f.path == p))
            .unwrap_or(0);
        ordered.get(ix).map(|f| (ix, *f))
    }

    fn viewed<'a>(&self, cx: &'a App) -> HashSet<&'a str> {
        self.data(cx)
            .map(|r| r.viewed.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Keeps the pane on the current file and its sides on the file's content.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some((_, file)) = self.current(cx) else {
            self.pane = None;
            self.place(cx);
            return;
        };
        let (path, oid, binary) = (file.path.clone(), file.content_oid.clone(), file.binary);
        // Task groups reorder as the plan and transcript load, so the shown file is pinned.
        self.selected = Some(path.clone());
        if self.pane.as_ref().is_none_or(|p| p.path != path) {
            self.drop_new_thread_composers(cx);
            self.pane = None;
            self.keys.leave_file();
        }
        let coasting = self.keys.coasting();
        let pane = self.pane.get_or_insert_with(|| Pane {
            path: path.clone(),
            oid: String::new(),
            sides: None,
            diff: None,
            slots: BTreeMap::new(),
            blocked: None,
        });
        // Binary files are known from the list; their sides aren't read at all.
        if !binary && pane.oid != oid && !coasting {
            pane.oid = oid.clone();
            self.read_sides(path, oid, cx);
        }
        self.place(cx);
    }

    fn read_sides(&mut self, path: String, oid: String, cx: &mut Context<Self>) {
        let (ws, asked) = (self.ws.clone(), path.clone());
        self.call(
            move |c| async move { c.review_file_sides(ws, asked).await },
            move |this, result, cx| {
                let Some(pane) = this
                    .pane
                    .as_mut()
                    .filter(|p| p.path == path && p.oid == oid)
                else {
                    return;
                };
                let result = result.map(Arc::new);
                let latest = pane.sides.as_ref().and_then(|s| s.as_ref().ok());
                // Its diff is shown, or still building.
                if latest
                    .zip(result.as_ref().ok())
                    .is_some_and(|(old, new)| same_sides(new, old))
                {
                    return;
                }
                match result.as_ref().ok().filter(|s| !s.binary && !s.too_large) {
                    Some(sides) => {
                        let asked = sides.clone();
                        let diff_path = pane.path.clone();
                        let built = cx.background_executor().spawn(async move {
                            hyprlayer_ui::diff::prepare(
                                &asked.original,
                                &asked.modified,
                                Some(&diff_path),
                            )
                        });
                        let sides = sides.clone();
                        cx.spawn(async move |this, cx| {
                            let built = built.await;
                            let _ = this.update(cx, |this, cx| this.adopt(&sides, built, cx));
                        })
                        .detach();
                    }
                    // A failed read is retried by the next refresh; the diff it had stays.
                    None if result.is_err() => pane.oid.clear(),
                    None => pane.diff = None,
                }
                pane.sides = Some(result);
                this.place(cx);
            },
            cx,
        );
    }

    /// Shows a diff built off the UI thread, if its sides are still the latest read.
    fn adopt(
        &mut self,
        sides: &Arc<ReviewFileSides>,
        built: hyprlayer_ui::diff::PreparedDiff,
        cx: &mut Context<Self>,
    ) {
        // A tab opened inside the shell's render can't read its choice until now.
        if let Some(nav) = self.services.nav.upgrade() {
            self.mode = nav.read(cx).state.diff_mode;
        }
        let mode = self.mode.into();
        let tab = cx.weak_entity();
        let Some(pane) = self.pane.as_mut().filter(|p| {
            p.sides
                .as_ref()
                .is_some_and(|s| s.as_ref().is_ok_and(|s| Arc::ptr_eq(s, sides)))
        }) else {
            return;
        };
        match &pane.diff {
            Some(diff) => diff.update(cx, |d, cx| d.set_prepared(built, cx)),
            None => {
                let diff = cx.new(|cx| DiffView::from_prepared(built, mode, Ground::Surface, cx));
                let on_add: hyprlayer_ui::diff::OnAdd = Rc::new(move |side, line, window, cx| {
                    let _ = tab.update(cx, |t, cx| t.compose_line(side, line, window, cx));
                });
                let tab = cx.weak_entity();
                let on_pick: hyprlayer_ui::diff::OnPick = Rc::new(move |window, cx| {
                    let _ = tab.update(cx, |t, cx| t.point_at_line(window, cx));
                });
                diff.update(cx, |d, cx| {
                    d.set_on_add(Some(on_add), cx);
                    d.set_on_pick(on_pick);
                });
                pane.diff = Some(diff);
            }
        }
        self.scroll_to_line(cx);
        self.follow_lines(cx);
        self.place(cx);
    }

    fn no_diff(&self, cx: &App) -> bool {
        self.pane.as_ref().is_some_and(|pane| {
            pane.sides
                .as_ref()
                .is_some_and(|s| s.as_ref().map_or(true, |s| s.binary || s.too_large))
                || self.data(cx).is_some_and(|r| {
                    (r.files.files.iter()).any(|f| f.path == pane.path && f.binary)
                })
        })
    }

    fn one_sided(&self) -> bool {
        self.pane
            .as_ref()
            .and_then(|p| p.sides.as_ref()?.as_ref().ok())
            .is_some_and(|s| !s.original_exists || !s.modified_exists)
    }

    fn placement(&self, lines: Option<[u32; 2]>, cx: &App) -> Placement {
        let (Some(review), Some(pane)) = (self.data(cx), &self.pane) else {
            return Placement::default();
        };
        let threads: Vec<_> = self
            .threads(review, cx)
            .into_iter()
            .filter(|t| t.root.path == pane.path)
            .collect();
        let notes: Vec<_> = review
            .notes
            .iter()
            .filter(|n| n.path == pane.path)
            .collect();
        let composers = self
            .composers
            .keys()
            .filter_map(|c| match c {
                Compose::Line { path, side, line } if *path == pane.path => {
                    Some((*side, *line, c.clone()))
                }
                _ => None,
            })
            .collect();
        model::place(&threads, &notes, lines, composers)
    }

    /// Recomputes where every note, thread and line composer goes, and hands the diff its blocks.
    fn place(&mut self, cx: &mut Context<Self>) {
        if self.drop_posted(cx) {
            self.save_drafts_now(cx);
        } else {
            self.save_drafts(cx);
        }
        let no_diff = self.no_diff(cx);
        let lines = self.shown_diff(cx).map(|d| {
            let diff = d.read(cx).diff();
            [
                diff.line_count(Side::Original),
                diff.line_count(Side::Modified),
            ]
        });
        self.placed = match lines.is_none() && !no_diff {
            true => Placement {
                above: self.opened_early(cx),
                ..Placement::default()
            },
            false => self.placement(lines, cx),
        };
        let pending = self.pending(cx);
        self.placed
            .above
            .extend(pending.clone().map(Item::Composer));
        let gone: Vec<Item> = (self.composers.keys())
            .filter(|c| self.gone(c, cx).is_some())
            .map(|c| Item::Composer(c.clone()))
            .collect();
        self.placed.above.extend(gone);
        let tab = cx.weak_entity();
        if let Some(pane) = self.pane.as_mut() {
            let wanted: Vec<(Side, u32)> = self.placed.slots.keys().copied().collect();
            let before: Vec<(Side, u32)> = pane.slots.keys().copied().collect();
            let fresh = pane.diff.as_ref().map(|d| d.entity_id()) != pane.blocked;
            if wanted != before || fresh {
                pane.slots.retain(|k, _| wanted.contains(k));
                for key in &wanted {
                    pane.slots.entry(*key).or_insert_with(|| {
                        let tab = tab.clone();
                        cx.new(|_| Slot::new(tab, key.0, key.1))
                    });
                }
                if let Some(diff) = &pane.diff {
                    let blocks = pane
                        .slots
                        .iter()
                        .map(|((side, line), slot)| (*side, *line, AnyView::from(slot.clone())))
                        .collect();
                    diff.update(cx, |d, cx| d.set_blocks(blocks, cx));
                }
                pane.blocked = pane.diff.as_ref().map(|d| d.entity_id());
            }
            for slot in pane.slots.values() {
                slot.update(cx, |_, cx| cx.notify());
            }
        }
        self.settle(cx);
        self.release_gone(cx);
        if let Some(pending) = pending {
            self.resolve_pending(pending, cx);
        }
        cx.notify();
    }

    fn path_of(&self, compose: &Compose, cx: &App) -> Option<String> {
        let review = self.data(cx)?;
        let path = match compose {
            Compose::Line { path, .. } | Compose::Pending(path) => path,
            Compose::Reply(id) | Compose::Edit(id) => {
                &review.comments.iter().find(|c| c.id == *id)?.path
            }
            Compose::Note(id) => &review.notes.iter().find(|n| n.id == *id)?.path,
        };
        (review.files.files.iter())
            .any(|f| f.path == *path)
            .then(|| path.clone())
    }

    fn gone(&self, compose: &Compose, cx: &App) -> Option<String> {
        let review = self.data(cx)?;
        if self.path_of(compose, cx).is_some() {
            return None;
        }
        let (path, what) = match compose {
            Compose::Line { path, .. } | Compose::Pending(path) => (Some(path), "The file"),
            Compose::Reply(id) | Compose::Edit(id) => (
                (review.comments.iter().find(|c| c.id == *id)).map(|c| &c.path),
                "The comment",
            ),
            Compose::Note(id) => (
                (review.notes.iter().find(|n| n.id == *id)).map(|n| &n.path),
                "The note",
            ),
        };
        Some(path.map_or(what, String::as_str).to_string())
    }

    fn release_gone(&mut self, cx: &mut Context<Self>) {
        if self.data(cx).is_none() {
            return;
        }
        let gone: Vec<Compose> = (self.composers.iter())
            .filter(|(compose, c)| {
                c.sent_as.is_some() && !c.sending && self.path_of(compose, cx).is_none()
            })
            .map(|(compose, _)| compose.clone())
            .collect();
        for compose in &gone {
            if let Some(c) = self.composers.get_mut(compose) {
                c.sent_as = None;
                c.queued = false;
            }
        }
        if !gone.is_empty() {
            self.note(
                "A comment you sent wasn't posted: its file or thread left the review".into(),
                cx,
            );
        }
    }

    fn unposted(&self, cx: &App) -> usize {
        (self.composers.values()).filter(|c| c.unposted(cx)).count()
    }

    pub(super) fn open_composers(&self, cx: &App) -> usize {
        (self.composers.values())
            .filter(|c| !c.unposted(cx))
            .count()
    }

    fn waiting(&self, cx: &App) -> Option<String> {
        let shown = self.pane.as_ref().map(|p| &p.path);
        self.composers
            .iter()
            .filter(|(_, c)| c.unposted(cx))
            .map(|(compose, c)| {
                let path = self.path_of(compose, cx);
                let moving = c.sending || (c.queued && path.as_ref() == shown);
                let on = path.map_or_else(String::new, |p| format!(" on {}", model::basename(&p)));
                (moving, on)
            })
            .min()
            .map(|(moving, on)| match moving {
                true => format!("Your comment{on} is still being posted"),
                false => {
                    format!("Your comment{on} isn't posted. Go back to it to send or discard it.")
                }
            })
    }

    fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        if let Some(diff) = self.pane.as_ref().and_then(|p| p.diff.clone()) {
            diff.update(cx, |d, cx| d.set_mode(mode.into(), cx));
        }
        cx.notify();
    }

    /// `useDiffMode`'s setter: the choice is the shell's, shared by every diff.
    fn choose_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.set_mode(mode, cx);
        let _ = self.services.nav.update(cx, |n, cx| {
            n.state.diff_mode = mode;
            n.save();
            cx.notify();
        });
    }

    fn select(&mut self, path: &str, cx: &mut Context<Self>) {
        self.go(path, cx);
    }

    fn set_viewed(&mut self, path: &str, viewed: bool, cx: &mut Context<Self>) {
        let Some(file) = self
            .data(cx)
            .and_then(|r| r.files.files.iter().find(|f| f.path == path))
        else {
            return;
        };
        let req = SetReviewFileViewedRequest {
            workstream_id: self.ws.clone(),
            path: file.path.clone(),
            content_oid: file.content_oid.clone(),
            viewed,
        };
        self.call(
            move |c| async move { c.set_review_file_viewed(req).await },
            |this, result, cx| {
                if let Err(e) = result {
                    this.fail(&e, cx);
                }
                this.reread(cx);
            },
            cx,
        );
    }

    fn mark_all_viewed(&mut self, cx: &mut Context<Self>) -> Did {
        if self.marking_all {
            return Did::Nothing;
        }
        let viewed = self.viewed(cx);
        let reqs: Vec<SetReviewFileViewedRequest> = self
            .ordered(cx)
            .into_iter()
            .filter(|f| !viewed.contains(f.path.as_str()))
            .map(|f| SetReviewFileViewedRequest {
                workstream_id: self.ws.clone(),
                path: f.path.clone(),
                content_oid: f.content_oid.clone(),
                viewed: true,
            })
            .collect();
        if reqs.is_empty() {
            return Did::Nothing;
        }
        self.marking_all = true;
        cx.notify();
        self.call(
            move |c| async move {
                let limit = Arc::new(tokio::sync::Semaphore::new(8));
                let mut tasks = tokio::task::JoinSet::new();
                for req in reqs {
                    let (c, limit) = (c.clone(), limit.clone());
                    tasks.spawn(async move {
                        let _permit = limit.acquire().await;
                        c.set_review_file_viewed(req).await
                    });
                }
                while let Some(res) = tasks.join_next().await {
                    match res {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => return Err(e),
                        Err(e) => return Err(WireError::internal(e.to_string())),
                    }
                }
                Ok(())
            },
            |this, result, cx| {
                this.marking_all = false;
                if let Err(e) = result {
                    this.fail(&e, cx);
                }
                this.reread(cx);
            },
            cx,
        );
        Did::Acted
    }

    /// "Mark viewed, next": marks the shown file, then moves to the next unviewed one.
    fn viewed_next(&mut self, cx: &mut Context<Self>) -> Did {
        let Some((_, file)) = self.current(cx).filter(|_| self.showing == Showing::Files) else {
            return Did::Nothing;
        };
        let path = file.path.clone();
        let next = self.next_file(cx).map(|f| f.path.clone());
        if !self.viewed(cx).contains(path.as_str()) {
            self.set_viewed(&path, true, cx);
        }
        if let Some(next) = next {
            self.select(&next, cx);
        }
        Did::Acted
    }

    // Composers

    fn open_composer(
        &mut self,
        compose: Compose,
        anchor: String,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composers.contains_key(&compose) {
            return self.focus_draft(&compose, window, cx);
        }
        let composer = self.composer(anchor, text.to_string(), text.to_string(), window, cx);
        composer.input.update(cx, |s, cx| s.focus(window, cx));
        self.composers.insert(compose.clone(), composer);
        self.place(cx);
        self.point_at_draft(&compose, cx);
    }

    fn composer(
        &self,
        anchor: String,
        initial: String,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Composer {
        let label = self.agent_label(cx);
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 12)
                .placeholder(format!("Leave a comment for {label}…"))
                .default_value(text)
        });
        let events = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.keys.follow_typing();
                this.save_drafts(cx);
                cx.notify();
            }
        });
        input.update(cx, |s, cx| {
            let end = s.value().len();
            s.set_selected_range(end..end, cx);
        });
        Composer {
            input,
            anchor,
            initial,
            sent_as: None,
            sending: false,
            queued: false,
            maybe_posted: None,
            outdated: false,
            error: None,
            _events: events,
        }
    }

    fn restore_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = cx.try_global::<Review>().map(|r| r.drafts.clone()) else {
            return;
        };
        let saved = store.read(cx).get(&self.ws);
        for draft in saved.composers {
            let composer = Composer {
                maybe_posted: draft.sent_as,
                ..self.composer(draft.anchor, draft.initial, draft.text, window, cx)
            };
            self.composers.insert(draft.compose, composer);
        }
        if !saved.summary.trim().is_empty() {
            self.kept = Some(self.make_submit(ReviewVerdict::Comment, saved.summary, window, cx));
        }
    }

    fn saved_drafts(&self, cx: &App) -> SavedReview {
        let composers = (self.composers.iter())
            .filter(|(_, c)| !c.untouched(cx))
            .map(|(compose, c)| Draft {
                compose: compose.clone(),
                text: c.input.read(cx).value().to_string(),
                anchor: c.anchor.clone(),
                initial: c.initial.clone(),
                sent_as: c.sent_as.clone().or_else(|| c.maybe_posted.clone()),
            })
            .collect();
        let summary = self
            .submit
            .as_ref()
            .or(self.kept.as_ref())
            .map(|s| s.summary(cx))
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_default();
        SavedReview { composers, summary }
    }

    fn save_drafts(&self, cx: &mut Context<Self>) {
        let Some(store) = cx.try_global::<Review>().map(|r| r.drafts.clone()) else {
            return;
        };
        let saved = self.saved_drafts(cx);
        store.update(cx, |s, _| s.set(&self.ws, saved));
    }

    fn save_drafts_now(&self, cx: &mut Context<Self>) {
        let Some(store) = cx.try_global::<Review>().map(|r| r.drafts.clone()) else {
            return;
        };
        let saved = self.saved_drafts(cx);
        store.update(cx, |s, _| s.set_now(&self.ws, saved));
    }

    fn drop_posted(&mut self, cx: &App) -> bool {
        let Some(review) = self.data(cx) else {
            return false;
        };
        let before = self.composers.len();
        self.composers.retain(|_, c| {
            (c.maybe_posted.take()).is_none_or(|at| {
                !model::posted(review, &at, &c.anchor, c.input.read(cx).value().trim())
            })
        });
        self.composers.len() != before
    }

    fn follow_lines(&mut self, cx: &App) {
        let Some((path, diff)) =
            (self.pane.as_ref()).and_then(|p| Some((p.path.clone(), p.diff.clone()?)))
        else {
            return;
        };
        let ours = |c: &Compose| matches!(c, Compose::Line { path: p, .. } if *p == path);
        let (here, rest): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.composers)
            .into_iter()
            .partition(|(compose, c)| ours(compose) && !c.sending);
        self.composers = rest;
        if here.is_empty() {
            return;
        }
        let diff = diff.read(cx).diff();
        let lines = [Side::Original, Side::Modified].map(|side| {
            (1..=diff.line_count(side))
                .filter_map(|n| diff.text(side, n))
                .collect::<Vec<_>>()
        });
        let mut moved = Vec::new();
        let mut lost = Vec::new();
        for (from, mut composer) in here {
            let Compose::Line { path, side, line } = &from else {
                continue;
            };
            let to = reanchor(&lines[*side as usize], *line, &composer.anchor)
                .map(|line| Compose::Line {
                    path: path.clone(),
                    side: *side,
                    line,
                })
                .filter(|to| !self.composers.contains_key(to));
            match to {
                Some(to) => {
                    composer.outdated = false;
                    self.composers.insert(to.clone(), composer);
                    moved.push((from, to));
                }
                None => lost.push((from, composer)),
            }
        }
        for (from, mut composer) in lost {
            let mut to = from.clone();
            while self.composers.contains_key(&to)
                && let Compose::Line { line, .. } = &mut to
            {
                *line += 1;
            }
            composer.outdated = true;
            self.composers.insert(to.clone(), composer);
            moved.push((from, to));
        }
        self.keys.follow_moved(&moved);
    }

    fn line_text(&self, side: Side, line: u32, cx: &App) -> String {
        (self.pane.as_ref().and_then(|p| p.diff.as_ref()))
            .and_then(|d| d.read(cx).diff().text(side, line).map(str::to_string))
            .unwrap_or_default()
    }

    /// The gutter's "+".
    fn compose_line(&mut self, side: Side, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = &self.pane else {
            return;
        };
        let anchor = self.line_text(side, line, cx);
        let compose = Compose::Line {
            path: pane.path.clone(),
            side,
            line,
        };
        if !self.composers.contains_key(&compose) {
            self.drop_new_thread_composers(cx);
        }
        self.open_composer(compose, anchor, "", window, cx);
    }

    fn compose_note_reply(&mut self, note: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.shown.insert(note.to_string());
        if !self
            .composers
            .contains_key(&Compose::Note(note.to_string()))
        {
            self.drop_new_thread_composers(cx);
        }
        self.open_composer(
            Compose::Note(note.to_string()),
            String::new(),
            "",
            window,
            cx,
        );
    }

    fn compose_reply(&mut self, root: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_composer(
            Compose::Reply(root.to_string()),
            String::new(),
            "",
            window,
            cx,
        );
    }

    fn compose_edit(&mut self, comment: &str, window: &mut Window, cx: &mut Context<Self>) {
        let body = self
            .data(cx)
            .and_then(|r| r.comments.iter().find(|c| c.id == comment))
            .map(|c| c.body.clone())
            .unwrap_or_default();
        self.open_composer(
            Compose::Edit(comment.to_string()),
            String::new(),
            &body,
            window,
            cx,
        );
    }

    fn drop_new_thread_composers(&mut self, cx: &App) {
        let idle: Vec<Compose> = self
            .composers
            .iter()
            .filter(|(c, s)| {
                matches!(
                    c,
                    Compose::Line { .. } | Compose::Pending(_) | Compose::Note(_)
                ) && !s.sending
                    && s.untouched(cx)
            })
            .map(|(c, _)| c.clone())
            .collect();
        idle.iter().for_each(|c| drop(self.composers.remove(c)));
    }

    fn close_composer(&mut self, compose: &Compose, cx: &mut Context<Self>) {
        if self.composers.get(compose).is_some_and(|c| c.sending) {
            return;
        }
        self.composers.remove(compose);
        self.save_drafts_now(cx);
        self.place(cx);
    }

    fn leave_composer(&mut self, compose: &Compose, window: &mut Window, cx: &mut Context<Self>) {
        hyprlayer_ui::keys::spend(cx);
        self.keys.focus.focus(window, cx);
        if self.composers.get(compose).is_some_and(|c| c.untouched(cx)) {
            self.close_composer(compose, cx);
        }
        cx.notify();
    }

    fn discard(&mut self, compose: &Compose, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.composers.get(compose).filter(|c| !c.sending) else {
            return;
        };
        if c.untouched(cx) {
            return self.close_composer(compose, cx);
        }
        slots::confirm_discard(cx.weak_entity(), c.input.entity_id(), window, cx);
    }

    fn compose_of(&self, draft: EntityId) -> Option<Compose> {
        (self.composers.iter())
            .find(|(_, c)| c.input.entity_id() == draft)
            .map(|(compose, _)| compose.clone())
    }

    /// Sends a composer's text; it closes, and its text clears, only once the send lands.
    fn send_composer(&mut self, compose: &Compose, cx: &mut Context<Self>) {
        let Some(composer) = self.composers.get_mut(compose) else {
            return;
        };
        let body = composer.input.read(cx).value().trim().to_string();
        if body.is_empty() || composer.sending {
            return;
        }
        composer.sent_as = Some(compose.clone());
        self.save_drafts_now(cx);
        if let Compose::Pending(_) = compose {
            return self.queue_pending(compose, cx);
        }
        let Some(composer) = self.composers.get(compose) else {
            return;
        };
        let anchor_text = composer.anchor.clone();
        let ws = self.ws.clone();
        let request = match compose {
            Compose::Line { path, side, line } => Some(AddReviewCommentRequest {
                workstream_id: ws.clone(),
                path: path.clone(),
                side: model::review_side(*side),
                line: *line,
                anchor_text,
                body: body.clone(),
                parent_id: None,
                reply_to_note_id: None,
            }),
            Compose::Reply(root) => self
                .data(cx)
                .and_then(|r| r.comments.iter().find(|c| c.id == *root))
                .map(|root| AddReviewCommentRequest {
                    workstream_id: ws.clone(),
                    path: root.path.clone(),
                    side: root.side,
                    line: root.line,
                    anchor_text: root.anchor_text.clone(),
                    body: body.clone(),
                    parent_id: Some(root.id.clone()),
                    reply_to_note_id: None,
                }),
            Compose::Note(id) => self
                .data(cx)
                .and_then(|r| r.notes.iter().find(|n| n.id == *id))
                .map(|note| AddReviewCommentRequest {
                    workstream_id: ws.clone(),
                    path: note.path.clone(),
                    side: ReviewSide::Modified,
                    line: note.current_line.unwrap_or(note.line),
                    anchor_text: String::new(),
                    body: body.clone(),
                    parent_id: None,
                    reply_to_note_id: Some(note.id.clone()),
                }),
            Compose::Edit(_) | Compose::Pending(_) => None,
        };
        if let Some(c) = self.composers.get_mut(compose) {
            c.sending = true;
            c.error = None;
        }
        cx.notify();
        let key = compose.clone();
        let done = move |this: &mut Self, result: Result<(), UiError>, cx: &mut Context<Self>| {
            match result {
                Ok(()) => {
                    this.composers.remove(&key);
                    this.save_drafts_now(cx);
                    this.reread(cx);
                    this.place(cx);
                }
                Err(e) => {
                    if let Some(c) = this.composers.get_mut(&key) {
                        c.sending = false;
                        c.error = Some(e);
                    }
                    this.place(cx);
                }
            }
        };
        match (compose, request) {
            (Compose::Edit(id), _) => {
                let id = id.clone();
                self.call(
                    move |c| async move { c.edit_review_comment(ws, id, body).await },
                    done,
                    cx,
                );
            }
            (_, Some(req)) => self.call(
                move |c| async move { c.add_review_comment(req).await.map(|_| ()) },
                done,
                cx,
            ),
            (_, None) => done(
                self,
                Err(UiError {
                    code: "review_comment_not_found".into(),
                    message: "That comment is gone.".into(),
                    remedy: None,
                }),
                cx,
            ),
        }
    }

    // Threads

    fn resolve(&mut self, root: &str, resolved: bool, cx: &mut Context<Self>) {
        if !self.busy.insert(root.to_string()) {
            return;
        }
        cx.notify();
        let (ws, id) = (self.ws.clone(), root.to_string());
        self.call(
            move |c| async move { c.resolve_review_comment(ws, id, resolved).await },
            {
                let root = root.to_string();
                move |this, result, cx| {
                    this.busy.remove(&root);
                    match result {
                        Ok(()) if resolved => {
                            this.shown.remove(&root);
                        }
                        Ok(()) => {}
                        Err(e) => this.fail(&e, cx),
                    }
                    this.reread(cx);
                }
            },
            cx,
        );
    }

    fn resolve_note(&mut self, note: &str, resolved: bool, cx: &mut Context<Self>) {
        if !self.busy.insert(note.to_string()) {
            return;
        }
        cx.notify();
        let (ws, id) = (self.ws.clone(), note.to_string());
        self.call(
            move |c| async move { c.resolve_review_note(ws, id, resolved).await },
            {
                let note = note.to_string();
                move |this, result, cx| {
                    this.busy.remove(&note);
                    match result {
                        Ok(()) if resolved => {
                            this.shown.remove(&note);
                        }
                        Ok(()) => {}
                        Err(e) => this.fail(&e, cx),
                    }
                    this.reread(cx);
                }
            },
            cx,
        );
    }

    fn delete(&mut self, comment: &str, cx: &mut Context<Self>) {
        if !self.busy.insert(comment.to_string()) {
            return;
        }
        cx.notify();
        let (ws, id) = (self.ws.clone(), comment.to_string());
        self.call(
            move |c| async move { c.delete_review_comment(ws, id).await },
            {
                let comment = comment.to_string();
                move |this, result, cx| {
                    this.busy.remove(&comment);
                    if let Err(e) = result {
                        this.fail(&e, cx);
                    }
                    this.composers.remove(&Compose::Edit(comment));
                    this.save_drafts_now(cx);
                    this.reread(cx);
                }
            },
            cx,
        );
    }

    fn toggle_shown(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.shown.remove(id) {
            self.shown.insert(id.to_string());
        } else {
            let idle: Vec<Compose> = self
                .thread_drafts(id, cx)
                .into_iter()
                .filter(|c| self.composers[c].untouched(cx) && !self.composers[c].sending)
                .collect();
            idle.iter().for_each(|c| drop(self.composers.remove(c)));
        }
        self.place(cx);
    }

    pub fn dump(&self, cx: &App) -> Value {
        let Some(review) = self.data(cx) else {
            let query = self.review.read(cx);
            return json!({
                "workstream": self.ws,
                "loaded": false,
                "error": query.error().map(|e| e.code.clone()),
            });
        };
        let viewed = self.viewed(cx);
        let threads = self.threads(review, cx);
        let counts = model::open_counts(&threads, &review.notes);
        let current = self.current(cx);
        let files: Vec<Value> = self
            .ordered(cx)
            .iter()
            .map(|f| {
                json!({
                    "path": f.path,
                    "viewed": viewed.contains(f.path.as_str()),
                    "open": counts.get(&f.path).copied().unwrap_or(0),
                })
            })
            .collect();
        let item = |i: &Item| match i {
            Item::Note {
                id,
                replies,
                outdated,
            } => {
                json!({ "note": id, "replies": replies, "outdated": outdated })
            }
            Item::Thread {
                root,
                outdated,
                context,
            } => json!({
                "thread": root,
                "outdated": outdated,
                "context": context,
                "folded": self.folds(root, *outdated, cx),
            }),
            Item::Composer(c) => json!({ "composer": c.key() }),
        };
        let pane = self.pane.as_ref().map(|p| {
            json!({
                "path": p.path,
                "diff": p.diff.as_ref().map(|d| d.read(cx).dump()),
                "sides": match &p.sides {
                    None => json!("loading"),
                    Some(Ok(s)) if s.binary => json!("binary"),
                    Some(Ok(s)) if s.too_large => json!("tooLarge"),
                    Some(Ok(_)) => json!("shown"),
                    Some(Err(e)) => json!({ "error": e.code }),
                },
                "above": self.placed.above.iter().map(item).collect::<Vec<_>>(),
                "slots": self.placed.slots.iter().map(|((side, line), items)| json!({
                    "side": model::side_tag(*side),
                    "line": line,
                    "items": items.iter().map(item).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        });
        let composers: Vec<Value> = self
            .composers
            .iter()
            .map(|(c, s)| {
                json!({
                    "key": c.key(),
                    "text": s.input.read(cx).value().to_string(),
                    "sending": s.sending || s.queued,
                    "outdated": s.outdated,
                    "gone": self.gone(c, cx),
                    "error": s.error.as_ref().map(|e| e.code.clone()),
                })
            })
            .collect();
        let plan = self.plan_read(cx);
        json!({
            "workstream": self.ws,
            "loaded": true,
            "tab": match self.showing { Showing::Files => "files", Showing::Plan => "plan" },
            "planTab": plan.as_ref().map(Self::plan_label),
            "plan": plan.as_ref().and_then(|p| self.coverage(p, cx)).map(|c| coverage::dump(&c)),
            "status": self.chip(cx),
            "unsent": model::unsent(review),
            "baseResolved": review.files.base_resolved,
            "files": files,
            "groupBy": match self.group_by(cx) { GroupBy::Task => "task", GroupBy::Folder => "folder" },
            "groups": self.groups(cx).iter().map(|g| json!({
                "key": g.key,
                "title": g.title,
                "detail": g.detail,
                "files": g.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "selected": current.map(|(_, f)| f.path.clone()),
            "mode": match self.mode { DiffMode::Unified => "unified", DiffMode::Split => "split" },
            "pane": pane,
            "composers": composers,
            "submit": self.submit.as_ref().map(|s| s.dump(self, cx)),
            "delivering": deliver::delivering(&self.ws, cx),
            "agent": self.agent_label(cx),
            "keyboard": self.dump_keys(cx),
        })
    }

    fn folds(&self, root: &str, outdated: bool, cx: &App) -> bool {
        let resolved = self
            .data(cx)
            .and_then(|r| r.comments.iter().find(|c| c.id == root))
            .is_some_and(|c| c.resolved);
        (resolved || outdated)
            && !self.shown.contains(root)
            && self.thread_drafts(root, cx).is_empty()
    }

    fn thread_drafts(&self, root: &str, cx: &App) -> Vec<Compose> {
        let comments = self
            .data(cx)
            .and_then(|r| self.thread_by_root(r, root, cx))
            .map(|t| std::iter::once(t.root).chain(t.replies).collect::<Vec<_>>())
            .unwrap_or_default();
        comments
            .into_iter()
            .map(|c| Compose::Edit(c.id.clone()))
            .chain([
                Compose::Reply(root.to_string()),
                Compose::Note(root.to_string()),
            ])
            .filter(|c| self.composers.contains_key(c))
            .collect()
    }

    fn note_folds(&self, note: &str, outdated: bool, cx: &App) -> bool {
        let resolved = self
            .data(cx)
            .is_some_and(|r| r.notes.iter().any(|n| n.id == note && n.resolved));
        (resolved || outdated)
            && !self.shown.contains(note)
            && !self
                .composers
                .contains_key(&Compose::Note(note.to_string()))
    }

    fn chip(&self, cx: &App) -> Option<String> {
        let review = self.data(cx)?;
        let label = self.agent_label(cx);
        model::chip(review, self.shipped(cx), self.agent_working(cx)).map(|chip| match chip {
            model::Chip::Undelivered => "Not delivered · Resend".to_string(),
            model::Chip::Shipped(n) => format!("Shipped · PR #{n}"),
            model::Chip::ChangesRequested { fixing: true } => {
                format!("Changes requested · {label} is fixing")
            }
            model::Chip::ChangesRequested { fixing: false } => "Changes requested".to_string(),
            model::Chip::Approved => "Approved".to_string(),
        })
    }
}
