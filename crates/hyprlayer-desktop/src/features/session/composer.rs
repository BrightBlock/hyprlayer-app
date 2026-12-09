//! The composer, `SessionChat.tsx`'s send box: Enter sends or queues behind a turn, cmd/ctrl-Enter
//! steers, Esc interrupts, Stop hands queued messages back; `/` and `@` menus, attachments, a
//! draft per session, and the sync guard.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, Anchor, App, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable as _, FontWeight, Hsla, Image, ImageFormat,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, PathPromptOptions,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task as GpuiTask, WeakEntity, Window,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use gpui_component::{Disableable as _, Sizable as _};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::session::transcript::{is_terminal, Attachment, AttachmentKind};
use hyprlayer_core::docs::vocab::DocType;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::skills::SlashCommand;
use hyprlayer_models::{GoalSource, Harness, Session, Stage, Workstream, WorktreeMode};
use hyprlayer_proto::WireError;
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};
use hyprlayer_ui::button::primary as primary_button;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, spinner, work_pulse, Key, Size};
use hyprlayer_ui::input::{
    Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, Textarea, TextareaState,
};
use hyprlayer_ui::popover::{self, popover, trigger as menu_tile};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::activity::{self, Activity, Clock};
use super::background::{Task, TaskStatus};
use super::complete::{self, Command, Suggestion, Trigger, TriggerKind};
use super::drafts::{self, Drafts};
use super::drawer::{Drawer, DrawerEvent};
use super::handoff;
use super::history::{self, Nav, Recall, Shown};
use super::model::{SessionModel, SessionNotice};
use super::question::Question;
use super::store;
use super::store::SessionEntry;
use super::sync::{SyncPhase, SyncState};
use super::tools::{base_name, Naming};
use super::transcript::{attachments, harness_label};
use crate::connection::Connection;
use crate::features::goals::{Launch, StartRequest, Target as GoalTarget};
use crate::format;
use crate::io::Io;
use crate::navigation::toast::keep_clear;
use crate::tabs::tree::HANDOFF;

/// Called while the composer is updated, so it is handed the stage rather than reading it.
pub type LaunchFor = std::rc::Rc<dyn Fn(Stage, &App) -> Option<Launch>>;

const FILE_LIMIT: u32 = 20;
const CLIPBOARD_IMAGE: &str = "pasted-image.png";
const IMAGE_EXTENSIONS: [&str; 12] = [
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "heic", "heif", "tiff", "tif", "avif",
];

/// `MODE_STAGES`: what an unstarted tab can launch as.
const MODES: [Stage; 5] = [
    Stage::General,
    Stage::Research,
    Stage::Plan,
    Stage::Implement,
    Stage::Validate,
];

pub(crate) fn mode_icon(stage: Stage) -> Key {
    match stage {
        Stage::Research => Key::Search,
        Stage::Plan => Key::Tasks,
        Stage::Implement => Key::Code,
        Stage::Validate => Key::Validate,
        _ => Key::Chat,
    }
}

/// `MODE_STYLES[stage].badge`: (background, ink).
pub(crate) fn mode_tone(stage: Stage, t: &Tokens) -> (Hsla, Hsla) {
    let tone = match stage {
        Stage::Research => Some(t.stages.research),
        Stage::Plan => Some(t.stages.plan),
        Stage::Implement => Some(t.stages.implement),
        Stage::Validate => Some(t.stages.validate),
        _ => None,
    };
    tone.map_or((t.edge.opacity(0.6), t.ink_dim), |c| (c.opacity(0.1), c))
}

/// `OptionMenuList`: the current option is ink with a check, not a highlight.
fn menu_rows(
    which: Popup,
    stage: Stage,
    cursor: Option<Stage>,
    library: bool,
    weak: &WeakEntity<Composer>,
    cx: &App,
) -> Vec<gpui::AnyElement> {
    let t = tokens(cx);
    let row =
        |id: String, key: Key, label: &'static str, tone: Hsla, current: bool, focused: bool| {
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .h(zpx(30.))
                    .rounded(zpx(3.))
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .px(zpx(10.))
                    .cursor_pointer()
                    .text_color(if current { t.ink } else { t.ink_dim })
                    // `MenuItem`: hover and focus tint the row and keep its ink.
                    .hover(move |s| s.bg(t.panel_2))
                    .when(focused, |el| el.bg(t.panel_2))
                    .child(div().text_color(tone).child(icon(key, Size::Sm)))
                    .child(label)
                    .when(current, |el| {
                        el.child(
                            div()
                                .ml_auto()
                                .text_color(t.ink)
                                .child(icon(Key::Check, Size::Sm)),
                        )
                    }),
            )
        };
    match which {
        Popup::None | Popup::Background => Vec::new(),
        Popup::Mode => MODES
            .iter()
            .map(|&mode| {
                let weak = weak.clone();
                row(
                    format!("composer:mode:{}", mode.as_str()),
                    mode_icon(mode),
                    stage_label(mode),
                    mode_tone(mode, &t).1,
                    mode == stage,
                    cursor == Some(mode),
                )
                .on_click(move |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| this.pick_mode(mode, window, cx));
                })
                .into_any_element()
            })
            .collect(),
        Popup::Attach => {
            // `onBrowseDocs` is null for a folder project.
            let browse = library.then(|| {
                let weak = weak.clone();
                row(
                    "composer:attach:library".into(),
                    Key::Library,
                    "Attach from library",
                    t.ink_dim,
                    false,
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.open = Popup::None;
                        cx.emit(ComposerEvent::Library);
                        cx.notify();
                    });
                })
                .into_any_element()
            });
            let files = [
                (false, Key::Doc, "Add files…"),
                (true, Key::Image, "Add screenshots…"),
            ]
            .into_iter()
            .map(|(images, key, label)| {
                let weak = weak.clone();
                let which = if images { "screenshots" } else { "files" };
                row(
                    format!("composer:attach:{which}"),
                    key,
                    label,
                    t.ink_dim,
                    false,
                    false,
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.pick_files(images, cx));
                })
                .into_any_element()
            });
            browse.into_iter().chain(files).collect()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Popup {
    None,
    Mode,
    Attach,
    Background,
}

pub enum ComposerEvent {
    /// A message went out: the transcript follows the tail again.
    Sent,
    /// `openGoalFromDraft`: the goal sheet, with the draft as its objective.
    Goal(Box<StartRequest>),
    /// An unstarted tab's mode pick, which its tab keeps.
    Mode(Stage),
    /// The first send started this session; the tab opens it directly on its pre-opened stream.
    Started(
        Box<ActiveSession>,
        std::rc::Rc<std::cell::RefCell<Option<super::model::PreOpenedStream>>>,
    ),
    /// `handleClear`: end this session and start over in the same tab.
    Clear,
    /// `onBrowseDocs`: the tab opens "Attach context from library" for this composer.
    Library,
    /// A doc chip's path, to open in its tab.
    OpenDoc(String),
    /// A doc chip's ✕: detach it from this tab, dismissing a suggestion for good.
    DetachDoc(String),
    /// A background task's row: the transcript shows its tool, by tool use id.
    JumpTo(String),
    /// A subagent's permission ask: the transcript shows its card, by item id.
    ShowAsk(String),
    /// A turn ended here, at this time: the tab asks for its recap if it ended out of view.
    TurnEnded(f64),
    /// `onDismissHandoffNudge`: the tab keeps the nudge away until its next session.
    DismissNudge,
    /// `handleClearAndResume`: clear with no confirm, then draft `/resume_handoff`.
    ClearAndResume,
}

/// One `AttachedDoc` as its chip shows it.
#[derive(Clone, Debug)]
pub struct DocChip {
    pub path: String,
    pub title: String,
    pub role: String,
    /// Derived from what the workstream's sessions wrote, not attached by hand.
    pub suggested: bool,
}

/// The tab's docs, read at render; an unstarted composer shows them. The stage it is handed is the
/// composer's live mode, which gates the suggestion (`suggestedDocKind`).
pub type DocSource = Rc<dyn Fn(Stage, &App) -> Vec<DocChip>>;

/// `suggestedDocKind`: the doc kind a mode suggests the last of, or `None` for no suggestion.
pub fn suggested_doc_kind(stage: Stage) -> Option<DocType> {
    match stage {
        Stage::Plan => Some(DocType::Research),
        Stage::Implement | Stage::Validate => Some(DocType::Plan),
        _ => None,
    }
}

impl EventEmitter<ComposerEvent> for Composer {}

/// `syncNotice` without the no-sync fallback.
#[derive(Debug, Clone, PartialEq)]
enum Notice {
    Behind {
        count: u64,
        device: String,
        at: Option<f64>,
    },
    Retry {
        count: u64,
        seconds: u64,
    },
    Syncing {
        count: u64,
    },
    Synced {
        device: String,
    },
    Guard {
        count: u64,
        device: String,
        syncing: bool,
    },
}

impl Notice {
    fn kind(&self) -> &'static str {
        match self {
            Notice::Behind { .. } => "behind",
            Notice::Retry { .. } => "retry",
            Notice::Syncing { .. } => "syncing",
            Notice::Synced { .. } => "synced",
            Notice::Guard { .. } => "guard",
        }
    }
}

