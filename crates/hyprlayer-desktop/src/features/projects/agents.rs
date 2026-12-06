//! The sidebar's agent rows: each project's sessions and PTY agents as one flat list, the Lead
//! first, then the agents waiting on the user, then the rest.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use gpui_component::menu::ContextMenuExt as _;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::worktree::thoughts_links::LinkStatus;
use hyprlayer_models::{PtyAgent, PtyAgentState, Session, SessionState, Stage, WorktreeMode};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::critter::{critter, Hue, Role};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{danger_menu_item, menu_item, sized_menu, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::pr_items;
use crate::features::dashboard;
use crate::features::session::subagents;
use crate::features::session_extras::sessions::session_title;
use crate::features::workstreams;
use crate::navigation::{Navigation, Route};

pub(super) const ROW_H: f32 = 44.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Working,
    NeedsYou,
    Idle,
    Finished,
    /// No agent to report on.
    Dormant,
}

#[derive(Clone)]
enum Open {
    Lead {
        workstream: String,
        session: String,
    },
    Session(Box<Session>),
    Pty(Box<PtyAgent>),
    /// A workstream with no live agent, so its row stays reachable.
    Workstream(String),
}

#[derive(Clone)]
pub(super) struct AgentRow {
    key: String,
    workstream: String,
    title: String,
    role: Role,
    lead: bool,
    pub(super) status: Status,
    meta: String,
    open: Open,
}

/// The critter's role from the session's stage; the Lead is its own.
fn role_of(lead: bool, stage: Option<Stage>) -> Role {
    match (lead, stage) {
        (true, _) => Role::Lead,
        (_, Some(Stage::Research)) => Role::Explorer,
        (_, Some(Stage::Validate)) => Role::Validator,
        (_, Some(Stage::Revise)) => Role::Reviewer,
        _ => Role::Implementer,
    }
}

fn session_status(s: &Session) -> Status {
    match s.state {
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion => Status::NeedsYou,
        state if is_terminal(state) => Status::Finished,
        _ if s.working => Status::Working,
        _ => Status::Idle,
    }
}

fn pty_status(state: PtyAgentState) -> Status {
    match state {
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => Status::NeedsYou,
        PtyAgentState::Starting | PtyAgentState::Working => Status::Working,
        PtyAgentState::Idle => Status::Idle,
        PtyAgentState::Exited => Status::Finished,
    }
}

fn session_ask(state: SessionState) -> &'static str {
    match state {
        SessionState::AwaitingPermission => "Wants a permission",
        _ => "Has a question",
    }
}

/// `branch · #PR`, the branch alone, or just the PR.
fn branch_line(branch: &str, pr: Option<u32>) -> String {
    match (branch.is_empty(), pr) {
        (false, Some(n)) => format!("{branch} · #{n}"),
        (false, None) => branch.to_string(),
        (true, Some(n)) => format!("#{n}"),
        (true, None) => String::new(),
    }
}

fn meta_of(status: Status, ask: Option<String>, plain: String) -> String {
    match (status, ask) {
        (Status::NeedsYou, Some(ask)) => ask,
        _ => plain,
    }
}

