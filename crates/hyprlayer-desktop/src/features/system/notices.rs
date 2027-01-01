//! Notifications runtime events earn: a goal's transitions (`goalBridge.ts`) and an agent's own
//! `notify_user`, `request_attention` and asks (`agentControlBridge.ts`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use gpui::{App, Context, Entity, Global, Task};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::{GoalStatus, LogCursor, PtyAgentState, SessionState, UiRequest};

use crate::features::goals::notice::{self, Change};
use crate::features::session::ask;
use crate::features::session::store;
use crate::features::session::tab::SessionTab;
use crate::features::session::tools::{self, Naming};
use crate::features::terminal::TerminalView;
use crate::features::terminal::engine_label;
use crate::navigation::{Navigation, Route};
use crate::notifications::{self, By, Source};
use crate::notify::{About, Ask, Target};
use crate::tabs::seed::{pty_tab, running};
use crate::tabs::tree::{LEAD_CHAT, SESSION, TabSpec};

/// The last change per live goal, so a notice reads one transition.
#[derive(Default)]
struct Seen(HashMap<String, Change>);

impl Global for Seen {}

#[derive(Default)]
struct Told(HashSet<String>);

impl Global for Told {}

pub(crate) fn told(terminal: &str, cx: &App) -> bool {
    cx.try_global::<Told>()
        .is_some_and(|told| told.0.contains(terminal))
}

pub(crate) fn tell(terminal: &str, cx: &mut App) {
    cx.default_global::<Told>().0.insert(terminal.to_string());
}

pub(crate) fn untell(terminal: &str, cx: &mut App) {
    cx.default_global::<Told>().0.remove(terminal);
}

pub(crate) fn untell_all(cx: &mut App) {
    cx.default_global::<Told>().0.clear();
}

const NEEDS: [&str; 5] = [
    "needs permission",
    "has a question",
    "needs a reply",
    "needs you",
    "was not resumed",
];
const HELD: usize = 32;
const NAMED_WITHIN: Duration = Duration::from_secs(3);
const CHECK_WITHIN: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct Unposted {
    held: VecDeque<Notice>,
    checking: Option<Task<()>>,
    naming: Option<Task<()>>,
}

struct Notice {
    workstream: String,
    title: String,
    body: String,
    about: About,
    ask: Option<Ask>,
    server_named: bool,
    view_posts: bool,
    unnamed: bool,
}

impl Notice {
    fn new(workstream: &str, title: &str, body: String, about: About, ask: Option<Ask>) -> Self {
        Self {
            workstream: workstream.into(),
            title: title.into(),
            body,
            about,
            server_named: ask.as_ref().is_some_and(|a| a.request.is_some()),
            view_posts: ask.is_some(),
            ask,
            unnamed: false,
        }
    }
}

#[derive(PartialEq)]
enum Known {
    Yes,
    NotYet,
    Unnamed,
    Never,
}

fn asking(state: PtyAgentState) -> bool {
    matches!(
        state,
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
    )
}

async fn still_open(client: &RpcClient, about: &About, ask: &Ask) -> bool {
    let open = async {
        match about {
            About::Session { session_id } => {
                let read = client.list_session_turns(session_id.clone(), LogCursor::Tail, 1);
                let open = read.await.ok().and_then(|page| page.open_request_ids);
                open.is_none_or(|open| match &ask.request {
                    Some(asked) => open.contains(asked),
                    None => !open.is_empty(),
                })
            }
            About::Terminal { terminal_id } => {
                client.list_pty_agents(None).await.map_or(true, |agents| {
                    agents
                        .iter()
                        .any(|a| a.terminal_id == *terminal_id && asking(a.state))
                })
            }
            _ => true,
        }
    };
    // WHY: an ask that can't be checked is better told than lost.
    tokio::time::timeout(CHECK_WITHIN, open)
        .await
        .unwrap_or(true)
}

