//! The status bar (`StatusBar.tsx`): the workstream's branch and diff, the live sessions, and the
//! server item. The bar says a word and a dot; versions and reasons live in its popover, and a
//! dropped link gets a toast, never a modal (`feedback_server_status_ux`).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::spinner::Spinner;
use gpui_component::Sizable as _;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::connection::Status;
use crate::navigation::Navigation;

const SESSION_ROW: &str = "session-row";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Ok,
    Warn,
    Bad,
}

impl Tone {
    fn color(self, t: Tokens) -> Hsla {
        match self {
            Self::Ok => t.ok,
            Self::Warn => t.warn,
            Self::Bad => t.bad,
        }
    }
}

/// `formatCompactCount`: floors, so a count never reads larger than it is.
fn compact(n: u32) -> String {
    match n {
        0..1_000 => n.to_string(),
        _ => {
            let (size, suffix) = if n >= 1_000_000 {
                (1_000_000, "M")
            } else {
                (1_000, "k")
            };
            let tenths = n / (size / 10);
            match (tenths / 10, tenths % 10) {
                (units, 0) => format!("{units}{suffix}"),
                (units, _) if units >= 10 => format!("{units}{suffix}"),
                (units, tenth) => format!("{units}.{tenth}{suffix}"),
            }
        }
    }
}

/// "offline · 12s", then a compact age past a minute.
fn age(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}

impl Navigation {
    fn server_label(&self, cx: &App) -> (String, Tone) {
        let c = self.connection.read(cx);
        // The drop an update causes is planned, not an outage.
        if self.hosts.read(cx).updating {
            return ("updating".into(), Tone::Warn);
        }
        match c.status() {
            Status::Connected { outdated } => {
                let named = self.hosts.read(cx).link(cx).and_then(|l| l.name());
                (
                    named.map_or("connected".into(), |n| format!("connected · {n}")),
                    if *outdated { Tone::Warn } else { Tone::Ok },
                )
            }
            Status::Connecting => ("connecting".into(), Tone::Warn),
            Status::Lost { .. } if c.attempting() && c.halted().is_none() => {
                ("retrying".into(), Tone::Warn)
            }
            Status::Lost { .. } => {
                let secs = self
                    .lost_at
                    .map(|at| at.elapsed().as_secs())
                    .unwrap_or_default();
                (format!("offline · {}", age(secs)), Tone::Warn)
            }
            Status::Blocked { .. } => ("offline".into(), Tone::Bad),
        }
    }

