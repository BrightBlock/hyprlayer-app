//! Git, PR, commit, ship and discard mutations for `ChangesPanel`.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, Context, FontWeight, HighlightStyle, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, StyledText, Window, div,
};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::pr::MergeMethod;
use hyprlayer_models::{MergeApproval, MergePlace, Session, Stage};
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::ui::spanned;
use super::{
    Call, ChangesPanel, Committing, Pane, Read, SEND_TICK, SEND_TICKS, Slot, commit, committing,
    read, set_committing, ship,
};
use crate::error::UiError;
use crate::features::session::live;
use crate::features::terminal::{ActionAgent, launch_in_cli};
use crate::format::basename;
use crate::format::harness_label;
use crate::query::fetch;

impl ChangesPanel {
    /// Runs one of `GitPanel`'s calls unless it is running, keeps how it ended, then `then(ok)`.
    fn mutate<T, Fut>(
        &mut self,
        slot: Slot<T>,
        call: impl FnOnce(Arc<RpcClient>, String) -> Fut,
        then: fn(&mut Self, bool, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        if slot(&mut self.calls).running() {
            return;
        }
        *slot(&mut self.calls) = Call::Running;
        cx.notify();
        let ws = self.workstream.clone();
        self.services.call_in(
            move |c| call(c, ws),
            move |this, result, _, cx| {
                let ok = result.is_ok();
                *slot(&mut this.calls) = result.map_or_else(Call::Failed, Call::Done);
                then(this, ok, cx);
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub(super) fn dismiss<T>(&mut self, slot: Slot<T>, cx: &mut Context<Self>) {
        *slot(&mut self.calls) = Call::Idle;
        cx.notify();
    }

    /// `useFetchWorkstreamRemote`.
    pub(super) fn fetch_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.fetch,
            |c, ws| async move { c.fetch_workstream_remote(ws).await },
            |this, _, cx| this.reread_git(true, cx),
            window,
            cx,
        );
    }

    /// `refreshBranches`: fetch, then re-list the bases whatever the fetch did.
    pub(super) fn refetch_bases(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.refetch_bases,
            |c, ws| async move { c.fetch_workstream_remote(ws).await },
            |this, _, cx| {
                this.reread_git(true, cx);
                if let Some(q) = &this.bases {
                    q.update(cx, |q, cx| q.invalidate(cx));
                }
            },
            window,
            cx,
        );
    }

    /// `useSetWorkstreamBase`.
    pub(super) fn set_base(&mut self, base: String, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.set_base,
            move |c, ws| async move { c.set_workstream_base_branch(ws, base).await },
            |this, ok, cx| {
                if ok {
                    this.reread_git(true, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `usePullWorkstreamBranch`.
    pub(super) fn pull_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.pull_branch,
            |c, ws| async move { c.pull_workstream_branch(ws).await },
            |this, ok, cx| {
                if ok {
                    this.reread_git(false, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `useUpdateFromBase`.
    pub(super) fn update_from_base(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mutate(
            |c| &mut c.update,
            |c, ws| async move { c.update_workstream_from_base(ws).await },
            |this, ok, cx| {
                if ok {
                    this.reread_git(false, cx);
                }
            },
            window,
            cx,
        );
    }

    /// `useMergePr`.
    pub(super) fn merge(
        &mut self,
        method: MergeMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.merge_menu = false;
        if self.merge_line_enabled(cx) {
            if self.calls.merge.running() {
                return;
            }
            let Some(services) = cx.try_global::<crate::services::Services>().cloned() else {
                return;
            };
            self.calls.merge = Call::Running;
            cx.notify();
            let ws = self.workstream.clone();
            let title = self
                .view(cx)
                .map_or_else(String::new, |v| v.item.title.clone());
            let pr_number = self.known(cx).map_or(0, |p| p.number);
            let ws_direct = ws.clone();
            let (connection, io, nav, workstreams) = (
                self.services.connection.clone(),
                self.services.io.clone(),
                self.services.nav.clone(),
                self.workstreams.clone(),
            );
            let panel = cx.weak_entity();
            services.merge_lines.update(cx, |ml, cx| {
                ml.join(
                    crate::state::merge_line::JoinRequest {
                        workstream_id: ws,
                        title,
                        pr_number,
                        place: MergePlace::Back,
                        method: Some(method),
                    },
                    move |result, cx| {
                        if let Err(err) = &result
                            && err.code == "merge_github_queue"
                        {
                            if panel
                                .update(cx, |this, cx| this.merge_direct(method, cx))
                                .is_err()
                            {
                                let Some(client) = connection.read(cx).client() else {
                                    let _ = nav.update(cx, |n, cx| {
                                        n.fail(&UiError::disconnected(), cx);
                                    });
                                    return;
                                };
                                let handle = io.handle().clone();
                                cx.spawn(async move |cx| {
                                    let res = handle
                                        .spawn(async move {
                                            client.merge_workstream_pr(ws_direct, method).await
                                        })
                                        .await;
                                    cx.update(|cx| match res {
                                        Ok(Ok(())) => {
                                            workstreams.update(cx, |q, cx| q.invalidate(cx));
                                        }
                                        Ok(Err(err)) => {
                                            let ui = UiError::from(err);
                                            let _ = nav.update(cx, |n, cx| n.fail(&ui, cx));
                                        }
                                        Err(_) => {}
                                    });
                                })
                                .detach();
                            }
                            return;
                        }
                        if panel
                            .update(cx, |this, cx| {
                                this.calls.merge = match result {
                                    Ok(_) => Call::Done(()),
                                    Err(ref e) => Call::Failed(e.clone()),
                                };
                                cx.notify();
                            })
                            .is_err()
                            && let Err(err) = result
                        {
                            let _ = nav.update(cx, |n, cx| n.fail(&err, cx));
                        }
                    },
                    cx,
                );
            });
            return;
        }
        self.mutate(
            |c| &mut c.merge,
            move |c, ws| async move { c.merge_workstream_pr(ws, method).await },
            // `invalidateWorkstreamPr` and `invalidateWorkstream`.
            |this, ok, cx| {
                if ok {
                    this.reread_git(true, cx);
                }
            },
            window,
            cx,
        );
    }

    fn merge_direct(&mut self, method: MergeMethod, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        crate::services::call_on(
            &self.services.connection,
            &self.services.io,
            move |c| async move { c.merge_workstream_pr(ws, method).await },
            |this, result, cx| {
                let ok = result.is_ok();
                this.calls.merge = result.map_or_else(Call::Failed, Call::Done);
                if ok {
                    this.reread_git(true, cx);
                }
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn move_in_merge_line(&mut self, place: MergePlace, cx: &mut Context<Self>) {
        self.merge_menu = false;
        if self.calls.merge.running() {
            return;
        }
        let Some(services) = cx.try_global::<crate::services::Services>().cloned() else {
            return;
        };
        self.calls.merge = Call::Running;
        cx.notify();
        let ws = self.workstream.clone();
        let panel = cx.weak_entity();
        services.merge_lines.update(cx, |ml, cx| {
            ml.move_entry(
                ws,
                place,
                move |result, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        this.calls.merge = match result {
                            Ok(_) => Call::Done(()),
                            Err(e) => Call::Failed(e),
                        };
                        cx.notify();
                    });
                },
                cx,
            );
        });
    }

    pub(super) fn take_out_of_merge_line(&mut self, cx: &mut Context<Self>) {
        self.merge_menu = false;
        if self.calls.merge.running() {
            return;
        }
        let Some(services) = cx.try_global::<crate::services::Services>().cloned() else {
            return;
        };
        self.calls.merge = Call::Running;
        cx.notify();
        let ws = self.workstream.clone();
        let panel = cx.weak_entity();
        services.merge_lines.update(cx, |ml, cx| {
            ml.take_out(
                ws,
                move |result, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        this.calls.merge = match result {
                            Ok(_) => Call::Done(()),
                            Err(e) => Call::Failed(e),
                        };
                        cx.notify();
                    });
                },
                cx,
            );
        });
    }

    pub(super) fn approve_in_merge_line(
        &mut self,
        project_path: String,
        target: String,
        approval: MergeApproval,
        cx: &mut Context<Self>,
    ) {
        self.merge_menu = false;
        if self.calls.merge.running() {
            return;
        }
        let Some(services) = cx.try_global::<crate::services::Services>().cloned() else {
            return;
        };
        self.calls.merge = Call::Running;
        cx.notify();
        let panel = cx.weak_entity();
        services.merge_lines.update(cx, |ml, cx| {
            ml.approve(
                project_path,
                target,
                approval,
                move |result, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        this.calls.merge = match result {
                            Ok(_) => Call::Done(()),
                            Err(e) => Call::Failed(e),
                        };
                        cx.notify();
                    });
                },
                cx,
            );
        });
    }

    /// `addressPrFeedback`: the Ship tab's live session takes it, else a new Revise session.
    pub(super) fn address(
        &mut self,
        feedback: ship::Feedback,
        number: u32,
        cx: &mut Context<Self>,
    ) {
        let ws = self.workstream.clone();
        let nav = self.services.nav.clone();
        let text = feedback.instruction(number);
        let live = self
            .active(cx)
            .filter(|s| matches!(s.stage, Stage::Ship | Stage::Revise) && s.archived_at.is_none())
            .max_by(|a, b| a.started_at.total_cmp(&b.started_at))
            .filter(|s| !is_terminal(s.state))
            .map(|s| s.id.clone());
        if let Some(session) = live {
            let _ = nav.update(cx, |n, cx| n.select_agent_tab(&ws, &session, "Ship", cx));
            let timeout = SEND_TICK * SEND_TICKS;
            cx.spawn(async move |_, cx| {
                if let Some(model) = live::wait_ready(&session, timeout, cx).await {
                    cx.update(|cx| {
                        model.update(cx, |m, cx| m.send_message(text, vec![], None, cx));
                    });
                    return;
                }
                let unread = UiError {
                    code: "dropped".into(),
                    message: "The Ship chat didn't load, so the feedback wasn't sent.".into(),
                    remedy: None,
                };
                cx.update(|cx| {
                    let _ = nav.update(cx, |n, cx| n.fail(&unread, cx));
                });
            })
            .detach();
            return;
        }
        let title = match feedback {
            ship::Feedback::Ci => "Fix CI",
            ship::Feedback::Comments => "Address comments",
        };
        let action = ActionAgent::new(Stage::Revise, title).input(text.clone());
        if launch_in_cli(&ws, action, cx).is_some() {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            self.toast(&UiError::disconnected(), cx);
            return;
        };
        let sessions = self.sessions.clone();
        let started = self
            .services
            .io
            .spawn(ship::revise(client, ws.clone(), text));
        cx.spawn(async move |_, cx| {
            let started = started
                .await
                .unwrap_or_else(|_| Err(WireError::disconnected()));
            cx.update(|cx| {
                let _ = nav.update(cx, |n, cx| match started {
                    Ok(session) => n.select_agent_tab(&ws, &session, "Ship", cx),
                    Err(e) => n.fail(&e.into(), cx),
                });
                sessions.update(cx, |q, cx| q.invalidate(cx));
            });
        })
        .detach();
    }

    /// `useWorkstreamBases(projectPath, open)`: read afresh on every open.
    pub(super) fn base_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        self.base_menu = open;
        match (&self.bases, open) {
            (Some(q), true) => q.update(cx, |q, cx| q.invalidate(cx)),
            (None, true) => {
                if let Some(view) = self.view(cx) {
                    let list = fetch(|c: Arc<RpcClient>, project: String| async move {
                        c.list_workstream_bases(project).await
                    });
                    self.bases = Some(read(
                        &self.services,
                        view.item.project_path,
                        list,
                        &mut self._subscriptions,
                        cx,
                    ));
                }
            }
            (_, false) => {}
        }
        cx.notify();
    }

    pub(super) fn pick_base(&mut self, base: String, window: &mut Window, cx: &mut Context<Self>) {
        self.base_menu(false, cx);
        let current = self.view(cx).map(|v| v.item.base_branch);
        if current.as_deref() != Some(base.as_str()) {
            self.set_base(base, window, cx);
        }
    }

    /// The Refresh button: re-reads the shown pane; Files has no spinner.
    pub(super) fn refresh_pane(&mut self, cx: &mut Context<Self>) {
        fn again<K: Clone + Send + 'static, T: Send + 'static>(
            q: &Read<K, T>,
            cx: &mut App,
        ) -> u64 {
            let at = q.read(cx).fetches();
            q.update(cx, |q, cx| q.invalidate(cx));
            at
        }
        let at = match self.pane {
            Pane::Changes => self.status.as_ref().map(|q| again(q, cx)),
            Pane::Commits => self.commits.as_ref().map(|q| again(q, cx)),
            Pane::Memory => self.memory.as_ref().map(|q| again(q, cx)),
            Pane::Files => {
                for q in self.dirs.values() {
                    q.update(cx, |q, cx| q.invalidate(cx));
                }
                None
            }
        };
        self.refreshing = at.map(|at| (self.pane, at));
        cx.notify();
    }

    pub(super) fn refreshing(&self, cx: &App) -> bool {
        fn waiting<K: Clone + Send + 'static, T: Send + 'static>(
            q: &Read<K, T>,
            at: u64,
            cx: &App,
        ) -> bool {
            let q = q.read(cx);
            !(q.settled() && q.fetches() > at)
        }
        match self.refreshing.filter(|(pane, _)| *pane == self.pane) {
            Some((Pane::Changes, at)) => self.status.as_ref().is_some_and(|q| waiting(q, at, cx)),
            Some((Pane::Commits, at)) => self.commits.as_ref().is_some_and(|q| waiting(q, at, cx)),
            Some((Pane::Memory, at)) => self.memory.as_ref().is_some_and(|q| waiting(q, at, cx)),
            _ => false,
        }
    }

    fn active<'a>(&self, cx: &'a App) -> impl Iterator<Item = &'a Session> {
        let ws = self.workstream.clone();
        self.sessions
            .read(cx)
            .current(cx)
            .into_iter()
            .flatten()
            .filter(move |a| a.workstream.id == ws)
            .map(|a| &a.session)
    }

    fn implement<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        ship::newest(self.active(cx), Stage::Implement)
    }

    /// `useImplementWorking`: an open implement tab's turn wins over the row.
    pub(super) fn implement_working(&self, cx: &App) -> bool {
        live::implement_working(&self.workstream, self.newest_implement(cx), None, cx)
    }

    /// `newestImplementSession` over every session, ended ones too.
    fn newest_implement<'a>(&self, cx: &'a App) -> Option<&'a Session> {
        self.history
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .and_then(|all| ship::newest(all.iter(), Stage::Implement))
            .or_else(|| self.implement(cx))
    }

    /// The check's agent label.
    pub(super) fn implement_label(&self, cx: &App) -> &'static str {
        harness_label(self.newest_implement(cx).map(|s| s.harness))
    }

    /// Ship for this git workstream; `None` for a folder or before the lists load.
    pub fn ship_gate(&self, cx: &App) -> Option<ship::Gate> {
        let view = self.view(cx).filter(|_| !self.folder)?;
        // `useShipCheck`'s in-flight flag alone: `shipNow` focuses a working Ship session.
        Some(ship::gate(
            &view,
            self.changed(cx),
            self.lookup(cx),
            // An open implement tab can run before any row names its harness.
            (self.implement_working(cx)).then(|| self.newest_implement(cx).map(|s| s.harness)),
            ship::shipping(&self.workstream, cx),
        ))
    }

    /// `actionAgentDefaults(settings).harness`, as the Ship check names it.
    pub(super) fn ship_harness(&self, cx: &App) -> &'static str {
        let settings = self.settings.read(cx).view();
        let features = self
            .services
            .connection
            .read(cx)
            .server_features()
            .unwrap_or_default();
        harness_label(settings.and_then(|s| commit::launch_opts(&s, &features).harness))
    }

    /// `doShip`: the Ship check, when Ship is ready.
    pub fn ship_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ship_gate(cx).is_some_and(|g| g.open()) {
            return;
        }
        if let Some(history) = &self.history {
            history.update(cx, |q, cx| q.invalidate(cx));
        }
        match &self.review {
            Some(review) => review.update(cx, |q, cx| q.invalidate(cx)),
            None => {
                let get =
                    fetch(|c: Arc<RpcClient>, ws: String| async move { c.get_review(ws).await });
                let ws = self.workstream.clone();
                self.review = Some(read(&self.services, ws, get, &mut self._subscriptions, cx));
            }
        }
        let checking = Rc::new(Cell::new(false));
        self.checking = Rc::downgrade(&checking);
        ship::open_check(cx.entity(), checking, window, cx);
    }

    /// `shipWorkstream`: a working Ship session is only focused; an idle one is ended for a fresh one.
    pub(super) fn ship_now(&mut self, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        if ship::shipping(&ws, cx) {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            self.toast(&UiError::disconnected(), cx);
            return;
        };
        let nav = self.services.nav.clone();
        let live = ship::newest(self.active(cx), Stage::Ship)
            .filter(|s| !is_terminal(s.state))
            .map(|s| match s.working {
                true => ship::Live::Busy(s.id.clone()),
                false => ship::Live::Idle(s.id.clone()),
            });
        let idle = match live {
            Some(ship::Live::Busy(session)) => {
                let _ = nav.update(cx, |n, cx| n.select_agent_tab(&ws, &session, "Ship", cx));
                return;
            }
            Some(ship::Live::Idle(session)) => Some(session),
            None => None,
        };
        if self.in_cli(Stage::Ship, "Ship", cx) {
            // Ship's describe follow-up is armed only when a session starts, so an idle one ends.
            if let Some(session) = idle {
                self.services.io.handle().spawn(async move {
                    let _ = client.kill_session(session).await;
                });
            }
            return;
        }
        ship::set_shipping(&ws, true, cx);
        let sessions = self.sessions.clone();
        let started = self
            .services
            .io
            .spawn(ship::start(client, ws.clone(), idle));
        cx.spawn(async move |_, cx| {
            let started = started
                .await
                .unwrap_or_else(|_| Err(WireError::disconnected()));
            let launched = match started {
                Ok(started) => {
                    let _ = nav.update(cx, |n, cx| {
                        n.select_agent_tab(&ws, &started.session, "Ship", cx)
                    });
                    started.launched.await.unwrap_or(Ok(()))
                }
                Err(e) => Err(e),
            };
            cx.update(|cx| {
                if let Err(e) = launched {
                    let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
                }
                ship::set_shipping(&ws, false, cx);
                sessions.update(cx, |q, cx| q.invalidate(cx));
            });
        })
        .detach();
    }

    /// Stage or unstage `paths`, then re-read the status.
    pub(super) fn git(
        &mut self,
        stage: bool,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let ws = self.workstream.clone();
        self.services.call_in(
            move |c| async move {
                if stage {
                    c.worktree_stage(ws, paths).await
                } else {
                    c.worktree_unstage(ws, paths).await
                }
            },
            |this, result, _, cx| this.settled(result, cx),
            window,
            cx,
        );
    }

    fn settled(&mut self, result: Result<(), UiError>, cx: &mut Context<Self>) {
        if let Err(e) = result {
            self.toast(&e, cx);
        }
        self.refresh(cx);
    }

    /// `ConfirmDialog` "Discard changes?", which stays open on a failure.
    pub(super) fn confirm_discard(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.discard_error = None;
        let panel = cx.entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let (busy, error) = {
                let p = panel.read(cx);
                (p.discarding, p.discard_error.clone())
            };
            let discard = {
                let (panel, path) = (panel.clone(), path.clone());
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    panel.update(cx, |p, cx| p.discard(path.clone(), window, cx));
                }
            };
            let (text, name) = spanned(
                "Discard working-tree changes to ",
                basename(&path),
                "? This cannot be undone.",
            );
            let ink = HighlightStyle {
                color: Some(t.ink),
                ..Default::default()
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title("Discard changes?"))
                .child(
                    div().typed(Type::Body).text_color(t.ink_dim).child(
                        StyledText::new(text)
                            .with_highlights([(name.clone(), ink)])
                            .with_font_family_overrides([(name, fonts::mono().family.into())]),
                    ),
                )
                .children(error.map(|e| {
                    tracked(
                        "discard-error",
                        div().relative().typed(Type::Body).text_color(t.bad_ink),
                    )
                    .child(e.message)
                }))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "discard-cancel",
                            button(
                                "discard-cancel",
                                "Cancel",
                                Variant::Subtle,
                                Ground::Panel,
                                cx,
                            )
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .on_click(move |_, window, cx| {
                                if !busy {
                                    window.close_dialog(cx)
                                }
                            }),
                        ))
                        .child(tracked(
                            "discard-confirm",
                            button(
                                "discard-confirm",
                                "Discard",
                                Variant::Danger,
                                Ground::Panel,
                                cx,
                            )
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .when(busy, |b| b.opacity(0.6))
                            .when(!busy, |b| b.on_click(discard)),
                        )),
                )
        });
    }

    fn discard(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.discarding {
            return;
        }
        self.discarding = true;
        cx.notify();
        let ws = self.workstream.clone();
        self.services.call_in(
            move |c| async move { c.worktree_discard(ws, vec![path]).await },
            |this, result, window, cx| {
                this.discarding = false;
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        this.refresh(cx);
                    }
                    Err(e) => this.discard_error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// Inert with nothing to commit or a start in flight. The start runs off the panel, so a
    /// rebuilt panel can't strand its guard.
    pub(super) fn commit(&mut self, reuse: Option<String>, cx: &mut Context<Self>) {
        let ws = self.workstream.clone();
        if self.folder || committing(&ws, cx).is_some() || self.changed(cx) == 0 {
            return;
        }
        if reuse.is_none() && self.in_cli(Stage::Commit, "Commit", cx) {
            return;
        }
        let Some(client) = self.services.connection.read(cx).client() else {
            self.toast(
                &UiError {
                    code: "server_disconnected".into(),
                    message: "Not connected to the Hyprlayer server.".into(),
                    remedy: None,
                },
                cx,
            );
            return;
        };
        set_committing(&ws, Some(Committing::Starting), cx);
        let (nav, sessions) = (self.services.nav.clone(), self.sessions.clone());
        let started = self
            .services
            .io
            .spawn(commit::start(client, ws.clone(), reuse));
        cx.spawn(async move |_, cx| {
            let started = started
                .await
                .unwrap_or_else(|_| Err(WireError::disconnected()));
            let started = match started {
                Ok(started) => started,
                Err(e) => {
                    cx.update(|cx| {
                        set_committing(&ws, None, cx);
                        let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
                    });
                    return;
                }
            };
            let _ = nav.update(cx, |n, cx| {
                n.select_agent_tab(&ws, &started.session, "Commit", cx)
            });
            let launched = started.launched.await;
            cx.update(|cx| {
                if let Ok(Err(e)) = launched {
                    let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
                }
                let at = sessions.read(cx).fetches();
                set_committing(&ws, Some(Committing::Rereading(at)), cx);
                sessions.update(cx, |q, cx| q.invalidate(cx));
            });
        })
        .detach();
    }

    /// `launchActionInCli`, when Settings send app actions to the default engine.
    fn in_cli(&self, stage: Stage, title: &str, cx: &mut Context<Self>) -> bool {
        launch_in_cli(&self.workstream, ActionAgent::new(stage, title), cx).is_some()
    }

    fn toast(&self, error: &UiError, cx: &mut Context<Self>) {
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, cx| n.fail(error, cx));
        }
    }
}
