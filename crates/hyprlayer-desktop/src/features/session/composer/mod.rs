use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, IntoElement, Subscription,
    Task as GpuiTask, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::Attachment;
use hyprlayer_core::agents::AgentFile;
use hyprlayer_core::docs::vocab::DocType;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::skills::SlashCommand;
use hyprlayer_models::{Harness, PermissionMode, Session, Stage, Workstream};
use hyprlayer_proto::WireError;
use hyprlayer_ui::input::{InputEvent, TextareaState};
use hyprlayer_ui::theme::tokens;
use serde_json::{Value, json};

use super::activity::Clock;
use super::drafts::{self, Drafts};
use super::drawer::{Drawer, DrawerEvent};
use super::handoff;
use super::history::Nav;
use super::lead_sign_in;
use super::model::{SessionModel, SessionNotice};
use super::question::Question;
use super::store::{self, SessionEntry, Timing};
use super::transcript::image_cache::ImageCache;
use crate::connection::{self, Connection};
use crate::events::Topic;
use crate::features::goals::{Launch, StartRequest};
use crate::format;
use crate::io::Io;
use crate::navigation::SignIns;
use crate::query::{Query, fetch};
use crate::tabs::tree::HANDOFF;

mod activity_bar;
mod agents;
mod attachments;
mod commands;
mod input;
mod menus;
mod view;

use activity_bar::{ActivityBarView, Notice};
pub use agents::{AgentBlock, ResolvedChatAgent};
use menus::{MODES, Menu, Popup};
pub(crate) use menus::{mode_icon, mode_tone};

pub(crate) const LEAD_HINT: &str = "Ask the Lead to start, check or land work…";
pub(crate) const LEAD_OFF: &str = "lead_disabled";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentOverrides {
    pub harness: Option<Harness>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<PermissionMode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerLaunch {
    pub normal: Launch,
    pub agent_overrides: AgentOverrides,
}

/// Called while the composer is updated, so it is handed the stage rather than reading it.
pub type LaunchFor = std::rc::Rc<dyn Fn(Stage, &App) -> Option<ComposerLaunch>>;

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
    NotStarted,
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
    /// `/model`, `/effort`, `/permissions`: the status bar's menu, open.
    Menu(crate::status_controls::Menu),
    /// `/plan`: the status bar's pick, made.
    Pick(crate::status_controls::Pick),
    AgentChanged(Option<ResolvedChatAgent>),
    DismissDefaultAgent,
    EditAgents,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Current,
    Past,
}

impl EventEmitter<ComposerEvent> for Composer {}

pub type LibraryDump = std::rc::Rc<dyn Fn(&App) -> Option<Value>>;

pub struct Composer {
    /// `None` until the first send starts one (`handleStart`).
    session: Option<Entity<SessionModel>>,
    /// The agent mode a start launches in; fixed once a session runs.
    stage: Stage,
    /// What the tab's status-bar picks start on, read at the start; with none, Settings.
    launch: Option<LaunchFor>,
    starting: bool,
    panel: Option<Panel>,
    attempt: Option<input::Attempt>,
    clearing: bool,
    after_clear: Option<Timing>,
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
    tray: attachments::TrayThumbs,
    /// The library dialog's dump callback while it is open.
    pub library: Option<LibraryDump>,
    /// The workstream's `/` commands and the app settings (custom prompts, default harness),
    /// re-read on every reconnect.
    slash: Entity<Query<String, Vec<SlashCommand>>>,
    settings: Entity<Query<(), AppSettings>>,
    agents: Entity<Query<Option<String>, Vec<AgentFile>>>,
    menu: Menu,
    question: Option<Entity<Question>>,
    error: Option<crate::error::UiError>,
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
    hovered_token: Option<Range<usize>>,
    default_agent_dismissed: bool,
    default_agent_applied: bool,
    person_typed: bool,
    suppress_typed_flag: bool,
    had_chat_agent: bool,
    last_active_agent: Option<ResolvedChatAgent>,
    allow_network_for: Option<(String, Harness)>,
    allow_network_focus: FocusHandle,
    session_row: Option<Session>,
    /// The session row's; the entry learns it only once its stream attaches.
    harness: Option<Harness>,
    clock: Clock,
    activity_bar: Entity<ActivityBarView>,
    drawer: Entity<Drawer>,
    _file_search: Option<GpuiTask<()>>,
    _keep_returned: Option<GpuiTask<()>>,
    _tick: Option<GpuiTask<()>>,
    _subscriptions: Vec<Subscription>,
    _session: Vec<Subscription>,
}