impl Navigation {
    pub(crate) fn notify_runtime(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        match event {
            RuntimeEvent::GoalChanged {
                goal_id,
                session_id,
                workstream_id,
                status,
                step,
                pause_reason,
                end_reason,
                reason,
                ..
            } => {
                let change = Change {
                    status: *status,
                    step: *step,
                    pause_reason: *pause_reason,
                    end_reason: *end_reason,
                    reason: reason.clone(),
                };
                self.goal_changed(goal_id, session_id, workstream_id, change, cx);
            }
            RuntimeEvent::PtyAgentChanged {
                terminal_id, state, ..
            } if !asking(*state) => untell(terminal_id, cx),
            RuntimeEvent::UiRequested {
                request:
                    UiRequest::Notify {
                        workstream_id,
                        title,
                        body,
                        session_id,
                        terminal_id,
                        about,
                        asking,
                        ..
                    },
            } => {
                let about = (session_id
                    .clone()
                    .map(|session_id| About::Session { session_id }))
                .or(terminal_id
                    .clone()
                    .map(|terminal_id| About::Terminal { terminal_id }))
                .or(about.clone().map(About::from))
                .unwrap_or(About::Workstream);
                let tool = asking.as_ref().and_then(|a| a.tool.as_deref());
                let named = tool.and_then(|t| Some((t, body.strip_prefix(t)?.trim())));
                let body = named.map_or(body.clone(), |(tool, target)| {
                    tools::asked_line(tool, target, Naming::default())
                });
                let ask = asking.as_ref().map(|a| Ask {
                    request: a.request.clone(),
                });
                let notice = Notice {
                    view_posts: session_id.is_some() || terminal_id.is_some(),
                    ..Notice::new(workstream_id, title, body, about, ask)
                };
                self.announce(notice, cx);
            }
            _ => {}
        }
    }

    /// `onGoalChanged`: goal notices fire on every device, unless the session is in view.
    fn goal_changed(
        &mut self,
        goal: &str,
        session: &str,
        workstream: &str,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        let seen = &mut cx.default_global::<Seen>().0;
        let found = notice::notice(seen.get(goal), &change);
        if notice::ended(change.status) {
            seen.remove(goal);
        } else {
            seen.insert(goal.to_string(), change.clone());
        }
        let Some((title, body)) = found else {
            return;
        };
        let session_id = session.to_string();
        if !change.asks() {
            let about = About::Goal { session_id };
            let ask = (change.status == GoalStatus::Paused).then_some(Ask { request: None });
            return self.announce(Notice::new(workstream, &title, body, about, ask), cx);
        }
        // WHY: a server that announces asks sent this one.
        if self.server_announces_asks(cx) {
            return;
        }
        let tool = !body.is_empty() && !body.contains(char::is_whitespace);
        let body = match tool {
            true => tools::asked_line(&body, "", Naming::default()),
            false => body,
        };
        let (about, ask) = (About::Session { session_id }, Ask { request: None });
        self.announce(Notice::new(workstream, &title, body, about, Some(ask)), cx);
    }

    fn announce(&mut self, notice: Notice, cx: &mut Context<Self>) {
        if !self.wanted(&notice, cx) {
            return;
        }
        if self.unposted.checking.is_none() && self.known(&notice, cx) == Known::Yes {
            return self.agent_notice(&notice, cx);
        }
        let settled = self.workstreams.read(cx).settled();
        if self.workstream(&notice.workstream, cx).is_none() && settled {
            // WHY: a read that landed before this workstream was made would drop it.
            self.workstreams.update(cx, |q, cx| q.invalidate(cx));
        }
        let held = &mut self.unposted.held;
        if held.len() == HELD {
            log::warn!("too many notices wait for their workstream; dropping the oldest");
            held.pop_front();
        }
        held.push_back(notice);
        self.post_held(cx);
    }