fn notice(
    sync: &SyncState,
    held_at: Option<f64>,
    terminal: bool,
    dismissed: Option<u64>,
) -> Option<Notice> {
    if sync.gone || terminal {
        return None;
    }
    let count = sync.remote_rev.saturating_sub(sync.local_rev);
    let device = sync.device_label().to_string();
    // A pull started from the guard keeps the card, so the draft's warning doesn't flicker away.
    if sync.phase == SyncPhase::Guard
        || (sync.phase == SyncPhase::Syncing && sync.draft && count > 0)
    {
        let device = if device == "another device" {
            "Another device".into()
        } else {
            device
        };
        return Some(Notice::Guard {
            count,
            device,
            syncing: sync.phase == SyncPhase::Syncing,
        });
    }
    match sync.phase {
        SyncPhase::Behind => match sync.retry {
            Some(retry) => Some(Notice::Retry {
                count,
                seconds: retry.delay.as_secs(),
            }),
            None if dismissed.is_some_and(|rev| sync.remote_rev <= rev) => None,
            None => Some(Notice::Behind {
                count,
                device,
                at: held_at,
            }),
        },
        SyncPhase::Syncing if count > 0 => Some(Notice::Syncing { count }),
        _ => sync
            .synced_with
            .clone()
            .map(|device| Notice::Synced { device }),
    }
}

fn noun(n: u64) -> &'static str {
    if n == 1 {
        "turn"
    } else {
        "turns"
    }
}

fn turns(n: u64) -> String {
    format!("{n} {}", noun(n))
}

#[derive(Default)]
struct Menu {
    active: usize,
    /// The trigger Esc closed the menu on; it stays closed until the token changes.
    dismissed: Option<String>,
    /// Search results for `files_for`'s query.
    files: Vec<String>,
    files_for: Option<String>,
    loading: bool,
}

/// Child view for the activity bar above the composer so its 1s elapsed timer re-renders
/// only this strip, not `Composer` or `SessionTab`.
#[derive(Default)]
struct ActivityBarView {
    activity: Option<Activity>,
    tick: Option<GpuiTask<()>>,
}

impl ActivityBarView {
    fn set(&mut self, next: Option<Activity>, cx: &mut Context<Self>) {
        if self.activity == next {
            return;
        }
        let ticking = next.as_ref().is_some_and(|a| a.since.is_some());
        self.activity = next;
        match (ticking, self.tick.is_some()) {
            (true, false) => {
                self.tick = Some(cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }));
            }
            (false, true) => self.tick = None,
            _ => {}
        }
        cx.notify();
    }

    fn is_shown(&self) -> bool {
        self.activity.is_some()
    }
}

impl Render for ActivityBarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.activity {
            Some(a) => activity::bar(a, format::now_ms(), cx).into_any_element(),
            None => div().into_any_element(),
        }
    }
}

pub struct Composer {
    /// `None` until the first send starts one (`handleStart`).
    session: Option<Entity<SessionModel>>,
    /// The agent mode a start launches in; fixed once a session runs.
    stage: Stage,
    /// What the tab's status-bar picks start on, read at the start; with none, Settings.
    launch: Option<LaunchFor>,
    starting: bool,
    open: Popup,
    /// The mode menu's keys; `None` sits on the checked mode, unhighlighted.
    mode_cursor: Option<Stage>,
    mode_focus: FocusHandle,
    connection: Entity<Connection>,
    io: Io,
    drafts: Entity<Drafts>,
    draft_key: String,
    workstream: Workstream,
    input: Entity<TextareaState>,
    attachments: Vec<Attachment>,
    /// The library dialog's panel while it is open.
    pub library: Option<WeakEntity<crate::features::workstreams::docs::DocsPanel>>,
    slash: Option<Vec<SlashCommand>>,
    prompts: Vec<CustomPrompt>,
    menu: Menu,
    question: Option<Entity<Question>>,
    error: Option<String>,
    /// The remote rev a dismissed "new turns" strip covered.
    dismissed: Option<u64>,
    docs: Option<DocSource>,
    /// The tab's `handoffNudgeDismissed`.
    nudge_dismissed: bool,
    /// A send waits on a pull, whose New from line `handleSendAnyway` clears once the send goes.
    unmark_after_pull: bool,
    /// The prompt walk, the text it put in, and the stack bar under the pointer.
    walk: Nav,
    recalled: Option<String>,
    hovered: Option<usize>,
    /// The session row's; the entry learns it only once its stream attaches.
    harness: Option<Harness>,
    clock: Clock,
    activity_bar: Entity<ActivityBarView>,
    drawer: Entity<Drawer>,
    _file_search: Option<GpuiTask<()>>,
    _tick: Option<GpuiTask<()>>,
    _subscriptions: Vec<Subscription>,
    _session: Vec<Subscription>,
}

