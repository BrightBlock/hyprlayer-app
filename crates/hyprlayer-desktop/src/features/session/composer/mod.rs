//! The composer, `SessionChat.tsx`'s send box: Enter sends or queues behind a turn, cmd/ctrl-Enter
//! steers, Esc interrupts, Stop hands queued messages back; `/` and `@` menus, attachments, a
//! draft per session, and the sync guard.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, IntoElement, Subscription,
    Task as GpuiTask, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::Attachment;
use hyprlayer_core::docs::vocab::DocType;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::skills::SlashCommand;
use hyprlayer_models::{Harness, Session, Stage, Workstream};
use hyprlayer_proto::WireError;
use hyprlayer_ui::input::{InputEvent, TextareaState};
use hyprlayer_ui::theme::tokens;
use serde_json::{json, Value};

use super::activity::Clock;
use super::drafts::{self, Drafts};
use super::drawer::{Drawer, DrawerEvent};
use super::handoff;
use super::history::Nav;
use super::model::{SessionModel, SessionNotice};
use super::question::Question;
use super::store::{self, SessionEntry};
use crate::connection::{self, Connection};
use crate::events::Topic;
use crate::features::goals::{Launch, StartRequest};
use crate::format;
use crate::io::Io;
use crate::query::{fetch, Query};
use crate::tabs::tree::HANDOFF;

mod activity_bar;
mod attachments;
mod commands;
mod input;
mod menus;
mod view;

use activity_bar::{ActivityBarView, Notice};
pub(crate) use menus::{mode_icon, mode_tone};
use menus::{Menu, Popup, MODES};

/// Called while the composer is updated, so it is handed the stage rather than reading it.
pub type LaunchFor = std::rc::Rc<dyn Fn(Stage, &App) -> Option<Launch>>;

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
    /// `/model`, `/effort`, `/permissions`: the status bar's menu, open.
    Menu(crate::features::statusbar::Menu),
    /// `/plan`: the status bar's pick, made.
    Pick(crate::status_controls::Pick),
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