    pub(crate) fn post_held(&mut self, cx: &mut Context<Self>) {
        if self.unposted.held.is_empty() || self.unposted.checking.is_some() {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            return;
        };
        let (mut ready, mut unnamed) = (Vec::new(), false);
        for notice in std::mem::take(&mut self.unposted.held) {
            match self.known(&notice, cx) {
                Known::Yes => ready.push(notice),
                Known::Never => {}
                Known::Unnamed => {
                    unnamed = true;
                    self.unposted.held.push_back(notice);
                }
                Known::NotYet => self.unposted.held.push_back(notice),
            }
        }
        if unnamed && self.unposted.naming.is_none() {
            self.unposted.naming = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(NAMED_WITHIN).await;
                let _ = this.update(cx, |this, cx| {
                    this.unposted.naming = None;
                    this.unposted.held.iter_mut().for_each(|n| n.unnamed = true);
                    this.post_held(cx);
                });
            }));
        }
        if ready.is_empty() {
            return;
        }
        let checks: Vec<_> = (ready.iter())
            .map(|n| {
                let (client, about, ask) = (client.clone(), n.about.clone(), n.ask.clone());
                (self.services.io).spawn(async move {
                    match ask {
                        Some(ask) => still_open(&client, &about, &ask).await,
                        None => true,
                    }
                })
            })
            .collect();
        self.unposted.checking = Some(cx.spawn(async move |this, cx| {
            let mut open = Vec::with_capacity(checks.len());
            for check in checks {
                open.push(check.await.unwrap_or(true));
            }
            let _ = this.update(cx, |this, cx| {
                this.unposted.checking = None;
                for (notice, open) in ready.iter().zip(open) {
                    if open && this.wanted(notice, cx) {
                        this.agent_notice(notice, cx);
                    }
                }
                this.post_held(cx);
            });
        }));
    }

    fn known(&self, notice: &Notice, cx: &App) -> Known {
        let query = self.workstreams.read(cx);
        if self.workstream(&notice.workstream, cx).is_none() {
            let read = query.fresh(cx).is_some();
            return if read { Known::Never } else { Known::NotYet };
        }
        let Some(settings) = self.services.settings.read(cx).view() else {
            return Known::NotYet;
        };
        let titled = |id: &str| {
            (self.sessions.read(cx).last().into_iter().flatten()).any(|a| {
                a.session.id == id
                    && (a.session.lead || a.session.title.is_some() || !settings.tab_titles.enabled)
            })
        };
        match &notice.about {
            About::Session { session_id }
                if notice.server_named && !notice.unnamed && !titled(session_id) =>
            {
                Known::Unnamed
            }
            _ => Known::Yes,
        }
    }

    fn wanted(&self, notice: &Notice, cx: &App) -> bool {
        let ws = &notice.workstream;
        match &notice.about {
            // WHY: a view posts its own asks, and one on screen may still be attaching.
            About::Session { .. } | About::Terminal { .. } if !notice.view_posts => true,
            About::Session { session_id: id } => {
                !self.streams(id, cx) && !self.on_screen(id, ws, cx)
            }
            About::Terminal { terminal_id: id } => {
                let muted = notice.ask.is_some()
                    && (self.services.settings.read(cx).view())
                        .is_some_and(|s| !s.multiplexer.notify_on_blocked);
                !muted && !self.binds(id, cx) && !self.on_screen(id, ws, cx)
            }
            About::Goal { session_id } => !self.on_screen(session_id, ws, cx),
            About::MergeQueue { project_path } => !self.board_in_view(project_path, cx),
            About::Review { .. } | About::Workstream | About::Queue { .. } | About::Server => true,
        }
    }

    fn server_announces_asks(&self, cx: &App) -> bool {
        (self.services.connection.read(cx).client())
            .is_some_and(|client| client.server_features().ask_notices)
    }

    fn board_in_view(&self, project: &str, cx: &App) -> bool {
        notifications::window_active(cx)
            && self.route == Route::project(project)
            && self.lead_main_workstream(cx).is_none()
            && !self.in_practice(cx)
    }

    fn on_screen(&self, id: &str, workstream: &str, cx: &App) -> bool {
        let in_tab = || {
            (self.state.tabs.get(workstream).into_iter())
                .flat_map(|t| &t.tabs)
                .any(|t| running(&t.spec) == Some(id) && self.shows(workstream, t.id, cx))
        };
        let in_panel = || {
            self.shows(workstream, LEAD_CHAT, cx)
                && (self.leads.read(cx).last().into_iter().flatten()).any(|l| {
                    l.workstream_id.as_deref() == Some(workstream)
                        && l.session_id.as_deref() == Some(id)
                })
        };
        let in_past = || {
            (self.lead_main_view(cx).and_then(|v| SessionTab::of(&v)))
                .is_some_and(|chat| chat.read(cx).session_id() == Some(id))
        };
        notifications::window_active(cx) && (in_tab() || in_panel() || in_past())
    }

    /// `isStreamingSession`: an open model of it, in a tab or the Lead's dock.
    fn streams(&self, session: &str, cx: &App) -> bool {
        self.session_model(session, cx).is_some()
            || self
                .lead_model(cx)
                .is_some_and(|m| m.read(cx).id() == session)
    }

    /// `isTerminalBound`: a built terminal view holds it.
    fn binds(&self, terminal: &str, cx: &App) -> bool {
        self.terminal_view(terminal, cx).is_some()
    }

    fn terminal_view(&self, terminal: &str, cx: &App) -> Option<Entity<TerminalView>> {
        (self.tab_views().into_iter())
            .filter_map(|view| view.clone().downcast::<TerminalView>().ok())
            .find(|v| v.read(cx).terminal_id() == Some(terminal))
    }

    fn agent_notice(&self, notice: &Notice, cx: &mut Context<Self>) {
        let (workstream, about) = (&notice.workstream, &notice.about);
        let Some(ws) = self.workstream(workstream, cx) else {
            return;
        };
        let settings = self.services.settings.read(cx).view();
        let from_lead = ws.item.lead
            && match about {
                About::Session { session_id } | About::Goal { session_id } => {
                    let chat = TabSpec::keyed(SESSION, session_id.clone(), "");
                    self.is_lead_chat(workstream, &chat, cx)
                }
                About::Terminal { .. } => false,
                _ => true,
            };
        let project = self.project_name(&ws.item.project_path, cx);
        let by = match about {
            About::MergeQueue { .. }
            | About::Review { .. }
            | About::Queue { .. }
            | About::Server => By::TitleItself,
            _ if from_lead => By::Lead { project: &project },
            _ => By::Workstream(&ws.item.title),
        };
        let from = Source {
            id: &ws.item.id,
            by,
            about: about.clone(),
            ask: notice.ask.clone(),
        };
        if let (About::Terminal { terminal_id }, Some(_)) = (about, &notice.ask) {
            tell(terminal_id, cx);
        }
        let title = self.current_title(notice, cx);
        let body = notifications::brief(&notice.body).unwrap_or_default();
        notifications::post(settings.as_ref(), from, &title, body, cx);
    }

    // WHY: the server names a new session after its first ask, so its notice may lack the name.
    fn current_title(&self, notice: &Notice, cx: &App) -> String {
        let Some((name, need)) = NEEDS
            .iter()
            .find_map(|need| Some((notice.title.strip_suffix(need)?.trim_end(), need)))
        else {
            return notice.title.clone();
        };
        let current = match &notice.about {
            About::Session { session_id } if notice.server_named => {
                (self.sessions.read(cx).last().into_iter().flatten())
                    .find(|a| a.session.id == *session_id && !a.session.lead)
                    .and_then(|a| a.session.title.clone())
            }
            // WHY: the server calls a terminal with no title by its engine's id.
            About::Terminal { .. } => {
                let settings = self.services.settings.read(cx).view();
                Some(engine_label(name, settings.as_ref()))
            }
            _ => None,
        };
        format!("{} {need}", current.as_deref().unwrap_or(name))
    }

    pub(crate) fn dealt_with(&self, target: &Target, cx: &App) -> bool {
        if (self.services.connection.read(cx).live_generation()).is_none() {
            return false;
        }
        if let About::Review { message_id } = &target.about {
            return self.lead_reviews.read(cx).decided(message_id, cx);
        }
        let Some(ask) = &target.ask else {
            return false;
        };
        let ws = &target.workstream_id;
        let gone =
            (self.workstreams.read(cx).fresh(cx)).is_some() && self.workstream(ws, cx).is_none();
        gone || match &target.about {
            About::Session { session_id } => self.session_answered(session_id, ask, cx),
            About::Terminal { terminal_id } => self.terminal_answered(ws, terminal_id, cx),
            About::Goal { session_id } => (self.sessions.read(cx).fresh(cx)).is_some_and(|rows| {
                !(rows.iter()).any(|a| {
                    a.session.id == *session_id
                        && (a.session.goal.as_ref()).is_some_and(|g| g.status == GoalStatus::Paused)
                })
            }),
            _ => false,
        }
    }

    fn session_answered(&self, session: &str, ask: &Ask, cx: &App) -> bool {
        let model = (self.session_model(session, cx))
            .or_else(|| self.lead_model(cx).filter(|m| m.read(cx).id() == session));
        let decided = (ask.request.as_ref().zip(model)).is_some_and(|(request, model)| {
            (model.read(cx).entry()).is_some_and(|e| store::decided(&e.view, request))
        });
        decided
            || (self.sessions.read(cx).fresh(cx)).is_some_and(|rows| {
                !(rows.iter()).any(|a| {
                    a.session.id == session
                        && matches!(
                            a.session.state,
                            SessionState::AwaitingPermission | SessionState::AwaitingQuestion
                        )
                })
            })
    }

    fn terminal_answered(&self, ws: &str, terminal: &str, cx: &App) -> bool {
        let Some(rows) = self.services.ptys.read(cx).fresh(cx) else {
            return false;
        };
        let row = rows.iter().find(|a| a.terminal_id == terminal);
        if let Some(agent) = row.filter(|a| a.hooked) {
            return !asking(agent.state);
        }
        let asks = (self.terminal_view(terminal, cx)).map(|v| v.read(cx).asks());
        let has_tab = (self.state.tabs.get(ws).into_iter())
            .flat_map(|t| &t.tabs)
            .any(|t| running(&t.spec) == Some(terminal));
        match asks {
            Some(Some(asks)) => !asks,
            Some(None) => false,
            None => row.is_none() && !has_tab,
        }
    }
}