impl Composer {
    /// `draft` keys the unsent text: the session's id, or the unstarted tab's.
    #[expect(clippy::too_many_arguments)]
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
        let (draft, draft_tokens) = {
            let store = drafts.read(cx);
            (
                store.get(&draft_key).to_string(),
                store.get_tokens(&draft_key),
            )
        };
        let initial_content = Self::content_from_draft(&draft, &draft_tokens);
        let had_initial_tokens = !initial_content.tokens().is_empty();
        let person_typed = !draft.is_empty();
        let input = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true);
            if !draft.is_empty() {
                input.set_value(initial_content, window, cx);
                input.set_selected_range(draft.len()..draft.len(), cx);
            }
            input
        });
        let drawer = cx.new(|cx| Drawer::new(workstream.worktree_path.clone(), cx));
        let activity_bar = cx.new(|_| ActivityBarView::default());
        let slash = cx.new(|cx| {
            let fetch = fetch(|c, id| async move { c.list_slash_commands(id).await });
            Query::new(
                workstream.id.clone(),
                &[],
                fetch,
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let settings = cx.new(|cx| {
            let fetch = fetch(|c, ()| async move { c.get_bootstrap().await.map(|b| b.settings) });
            let topics = &[Topic::Bootstrap, Topic::Settings];
            Query::new((), topics, fetch, connection.clone(), io.clone(), cx)
        });
        let agents = cx.new(|cx| {
            let fetch = fetch(|c, path| async move { c.list_agent_files(path).await });
            let topics = &[Topic::Bootstrap, Topic::Settings, Topic::Worktree];
            let mut query = Query::new(
                Some(workstream.worktree_path.clone()),
                topics,
                fetch,
                connection.clone(),
                io.clone(),
                cx,
            );
            query.reread_on_focus(|_| Duration::ZERO, cx);
            query
        });
        let owner = cx.entity_id();
        let subscriptions = vec![
            cx.on_release(move |_, cx| ImageCache::release_owner(cx, owner)),
            cx.subscribe(&drawer, |_, _, event: &DrawerEvent, cx| {
                let DrawerEvent::ShowAsk(item) = event;
                cx.emit(ComposerEvent::ShowAsk(item.clone()));
            }),
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.changed(cx),
                    InputEvent::PressEnter { secondary, shift } if !shift => {
                        let timing = match secondary {
                            true => Timing::Now,
                            false => Timing::NextStep,
                        };
                        this.submit(timing, window, cx)
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &drafts,
                window,
                |this, _, replaced: &drafts::Replaced, window, cx| {
                    if replaced.key == this.draft_key
                        && (replaced.text != this.text(cx)
                            || replaced.tokens != this.draft_tokens(cx))
                    {
                        let content = Self::content_from_draft(&replaced.text, &replaced.tokens);
                        this.set_content(content, replaced.text.len(), window, cx);
                    }
                },
            ),
            cx.observe(&slash, |_, _, cx| cx.notify()),
            cx.observe_in(&settings, window, |this, _, window, cx| {
                this.forget_lead_off(cx);
                this.follow_hint(window, cx);
                this.maybe_apply_default_agent(window, cx);
                this.sync_agent_change(cx);
                cx.notify();
            }),
            cx.observe_in(&agents, window, |this, _, window, cx| {
                this.sync_renamed_tokens(window, cx);
                this.reconcile_running_helper_tokens(window, cx);
                this.maybe_apply_default_agent(window, cx);
                this.sync_agent_change(cx);
                cx.notify();
            }),
            cx.subscribe(&connection, |this, _, notice: &connection::Notice, cx| {
                if matches!(notice, connection::Notice::Connected) {
                    this.reconnected(cx);
                }
            }),
        ];
        let mut this = Self {
            session: None,
            stage,
            launch: None,
            starting: false,
            panel: None,
            attempt: None,
            clearing: false,
            after_clear: None,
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
            tray: attachments::TrayThumbs::default(),
            library: None,
            slash,
            settings,
            agents,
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
            hovered_token: None,
            default_agent_dismissed: false,
            default_agent_applied: false,
            person_typed,
            suppress_typed_flag: false,
            had_chat_agent: session.is_none() && had_initial_tokens,
            last_active_agent: None,
            allow_network_for: None,
            allow_network_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            session_row: None,
            harness: None,
            clock: Clock::default(),
            activity_bar,
            drawer,
            _file_search: None,
            _keep_returned: None,
            _tick: None,
            _subscriptions: subscriptions,
            _session: Vec::new(),
        };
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
        let key = drafts::key(&target, model.read(cx).id());
        self.carry_draft(key, window, cx);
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
            cx.subscribe_in(&model, window, |this, _, notice, window, cx| match notice {
                SessionNotice::Returned => this.take_returned(window, cx),
                SessionNotice::Failed(error) => {
                    this.error = Some(error.clone());
                    cx.notify();
                }
                SessionNotice::ErrorCleared if this.error.take().is_some() => cx.notify(),
                _ => {}
            }),
            cx.observe_global_in::<SignIns>(window, |this, window, cx| {
                let target = this.connection.read(cx).target().name();
                if lead_sign_in::landed_on(&target, cx) && this.lead_signed_out(cx) {
                    this.retry_lead(window, cx);
                }
            }),
        ];
        self.drawer
            .update(cx, |d, cx| d.follow(Some(model.clone()), cx));
        self.session = Some(model);
        self.end_walk();
        self.clock = Clock::default();
        self.follow_model(cx);
        self.take_returned(window, cx);
    }

    pub fn set_docs(&mut self, docs: DocSource) {
        self.docs = Some(docs);
    }

    /// `WorkstreamDocChips`' docs, less any the composer already stages (`suggestDocToShell`).
    pub(super) fn chips(&self, cx: &App) -> Vec<DocChip> {
        match (&self.session, &self.docs) {
            (None, Some(source)) => source(self.stage, cx)
                .into_iter()
                .filter(|c| !self.attachments.iter().any(|a| a.path == c.path))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn set_session(&mut self, session: &Session, cx: &mut Context<Self>) {
        self.session_row = Some(session.clone());
        self.set_harness(session.harness);
        self.drawer.update(cx, |d, cx| d.set_session(session, cx));
        self.sync_activity(cx);
        cx.notify();
    }

    pub fn set_harness(&mut self, harness: Harness) {
        self.harness = Some(harness);
    }

    /// Back to an unstarted tab's composer, keeping the mode it ran in.
    pub fn detach(&mut self, draft: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.connection.read(cx).target().name();
        let key = drafts::key(&target, draft);
        let old = std::mem::replace(&mut self.draft_key, key.clone());
        let text = if self.session.is_some() && !self.input.read(cx).tokens().is_empty() {
            let plain = self.serialized_running_text(cx);
            let caret = plain.len();
            self.input.update(cx, |s, cx| {
                s.set_value(
                    hyprlayer_ui::input::InputContent::new(plain.clone()),
                    window,
                    cx,
                );
                s.set_selected_range(caret..caret, cx);
            });
            plain
        } else {
            self.text(cx)
        };
        let tokens = self.draft_tokens(cx);
        self.drafts.update(cx, |d, _| {
            d.set_with_tokens(&old, "", Vec::new());
            d.set_with_tokens(&key, &text, tokens);
        });
        self.session = None;
        self.session_row = None;
        self.attempt = None;
        self.drawer.update(cx, |d, cx| d.follow(None, cx));
        self._session.clear();
        self.question = None;
        self.error = None;
        self.dismissed = None;
        self.hovered = None;
        self.hovered_token = None;
        self.end_walk();
        self.harness = None;
        self.allow_network_for = None;
        self.had_chat_agent = !self.input.read(cx).tokens().is_empty();
        self.person_typed = !text.is_empty();
        self.default_agent_applied = false;
        self.clock = Clock::default();
        self.open = Popup::None;
        self._tick = None;
        self.activity_bar.update(cx, |b, cx| b.set(None, cx));
        self.sync_agent_change(cx);
        cx.notify();
    }

    fn carry_draft(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.draft_key, key.clone());
        if old == key {
            return;
        }
        let typed = self.text(cx);
        let typed_tokens = self.draft_tokens(cx);
        let (kept, kept_tokens) = {
            let store = self.drafts.read(cx);
            (store.get(&key).to_string(), store.get_tokens(&key))
        };
        let (text, tokens) = match kept.is_empty() || drafts::holds(&typed, &kept) {
            true => (typed.clone(), typed_tokens.clone()),
            false => {
                let (joined, mut shifted_typed) =
                    drafts::ahead_of_with_tokens([kept.as_str()], &typed, &typed_tokens);
                let leading_trim = kept.len() - kept.trim_start().len();
                let mut combined: Vec<drafts::DraftToken> = kept_tokens
                    .into_iter()
                    .filter_map(|t| {
                        let start = t.start.checked_sub(leading_trim)?;
                        let end = t.end.checked_sub(leading_trim)?;
                        let next = drafts::DraftToken {
                            key: t.key,
                            name: t.name,
                            start,
                            end,
                        };
                        next.matches_text(&joined).then_some(next)
                    })
                    .collect();
                combined.append(&mut shifted_typed);
                (joined, combined)
            }
        };
        self.drafts.update(cx, |d, _| {
            d.set_with_tokens(&old, "", Vec::new());
            d.set_with_tokens(&key, &text, tokens.clone());
        });
        if text != typed || tokens != typed_tokens {
            let content = Self::content_from_draft(&text, &tokens);
            self.set_content(content, text.len(), window, cx);
        }
    }

    pub fn set_panel(&mut self, panel: Option<Panel>, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = panel;
        self.follow_hint(window, cx);
    }

    fn forget_lead_off(&mut self, cx: &App) {
        let settings = self.settings.read(cx).last();
        let on = settings.is_some_and(|s| s.agent_control.lead().enabled);
        self.error.take_if(|e| on && e.code == LEAD_OFF);
    }

    fn follow_hint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hint = self.hint(cx);
        self.input
            .update(cx, |i, cx| i.set_placeholder(hint, window, cx));
    }

    fn hint(&self, cx: &App) -> &'static str {
        let reaches_lead = match &self.session {
            Some(model) => self.panel.is_some() || model.read(cx).is_lead(),
            None => {
                let settings = self.settings.read(cx).last();
                self.panel.is_some() && settings.is_none_or(|s| s.agent_control.lead().enabled)
            }
        };
        match reaches_lead {
            true => LEAD_HINT,
            false => "",
        }
    }

    pub fn waiting(&self) -> bool {
        self.starting || self.after_clear.is_some()
    }

    pub fn hold(&mut self, cx: &mut Context<Self>) {
        self.clearing = true;
        cx.notify();
    }

    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clearing = false;
        if let Some(timing) = self.after_clear.take() {
            self.submit(timing, window, cx);
        }
        cx.notify();
    }

    pub fn release_unsent(&mut self, error: crate::error::UiError, cx: &mut Context<Self>) {
        self.clearing = false;
        self.after_clear = None;
        self.error = Some(error);
        self.sync_activity(cx);
        cx.notify();
    }

    pub fn sends_after_clear(&self) -> bool {
        self.after_clear.is_some()
    }

    pub(super) fn entry<'a>(&self, cx: &'a App) -> Option<&'a SessionEntry> {
        self.session.as_ref()?.read(cx).entry()
    }

    pub(super) fn update_session<R>(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SessionModel, &mut Context<SessionModel>) -> R,
    ) -> Option<R> {
        self.session.as_ref().map(|m| m.update(cx, f))
    }

    pub(super) fn client(&self, cx: &App) -> Option<Arc<RpcClient>> {
        self.connection.read(cx).client()
    }

    /// Runs `call` on the io thread and hands its result back on the UI thread.
    pub(super) fn rpc<T: Send + 'static>(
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
                    .map(|model| cx.new(|cx| Question::new(model, p, cx)));
            }
            None if self.question.is_some() => self.question = None,
            _ => {}
        }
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

    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub fn cycle_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Stage> {
        self.session.is_none().then(|| {
            let next = MODES
                .iter()
                .position(|m| *m == self.stage)
                .map_or(Stage::General, |at| MODES[(at + 1) % MODES.len()]);
            self.pick_mode(next, window, cx);
            next
        })
    }

    pub fn set_launch(&mut self, launch: LaunchFor) {
        self.launch = Some(launch);
    }

    pub fn has_launch(&self) -> bool {
        self.launch.is_some()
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

    pub(super) fn handoff(&self, cx: &App) -> Option<handoff::Banner> {
        // The Lead leaves a full context to its harness's auto-compact.
        self.session.as_ref().filter(|m| !m.read(cx).is_lead())?;
        handoff::banner(self.entry(cx)?, self.handoff_doc(cx), self.nudge_dismissed)
    }

    pub(super) fn handoff_view(
        &self,
        banner: handoff::Banner,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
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
                            m.send_message(handoff::COMMAND.into(), Vec::new(), None, cx)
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
            "stage": self.stage.as_str(),
            "attachments": self.attachments,
            "library": self.library.as_ref().and_then(|dump| dump(cx)),
            "menu": menu.map(|(trigger, rows)| {
                let mut m = json!({
                    "kind": format!("{:?}", trigger.kind),
                    "query": trigger.query,
                    "active": self.menu.active,
                    "rows": rows.iter().map(|r| {
                        let shown = match &r.kind {
                            super::complete::SuggestionKind::Agent { name, .. } => name.as_str(),
                            _ => r.value.as_str(),
                        };
                        format!("{}{}", r.sigil, shown)
                    }).collect::<Vec<_>>(),
                });
                if rows
                    .iter()
                    .any(|r| matches!(r.kind, super::complete::SuggestionKind::Agent { .. }))
                    && let Some(obj) = m.as_object_mut()
                {
                    obj.insert(
                        "details".into(),
                        rows.iter()
                            .map(|r| r.detail.as_str())
                            .collect::<Vec<_>>()
                            .into(),
                    );
                }
                m
            }),
            "notice": notice.as_ref().map(Notice::kind),
            "question": self.question.as_ref().map(|q| q.read(cx).dump(cx)),
            "handoff": self.handoff(cx).map(|b| b.dump()),
            "error": self.error.as_ref().map(crate::error::UiError::line),
            "history": { "prompts": self.prompts(cx).len(), "active": self.walk.index },
            "activity": self.activity(cx),
            "background": self.background(cx).iter().map(|(t, _)| &t.label).collect::<Vec<_>>(),
        });
        if let (Some(count), Some(fields)) = (
            notice.as_ref().and_then(Notice::count),
            dump.as_object_mut(),
        ) {
            fields.insert("noticeCount".into(), count.into());
        }
        if let (Popup::Mode, Some(fields)) = (self.open, dump.as_object_mut()) {
            let at = MODES[self.mode_at()].as_str();
            fields.insert("modeCursor".into(), format!("composer:mode:{at}").into());
        }
        let hint = self.input.read(cx).presentation().placeholder().to_string();
        if let (false, Some(fields)) = (hint.is_empty(), dump.as_object_mut()) {
            fields.insert("hint".into(), hint.into());
        }
        if let (Some(_), Some(fields)) = (self.after_clear, dump.as_object_mut()) {
            fields.insert("sendsAfterClear".into(), true.into());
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
        let tokens = self.draft_tokens(cx);
        if let (false, Some(fields)) = (tokens.is_empty(), dump.as_object_mut()) {
            let chips: Vec<Value> = tokens
                .iter()
                .map(|t| {
                    json!({
                        "key": t.key,
                        "name": t.name,
                        "start": t.start,
                        "end": t.end,
                    })
                })
                .collect();
            fields.insert("agentChips".into(), chips.into());
        }
        if let (Some(block), Some(fields)) = (self.agent_block(cx), dump.as_object_mut()) {
            fields.insert(
                "agentBlock".into(),
                json!({
                    "message": block.message,
                    "removable": block.removable,
                    "canAllowNetwork": block.can_allow_network,
                }),
            );
        }
        if self.allow_network_for.is_some()
            && let Some(fields) = dump.as_object_mut()
        {
            fields.insert("allowNetwork".into(), true.into());
        }
        dump
    }
}