pub type LibraryDump = std::rc::Rc<dyn Fn(&App) -> Option<Value>>;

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
    /// The library dialog's dump callback while it is open.
    pub library: Option<LibraryDump>,
    /// The workstream's `/` commands and the app settings (custom prompts, default harness),
    /// re-read on every reconnect.
    slash: Entity<Query<String, Vec<SlashCommand>>>,
    settings: Entity<Query<(), AppSettings>>,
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
                cx.observe(&slash, |_, _, cx| cx.notify()),
                cx.observe(&settings, |_, _, cx| cx.notify()),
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
            slash,
            settings,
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

    #[cfg(test)]
    pub(crate) fn question_for_test(&self) -> Option<Entity<Question>> {
        self.question.clone()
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

    pub fn stage(&self) -> Stage {
        self.stage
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
            "library": self.library.as_ref().and_then(|dump| dump(cx)),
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{look, ThemeMode};
    use crate::config::Config;
    use gpui::{
        div, point, px, InteractiveElement as _, Modifiers, ParentElement as _, Pixels, Render,
        ScrollDelta, ScrollEvent, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
        TestAppContext, VisualTestContext,
    };
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::skills::SlashKind;
    use hyprlayer_models::{Stage, Workstream, WorkstreamStatus, WorktreeMode};
    use hyprlayer_ui::theme;

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Host {
        composer: Entity<Composer>,
        behind: ScrollHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("behind-transcript")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.behind)
                        .children((0..40).map(|i| div().h(px(40.)).child(format!("line {i}")))),
                )
                .child(self.composer.clone())
        }
    }

    struct TestComposer<'a> {
        composer: Entity<Composer>,
        behind: ScrollHandle,
        vcx: &'a mut VisualTestContext,
        _dir: TempDir,
    }

    impl TestComposer<'_> {
        fn draw(&mut self) {
            self.vcx.run_until_parked();
            self.vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            self.vcx.run_until_parked();
            self.vcx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            self.vcx.run_until_parked();
        }

        fn press(&mut self, keystrokes: &str) {
            self.vcx.simulate_keystrokes(keystrokes);
            self.draw();
        }

        fn active_row_visible(&self) -> (usize, Pixels, Pixels) {
            self.composer.read_with(&*self.vcx, |c, _| {
                let active = c.menu.active;
                let viewport = c.menu.scroll.bounds();
                let offset = c.menu.scroll.offset();
                let row = c
                    .menu
                    .scroll
                    .bounds_for_item(active)
                    .expect("active row bounds");
                let top = row.top() + offset.y;
                let bottom = row.bottom() + offset.y;
                assert!(
                    top >= viewport.top() && bottom <= viewport.bottom(),
                    "active row {active} ({top:?}..{bottom:?}) outside viewport ({:?}..{:?}), offset={:?}",
                    viewport.top(),
                    viewport.bottom(),
                    offset.y,
                );
                (active, offset.y, c.menu.scroll.max_offset().y)
            })
        }
    }

    fn setup(cx: &mut TestAppContext) -> TestComposer<'_> {
        let root = std::env::temp_dir().join(format!("hl-composer-test-{}", uuid::Uuid::new_v4()));
        let dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.composer".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let look = look(ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::keymap::bind(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let drafts = cx.new(|_| Drafts::load(&paths.config, io.clone()));
        let ws = Workstream {
            id: "ws-1".into(),
            project_path: "/repo".into(),
            title: "t".into(),
            slug: "t".into(),
            branch: "main".into(),
            worktree_path: "/repo".into(),
            base_branch: "main".into(),
            worktree_mode: WorktreeMode::Existing,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            parent_workstream_id: None,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: 0.,
            updated_at: 0.,
            archived_at: None,
        };
        let behind = ScrollHandle::new();
        let behind_for_host = behind.clone();
        let (host, vcx) = cx.add_window_view(|window, cx| {
            let composer = cx.new(|cx| {
                Composer::new(
                    None,
                    Stage::General,
                    "draft-1",
                    ws,
                    connection,
                    io,
                    drafts,
                    window,
                    cx,
                )
            });
            Host {
                composer,
                behind: behind_for_host,
            }
        });
        let composer = host.read_with(vcx, |h, _| h.composer.clone());
        let mut t = TestComposer {
            composer,
            behind,
            vcx,
            _dir: dir,
        };
        t.draw();
        t
    }

    /// A peer that says hello and answers `list_slash_commands` with `commands`, anything else
    /// with an error.
    fn scripted_server(io: &Io, commands: Vec<SlashCommand>) -> Arc<RpcClient> {
        use hyprlayer_proto::{Outcome, PROTOCOL_VERSION};
        use hyprlayer_server::rpc::{Request, Response};
        use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
        io.handle().block_on(async move {
            let (ours, theirs) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let (rd, wr) = tokio::io::split(theirs);
                let (mut reader, mut writer) = (FrameReader::new(rd), FrameWriter::new(wr));
                let _ = reader.next_control().await;
                let hello = Control::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    build: None,
                    version: None,
                    features: Vec::new(),
                    stream_window: None,
                };
                let _ = writer.write_control(&hello).await;
                while let Ok(Some(control)) = reader.next_control().await {
                    let Control::Request { id, body } = control else {
                        continue;
                    };
                    let outcome = match body {
                        Request::ListSlashCommands { .. } => {
                            Outcome::Ok(Response::ListSlashCommands(commands.clone()))
                        }
                        _ => Outcome::Err(WireError::internal("not scripted")),
                    };
                    let _ = writer
                        .write_control(&Control::Response { id, outcome })
                        .await;
                }
            });
            RpcClient::connect(ours).await.expect("the peer says hello")
        })
    }

    fn menu_rows(t: &mut TestComposer) -> Vec<String> {
        t.composer.read_with(&*t.vcx, |c, cx| {
            c.menu(cx)
                .map(|(_, rows)| rows.into_iter().map(|r| r.value).collect())
                .unwrap_or_default()
        })
    }

    /// The events a send emitted, by name.
    fn sent(t: &mut TestComposer, draft: &str) -> Vec<String> {
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = seen.clone();
        let composer = t.composer.clone();
        let _sub = t.vcx.update(|_, cx| {
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                log.borrow_mut().push(match event {
                    ComposerEvent::Menu(menu) => format!("menu:{menu:?}"),
                    ComposerEvent::Pick(pick) => format!("pick:{pick:?}"),
                    ComposerEvent::Clear => "clear".into(),
                    ComposerEvent::Goal(start) => format!("goal:{:?}", start.text),
                    ComposerEvent::Sent => "sent".into(),
                    _ => "other".into(),
                })
            })
        });
        t.composer.update_in(t.vcx, |c, window, cx| {
            c.set_draft(draft, window, cx);
            c.submit(false, window, cx);
        });
        t.draw();
        let seen = seen.borrow().clone();
        seen
    }

    #[gpui::test]
    fn built_in_commands_run_in_the_app(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        assert_eq!(sent(&mut t, "/model"), ["menu:Model"]);
        assert_eq!(sent(&mut t, "/effort"), ["menu:Effort"]);
        assert_eq!(sent(&mut t, "/permissions"), ["menu:Permission"]);
        assert_eq!(sent(&mut t, "/plan"), ["pick:Permission(Plan)"]);
        assert_eq!(sent(&mut t, "/clear"), ["clear"]);
        assert_eq!(
            sent(&mut t, "/goal ship the parser"),
            [r#"goal:Some("ship the parser")"#]
        );
        let text = t.composer.read_with(&*t.vcx, |c, cx| c.text(cx));
        assert_eq!(text, "", "a command the app ran leaves no draft");
    }

    #[gpui::test]
    fn a_terminal_only_command_is_refused_not_sent(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        assert!(sent(&mut t, "/vim").is_empty());
        let (text, error) = t
            .composer
            .read_with(&*t.vcx, |c, cx| (c.text(cx), c.error.clone()));
        assert_eq!(text, "/vim", "the draft stays");
        assert_eq!(
            error.as_deref(),
            Some("/vim only works in the Claude Code terminal UI.")
        );
    }

    /// Enter on a refused command leaves the draft as typed, without the newline Enter inserted.
    #[gpui::test]
    fn enter_on_a_refused_command_leaves_the_draft_as_typed(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        t.composer
            .update_in(t.vcx, |c, window, cx| c.type_text("/vim", window, cx));
        t.draw();
        t.press("escape");
        t.press("enter");
        let (text, error) = t
            .composer
            .read_with(&*t.vcx, |c, cx| (c.text(cx), c.error.clone()));
        assert_eq!(
            error.as_deref(),
            Some("/vim only works in the Claude Code terminal UI.")
        );
        assert_eq!(text, "/vim");
        t.press("shift-enter");
        let text = t.composer.read_with(&*t.vcx, |c, cx| c.text(cx));
        assert_eq!(text, "/vim\n", "shift-enter still breaks the line");
    }

    /// A tab nobody picked for starts on the default harness, so its `/` list is that harness's.
    #[gpui::test]
    fn an_unpicked_tab_lists_the_default_harness_commands(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        let mut settings = AppSettings::default();
        settings.providers.default_harness = Some("opencode".into());
        t.composer.update(t.vcx, |c, cx| {
            c.settings.update(cx, |q, cx| q.seed(settings, cx))
        });
        t.composer
            .update_in(t.vcx, |c, window, cx| c.type_text("/", window, cx));
        t.draw();
        let rows = menu_rows(&mut t);
        assert!(rows.iter().any(|r| r == "undo"), "{rows:?}");
        assert!(!rows.iter().any(|r| r == "rewind"), "{rows:?}");
    }

    /// Esc closes the `/` menu for that token only: deleted and typed again, it opens.
    #[gpui::test]
    fn a_dismissed_menu_opens_again_once_its_token_is_retyped(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        let mut settings = AppSettings::default();
        settings.providers.default_harness = Some("opencode".into());
        t.composer.update(t.vcx, |c, cx| {
            c.settings.update(cx, |q, cx| q.seed(settings, cx))
        });
        t.composer
            .update_in(t.vcx, |c, window, cx| c.type_text("/", window, cx));
        t.draw();
        assert!(!menu_rows(&mut t).is_empty(), "/ opens the menu");
        t.press("escape");
        assert!(menu_rows(&mut t).is_empty(), "Esc closes it");
        t.press("backspace");
        assert_eq!(t.composer.read_with(&*t.vcx, |c, cx| c.text(cx)), "");
        t.composer
            .update_in(t.vcx, |c, window, cx| c.type_text("/", window, cx));
        t.draw();
        assert!(!menu_rows(&mut t).is_empty(), "a retyped / opens it again");
    }

    /// A composer built while the server was down lists `/` commands once the link is back.
    #[gpui::test]
    fn command_menu_fills_again_after_a_reconnect(cx: &mut TestAppContext) {
        // The scripted server answers on the io thread.
        cx.executor().allow_parking();
        let mut t = setup(cx);
        t.composer
            .update_in(t.vcx, |c, window, cx| c.type_text("/dep", window, cx));
        t.draw();
        assert!(
            menu_rows(&mut t).is_empty(),
            "no server, no project commands"
        );

        let (connection, io) = t
            .composer
            .read_with(&*t.vcx, |c, _| (c.connection.clone(), c.io.clone()));
        let client = scripted_server(
            &io,
            vec![SlashCommand {
                name: "deploy".into(),
                description: "Ship it".into(),
                source: "project".into(),
                kind: SlashKind::Command,
            }],
        );
        connection.update(t.vcx, |c, cx| c.attach_for_test(client, cx));
        for _ in 0..50 {
            t.draw();
            if !menu_rows(&mut t).is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(menu_rows(&mut t), vec!["deploy".to_string()]);
    }

    #[gpui::test]
    fn file_menu_scrolls_with_arrows_and_mouse_wheel(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        let files: Vec<String> = (0..20)
            .map(|i| format!("src/features/session/file_{i:02}.rs"))
            .collect();
        t.composer.update_in(t.vcx, |c, window, cx| {
            c.type_text("@", window, cx);
            c.set_files_for_test("", files, cx);
        });
        t.draw();

        let (active, offset, max) = t.active_row_visible();
        assert_eq!(active, 0);
        assert_eq!(offset, px(0.));
        assert!(max > px(0.), "20 rows should overflow the 256px menu");

        // Move selection past the visible rows (~8 rows fit in 256px).
        for _ in 0..12 {
            t.press("down");
        }
        let (active, offset_after_down, _) = t.active_row_visible();
        assert_eq!(active, 12);
        assert!(
            offset_after_down < px(0.),
            "arrowing past visible rows should scroll the menu down, got {offset_after_down:?}"
        );

        // Move to the last row and wrap back to the top.
        for _ in 0..7 {
            t.press("down");
        }
        let (active, offset_bottom, max) = t.active_row_visible();
        assert_eq!(active, 19);
        assert_eq!(offset_bottom, -max);

        t.press("down");
        let (active, offset_wrapped, _) = t.active_row_visible();
        assert_eq!(active, 0);
        assert_eq!(offset_wrapped, px(0.));

        // Wrap upward from row 0 to the last row, then move up past the viewport top.
        t.press("up");
        let (active, offset_up_wrap, max) = t.active_row_visible();
        assert_eq!(active, 19);
        assert_eq!(offset_up_wrap, -max);

        for _ in 0..10 {
            t.press("up");
        }
        let (active, offset_up, _) = t.active_row_visible();
        assert_eq!(active, 9);
        assert!(
            offset_up > offset_up_wrap,
            "arrowing up past visible rows should scroll upward ({offset_up_wrap:?} -> {offset_up:?})"
        );

        // Mouse wheel over the menu scrolls the menu and not the pane behind it.
        let menu_bounds = t.composer.read_with(&*t.vcx, |c, _| c.menu.scroll.bounds());
        let menu_before = t
            .composer
            .read_with(&*t.vcx, |c, _| c.menu.scroll.offset().y);
        let behind_before = t.behind.offset().y;
        t.vcx.simulate_event(ScrollEvent {
            position: menu_bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-90.))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            ..ScrollEvent::default()
        });
        t.draw();
        let menu_after = t
            .composer
            .read_with(&*t.vcx, |c, _| c.menu.scroll.offset().y);
        assert!(
            menu_after < menu_before,
            "scroll wheel down should move menu offset ({menu_before:?} -> {menu_after:?})"
        );
        assert_eq!(
            t.behind.offset().y,
            behind_before,
            "scrolling the menu must not scroll the transcript behind it"
        );
    }

    #[gpui::test]
    fn command_menu_scrolls_and_resets_when_query_changes(cx: &mut TestAppContext) {
        let mut t = setup(cx);
        let commands: Vec<SlashCommand> = (0..20)
            .map(|i| SlashCommand {
                name: format!("cmd-{i:02}"),
                description: format!("Command number {i}"),
                source: "builtin".into(),
                kind: SlashKind::Command,
            })
            .collect();
        t.composer.update_in(t.vcx, |c, window, cx| {
            c.slash.update(cx, |q, cx| q.seed(commands, cx));
            c.type_text("/", window, cx);
        });
        t.draw();

        for _ in 0..12 {
            t.press("down");
        }
        let (active, offset, _) = t.active_row_visible();
        assert_eq!(active, 12);
        assert!(offset < px(0.));

        // Narrowing the query resets active row and scroll position to the top.
        t.composer.update_in(t.vcx, |c, window, cx| {
            c.type_text("cmd-", window, cx);
        });
        t.draw();
        let (active, offset, _) = t.active_row_visible();
        assert_eq!(active, 0);
        assert_eq!(offset, px(0.));
    }
}