pub(crate) struct PendingTarget {
    target: Target,
    elapsed: Duration,
    waiting_since: Option<Instant>,
    _timer: Option<Task<()>>,
}

impl PendingTarget {
    fn notification(target: Target) -> Self {
        Self {
            target,
            elapsed: Duration::ZERO,
            waiting_since: None,
            _timer: None,
        }
    }

    fn bar(target: Target) -> Self {
        Self {
            target,
            elapsed: Duration::ZERO,
            waiting_since: None,
            _timer: None,
        }
    }
}

impl Navigation {
    pub(crate) fn cancel_pending_bar_target(&mut self) {
        if !self.applying_target
            && self
                .early_target
                .as_ref()
                .is_some_and(|pending| pending.target.server_id.is_some())
        {
            self.early_target = None;
        }
    }

    pub(crate) fn open_early_target(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.early_target.take() else {
            return;
        };
        if pending.target.server_id.is_none() {
            self.open_notification_target(pending.target, cx);
        } else {
            self.try_open_bar_target(pending, cx);
        }
    }

    fn waiting_for_sign_in(&self, cx: &App) -> bool {
        self.hosts.read(cx).prompt().is_some()
            || self.services.connection.read(cx).halted() == Some(crate::connection::Halt::SignIn)
    }

    fn park_bar_target(&mut self, mut pending: PendingTarget, cx: &mut Context<Self>) {
        if self.waiting_for_sign_in(cx) {
            if let Some(since) = pending.waiting_since.take() {
                pending.elapsed += since.elapsed();
            }
            pending._timer = None;
            self.early_target = Some(pending);
            return;
        }
        let limit = self.bar_target_wait_limit;
        let since = *pending.waiting_since.get_or_insert_with(Instant::now);
        let total = pending.elapsed + since.elapsed();
        if total >= limit {
            log::info!(
                "dropping pending bar open target after {}ms",
                total.as_millis()
            );
            return;
        }
        let remaining = limit - total;
        let wait = self.services.io.spawn(async move {
            tokio::time::sleep(remaining).await;
        });
        pending._timer = Some(cx.spawn(async move |this, cx| {
            let _ = wait.await;
            let _ = this.update(cx, |this, cx| this.open_early_target(cx));
        }));
        self.early_target = Some(pending);
    }