impl Composer {
    /// `draft` keys the unsent text: the session's id, or the unstarted tab's.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: Option<Entity<SessionModel>>,
        stage: Stage,
        draft: &str,
        workstream: Workstream,
        connection: Entity<Connection>,
        io: Io,
        drafts: Entity<Drafts>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft_key = drafts::key(&connection.read(cx).target().name(), draft);
        let draft = drafts.read(cx).get(&draft_key).to_string();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .default_value(draft.clone())
        });
        let drawer = cx.new(|cx| Drawer::new(workstream.worktree_path.clone(), cx));
        let activity_bar = cx.new(|_| ActivityBarView::default());
        let subscriptions =
            vec![
                cx.subscribe(&drawer, |_, _, event: &DrawerEvent, cx| {
                    let DrawerEvent::ShowAsk(item) = event;
                    cx.emit(ComposerEvent::ShowAsk(item.clone()));
                }),
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => this.changed(cx),
                        InputEvent::PressEnter { secondary, shift } if !shift => {
                            this.submit(*secondary, window, cx)
                        }
                        _ => {}
                    }
                }),
            ];
        let mut this = Self {
            session: None,
            stage,
            launch: None,
            starting: false,
            open: Popup::None,
            mode_cursor: None,
            mode_focus: cx.focus_handle(),
            connection,
            io,
            drafts,
            draft_key,
            workstream,
            input,
            attachments: Vec::new(),
            library: None,
            slash: None,
            prompts: Vec::new(),
            menu: Menu::default(),
            question: None,
            error: None,
            dismissed: None,
            docs: None,
            nudge_dismissed: false,
            unmark_after_pull: false,
            walk: Nav::default(),
            recalled: None,
            hovered: None,
            harness: None,
            clock: Clock::default(),
            activity_bar,
            drawer,
            _file_search: None,
            _tick: None,
            _subscriptions: subscriptions,
            _session: Vec::new(),
        };
        this.load_menus(cx);
        if !draft.trim().is_empty() {
            this.changed(cx);
        }
        if let Some(model) = session {
            this.attach(model, stage, window, cx);
        }
        this
    }

    /// Follows the session its first send started, or the one its tab opened.
    pub fn attach(
        &mut self,
        model: Entity<SessionModel>,
        stage: Stage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.connection.read(cx).target().name();
        self.draft_key = drafts::key(&target, model.read(cx).id());
        self.stage = stage;
        let mut last_rev = model.read(cx).structural_rev();
        self._session = vec![
            cx.observe(&model, move |this, model, cx| {
                let rev = model.read(cx).structural_rev();
                if rev != last_rev {
                    last_rev = rev;
                    this.follow_model(cx);
                }
            }),
            cx.subscribe_in(&model, window, |this, _, notice, window, cx| {
                if *notice == SessionNotice::Returned {
                    this.take_returned(window, cx);
                }
            }),
        ];
        self.drawer
            .update(cx, |d, cx| d.follow(Some(model.clone()), cx));
        self.session = Some(model);
        self.end_walk();
        self.clock = Clock::default();
        self.follow_model(cx);
    }

    pub fn set_docs(&mut self, docs: DocSource) {
        self.docs = Some(docs);
    }

    /// `WorkstreamDocChips`' docs, less any the composer already stages (`suggestDocToShell`).
    fn chips(&self, cx: &App) -> Vec<DocChip> {
        match (&self.session, &self.docs) {
            (None, Some(source)) => source(self.stage, cx)
                .into_iter()
                .filter(|c| !self.attachments.iter().any(|a| a.path == c.path))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn set_session(&mut self, session: &Session, cx: &mut Context<Self>) {
        self.set_harness(session.harness);
        self.drawer.update(cx, |d, cx| d.set_session(session, cx));
        self.sync_activity(cx);
    }

    pub fn set_harness(&mut self, harness: Harness) {
        self.harness = Some(harness);
    }

    /// Back to an unstarted tab's composer, keeping the mode it ran in.
    pub fn detach(&mut self, draft: &str, cx: &mut Context<Self>) {
        let target = self.connection.read(cx).target().name();
        self.draft_key = drafts::key(&target, draft);
        self.session = None;
        self.drawer.update(cx, |d, cx| d.follow(None, cx));
        self._session.clear();
        self.question = None;
        self.dismissed = None;
        self.hovered = None;
        self.end_walk();
        self.harness = None;
        self.clock = Clock::default();
        self.open = Popup::None;
        self._tick = None;
        self.activity_bar.update(cx, |b, cx| b.set(None, cx));
        cx.notify();
    }

    fn end_walk(&mut self) {
        self.walk = Nav::default();
        self.recalled = None;
    }

    fn prompts(&self, cx: &App) -> Vec<String> {
        self.entry(cx)
            .map(|e| history::user_prompts(&e.view.items))
            .unwrap_or_default()
    }

    /// What the history stack shows; `None` with no prompts, an ended session or a question.
    pub fn history(&self, cx: &App) -> Option<Shown> {
        let entry = self.entry(cx)?;
        let gone = entry.sync.as_ref().is_some_and(|s| s.gone);
        if gone || is_terminal(entry.view.state) || self.question.is_some() {
            return None;
        }
        let prompts = history::user_prompts(&entry.view.items);
        (!prompts.is_empty()).then_some(Shown {
            prompts,
            active: self.walk.index,
            hovered: self.hovered,
        })
    }

    /// `applyRecall`: the text in, focus back, the caret at its end.
    fn recall(&mut self, recall: Option<Recall>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Recall { nav, draft }) = recall else {
            return;
        };
        self.walk = nav;
        self.recalled = Some(draft.clone());
        self.set_text(&draft, draft.len(), window, cx);
        self.focus(window, cx);
    }

    /// `session.historyPrev`: only from a focused composer, with no question open.
    pub fn history_prev(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = (self.input.read(cx).focus_handle(cx)).contains_focused(window, cx);
        if !focused || self.question.is_some() {
            return;
        }
        let recall = history::prev(&self.prompts(cx), &self.walk, &self.text(cx));
        self.recall(recall, window, cx);
    }

    pub fn walking(&self) -> bool {
        self.walk.index.is_some()
    }

    /// `session.historyNext`: only while walking.
    pub fn history_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recall = history::next(&self.prompts(cx), &self.walk);
        self.recall(recall, window, cx);
    }

    /// A stack bar's click.
    pub fn recall_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let recall = history::at(&self.prompts(cx), &self.walk, &self.text(cx), index);
        self.recall(recall, window, cx);
    }

    pub fn hover_prompt(&mut self, index: usize, over: bool, cx: &mut Context<Self>) {
        let hovered = match over {
            true => Some(index),
            false => self.hovered.filter(|&i| i != index),
        };
        if hovered != self.hovered {
            self.hovered = hovered;
            cx.notify();
        }
    }

    fn entry<'a>(&self, cx: &'a App) -> Option<&'a SessionEntry> {
        self.session.as_ref()?.read(cx).entry()
    }

    fn update_session<R>(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionModel, &mut Context<SessionModel>) -> R,
    ) -> Option<R> {
        self.session.as_ref().map(|m| m.update(cx, f))
    }

    fn client(&self, cx: &App) -> Option<Arc<RpcClient>> {
        self.connection.read(cx).client()
    }

    /// Runs `call` on the io thread and hands its result back on the UI thread.
    fn rpc<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        call: impl FnOnce(
                Arc<RpcClient>,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, WireError>> + Send>,
            > + Send
            + 'static,
        done: impl FnOnce(&mut Self, Result<T, WireError>, &mut Context<Self>) + 'static,
    ) {
        let Some(client) = self.client(cx) else {
            done(self, Err(WireError::disconnected()), cx);
            return;
        };
        let reply = self.io.spawn(call(client));
        cx.spawn(async move |this, cx| {
            let result = reply
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| done(this, result, cx));
        })
        .detach();
    }

    fn load_menus(&mut self, cx: &mut Context<Self>) {
        let id = self.workstream.id.clone();
        self.rpc(
            cx,
            move |c| Box::pin(async move { c.list_slash_commands(id).await }),
            |this, result, cx| {
                this.slash = Some(result.unwrap_or_else(|e| {
                    log::warn!("listing slash commands failed: {}", e.message);
                    Vec::new()
                }));
                cx.notify();
            },
        );
        self.rpc(
            cx,
            |c| Box::pin(async move { c.get_bootstrap().await }),
            |this, result, cx| {
                if let Ok(boot) = result {
                    this.prompts = boot.settings.prompts.custom;
                    cx.notify();
                }
            },
        );
    }

    /// A question opens its own card; the composer waits until it is answered.
    fn follow_model(&mut self, cx: &mut Context<Self>) {
        let pending = self.entry(cx).and_then(|e| e.view.pending_question.clone());
        match pending {
            Some(p)
                if self.question.as_ref().map(|q| q.read(cx).request_id())
                    != Some(&p.request_id) =>
            {
                self.question = self
                    .session
                    .clone()
                    .map(|model| cx.new(|_| Question::new(model, p)));
            }
            None if self.question.is_some() => self.question = None,
            _ => {}
        }
        // A hidden stack gets no hover-out, as Tauri's unmounted one keeps no hover.
        if self.history(cx).is_none() {
            self.hovered = None;
        }
        let next = self
            .entry(cx)
            .map_or_else(Clock::default, |e| self.clock.next(e, format::now_ms()));
        let ended = self
            .entry(cx)
            .and_then(|e| self.clock.recap_wanted(&next, e));
        self.clock = next;
        if let Some(at) = ended {
            cx.emit(ComposerEvent::TurnEnded(at));
        }
        if self.open == Popup::Background && self.background(cx).is_empty() {
            self.open = Popup::None;
        }
        let pulled = self
            .entry(cx)
            .is_some_and(|e| e.pull == store::Pull::Idle && !e.reloading);
        if self.unmark_after_pull && pulled {
            self.unmark_after_pull = false;
            self.update_session(cx, |m, cx| m.clear_divider(cx));
        }
        self.sync_activity(cx);
        self.retick(cx);
        cx.notify();
    }

    /// `recapIfAway`'s call: a recap of the turn that ended at `ended_at`, kept only while that turn
    /// is still the last. Errors (an older server, recaps off) just leave none.
    pub fn recap(&mut self, ended_at: f64, cx: &mut Context<Self>) {
        let Some(id) = self.session.as_ref().map(|m| m.read(cx).id().to_string()) else {
            return;
        };
        self.rpc(
            cx,
            move |c| Box::pin(async move { c.recap_session(id).await }),
            move |this, result, cx| {
                let text = result.ok().flatten().filter(|t| !t.trim().is_empty());
                if text.is_some_and(|text| this.clock.set_recap(text, ended_at)) {
                    this.sync_activity(cx);
                    cx.notify();
                }
            },
        );
    }

    fn activity(&self, cx: &App) -> Option<Activity> {
        let entry = self.entry(cx);
        let harness = entry.and_then(|e| e.harness).or(self.harness);
        let ctx = activity::Ctx {
            harness: harness.map_or("the agent", |h| harness_label(Some(h))),
            naming: Naming {
                harness,
                mcp_servers: entry.map_or(&[][..], |e| e.view.mcp_servers.as_slice()),
                cwd: Some(self.workstream.worktree_path.as_str()),
            },
            started: self.session.is_some() || self.starting,
        };
        activity::status(entry, &self.clock, ctx)
    }

    fn sync_notice(&self, cx: &App) -> Option<Notice> {
        let entry = self.entry(cx)?;
        let terminal = is_terminal(entry.view.state);
        notice(
            entry.sync.as_ref()?,
            entry.held_at,
            terminal,
            self.dismissed,
        )
    }

    /// `useSessionBackgroundTasks`: none once the harness is gone.
    fn background(&self, cx: &App) -> &[(Task, f64)] {
        match self
            .entry(cx)
            .is_some_and(|e| e.live && !is_terminal(e.view.state))
        {
            true => &self.clock.tasks,
            false => &[],
        }
    }

    fn sync_activity(&self, cx: &mut Context<Self>) {
        let next = self.activity(cx);
        self.activity_bar.update(cx, |bar, cx| bar.set(next, cx));
    }

    /// The task list's tick and a held notice's age, only while one shows; the activity bar
    /// ticks inside its own `ActivityBarView` child entity.
    fn retick(&mut self, cx: &mut Context<Self>) {
        let ticking = (self.open == Popup::Background && !self.background(cx).is_empty())
            || matches!(
                self.sync_notice(cx),
                Some(Notice::Behind { at: Some(_), .. })
            );
        match (ticking, self._tick.is_some()) {
            (true, false) => {
                self._tick = Some(cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }))
            }
            (false, true) => self._tick = None,
            _ => {}
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        // Any other text ends the walk; a recall's own change events carry the recalled text.
        if self.walk.index.is_some() && self.recalled.as_deref() != Some(text.as_str()) {
            self.end_walk();
        }
        let key = self.draft_key.clone();
        self.drafts.update(cx, |d, _| d.set(&key, &text));
        self.update_session(cx, |m, cx| m.note_composer_input(&text, cx));
        self.search_files(cx);
        cx.notify();
    }

    fn set_text(&mut self, text: &str, caret: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| {
            s.set_value(text.to_string(), window, cx);
            s.set_selected_range(caret..caret, cx);
        });
        self.changed(cx);
    }

    /// Replaces the draft, caret at its end.
    pub fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_text(text, text.len(), window, cx);
    }

    pub fn type_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| {
            s.focus(window, cx);
            s.insert(text.to_string(), window, cx);
        });
        self.changed(cx);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn input_focused(&self, window: &Window, cx: &App) -> bool {
        self.input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    }

    #[cfg(test)]
    pub(crate) fn cursor_offset(&self, cx: &App) -> usize {
        self.input.read(cx).cursor()
    }

    fn project(&self) -> &str {
        &self.workstream.project_path
    }

    fn offered(&self) -> Vec<(String, &CustomPrompt)> {
        complete::offered(
            &self.prompts,
            self.project(),
            self.slash.as_deref().unwrap_or_default(),
        )
    }

    fn commands(&self, cx: &App) -> Vec<Command> {
        let harness = self.entry(cx).and_then(|e| e.harness);
        complete::commands(
            &self.offered(),
            self.project(),
            self.slash.as_deref().unwrap_or_default(),
            harness,
        )
    }

    fn trigger(&self, cx: &App) -> Option<Trigger> {
        if self.question.is_some() {
            return None;
        }
        let state = self.input.read(cx);
        complete::detect_trigger(&state.value(), state.cursor())
    }

    fn suggestions(&self, trigger: &Trigger, cx: &App) -> Vec<Suggestion> {
        match trigger.kind {
            TriggerKind::Command => {
                let entry = self.entry(cx);
                let sigil = complete::skill_sigil(
                    entry.and_then(|e| e.harness),
                    entry.and_then(|e| e.view.model.as_deref()),
                );
                let all = self.commands(cx);
                complete::filter_commands(&all, &trigger.query)
                    .into_iter()
                    .map(|c| Suggestion {
                        value: c.name.clone(),
                        label: c.name.clone(),
                        detail: c.description.clone(),
                        badge: c.prompt.then_some("prompt"),
                        sigil: if c.skill { sigil } else { "/" }.into(),
                    })
                    .collect()
            }
            TriggerKind::File => self
                .menu
                .files
                .iter()
                .map(|path| Suggestion {
                    value: path.clone(),
                    label: base_name(path).to_string(),
                    detail: path.rsplit_once('/').map_or("", |(d, _)| d).to_string(),
                    badge: None,
                    sigil: "@".into(),
                })
                .collect(),
        }
    }

    fn menu(&self, cx: &App) -> Option<(Trigger, Vec<Suggestion>)> {
        let trigger = self.trigger(cx)?;
        if self.menu.dismissed.as_deref() == Some(trigger.key().as_str()) {
            return None;
        }
        let rows = self.suggestions(&trigger, cx);
        let searching = trigger.kind == TriggerKind::File && self.menu.loading;
        (!rows.is_empty() || searching).then_some((trigger, rows))
    }

    fn search_files(&mut self, cx: &mut Context<Self>) {
        const FILE_SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);
        let query = match self.trigger(cx) {
            Some(Trigger {
                kind: TriggerKind::File,
                query,
                ..
            }) => query,
            _ => {
                self._file_search = None;
                self.menu.files.clear();
                self.menu.files_for = None;
                self.menu.loading = false;
                return;
            }
        };
        if self.menu.files_for.as_deref() == Some(query.as_str()) {
            return;
        }
        self.menu.files_for = Some(query.clone());
        self.menu.loading = true;
        self.menu.active = 0;
        self._file_search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILE_SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this._file_search = None;
                if this.menu.files_for.as_deref() != Some(query.as_str()) {
                    return;
                }
                let id = this.workstream.id.clone();
                let asked = query.clone();
                this.rpc(
                    cx,
                    move |c| {
                        Box::pin(
                            async move { c.worktree_search_files(id, query, FILE_LIMIT).await },
                        )
                    },
                    move |this, result, cx| {
                        if this.menu.files_for.as_deref() != Some(asked.as_str()) {
                            return;
                        }
                        this.menu.files = result.unwrap_or_default();
                        this.menu.loading = false;
                        cx.notify();
                    },
                );
            });
        }));
    }

    fn apply(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((trigger, rows)) = self.menu(cx) else {
            return;
        };
        let Some(pick) = rows.get(index) else {
            return;
        };
        let (text, caret) = (
            self.text(cx),
            self.input.read(cx).cursor().min(self.text(cx).len()),
        );
        self.menu.dismissed = None;
        self.menu.active = 0;
        if trigger.kind == TriggerKind::File {
            let mut end = caret;
            if text[..trigger.start].ends_with(' ') && text[end..].starts_with(' ') {
                end += 1;
            }
            let next = format!("{}{}", &text[..trigger.start], &text[end..]);
            let root = self.workstream.worktree_path.trim_end_matches('/');
            self.attachments.push(Attachment {
                path: format!("{root}/{}", pick.value),
                name: base_name(&pick.value).to_string(),
                kind: AttachmentKind::File,
            });
            self.set_text(&next, trigger.start, window, cx);
            return;
        }
        let insert = format!("{}{} ", pick.sigil, pick.value);
        let next = format!("{}{insert}{}", &text[..trigger.start], &text[caret..]);
        self.set_text(&next, trigger.start + insert.len(), window, cx);
    }

    fn take_returned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let returned = self
            .update_session(cx, |m, _| m.take_returned())
            .unwrap_or_default();
        if returned.is_empty() {
            return;
        }
        let current = self.text(cx);
        let text = drafts::ahead_of(returned.iter().map(|m| m.text.as_str()), &current);
        for message in returned {
            self.attachments.extend(message.attachments);
        }
        let caret = text.len();
        self.set_text(&text, caret, window, cx);
    }

    fn sync_blocks(&self, cx: &App) -> bool {
        self.entry(cx)
            .and_then(|e| e.sync.as_ref())
            .is_some_and(|s| !s.can_send())
    }

    fn submit(&mut self, steer: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.send(steer, true, window, cx);
    }

    /// `handleSend`; `guarded` is false for "Send anyway", which the store defers behind a pull.
    fn send(&mut self, steer: bool, guarded: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx).trim().to_string();
        if steer && text.is_empty() && self.attachments.is_empty() {
            self.update_session(cx, |m, cx| m.steer_queued(cx));
            return;
        }
        if text.is_empty() && self.attachments.is_empty() {
            return;
        }
        if self.question.is_some() || (guarded && self.sync_blocks(cx)) {
            return;
        }
        let project = self.project().to_string();
        let matched = complete::match_prompt(&text, &self.offered())
            .map(|(prompt, typed)| (prompt.clone(), typed));
        let Some((prompt, typed)) = matched else {
            self.deliver(text, None, steer, window, cx);
            return;
        };
        if complete::pending_arg(&prompt, &typed, &project).is_some() {
            return;
        }
        self.run_prompt(
            prompt,
            typed,
            window,
            cx,
            move |this, resolved, window, cx| this.deliver_prompt(resolved, steer, window, cx),
        );
    }

    /// `pickPrompt`'s `runCustomPrompt`: a chip whose `/command` isn't its own sends its prompt
    /// straight to the session, leaving the draft as it was.
    pub fn run_pinned(
        &mut self,
        prompt: CustomPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(arg) = complete::pending_arg(&prompt, "", self.project()) {
            self.error = Some(format!(
                "{} takes an argument ({arg}), which this composer can't ask for yet.",
                prompt.name
            ));
            cx.notify();
            return;
        }
        self.run_prompt(
            prompt,
            String::new(),
            window,
            cx,
            |this, resolved, window, cx| {
                if resolved.text.trim().is_empty() {
                    return;
                }
                this.error = None;
                match this.session.clone() {
                    Some(model) => model.update(cx, |m, cx| {
                        m.send_message(resolved.text, Vec::new(), Some(resolved.title), false, cx);
                    }),
                    None => this.start(resolved.text, Some(resolved.title), window, cx),
                }
            },
        );
    }

    /// `resolveCustomPrompt`, reading the workstream's context only when the body names it.
    fn run_prompt(
        &mut self,
        prompt: CustomPrompt,
        typed: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, complete::Resolved, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let project = self.project().to_string();
        let body = complete::effective_body(&prompt, &project).to_string();
        if complete::prompt_inputs(&body).len() > 1 {
            self.error = Some(format!(
                "{} takes more than one argument, which this composer can't ask for yet.",
                prompt.name
            ));
            cx.notify();
            return;
        }
        if !complete::has_vars(&body) {
            let resolved = complete::resolve(&prompt, &typed, &project, None);
            done(self, resolved, window, cx);
            return;
        }
        let Some(client) = self.client(cx) else {
            return;
        };
        let id = self.workstream.id.clone();
        let context = self
            .io
            .spawn(async move { client.workstream_prompt_context(id).await });
        cx.spawn_in(window, async move |this, cx| {
            let context = context
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update_in(cx, |this, window, cx| match context {
                Ok(ctx) => {
                    let resolved = complete::resolve(&prompt, &typed, &project, Some(&ctx));
                    done(this, resolved, window, cx);
                }
                Err(e) => {
                    this.error = Some(e.message);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn deliver_prompt(
        &mut self,
        resolved: complete::Resolved,
        steer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if resolved.text.trim().is_empty() {
            self.error = Some(format!(
                "{} needs an argument, so nothing to send.",
                resolved.title
            ));
            cx.notify();
            return;
        }
        self.deliver(resolved.text, Some(resolved.title), steer, window, cx);
    }

    fn deliver(
        &mut self,
        text: String,
        prompt_name: Option<String>,
        steer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        let Some(model) = self.session.clone() else {
            return self.start(text, prompt_name, window, cx);
        };
        let attachments = std::mem::take(&mut self.attachments);
        // While behind, `send_message` defers this send behind a pull, which sets the line again.
        self.unmark_after_pull = self.sync_blocks(cx);
        model.update(cx, |m, cx| {
            m.clear_divider(cx);
            m.send_armed(text, attachments, prompt_name, steer, cx);
        });
        self.set_text("", 0, window, cx);
        cx.emit(ComposerEvent::Sent);
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub fn set_launch(&mut self, launch: LaunchFor) {
        self.launch = Some(launch);
    }

    pub fn has_launch(&self) -> bool {
        self.launch.is_some()
    }

    /// `handleStart`: the text and attachments stay until the start succeeds.
    fn start(
        &mut self,
        text: String,
        prompt_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client(cx).filter(|_| !self.starting) else {
            return;
        };
        self.starting = true;
        self.sync_activity(cx);
        let launch = self.launch.as_ref().and_then(|f| f(self.stage, cx));
        let (workstream, stage) = (self.workstream.clone(), self.stage);
        // The tab's chips go ahead of the user's own attachments, as `handleStart` orders them.
        let docs = (self.chips(cx).into_iter().map(|c| c.path))
            .chain(self.attachments.iter().map(|a| a.path.clone()))
            .collect();
        let with_meta = self.connection.read(cx).transcript_sync();
        let reply = (self.io).spawn(start(
            client,
            workstream,
            stage,
            launch,
            text,
            docs,
            prompt_name,
            with_meta,
        ));
        cx.spawn_in(window, async move |this, cx| {
            let result = reply
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update_in(cx, |this, window, cx| {
                this.starting = false;
                this.sync_activity(cx);
                match result {
                    Ok((session, stream)) => {
                        this.attachments.clear();
                        this.set_text("", 0, window, cx);
                        cx.emit(ComposerEvent::Started(
                            Box::new(session),
                            std::rc::Rc::new(std::cell::RefCell::new(Some(stream))),
                        ));
                    }
                    Err(e) => this.error = Some(e.message),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether there was a turn to interrupt.
    fn interrupt(&mut self, cx: &mut Context<Self>) -> bool {
        let busy = self.entry(cx).is_some_and(|e| store::is_busy(&e.view));
        if busy {
            self.update_session(cx, |m, cx| m.interrupt(cx));
        }
        busy
    }

    /// The paste hook: images and copied files attach; text falls through to the input.
    pub fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let images: Vec<Image> = (item.entries().iter())
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image.clone()),
                _ => None,
            })
            .collect();
        let paths: Vec<PathBuf> = (item.entries().iter())
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(p) => Some(p.paths()),
                _ => None,
            })
            .flatten()
            .cloned()
            .collect();
        if !images.is_empty() {
            for image in images {
                self.save_image(image, cx);
            }
            return true;
        }
        if !paths.is_empty() {
            self.import(paths, cx);
            return true;
        }
        false
    }

    /// PNG bytes go as they are; any other format is decoded and re-encoded as PNG.
    fn save_image(&mut self, image: Image, cx: &mut Context<Self>) {
        let svg = cx.svg_renderer();
        let png = cx
            .background_executor()
            .spawn(async move { png_bytes(&image, svg) });
        let id = self.workstream.id.clone();
        let (io, connection) = (self.io.clone(), self.connection.clone());
        cx.spawn(async move |this, cx| {
            let Some(png) = png.await else {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some("The clipboard image couldn't be read.".into());
                    cx.notify();
                });
                return;
            };
            let Some(client) = cx.update(|cx| connection.read(cx).client()) else {
                return;
            };
            let data = base64::engine::general_purpose::STANDARD.encode(png);
            let saved = io
                .spawn(async move {
                    client
                        .save_attachment(id, CLIPBOARD_IMAGE.into(), data)
                        .await
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match saved {
                    Ok(Ok(path)) => this.attachments.push(Attachment {
                        path,
                        name: CLIPBOARD_IMAGE.into(),
                        kind: AttachmentKind::Image,
                    }),
                    Ok(Err(e)) => this.error = Some(e.message),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `importDroppedPaths`: an image is copied into the session's attachments, a file is attached by path.
    pub(crate) fn import(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let remote = matches!(self.connection.read(cx).target(), Target::Remote(_));
        for path in paths {
            let shown = path.display().to_string();
            let name = base_name(&shown).to_string();
            if !is_image(&path) {
                self.attachments.push(Attachment {
                    path: shown,
                    name,
                    kind: AttachmentKind::File,
                });
                continue;
            }
            let id = self.workstream.id.clone();
            let file_name = name.clone();
            self.rpc(
                cx,
                move |c| {
                    Box::pin(async move {
                        // A remote server can't read this machine's path, so the bytes go instead.
                        if remote {
                            let bytes = tokio::fs::read(&path)
                                .await
                                .map_err(|e| WireError::internal(e.to_string()))?;
                            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                            c.save_attachment(id, file_name, data).await
                        } else {
                            c.import_attachment(id, shown).await
                        }
                    })
                },
                move |this, result, cx| {
                    match result {
                        Ok(stored) => this.attachments.push(Attachment {
                            path: stored,
                            name,
                            kind: AttachmentKind::Image,
                        }),
                        Err(e) => this.error = Some(e.message),
                    }
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    pub fn attached(&self) -> impl Iterator<Item = &str> {
        self.attachments.iter().map(|a| a.path.as_str())
    }

    /// `attachDocToShell` and `detachDocFromShell`: a doc rides as a file chip.
    pub fn toggle_doc(&mut self, path: &str, name: String, cx: &mut Context<Self>) {
        match self.attachments.iter().position(|a| a.path == path) {
            Some(at) => drop(self.attachments.remove(at)),
            None => self.attachments.push(Attachment {
                path: path.to_string(),
                name,
                kind: AttachmentKind::File,
            }),
        }
        cx.notify();
    }

    /// "Add files…" or "Add screenshots…"; the prompt has no type filter, so screenshots keep images.
    fn pick_files(&mut self, images: bool, cx: &mut Context<Self>) {
        self.open = Popup::None;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let paths = paths
                .into_iter()
                .filter(|p| !images || is_image(p))
                .collect();
            let _ = this.update(cx, |this, cx| this.import(paths, cx));
        })
        .detach();
        cx.notify();
    }

    /// `MenuPanel`'s cursor over `MODES`.
    fn mode_at(&self) -> usize {
        let checked = |m: &Stage| *m == self.stage;
        popover::roving_start(&MODES, |m| Some(*m) == self.mode_cursor, checked).unwrap_or_default()
    }

    fn mode_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let at = self.mode_at();
        if matches!(key, "enter" | "space") {
            self.pick_mode(MODES[at], window, cx);
            return true;
        }
        let Some(to) = popover::roving_step(at, MODES.len(), key) else {
            return false;
        };
        self.mode_cursor = Some(MODES[to]);
        cx.notify();
        true
    }

    fn pick_mode(&mut self, stage: Stage, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = stage;
        self.open = Popup::None;
        if self.session.is_none() {
            cx.emit(ComposerEvent::Mode(stage));
        }
        self.focus(window, cx);
        cx.notify();
    }

    /// `openGoalFromDraft`: a running session's goal targets it; an unstarted tab's starts one.
    fn goal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx).trim().to_string();
        let target = match &self.session {
            Some(model) => GoalTarget::Session {
                id: model.read(cx).id().to_string(),
            },
            None => GoalTarget::NewSession {
                stage: self.stage,
                attached: Vec::new(),
            },
        };
        cx.emit(ComposerEvent::Goal(Box::new(StartRequest {
            source: GoalSource::Composer,
            text: (!text.is_empty()).then_some(text),
            plan: None,
            phases: Vec::new(),
            manual: None,
            spec: None,
            target,
            findings: Vec::new(),
            with_validation: false,
        })));
        self.set_text("", 0, window, cx);
    }

    /// `AgentModePicker` and `AttachMenu`: a `Popover` (ADR-0006), open while `self.open` is `which`.
    fn menu_popover(
        &self,
        which: Popup,
        tile: popover::Trigger,
        anchor: Anchor,
        cx: &mut Context<Self>,
    ) -> Popover {
        let (weak, stage, cursor) = (cx.weak_entity(), self.stage, self.mode_cursor);
        let library = self.workstream.worktree_mode != WorktreeMode::Folder;
        let close = weak.clone();
        let keys = weak.clone();
        // `MenuPanel`: the mode menu takes focus, so its keys walk it; Escape hands focus back.
        let focus = (which == Popup::Mode).then(|| self.mode_focus.clone());
        popover(SharedString::from(format!("composer:menu:{which:?}")))
            .anchor(anchor)
            .open(self.open == which)
            .when_some(focus.clone(), |p, focus| p.track_focus(&focus))
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| {
                    this.open = if *open { which } else { Popup::None };
                    this.mode_cursor = None;
                    cx.notify();
                });
            })
            .p(zpx(4.))
            .rounded(zpx(5.))
            .min_w(zpx(176.))
            .trigger(tile)
            .content(move |_, _, cx| {
                div()
                    .flex()
                    .flex_col()
                    // AttachMenu's rows are MenuItem's `text-body`; the mode menu's options are `text-ui`.
                    .typed(match which {
                        Popup::Attach => Type::Body,
                        _ => Type::Ui,
                    })
                    .when_some(focus.clone(), |el, focus| {
                        let keys = keys.clone();
                        el.track_focus(&focus)
                            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                                let m = e.keystroke.modifiers;
                                if m.control || m.platform || m.alt {
                                    return;
                                }
                                let key = e.keystroke.key.as_str();
                                let handled = (keys
                                    .update(cx, |this, cx| this.mode_key(key, window, cx)))
                                .unwrap_or(false);
                                if handled {
                                    cx.stop_propagation();
                                }
                            })
                    })
                    .children(menu_rows(which, stage, cursor, library, &weak, cx))
            })
    }

    /// `BackgroundTasksIndicator`: the count chip, and a popover listing what still runs.
    fn background_popover(
        &self,
        tasks: &[(Task, f64)],
        now: f64,
        cx: &mut Context<Self>,
    ) -> Popover {
        let t = tokens(cx);
        let count = match tasks.len() {
            1 => "1 background task".to_string(),
            n => format!("{n} background tasks"),
        };
        let tip = count.clone();
        let chip = tracked(
            "composer:background",
            div()
                .id("composer:background")
                .relative()
                .h(zpx(24.))
                .flex()
                .items_center()
                .gap(zpx(6.))
                .rounded(zpx(4.))
                .px(zpx(6.))
                .cursor_pointer()
                .text_color(t.tints.background)
                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(work_pulse(
                    Key::Terminal,
                    Size::Xs,
                    Some(t.tints.background),
                ))
                .child(div().typed(Type::Meta).child(tasks.len().to_string())),
        );
        let rows: Vec<(Task, String)> = tasks
            .iter()
            .map(|(task, at)| (task.clone(), format::elapsed(now - at)))
            .collect();
        let weak = cx.weak_entity();
        let close = weak.clone();
        popover("composer:background:list")
            .anchor(Anchor::BottomRight)
            .open(self.open == Popup::Background)
            .on_open_change(move |open, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.open = if *open {
                        Popup::Background
                    } else {
                        Popup::None
                    };
                    this.retick(cx);
                    cx.notify();
                });
            })
            .p(zpx(6.))
            .w(zpx(288.))
            .rounded(zpx(5.))
            .trigger(menu_tile(chip))
            .content(move |_, _, cx| {
                let t = tokens(cx);
                let items = rows.iter().map(|(task, elapsed)| {
                    let id = format!("composer:background:{}", task.tool_use_id);
                    let awaiting = task.status == TaskStatus::Awaiting;
                    let (close, tool) = (close.clone(), task.tool_use_id.clone());
                    tracked(
                        id.clone(),
                        div()
                            .id(SharedString::from(id))
                            .relative()
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(zpx(8.))
                            .rounded(zpx(6.))
                            .px(zpx(6.))
                            .py(zpx(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.4)))
                            .tooltip(|window, cx| {
                                Tooltip::new("Jump to transcript").build(window, cx)
                            })
                            .on_click(move |_, _, cx| {
                                let _ = close.update(cx, |this, cx| {
                                    this.open = Popup::None;
                                    this.retick(cx);
                                    // A running subagent has no transcript row to jump to.
                                    match this.drawer.update(cx, |d, cx| d.reveal(&tool, cx)) {
                                        true => {}
                                        false => cx.emit(ComposerEvent::JumpTo(tool.clone())),
                                    }
                                    cx.notify();
                                });
                            })
                            .child(spinner(Size::Xs, t.ink_dim))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(fonts::MONO)
                                    .text_color(t.ink)
                                    .child(task.label.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(t.ink_dim)
                                    .child(elapsed.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_color(if awaiting { t.warn_ink } else { t.ink_dim })
                                    .child(if awaiting { "waiting…" } else { "running" }),
                            ),
                    )
                });
                div()
                    .flex()
                    .flex_col()
                    .typed(Type::Ui)
                    .child(
                        div()
                            .px(zpx(6.))
                            .pb(zpx(4.))
                            .pt(zpx(2.))
                            .typed(Type::Label)
                            .text_color(t.ink_dim.opacity(0.6))
                            .child(count.to_uppercase()),
                    )
                    .children(items)
            })
    }

    pub fn set_nudge_dismissed(&mut self, dismissed: bool, cx: &mut Context<Self>) {
        self.nudge_dismissed = dismissed;
        cx.notify();
    }

    /// `handoffDoc`: the tab's attached handoff, which a started session reads too.
    pub fn handoff_doc(&self, cx: &App) -> Option<String> {
        let docs = self.docs.as_ref()?(self.stage, cx);
        (docs.into_iter())
            .find(|d| d.role == HANDOFF && !d.suggested)
            .map(|d| d.path)
    }

    fn handoff(&self, cx: &App) -> Option<handoff::Banner> {
        // The Lead leaves a full context to its harness's auto-compact.
        self.session.as_ref().filter(|m| !m.read(cx).is_lead())?;
        handoff::banner(self.entry(cx)?, self.handoff_doc(cx), self.nudge_dismissed)
    }

    fn handoff_view(&self, banner: handoff::Banner, cx: &mut Context<Self>) -> gpui::AnyElement {
        let act: handoff::Handler = match &banner {
            handoff::Banner::Ready(_) => {
                Box::new(cx.listener(|_, _: &gpui::ClickEvent, _, cx| {
                    cx.emit(ComposerEvent::ClearAndResume)
                }))
            }
            handoff::Banner::Suggest { .. } => {
                let model = self.session.clone();
                Box::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(model) = &model {
                        model.update(cx, |m, cx| {
                            m.send_message(handoff::COMMAND.into(), Vec::new(), None, false, cx)
                        });
                    }
                })
            }
        };
        let ready = match &banner {
            handoff::Banner::Ready(path) => Some(path.clone()),
            handoff::Banner::Suggest { .. } => None,
        };
        let dismiss = cx.listener(move |this, _: &gpui::ClickEvent, _, cx| match &ready {
            Some(path) => cx.emit(ComposerEvent::DetachDoc(path.clone())),
            None => {
                this.set_nudge_dismissed(true, cx);
                cx.emit(ComposerEvent::DismissNudge);
            }
        });
        handoff::view(&banner, act, Box::new(dismiss), tokens(cx)).into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let menu = self.menu(cx);
        let notice = self.sync_notice(cx);
        let mut dump = json!({
            "text": self.text(cx),
            "attachments": self.attachments,
            "library": self.library.as_ref().and_then(WeakEntity::upgrade).map(|p| p.read(cx).dump(cx)),
            "menu": menu.map(|(trigger, rows)| json!({
                "kind": format!("{:?}", trigger.kind),
                "query": trigger.query,
                "active": self.menu.active,
                "rows": rows.iter().map(|r| format!("{}{}", r.sigil, r.value)).collect::<Vec<_>>(),
            })),
            "notice": notice.as_ref().map(Notice::kind),
            "question": self.question.as_ref().map(|q| q.read(cx).dump(cx)),
            "handoff": self.handoff(cx).map(|b| b.dump()),
            "error": self.error,
            "history": { "prompts": self.prompts(cx).len(), "active": self.walk.index },
            "activity": self.activity(cx),
            "background": self.background(cx).iter().map(|(t, _)| &t.label).collect::<Vec<_>>(),
        });
        if let (Popup::Mode, Some(fields)) = (self.open, dump.as_object_mut()) {
            let at = MODES[self.mode_at()].as_str();
            fields.insert("modeCursor".into(), format!("composer:mode:{at}").into());
        }
        let drawer = self.drawer.read(cx);
        if let (false, Some(fields)) = (drawer.is_empty(), dump.as_object_mut()) {
            fields.insert("drawer".into(), drawer.dump(cx));
        }
        // Only a tab that carries docs says so, so every other composer's dump reads as before.
        let docs = self.chips(cx);
        if let (false, Some(fields)) = (docs.is_empty(), dump.as_object_mut()) {
            let docs = docs.iter().map(|c| {
                json!({
                    "path": c.path,
                    "label": c.title,
                    "role": c.role,
                    "suggested": c.suggested,
                })
            });
            fields.insert("docs".into(), docs.collect::<Vec<_>>().into());
        }
        dump
    }

    fn notice_view(
        &self,
        notice: &Notice,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let t = tokens(cx);
        let arrow = icon(Key::ArrowDown, Size::Xs).for_control(Size::Sm, window);
        let model = self.session.clone();
        let pull = move |label: &str, primary: bool, disabled: bool, cx: &App| {
            let model = model.clone();
            let b = Button::new("composer:pull")
                .relative()
                .when(primary, |b| b.icon(arrow.clone()))
                .label(label.to_string())
                .small()
                .on_click(move |_, _, cx| {
                    if let Some(model) = &model {
                        model.update(cx, |m, cx| m.pull_now(cx));
                    }
                });
            let b = if primary {
                primary_button(b, disabled, cx)
            } else {
                b.disabled(disabled)
            };
            tracked("composer:pull", b)
        };
        let line = || {
            div()
                .mb(zpx(8.))
                .flex()
                .items_center()
                .gap(zpx(6.))
                .px(zpx(4.))
                .typed(Type::Meta)
                .text_color(t.ink_dim)
        };
        let dot = |c| div().size(zpx(6.)).rounded_full().bg(c);
        match notice {
            Notice::Behind { count, device, at } => {
                let rev = self
                    .entry(cx)
                    .and_then(|e| e.sync.as_ref())
                    .map(|s| s.remote_rev);
                let line = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .map(|el| match *count {
                        0 => el.child("New from\u{a0}"),
                        n => el
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(format!("{n} new {}", noun(n))),
                            )
                            .child("\u{a0}from\u{a0}"),
                    })
                    .child(
                        div()
                            .truncate()
                            .font_family(fonts::MONO)
                            .text_color(t.ink)
                            .child(device.clone()),
                    )
                    .children(
                        at.map(|at| div().child(format!("\u{a0}· {}", format::relative_time(at)))),
                    );
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.))
                    .rounded_t(zpx(8.))
                    .border_b_1()
                    .border_color(t.info.opacity(0.3))
                    .bg(t.info.opacity(0.1))
                    .py(zpx(6.))
                    .pl(zpx(12.))
                    .pr(zpx(6.))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(dot(t.info))
                    .child(line)
                    .child(pull("Load", true, false, cx))
                    .child(tracked(
                        "composer:dismiss",
                        div()
                            .id("composer:dismiss")
                            .relative()
                            .size(zpx(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dismissed = rev;
                                cx.notify();
                            }))
                            .child(icon(Key::Close, Size::Xs)),
                    ))
                    .into_any_element()
            }
            Notice::Retry { count, seconds } => {
                let what = if *count > 0 {
                    turns(*count)
                } else {
                    "new turns".into()
                };
                line()
                    .child(dot(t.info))
                    .child(format!("Couldn't pull {what} · retrying in {seconds}s"))
                    .child(pull("now", false, false, cx))
                    .into_any_element()
            }
            Notice::Syncing { count } => line()
                .child(icon(Key::Loading, Size::Xs))
                .child(format!(
                    "Syncing {} · keep typing, send waits",
                    turns(*count)
                ))
                .into_any_element(),
            Notice::Synced { device } => line()
                .child(icon(Key::Check, Size::Xs).text_color(t.info))
                .child(format!("Synced with {device}"))
                .into_any_element(),
            Notice::Guard {
                count,
                device,
                syncing,
            } => {
                let added = if *count > 0 {
                    turns(*count)
                } else {
                    "to this session".into()
                };
                let label = if *count > 0 {
                    format!("Pull {}", turns(*count))
                } else {
                    "Pull".into()
                };
                div()
                    .mb(zpx(8.))
                    .flex()
                    .flex_col()
                    .gap(zpx(6.))
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(t.warn.opacity(0.4))
                    .bg(t.warn.opacity(0.05))
                    .px(zpx(12.))
                    .py(zpx(10.))
                    .typed(Type::Ui)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.))
                            .text_color(t.ink)
                            .child(dot(t.warn))
                            .child("This session moved on from another client"),
                    )
                    .child(div().text_color(t.ink_dim).child(format!(
                        "{device} added {added} while you were drafting. Pull them in first so your message answers the latest state. Your draft stays."
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.))
                            .child(pull(&label, true, *syncing, cx))
                            .child(tracked(
                                "composer:send-anyway",
                                Button::new("composer:send-anyway")
                                    .relative()
                                    .label("Send anyway")
                                    .small()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send(false, false, window, cx)
                                    })),
                            )),
                    )
                    .into_any_element()
            }
        }
    }
}

fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn png_bytes(image: &Image, svg: gpui::SvgRenderer) -> Option<Vec<u8>> {
    if image.format == ImageFormat::Png {
        return Some(image.bytes.clone());
    }
    let decoded = image.to_image_data(svg).ok()?;
    let size = decoded.size(0);
    let mut rgba = decoded.as_bytes(0)?.to_vec();
    // GPUI decodes to BGRA.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let (w, h) = (
        u32::try_from(size.width.0).ok()?,
        u32::try_from(size.height.0).ok()?,
    );
    hyprlayer_client::attachments::encode_png(w, h, &rgba)
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let entry = self.entry(cx);
        let busy = entry.is_some_and(|e| store::is_busy(&e.view));
        let sync = entry.and_then(|e| e.sync.as_ref());
        let notice = self.sync_notice(cx);
        let guard = sync.is_some_and(|s| s.phase == SyncPhase::Guard);
        let blocked = sync.is_some_and(|s| !s.can_send());
        let text = self.text(cx);
        let pending_arg = complete::match_prompt(&text, &self.offered())
            .and_then(|(p, typed)| complete::pending_arg(p, &typed, self.project()));
        let can_submit = !text.trim().is_empty() || !self.attachments.is_empty();
        let asking = self.question.is_some();
        let menu = self.menu(cx);
        if let Some((_, rows)) = &menu {
            self.menu.active = self.menu.active.min(rows.len().saturating_sub(1));
        }
        let open = menu.is_some();
        let behind = matches!(notice, Some(Notice::Behind { .. }));
        let above = notice
            .as_ref()
            .filter(|_| !behind)
            .map(|n| self.notice_view(n, window, cx));
        let strip = notice
            .as_ref()
            .filter(|_| behind)
            .map(|n| self.notice_view(n, window, cx));
        let banner = self.handoff(cx).map(|b| self.handoff_view(b, cx));
        let dropdown = menu.map(|(trigger, rows)| {
            let active = self.menu.active;
            let title = match trigger.kind {
                TriggerKind::Command => "SKILLS & COMMANDS",
                TriggerKind::File => "FILES",
            };
            let items = rows.iter().enumerate().map(|(i, s)| {
                let id = format!("composer:suggestion:{i}");
                let label = match trigger.kind {
                    TriggerKind::Command => format!("{}{}", s.sigil, s.label),
                    TriggerKind::File => s.label.clone(),
                };
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .px(zpx(12.))
                        .py(zpx(6.))
                        .cursor_pointer()
                        .map(|el| match i == active {
                            true => el.bg(t.accent.opacity(0.15)),
                            false => el.hover(move |s| s.bg(t.edge.opacity(0.5))),
                        })
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            if *hovered && this.menu.active != i {
                                this.menu.active = i;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| this.apply(i, window, cx)))
                        .child(div().flex_shrink_0().text_color(t.ink).child(label))
                        .when(!s.detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim)
                                    .child(s.detail.clone()),
                            )
                        })
                        .when_some(s.badge, |el, badge| {
                            el.child(
                                div()
                                    .ml_auto()
                                    .rounded(zpx(4.))
                                    .bg(t.edge.opacity(0.6))
                                    .px(zpx(4.))
                                    .typed(Type::Label)
                                    .text_color(t.ink_dim)
                                    .child(badge.to_uppercase()),
                            )
                        }),
                )
            });
            div()
                .absolute()
                .bottom_full()
                .left_0()
                .mb(zpx(4.))
                .w_full()
                .max_w(zpx(448.))
                .rounded(zpx(8.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_lg()
                .typed(Type::Body)
                .map(keep_clear)
                .child(
                    div()
                        .border_b_1()
                        .border_color(t.edge.opacity(0.6))
                        .px(zpx(12.))
                        .py(zpx(6.))
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(title),
                )
                .child(
                    div()
                        .id("composer:menu")
                        .max_h(zpx(256.))
                        .overflow_y_scroll()
                        .py(zpx(4.))
                        .when(rows.is_empty(), |el| {
                            el.child(
                                div()
                                    .px(zpx(12.))
                                    .py(zpx(8.))
                                    .text_color(t.ink_dim)
                                    .child("Searching…"),
                            )
                        })
                        .children(items),
                )
        });
        let files = (!self.attachments.is_empty()).then(|| {
            let removes = (0..self.attachments.len()).map(|i| {
                let id = format!("composer:attachment:{i}:remove");
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if i < this.attachments.len() {
                                this.attachments.remove(i);
                            }
                            cx.notify();
                        }))
                        .child(icon(Key::Close, Size::Xs)),
                )
            });
            tracked(
                "composer:attachments",
                div()
                    .id("composer:attachments")
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(6.))
                    .child(attachments(&self.attachments, cx))
                    .child(
                        div()
                            .flex()
                            .gap(zpx(4.))
                            .text_color(t.ink_dim)
                            .children(removes),
                    ),
            )
        });
        let docs = self.chips(cx);
        let doc_chips = (!docs.is_empty()).then(|| {
            tracked(
                "composer:doc-chips",
                div()
                    .id("composer:doc-chips")
                    .relative()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(zpx(6.))
                    .children(docs.into_iter().map(|chip| doc_chip(chip, &t, cx))),
            )
        });
        // One `space-y-1.5 px-3 pt-2.5` wrapper, so the chips sit 6 above the attachment cards.
        let staged = (doc_chips.is_some() || files.is_some()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(6.))
                .px(zpx(12.))
                .pt(zpx(10.))
                .children(doc_chips)
                .children(files)
        });
        let paste = cx.weak_entity();
        // Tauri's composer: `text-body leading-5`, a 20px line whatever the text size.
        let input = Textarea::new(&self.input)
            .appearance(false)
            .bordered(false)
            .typed(Type::Body)
            .line_height(zpx(20.))
            .disabled(asking)
            .on_paste(move |item, _, cx| {
                paste
                    .update(cx, |this, cx| this.paste(item, cx))
                    .unwrap_or(false)
            });
        let now = format::now_ms();
        let status = self
            .activity_bar
            .read(cx)
            .is_shown()
            .then(|| self.activity_bar.clone());
        let tasks = self.background(cx).to_vec();
        let chip = (!tasks.is_empty()).then(|| self.background_popover(&tasks, now, cx));
        let started = self.session.is_some();
        let send_title = match (started, busy) {
            (false, _) => "Start session",
            (true, true) => "Queue message",
            (true, false) => "Send",
        };
        let sendable = can_submit && pending_arg.is_none() && !asking && !blocked && !self.starting;
        let focused = self
            .input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let border = match (guard, behind, focused) {
            (true, _, _) => t.warn.opacity(0.5),
            (false, true, true) => t.info.opacity(0.6),
            (false, true, false) => t.info.opacity(0.4),
            (false, false, true) => t.accent.opacity(0.5),
            (false, false, false) => t.edge,
        };
        let tile = |id: &'static str| {
            div()
                .id(id)
                .relative()
                .size(zpx(32.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(6.))
        };
        let ghost = |id: &'static str| {
            tile(id)
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
        };
        let (mode_bg, mode_ink) = mode_tone(self.stage, &t);
        let mode_tile = tracked(
            "composer:mode",
            tile("composer:mode")
                .bg(mode_bg)
                .text_color(mode_ink)
                .when(!started, |el| el.cursor_pointer().hover(|s| s.opacity(0.8)))
                .child(icon(mode_icon(self.stage), Size::Md)),
        );
        let mode = match started {
            true => mode_tile.into_any_element(),
            false => self
                .menu_popover(Popup::Mode, menu_tile(mode_tile), Anchor::BottomLeft, cx)
                .into_any_element(),
        };
        let goal = tracked(
            "composer:goal",
            ghost("composer:goal")
                .tooltip(|window, cx| Tooltip::new("Run until a goal is met").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| this.goal(window, cx)))
                .child(icon(Key::Goal, Size::Md)),
        );
        let ready = matches!(self.handoff(cx), Some(handoff::Banner::Ready(_)));
        let clear = started.then(|| {
            let tip = match ready {
                true => "Clear context and resume from the handoff doc",
                false => "Clear context, ending this conversation to start fresh",
            };
            let button = match ready {
                true => tile("composer:clear")
                    .cursor_pointer()
                    .text_color(t.warn_ink)
                    .border_1()
                    .border_color(t.warn.opacity(0.5))
                    .hover(move |s| s.bg(t.warn.opacity(0.1))),
                false => ghost("composer:clear"),
            };
            tracked(
                "composer:clear",
                button
                    .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Clear)))
                    .child(icon(Key::Clear, Size::Md)),
            )
        });
        let attach_tile = tracked(
            "composer:attach",
            ghost("composer:attach")
                .tooltip(|window, cx| Tooltip::new("Attach context").build(window, cx))
                .child(icon(Key::Add, Size::Md)),
        );
        let attach = self.menu_popover(
            Popup::Attach,
            menu_tile(attach_tile),
            Anchor::BottomRight,
            cx,
        );
        let stop = busy.then(|| {
            tracked(
                "composer:stop",
                tile("composer:stop")
                    .cursor_pointer()
                    .border_1()
                    .border_color(t.bad.opacity(0.4))
                    .bg(t.bad.opacity(0.1))
                    .text_color(t.bad)
                    .hover(move |s| s.bg(t.bad.opacity(0.2)))
                    .tooltip(|window, cx| {
                        Tooltip::new("Stop the current turn (interrupt, then force-stop if it doesn't respond)")
                            .build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.update_session(cx, |m, cx| m.stop(cx));
                    }))
                    .child(icon(Key::Stop, Size::Md)),
            )
        });
        let send = tracked(
            "composer:send",
            tile("composer:send")
                .map(|el| match sendable {
                    true => el
                        .cursor_pointer()
                        .bg(t.accent)
                        .text_color(t.accent_ink)
                        .hover(move |s| s.bg(t.accent.opacity(0.9)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.submit(false, window, cx)),
                        ),
                    false => el.bg(t.edge.opacity(0.7)).text_color(t.ink_dim),
                })
                .tooltip(move |window, cx| Tooltip::new(send_title).build(window, cx))
                .child(icon(
                    if self.starting {
                        Key::Loading
                    } else {
                        Key::Send
                    },
                    Size::Md,
                )),
        );
        div().px(zpx(16.)).pb(zpx(16.)).pt(zpx(8.)).child(
            div()
                .relative()
                .mx_auto()
                .w(relative(0.9))
                .flex()
                .flex_col()
                .map(keep_clear)
                .when_some(self.error.clone(), |el, e| {
                    el.child(div().mb(zpx(8.)).typed(Type::Ui).text_color(t.bad).child(e))
                })
                .when_some(banner, |el, b| el.child(b))
                .when_some(self.question.clone(), |el, q| el.child(q))
                .when_some(above, |el, n| el.child(n))
                .children(crate::features::session_extras::above_composer(
                    &self.prompts,
                    &self.offered(),
                    self.project(),
                    &text,
                    Self::set_text,
                    cx,
                ))
                .when_some(status, |el, bar| el.child(bar))
                .child(tracked(
                    "composer:box",
                    div()
                        .id("composer")
                        .relative()
                        .flex()
                        .flex_col()
                        .rounded(zpx(8.))
                        .border_1()
                        .border_color(border)
                        .bg(t.panel_2)
                        .key_context("Composer")
                        .capture_action(cx.listener(move |this, _: &MoveUp, _, cx| {
                            if open {
                                let n = this.menu(cx).map_or(0, |(_, r)| r.len()).max(1);
                                this.menu.active = (this.menu.active + n - 1) % n;
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .capture_action(cx.listener(move |this, _: &MoveDown, _, cx| {
                            if open {
                                let n = this.menu(cx).map_or(0, |(_, r)| r.len()).max(1);
                                this.menu.active = (this.menu.active + 1) % n;
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .capture_action(cx.listener(move |this, _: &Enter, window, cx| {
                            if open && this.menu(cx).is_some_and(|(_, r)| !r.is_empty()) {
                                cx.stop_propagation();
                                this.apply(this.menu.active, window, cx);
                            }
                        }))
                        .capture_action(cx.listener(move |this, _: &IndentInline, window, cx| {
                            if open && this.menu(cx).is_some_and(|(_, r)| !r.is_empty()) {
                                cx.stop_propagation();
                                this.apply(this.menu.active, window, cx);
                            }
                        }))
                        // A menu closes before Esc reaches the turn.
                        .capture_action(cx.listener(move |this, _: &Escape, _, cx| {
                            match (this.open, open) {
                                (Popup::None, false) => return,
                                (Popup::None, true) => {
                                    this.menu.dismissed = this.trigger(cx).map(|t| t.key())
                                }
                                _ => this.open = Popup::None,
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        // With no turn to stop, Esc goes on to `Dismiss`, as `LeadDock`'s minimize hears it.
                        .on_action(cx.listener(|this, _: &Escape, _, cx| {
                            if !this.interrupt(cx) {
                                cx.propagate();
                            }
                        }))
                        .child(self.drawer.clone())
                        .when_some(strip, |el, s| el.child(s))
                        .when_some(dropdown, |el, d| el.child(d))
                        .when_some(staged, |el, c| el.child(c))
                        .child(
                            div()
                                .flex()
                                .items_end()
                                .gap(zpx(4.))
                                .pr(zpx(4.))
                                .child(div().flex_shrink_0().pb(zpx(4.)).pl(zpx(4.)).child(mode))
                                .child(tracked(
                                    "composer:input",
                                    div()
                                        .relative()
                                        .flex_1()
                                        .min_w_0()
                                        // The textarea pads 10/8 itself; Tauri's is 12/10.
                                        .px(zpx(2.))
                                        .py(zpx(2.))
                                        .typed(Type::Body)
                                        .child(input),
                                ))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap(zpx(4.))
                                        .pb(zpx(4.))
                                        .when_some(pending_arg, |el, arg| {
                                            el.child(
                                                div()
                                                    .typed(Type::Meta)
                                                    .text_color(t.ink_dim)
                                                    .child(format!("‹{arg}›")),
                                            )
                                        })
                                        .when_some(chip, |el, c| el.child(c))
                                        .child(goal)
                                        .when_some(clear, |el, c| el.child(c))
                                        .child(attach)
                                        .when_some(stop, |el, s| el.child(s))
                                        .child(send),
                                ),
                        ),
                )),
        )
    }
}

/// `RoleIcon`: a research or plan doc takes its stage's glyph, anything else the doc glyph.
fn role_icon(role: &str) -> Key {
    match role {
        "research" => mode_icon(Stage::Research),
        "plan" => mode_icon(Stage::Plan),
        _ => Key::Doc,
    }
}

/// `WorkstreamDocChips`' chip. Tests click a plan's by `plan-chip:<path>`.
fn doc_chip(chip: DocChip, t: &Tokens, cx: &mut Context<Composer>) -> impl IntoElement {
    let DocChip {
        path,
        title,
        role,
        suggested,
    } = chip;
    let id = match role.as_str() {
        "plan" => format!("plan-chip:{path}"),
        _ => format!("doc-chip:{path}"),
    };
    let (ink, ink_dim) = (t.ink, t.ink_dim);
    let open = path.clone();
    let detach_id = format!("doc-detach:{path}");
    let tip = match suggested {
        true => "Dismiss suggestion",
        false => "Detach from this tab",
    };
    let detach = tracked(
        detach_id.clone(),
        div()
            .id(SharedString::from(detach_id))
            .relative()
            .flex_none()
            .size(zpx(20.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(4.))
            .hover(move |s| s.bg(t.edge).text_color(ink))
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ComposerEvent::DetachDoc(path.clone()))
            }))
            .child(icon(Key::Close, Size::Xs)),
    );
    let tag = suggested.then(|| {
        let tag_id = format!("doc-suggested:{open}");
        tracked(
            tag_id.clone(),
            div()
                .id(SharedString::from(tag_id))
                .relative()
                .flex_none()
                .px(zpx(4.))
                .py(zpx(2.))
                .rounded(zpx(4.))
                .typed(Type::UiSm)
                .text_color(t.ink_dim.opacity(0.6))
                .child("Suggested"),
        )
    });
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(4.))
            // `py-1` around a 16.875 line, plus the border.
            .h(zpx(27.))
            .pl(zpx(6.))
            .pr(zpx(2.))
            .max_w(zpx(224.))
            .rounded(zpx(6.))
            .border_1()
            .when(suggested, |el| el.border_dashed())
            .border_color(match suggested {
                true => t.edge.opacity(0.7),
                false => t.edge,
            })
            .bg(t.panel_2)
            .cursor_pointer()
            .typed(Type::Ui)
            .text_color(ink_dim)
            .hover(move |s| s.text_color(ink))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(ComposerEvent::OpenDoc(open.clone()))))
            .child(
                div()
                    .flex_none()
                    .text_color(t.accent)
                    .child(icon(role_icon(&role), Size::Xs)),
            )
            .child(div().min_w_0().truncate().child(title))
            .children(tag)
            .child(detach),
    )
}

fn stage_label(stage: Stage) -> &'static str {
    match stage {
        Stage::Research => "Research",
        Stage::Plan => "Plan",
        Stage::Implement => "Implement",
        Stage::Validate => "Validate",
        _ => "General",
    }
}

/// `startSession`: opens the session, launches its harness, and hands back both its row and the
/// live stream so `SessionModel` consumes it directly without cancelling and re-opening.
/// A launch that fails still binds the tab, as `startSession` does: the session records the exit.
#[allow(clippy::too_many_arguments)]
async fn start(
    client: Arc<RpcClient>,
    workstream: Workstream,
    stage: Stage,
    launch: Option<Launch>,
    input: String,
    attached_docs: Vec<String>,
    prompt_name: Option<String>,
    with_meta: bool,
) -> Result<(ActiveSession, super::model::PreOpenedStream), WireError> {
    let launch = match launch {
        Some(launch) => launch,
        None => Launch::from_settings(client.get_app_settings().await.ok().as_ref()),
    };
    let request = StreamRequest::StartStageSession {
        workstream_id: workstream.id.clone(),
        stage,
        input,
        attached_docs,
        opts: StreamStartOpts {
            harness: Some(launch.harness),
            model: launch.model,
            effort: launch.effort,
            permission_mode: launch.permission,
            prompt_name,
            ..StreamStartOpts::default()
        },
        echo_user_messages: true,
        with_meta,
        all_partials: false,
    };
    let (response, stream_id, events) = client.open_session_stream(request).await?;
    let StreamResponse::StartStageSession { session, .. } = response else {
        let _ = client.cancel_stream(stream_id).await;
        return Err(WireError::protocol(
            "start_stage_session was answered with another command's response",
        ));
    };
    if let Err(e) = client.launch_and_converse(session.id.clone()).await {
        log::warn!("session {} failed to launch: {}", session.id, e.message);
    }
    let stream = super::model::PreOpenedStream {
        client,
        stream_id,
        events,
        harness: session.harness,
        permission_mode: session.requested_permission_mode.or(launch.permission),
    };
    Ok((
        ActiveSession {
            session,
            workstream,
            background_pending: false,
        },
        stream,
    ))
}