    /// `RepoStatus`: a git workstream's branch and its uncommitted diff.
    fn render_repo(&self, cx: &App) -> Option<impl IntoElement> {
        let t = tokens(cx);
        let w = self.route.item().and_then(|id| self.workstream(id, cx))?;
        let folder = w.item.worktree_mode == hyprlayer_models::WorktreeMode::Folder;
        (!folder && w.git.exists).then(|| {
            // Past the gate a missing branch is a detached HEAD (`isDetachedHead`).
            let branch = w.git.branch.clone().unwrap_or_else(|| "detached".into());
            div()
                .min_w_0()
                .flex()
                .items_center()
                .gap(zpx(12.0))
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(icon(Key::Branch, Size::Xs)),
                        )
                        .child(div().truncate().text_color(t.ink_2).child(branch)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .child(
                            div()
                                .text_color(t.diff_add)
                                .child(format!("+{}", compact(w.git.additions))),
                        )
                        .child(
                            div()
                                .text_color(t.diff_del)
                                .child(format!("−{}", compact(w.git.deletions))),
                        ),
                )
        })
    }

    pub fn render_status_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let floor = (self.route.item().is_some() && crate::features::changes::shows(self, window))
            .then(|| self.state.diff_width.get());
        let (label, tone) = self.server_label(cx);
        let (updating, outdated) = {
            let h = self.hosts.read(cx);
            let outdated = !h.updating && h.link(cx).is_some_and(|l| l.outdated);
            (h.updating, outdated)
        };
        let live = self
            .sessions
            .read(cx)
            .last()
            .map(|s| s.len())
            .unwrap_or_default();
        let bar_button = |id: &'static str| {
            div()
                .id(id)
                .relative()
                .h(zpx(24.0))
                .flex()
                .items_center()
                .rounded(zpx(3.0))
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
        };
        let sessions = tracked(
            "status-sessions",
            bar_button("status-sessions")
                .min_w(zpx(26.0))
                .px(zpx(4.0))
                .gap(zpx(4.0))
                .justify_center()
                .when(self.sessions_open, |el| {
                    el.bg(t.edge.opacity(0.6)).text_color(t.ink)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sessions_open = !this.sessions_open;
                    this.status_open = false;
                    cx.notify();
                }))
                .child(icon(Key::Sessions, Size::Xs))
                .when(live > 0, |el| el.child(live.to_string())),
        );
        let server = tracked(
            "status",
            bar_button("status")
                .px(zpx(6.0))
                .gap(zpx(6.0))
                .on_click(cx.listener(|this, _, _, cx| {
                    // Disconnected, the server dialog says why and what to do.
                    if this.connection.read(cx).client().is_none() {
                        this.hosts.update(cx, |h, cx| h.open_dialog(cx));
                        this.status_open = false;
                    } else {
                        this.status_open = !this.status_open;
                        if this.status_open {
                            this.hosts.update(cx, |h, cx| h.reload(cx));
                        }
                    }
                    this.sessions_open = false;
                    cx.notify();
                }))
                .map(|el| {
                    if updating {
                        el.child(Spinner::new().xsmall().color(t.ink_dim))
                    } else {
                        el.child(
                            div()
                                .text_color(match tone {
                                    Tone::Ok => t.ink_dim,
                                    Tone::Warn => t.warn,
                                    Tone::Bad => t.bad_ink,
                                })
                                .child(icon(Key::Server, Size::Xs)),
                        )
                    }
                })
                .child(label)
                .child(div().size(zpx(6.0)).rounded_full().bg(tone.color(t))),
        );
        // A pending update runs to the bar's right edge.
        let update = outdated.then(|| {
            tracked(
                "status-update",
                div()
                    .id("status-update")
                    .relative()
                    .h_full()
                    .px(zpx(12.0))
                    .mr(zpx(-10.0))
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .bg(t.warn.opacity(0.15))
                    .text_color(t.warn_ink)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.warn.opacity(0.25)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.status_open = false;
                        this.hosts.update(cx, |h, cx| h.request_update(true, cx));
                    }))
                    .child(icon(Key::Retry, Size::Xs))
                    .child("Update server"),
            )
        });
        let popover = if self.status_open {
            Some(self.render_server_popover(window, cx))
        } else if self.sessions_open {
            Some(self.render_sessions_popover(cx))
        } else {
            None
        };
        div()
            .relative()
            .h(zpx(34.0))
            .flex_none()
            .flex()
            .items_center()
            .px(zpx(12.0))
            .gap(zpx(12.0))
            .border_t_1()
            .border_color(t.edge)
            .bg(t.panel)
            .typed(Type::Meta)
            .tabular()
            .text_color(t.ink_dim)
            .children(self.render_repo(cx))
            .child(div().flex_1())
            .child(tracked(
                "status-controls",
                div()
                    .relative()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0)),
            ))
            .child(
                div()
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(zpx(8.0))
                    .pl(zpx(8.0))
                    .border_l_1()
                    .border_color(t.edge)
                    // A floor under the aside, not a width: a long server label still fits.
                    .when_some(floor, |el, w| el.min_w(zpx(w - 12.0)))
                    // `SyncStatus` leads with the sessions button, flush against it.
                    .child(div().flex().items_center().child(sessions).child(server))
                    .children(update),
            )
            .children(popover)
    }

    fn panel(t: Tokens) -> gpui::Div {
        div()
            .absolute()
            .right(zpx(8.0))
            .bottom(zpx(32.0))
            .w(zpx(320.0))
            .p(zpx(10.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .shadow_md()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .text_color(t.ink)
    }

    /// `ServerMenu`, opened from the bar while connected.
    fn render_server_popover(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let worktrees = Self::worktree_count(&self.workstreams, cx);
        let nav = cx.entity();
        let menu = crate::features::hosts::menu::render(
            &self.hosts,
            worktrees,
            move |cx| {
                nav.update(cx, |n, cx| {
                    n.status_open = false;
                    n.open_settings(crate::features::settings::Section::Servers, None, cx);
                })
            },
            cx,
        );
        tracked(
            "status-popover",
            Self::panel(t)
                .w(zpx(306.0))
                .p(zpx(6.0))
                .bottom(zpx(38.0))
                .child(menu),
        )
        .into_any_element()
    }

    fn render_sessions_popover(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let sessions = self.sessions.read(cx).last().cloned().unwrap_or_default();
        let mut panel = Self::panel(t).child(
            div()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child("SESSIONS"),
        );
        if sessions.is_empty() {
            panel = panel.child(div().text_color(t.ink_4).child("No sessions running."));
        }
        for a in sessions {
            let key = format!("sessions:{}", a.session.id);
            let (ws, project, session) = (
                a.workstream.id.clone(),
                a.workstream.project_path.clone(),
                a.session.id.clone(),
            );
            let stage = a.session.stage.as_str().to_string();
            panel = panel.child(tracked(
                key.clone(),
                hyprlayer_ui::rows::row(
                    SharedString::from(key),
                    hyprlayer_ui::rows::Tier::Compact,
                    cx,
                )
                .gap(zpx(6.0))
                .group(SESSION_ROW)
                .on_click(cx.listener(move |this, _, _, cx| {
                    // `go` leaves it open when the row's workstream is already shown.
                    this.sessions_open = false;
                    this.go(crate::navigation::Route::workstream(&project, &ws), cx);
                    this.select_agent_tab(&ws, &session, &stage, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Meta)
                        .font_weight(FontWeight::MEDIUM)
                        .group_hover(SESSION_ROW, |s| s.font_weight(FontWeight::SEMIBOLD))
                        .child(a.workstream.title.clone()),
                )
                .child(
                    div()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(a.session.stage.as_str()),
                ),
            ));
        }
        tracked("sessions-popover", panel).into_any_element()
    }

    /// The lost-link notice (`ServerDisconnectedNotice`) and the last action's toast.
    pub fn render_toast(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let card = || {
            div()
                .absolute()
                .right(zpx(12.0))
                .bottom(zpx(40.0))
                .w(zpx(340.0))
                .p(zpx(12.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_md()
                .flex()
                .flex_col()
                .gap(zpx(6.0))
        };
        let c = self.connection.read(cx);
        let planned = {
            let h = self.hosts.read(cx);
            h.planned_restart || h.updating
        };
        // An update's drop toasts nothing; a server that never came back is an outage.
        if let (false, Status::Lost { error }) = (planned, c.status()) {
            let attempting = c.attempting();
            let body = error
                .as_ref()
                .map(|e| e.message.clone())
                .unwrap_or_else(|| {
                    "Sessions and terminals keep running on it. Reconnecting…".into()
                });
            return Some(
                tracked(
                    "recovery",
                    card()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .text_color(t.warn_ink)
                                .child(icon(Key::Warning, Size::Sm))
                                .child(tracked(
                                    "recovery-title",
                                    div()
                                        .relative()
                                        .typed(Type::Body)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(t.ink)
                                        .child("Lost connection to the Hyprlayer server"),
                                )),
                        )
                        .child(tracked(
                            "recovery-message",
                            div()
                                .relative()
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(body),
                        ))
                        .child(tracked(
                            "recovery-retry",
                            button(
                                "recovery-retry",
                                if attempting {
                                    "Reconnecting…"
                                } else {
                                    "Retry now"
                                },
                                Variant::Subtle,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.connection.update(cx, |c, cx| c.connect(cx))
                            })),
                        )),
                )
                .into_any_element(),
            );
        }
        let toast = self.toast.clone()?;
        Some(
            tracked(
                "toast",
                card()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .typed(Type::Ui)
                            .text_color(if toast.bad { t.bad_ink } else { t.ink })
                            .child(toast.message),
                    )
                    .child(
                        div()
                            .id("toast-dismiss")
                            .cursor_pointer()
                            .text_color(t.ink_4)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toast = None;
                                cx.notify();
                            }))
                            .child(icon(Key::Close, Size::Xs)),
                    ),
            )
            .into_any_element(),
        )
    }

    pub fn status_dump(&self, cx: &App) -> Value {
        let (label, tone) = self.server_label(cx);
        json!({ "label": label, "tone": format!("{tone:?}").to_lowercase(), "popover": self.status_open })
    }
}