impl Navigation {
    /// The project's agents in sidebar order: Lead, then needs you, then the rest as listed.
    pub(super) fn agent_rows(
        &self,
        project: &str,
        all: &[WorkstreamView],
        cx: &App,
    ) -> Vec<AgentRow> {
        let sessions = self.sessions.read(cx).last().map_or(&[][..], Vec::as_slice);
        let listed = sessions
            .iter()
            .filter(|a| a.workstream.project_path == project && a.session.archived_at.is_none())
            .map(|a| {
                let s = &a.session;
                let status = session_status(s);
                let plain = if s.lead {
                    "main checkout".to_string()
                } else {
                    branch_line(&a.workstream.branch, a.workstream.pr_number)
                };
                let meta = meta_of(status, Some(session_ask(s.state).into()), plain);
                let open = if s.lead {
                    Open::Lead {
                        workstream: s.workstream_id.clone(),
                        session: s.id.clone(),
                    }
                } else {
                    Open::Session(Box::new(s.clone()))
                };
                AgentRow {
                    key: s.id.clone(),
                    workstream: s.workstream_id.clone(),
                    title: if s.lead {
                        "Lead Engineer".into()
                    } else {
                        session_title(s)
                    },
                    role: role_of(s.lead, Some(s.stage)),
                    lead: s.lead,
                    status,
                    meta,
                    open,
                }
            });
        let ptys = dashboard::ptys(self, cx)
            .iter()
            .filter(|p| p.state != PtyAgentState::Exited)
            .filter_map(|p| {
                let view = all
                    .iter()
                    .find(|w| w.item.id == p.workstream_id && w.item.project_path == project)?;
                let status = pty_status(p.state);
                let ask = subagents::pty_ask(p.state).map(|a| a.words);
                let plain = branch_line(&view.item.branch, view.item.pr_number);
                Some(AgentRow {
                    key: p.terminal_id.clone(),
                    workstream: p.workstream_id.clone(),
                    title: p.title.clone().unwrap_or_else(|| p.engine_id.clone()),
                    role: Role::Implementer,
                    lead: false,
                    status,
                    meta: meta_of(status, ask, plain),
                    open: Open::Pty(Box::new(p.clone())),
                })
            });
        let mut rows: Vec<AgentRow> = listed.chain(ptys).collect();
        let lead_ws = self.lead_for(project, cx).and_then(|l| l.workstream_id);
        let idle: Vec<AgentRow> = all
            .iter()
            .filter(|w| w.item.project_path == project)
            .filter(|w| lead_ws.as_deref() != Some(w.item.id.as_str()))
            .filter(|w| !rows.iter().any(|r| r.workstream == w.item.id))
            .map(|w| AgentRow {
                key: w.item.id.clone(),
                workstream: w.item.id.clone(),
                title: w.item.title.clone(),
                role: role_of(false, Some(w.item.stage)),
                lead: false,
                status: Status::Dormant,
                meta: branch_line(&w.item.branch, w.item.pr_number),
                open: Open::Workstream(w.item.id.clone()),
            })
            .collect();
        rows.sort_by_key(|r| match (r.lead, r.status == Status::NeedsYou) {
            (true, _) => 0,
            (_, true) => 1,
            _ => 2,
        });
        rows.extend(idle);
        rows
    }

    fn agent_selected(&self, row: &AgentRow) -> bool {
        if matches!(row.open, Open::Workstream(_)) {
            return self.route.item() == Some(row.workstream.as_str());
        }
        self.current_tabs()
            .filter(|(id, _)| *id == row.workstream)
            .and_then(|(_, tabs)| tabs.active_tab())
            .is_some_and(|tab| match &row.open {
                Open::Pty(agent) => {
                    crate::tabs::seed::pty_tab((**agent).clone()).key == tab.spec.key
                }
                _ => tab.spec.key.as_deref() == Some(row.key.as_str()),
            })
    }