    fn query_ready<K: Clone + PartialEq + Send + 'static, T: Send + 'static>(
        query: &Entity<crate::query::Query<K, T>>,
        cx: &App,
    ) -> bool {
        let q = query.read(cx);
        q.current(cx).is_some() || (q.settled() && q.error().is_some())
    }

    fn target_ready(&self, target: &Target, cx: &App) -> bool {
        if self
            .services
            .connection
            .read(cx)
            .live_generation()
            .is_none()
        {
            return false;
        }
        if !Self::query_ready(&self.workstreams, cx)
            || !Self::query_ready(&self.services.bootstrap, cx)
        {
            return false;
        }
        match &target.about {
            About::Session { .. } | About::Goal { .. } => {
                Self::query_ready(&self.sessions, cx) && Self::query_ready(&self.leads, cx)
            }
            About::Terminal { .. } => Self::query_ready(&self.services.ptys, cx),
            About::Queue { .. } => Self::query_ready(&self.leads, cx),
            About::Workstream | About::MergeQueue { .. } | About::Review { .. } | About::Server => {
                true
            }
        }
    }

    fn switch_server_for_target(
        &mut self,
        server_id: String,
        target: Target,
        cx: &mut Context<Self>,
    ) {
        if self.updates.read(cx).busy() {
            log::info!("skipping server switch to {server_id} while desktop update is in progress");
            return;
        }
        if self.switching_server {
            return;
        }
        let config_dir = self
            .services
            .connection
            .read(cx)
            .config()
            .paths
            .config
            .clone();
        let open_arg = target.to_open_arg();
        self.switching_server = true;
        let switch = self.services.io.spawn(async move {
            tokio::task::spawn_blocking(move || {
                let change = if server_id == hyprlayer_client::hosts::LOCAL_PROFILE {
                    hyprlayer_client::hosts::HostsChange::Switch {
                        active: None,
                        local_profile: None,
                    }
                } else {
                    let file = hyprlayer_client::hosts::load(&config_dir);
                    if !file.hosts.iter().any(|h| h.destination == server_id) {
                        return Ok(None);
                    }
                    hyprlayer_client::hosts::HostsChange::Switch {
                        active: Some(server_id),
                        local_profile: None,
                    }
                };
                hyprlayer_client::hosts::update(&config_dir, &[change]).map(Some)
            })
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?
        });
        cx.spawn(async move |this, cx| {
            let outcome = switch.await;
            let _ = this.update(cx, |this, cx| {
                this.switching_server = false;
                match outcome {
                    Ok(Ok(Some(hyprlayer_client::hosts::UpdateOutcome::Saved(_)))) => {
                        crate::relaunch::relaunch_with_open(open_arg, cx);
                    }
                    Ok(Ok(None)) => {
                        log::warn!("ignoring open target for unknown server");
                    }
                    Ok(Ok(_)) => {
                        log::warn!("could not switch server for open target");
                    }
                    Ok(Err(e)) => {
                        log::warn!("failed to write hosts.json for open target: {e}");
                    }
                    Err(e) => {
                        log::warn!("server switch task failed: {e}");
                    }
                }
            });
        })
        .detach();
    }

