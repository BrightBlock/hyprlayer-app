//! The status bar (`StatusBar.tsx`): the workstream's branch and diff, the live sessions, and the
//! server item. The bar says a word and a dot; versions and reasons live in its popover, and a
//! dropped link gets a toast, never a modal (`feedback_server_status_ux`).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window,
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

mod cluster;
pub mod controls;
mod goal_chip;

pub use cluster::ControlsState;
pub use goal_chip::GoalChip;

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
        let floor = (self.route.item().is_some() && crate::features::changes::shows(self))
            .then(|| self.aside_width.get());
        let (label, tone) = self.server_label(cx);
        let (updating, outdated) = {
            let h = self.hosts.read(cx);
            let outdated = !h.updating && h.link(cx).is_some_and(|l| l.outdated);
            (h.updating, outdated)
        };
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
        let sessions = crate::features::session_extras::sessions::button(self.route.item(), cx);
        let compact = self.compact();
        let thoughts = self.thoughts_sync_status(compact, cx);
        // `SyncStatus`'s `divided`: the server item leads with a rule only when thoughts shows.
        let divider = thoughts
            .is_some()
            .then(|| div().flex_none().h(zpx(16.0)).w(zpx(1.0)).bg(t.edge));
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
                    crate::features::session_extras::sessions::close(cx);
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
        let popover = self
            .status_open
            .then(|| self.render_server_popover(window, cx));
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
            .children(
                self.tour
                    .as_ref()
                    .and_then(|t| t.upgrade())
                    .and_then(|t| crate::features::tour::Tour::resume_button(&t, cx)),
            )
            .child(div().flex_1())
            .child(tracked(
                "status-controls",
                div()
                    .relative()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0))
                    .children(self.render_session_controls(cx))
                    .children(crate::features::session_extras::pty::controls(self, cx))
                    .children(self.scripts_button(cx)),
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
                    .children(thoughts)
                    .children(divider)
                    // `SyncStatus` leads with the sessions button, flush against it.
                    .child(div().flex().items_center().children(sessions).child(server))
                    .children(update),
            )
            .children(popover)
    }

    fn panel(t: Tokens) -> gpui::Div {
        // Over the composer: a row's click must not also press what's under it.
        div()
            .occlude()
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
        self.render_toast_card(cx)
    }

    pub fn status_dump(&self, cx: &App) -> Value {
        let (label, tone) = self.server_label(cx);
        json!({ "label": label, "tone": format!("{tone:?}").to_lowercase(), "popover": self.status_open })
    }
}