    pub(super) fn render_agent_row(
        &mut self,
        project: &ProjectView,
        row: &AgentRow,
        nav: Entity<Navigation>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let key = match row.open {
            Open::Workstream(_) => format!("workstreams:{}", row.workstream),
            _ => format!("agents:{}", row.key),
        };
        let selected = self.agent_selected(row);
        let hue = Hue::of(&row.workstream);
        let archiving = self.archiving.contains(&row.workstream);
        let accent = critter_accent(row.role, hue, t);
        let working = row.status == Status::Working;
        let el = div()
            .id(SharedString::from(key.clone()))
            .relative()
            .w_full()
            .h(zpx(ROW_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .pl(zpx(24.0))
            .pr(zpx(12.0))
            .border_b_1()
            .border_color(t.edge_2)
            .cursor_pointer()
            .when_else(
                selected,
                |el| {
                    el.bg(accent.opacity(0.16)).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(zpx(3.0))
                            .bg(accent),
                    )
                },
                |el| el.hover(move |s| s.bg(t.edge.opacity(0.5))),
            )
            .when(archiving, |el| el.opacity(0.5))
            .on_click(cx.listener({
                let (open, path) = (row.open.clone(), project.path.clone());
                move |this, _, _, cx| this.open_agent(&path, &open, cx)
            }))
            .child(div().flex_none().child(critter(row.role, hue, t)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(1.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Body)
                                    .text_color(if selected || working { t.ink } else { t.ink_2 })
                                    .child(row.title.clone()),
                            )
                            .children(status_badge(row.status, t)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(if row.status == Status::NeedsYou {
                                t.warn_ink
                            } else {
                                t.ink_dim
                            })
                            .child(row.meta.clone()),
                    ),
            )
            .context_menu(self.agent_menu(row, nav, cx));
        tracked(key, el).into_any_element()
    }

    /// What the old workstream row's menu held, on the agent's own workstream; the Lead has no
    /// workstream row to act on.
    fn agent_menu(
        &self,
        row: &AgentRow,
        nav: Entity<Navigation>,
        cx: &App,
    ) -> impl Fn(
        gpui_component::menu::PopupMenu,
        &mut gpui::Window,
        &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu
           + 'static {
        let (open, lead, id) = (row.open.clone(), row.lead, row.workstream.clone());
        let view = self.workstream(&id, cx);
        let pinned = self.state.pins.contains(&id);
        let title = view
            .as_ref()
            .map(|w| w.item.title.clone())
            .unwrap_or_default();
        let broken = view
            .as_ref()
            .is_some_and(|w| w.git.exists && w.git.thoughts == LinkStatus::Broken);
        let folder = view
            .as_ref()
            .is_some_and(|w| w.item.worktree_mode == WorktreeMode::Folder);
        let pr = view.as_ref().and_then(|w| w.item.pr_number);
        let project = view.map(|w| w.item.project_path).unwrap_or_default();
        move |menu, window, _| {
            let (opener, pin, rename, archive) =
                (nav.clone(), nav.clone(), nav.clone(), nav.clone());
            let (i2, i3, i4) = (id.clone(), id.clone(), id.clone());
            let (title, repaired, open, project) =
                (title.clone(), title.clone(), open.clone(), project.clone());
            let menu = sized_menu(menu, window).item(menu_item("menu:open", "Open").on_click(
                move |_, _, cx| opener.update(cx, |n, cx| n.open_agent(&project, &open, cx)),
            ));
            if lead {
                return menu;
            }
            menu.item(
                menu_item(
                    "menu:pin",
                    if pinned {
                        "Unpin workstream"
                    } else {
                        "Pin workstream"
                    },
                )
                .on_click(move |_, _, cx| pin.update(cx, |n, cx| n.toggle_pin(&i2, cx))),
            )
            .item(
                menu_item("menu:rename", "Rename workstream…").on_click(move |_, window, cx| {
                    rename.update(cx, |n, cx| n.rename_dialog(&i3, &title, window, cx))
                }),
            )
            .map(|menu| pr_items(menu, &nav, &id, pr, !folder))
            .when(broken, |menu| {
                menu.item(workstreams::repair_item(nav.clone(), id.clone(), repaired))
            })
            .item(
                danger_menu_item("menu:archive", "Archive workstream…").on_click(
                    move |_, window, cx| {
                        archive.update(cx, |n, cx| n.archive_dialog(&i4, window, cx))
                    },
                ),
            )
        }
    }

    fn open_agent(&mut self, project: &str, open: &Open, cx: &mut Context<Self>) {
        match open {
            Open::Lead {
                workstream,
                session,
            } => {
                self.go(Route::workstream(project, workstream), cx);
                self.select_agent_tab(workstream, session, "Lead Engineer", cx);
            }
            Open::Session(session) => {
                self.go(Route::workstream(project, &session.workstream_id), cx);
                self.select_session_tab(&session.workstream_id, &session.id, session.stage, cx);
            }
            Open::Workstream(workstream_of) => {
                self.go(Route::workstream(project, workstream_of), cx);
            }
            Open::Pty(agent) => {
                let spec = crate::tabs::seed::pty_tab((**agent).clone());
                self.reveal_tab(&agent.workstream_id, spec, cx);
            }
        }
    }
}

/// The row's colour: the critter's body hue, or the Lead's ink.
fn critter_accent(role: Role, hue: Hue, t: Tokens) -> Hsla {
    hyprlayer_ui::critter::accent(role, hue, t)
}

/// A compact status pill: WORKING, NEEDS YOU (amber), IDLE or FINISHED.
fn status_badge(status: Status, t: Tokens) -> Option<Div> {
    let (label, fg, bg, dot) = match status {
        Status::Dormant => return None,
        Status::Working => ("WORKING", t.ink, t.accent_soft, Some(t.ink)),
        Status::NeedsYou => ("NEEDS YOU", t.warn_ink, t.warn.opacity(0.14), Some(t.warn)),
        Status::Idle => ("IDLE", t.ok, t.ok.opacity(0.14), Some(t.ok)),
        Status::Finished => ("FINISHED", t.ink_dim, t.edge.opacity(0.6), None),
    };
    div()
        .flex_none()
        .h(zpx(16.0))
        .px(zpx(5.0))
        .rounded(zpx(3.0))
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .bg(bg)
        .typed(Type::Tag)
        .text_color(fg)
        .children(dot.map(|c| div().size(zpx(5.0)).rounded_full().bg(c)))
        .child(label)
        .into()
}