    fn open_project_fallback(&mut self, project_path: Option<&str>, cx: &mut Context<Self>) {
        if let Some(project) = project_path.filter(|p| self.project(p, cx).is_some()) {
            self.uncover();
            self.go(Route::project(project), cx);
            cx.notify();
        }
    }

    fn server_matches_target(&self, wanted: &str, cx: &App) -> bool {
        match self.services.connection.read(cx).target() {
            hyprlayer_client::hosts::Target::Own
            | hyprlayer_client::hosts::Target::LocalProfile(_) => {
                wanted == hyprlayer_client::hosts::LOCAL_PROFILE
                    || wanted == self.services.connection.read(cx).target().profile_id()
            }
            hyprlayer_client::hosts::Target::Remote(host) => wanted == host.destination,
        }
    }

    pub(crate) fn open_target(&mut self, target: Target, cx: &mut Context<Self>) {
        self.early_target = None;
        if target.server_id.is_none() {
            self.open_notification_target(target, cx);
        } else {
            self.try_open_bar_target(PendingTarget::bar(target), cx);
        }
    }

    fn open_notification_target(&mut self, target: Target, cx: &mut Context<Self>) {
        if self.workstreams.read(cx).last().is_none() {
            self.early_target = Some(PendingTarget::notification(target));
            return;
        }
        self.applying_target = true;
        let ws = target.workstream_id;
        match target.about {
            About::MergeQueue { project_path } => {
                self.open_queue_item(&project_path, &ws, cx);
            }
            About::Queue {
                project_path,
                queue_item_id,
            } => {
                self.open_lead_queue(&project_path, queue_item_id.as_deref(), &ws, cx);
            }
            About::Server => {}
            about => {
                if self.workstream(&ws, cx).is_some() {
                    self.uncover();
                    match about {
                        About::Session { session_id } => {
                            self.open_asking_session(&ws, session_id, cx);
                        }
                        About::Terminal { terminal_id } => {
                            self.open_asking_terminal(&ws, &terminal_id, cx);
                        }
                        About::Goal { session_id } => {
                            self.open_asking_session(&ws, session_id, cx);
                            if !self.is_lead_workstream(&ws, cx) {
                                self.show_goal(cx);
                            }
                        }
                        About::Review { message_id } => {
                            self.open_workstream(&ws, cx);
                            (self.lead_reviews).update(cx, |r, cx| r.open_at(message_id, cx));
                        }
                        About::Workstream
                        | About::MergeQueue { .. }
                        | About::Queue { .. }
                        | About::Server => {
                            self.open_workstream(&ws, cx);
                            (self.lead_reviews).update(cx, |r, cx| r.open_for(&ws, cx));
                        }
                    }
                    cx.notify();
                }
            }
        }
        self.applying_target = false;
    }

    fn try_open_bar_target(&mut self, pending: PendingTarget, cx: &mut Context<Self>) {
        if let Some(wanted) = pending.target.server_id.as_deref()
            && !self.server_matches_target(wanted, cx)
        {
            self.switch_server_for_target(wanted.to_string(), pending.target, cx);
            return;
        }
        if matches!(pending.target.about, About::Server) {
            let show_hosts = {
                let conn = self.services.connection.read(cx);
                conn.halted().is_some()
                    || !matches!(
                        conn.status(),
                        crate::connection::Status::Connected { outdated: false }
                    )
            };
            if show_hosts {
                self.hosts.update(cx, |h, cx| h.show_dialog(cx));
            }
            cx.notify();
            return;
        }
        if !self.target_ready(&pending.target, cx) {
            self.park_bar_target(pending, cx);
            return;
        }
        let target = pending.target;
        self.applying_target = true;
        let mut ws = target.workstream_id;
        let fallback_project = target.project_path;
        match target.about {
            About::MergeQueue { project_path } => {
                self.open_queue_item(&project_path, &ws, cx);
            }
            About::Queue {
                project_path,
                queue_item_id,
            } => {
                self.open_lead_queue(&project_path, queue_item_id.as_deref(), &ws, cx);
            }
            About::Session { session_id } => {
                let resolved_project = if ws.is_empty() {
                    (self.sessions.read(cx).last().into_iter().flatten())
                        .find(|a| a.session.id == session_id)
                        .map(|a| {
                            ws = a.session.workstream_id.clone();
                            a.workstream.project_path.clone()
                        })
                } else {
                    None
                };
                if !ws.is_empty() && self.workstream(&ws, cx).is_some() {
                    self.uncover();
                    self.open_asking_session(&ws, session_id, cx);
                    cx.notify();
                } else {
                    self.open_project_fallback(
                        resolved_project.as_deref().or(fallback_project.as_deref()),
                        cx,
                    );
                }
            }
            About::Terminal { terminal_id } => {
                if ws.is_empty()
                    && let Some(found) = (self.services.ptys.read(cx).last().into_iter().flatten())
                        .find(|a| a.terminal_id == terminal_id)
                        .map(|a| a.workstream_id.clone())
                {
                    ws = found;
                }
                if !ws.is_empty() && self.workstream(&ws, cx).is_some() {
                    self.uncover();
                    self.open_asking_terminal(&ws, &terminal_id, cx);
                    cx.notify();
                } else {
                    self.open_project_fallback(fallback_project.as_deref(), cx);
                }
            }
            About::Goal { session_id } => {
                if !ws.is_empty() && self.workstream(&ws, cx).is_some() {
                    self.uncover();
                    self.open_asking_session(&ws, session_id, cx);
                    if !self.is_lead_workstream(&ws, cx) {
                        self.show_goal(cx);
                    }
                    cx.notify();
                } else {
                    self.open_project_fallback(fallback_project.as_deref(), cx);
                }
            }
            About::Review { message_id } => {
                if !ws.is_empty() && self.workstream(&ws, cx).is_some() {
                    self.uncover();
                    self.open_workstream(&ws, cx);
                    (self.lead_reviews).update(cx, |r, cx| r.open_at(message_id, cx));
                    cx.notify();
                } else {
                    self.open_project_fallback(fallback_project.as_deref(), cx);
                }
            }
            About::Workstream => {
                if !ws.is_empty() && self.workstream(&ws, cx).is_some() {
                    self.uncover();
                    self.open_workstream(&ws, cx);
                    (self.lead_reviews).update(cx, |r, cx| r.open_for(&ws, cx));
                    cx.notify();
                } else {
                    self.open_project_fallback(fallback_project.as_deref(), cx);
                }
            }
            About::Server => {}
        }
        self.applying_target = false;
    }

    fn open_lead_queue(
        &mut self,
        project: &str,
        queue_item_id: Option<&str>,
        workstream: &str,
        cx: &mut Context<Self>,
    ) {
        if self.project(project, cx).is_none() {
            return;
        }
        if queue_item_id.is_some() {
            self.uncover();
            self.state.lead_panel_hidden = false;
            if let Some(lead_ws) = self.lead_for(project, cx).and_then(|l| l.workstream_id) {
                self.show_lead(&lead_ws, None, cx);
            } else {
                self.state.lead.set_expanded(project, true);
                self.save();
                self.go(Route::project(project), cx);
            }
            cx.notify();
            return;
        }
        if !workstream.is_empty() {
            self.open_queue_item(project, workstream, cx);
            return;
        }
        self.uncover();
        self.go(Route::project(project), cx);
        cx.notify();
    }

    fn open_queue_item(&mut self, project: &str, workstream: &str, cx: &mut Context<Self>) {
        if self.project(project, cx).is_none() {
            return;
        }
        self.uncover();
        self.fold_lead(project, cx);
        self.go(Route::project(project), cx);
        if !workstream.is_empty() {
            (self.board).update(cx, |b, cx| b.show_item(workstream.to_string(), cx));
        }
        cx.notify();
    }

    fn uncover(&mut self) {
        self.set_overlay(None);
        self.reviewing = None;
        self.shown = None;
    }

    fn open_asking_session(&mut self, ws: &str, session: String, cx: &mut Context<Self>) {
        let spec = TabSpec::keyed(SESSION, &session, "");
        if self.is_lead_chat(ws, &spec, cx) {
            ask::want(&session, cx);
            return self.show_lead(ws, Some(&session), cx);
        }
        let open = (self.state.tabs.get(ws))
            .and_then(|tabs| (tabs.tabs.iter()).find(|t| running(&t.spec) == Some(&session)))
            .map(|tab| tab.id);
        if let Some(tab) = open {
            ask::want(&session, cx);
            return self.show_tab(ws, tab, cx);
        }
        let listed = (self.sessions.read(cx).last().into_iter().flatten())
            .find(|a| a.session.id == session)
            .map(|a| (a.session.clone(), a.workstream.project_path.clone()));
        if let Some((row, project)) = listed {
            ask::want(&session, cx);
            return self.open_listed_session(&row, &project, cx);
        }
        self.open_workstream(ws, cx);
        self.open_ended_session(ws.to_string(), session, cx);
    }

    fn open_ended_session(&mut self, ws: String, session: String, cx: &mut Context<Self>) {
        let Some(client) = self.services.connection.read(cx).client() else {
            return;
        };
        let of = ws.clone();
        let read = (self.services.io).spawn(async move { client.list_sessions(of).await });
        cx.spawn(async move |this, cx| {
            let row = (read.await.ok())
                .and_then(Result::ok)
                .and_then(|rows| rows.into_iter().find(|s| s.id == session))
                .filter(|s| s.archived_at.is_none());
            let _ = this.update(cx, |this, cx| {
                let project = (this.workstream(&ws, cx))
                    .filter(|_| this.route.item() == Some(&ws))
                    .map(|w| w.item.project_path);
                if let Some((row, project)) = row.zip(project) {
                    ask::want(&row.id, cx);
                    this.shown = None;
                    this.open_session(&row, &project, cx);
                }
            });
        })
        .detach();
    }

    fn open_asking_terminal(&mut self, ws: &str, terminal: &str, cx: &mut Context<Self>) {
        let holds = |spec: &TabSpec| running(spec) == Some(terminal);
        let tabs = self.state.tabs.get(ws);
        let open = tabs.and_then(|t| t.tabs.iter().find(|t| holds(&t.spec)).map(|t| t.id));
        if let Some(tab) = open {
            return self.show_tab(ws, tab, cx);
        }
        let closed = tabs.and_then(|t| t.archived.iter().find(|a| holds(&a.spec)).map(|a| a.id));
        match (self.pty_agent(ws, terminal, cx), closed) {
            (Some(_), Some(tab)) => {
                self.tabs(ws).unarchive(tab);
                self.show_tab(ws, tab, cx);
            }
            (Some(agent), None) => self.reveal_tab(ws, pty_tab(agent), cx),
            (None, _) => self.open_workstream(ws, cx),
        }
    }
}
