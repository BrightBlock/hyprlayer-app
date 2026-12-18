//! The status bar (`StatusBar.tsx`): the workstream's branch and diff, the live sessions, and the
//! server item. The bar says a word and a dot; versions and reasons live in its popover, and a
//! dropped link gets a toast, never a modal (`feedback_server_status_ux`).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::Sizable as _;
use gpui_component::spinner::Spinner;
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::{anchor, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::connection::Status;
use crate::error::UiError;
use crate::navigation::Navigation;
use hyprlayer_client::hosts::Target;

mod cluster;
mod controls;
mod goal_chip;

pub use cluster::SessionControls;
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

/// What the bar drops as the page narrows, lowest priority first. The bar spans the page, not the
/// window, so the page's width decides. The branch and the model only truncate; Ask, Scripts,
/// the sessions button and the server's icon and dot always show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Drops {
    Diff,
    ThoughtsLabel,
    Context,
    ServerLabel,
    Effort,
}

impl Drops {
    /// The page width, in CSS px, below which the bar drops it.
    fn below(self) -> f32 {
        match self {
            Self::Diff => 960.,
            Self::ThoughtsLabel => 920.,
            Self::Context => 780.,
            Self::ServerLabel => 660.,
            Self::Effort => 500.,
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
    pub(super) fn bar_shows(&self, item: Drops) -> bool {
        self.page_width() >= item.below()
    }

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

    /// `RepoStatus`: a git workstream's branch and its uncommitted diff, as two items of the bar's
    /// row: the branch truncates down to its icon, the counts keep their width.
    fn render_repo(&self, cx: &App) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(w) = (self.route.item())
            .and_then(|id| self.workstream(id, cx))
            .filter(|w| {
                w.item.worktree_mode != hyprlayer_models::WorktreeMode::Folder && w.git.exists
            })
        else {
            return Vec::new();
        };
        // Past the gate a missing branch is a detached HEAD (`isDetachedHead`).
        let branch = w.git.branch.clone().unwrap_or_else(|| "detached".into());
        let diff = self.bar_shows(Drops::Diff).then(|| {
            tracked(
                "status-diff",
                div()
                    .relative()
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
            .into_any_element()
        });
        std::iter::once(
            tracked(
                "status-branch",
                div()
                    .relative()
                    // The icon and its gap.
                    .min_w(zpx(18.0))
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Branch, Size::Xs)),
                    )
                    .child(div().min_w_0().truncate().text_color(t.ink_2).child(branch)),
            )
            .into_any_element(),
        )
        .chain(diff)
        .collect()
    }

    pub fn render_status_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let floor = (self.route.item().is_some() && crate::features::changes::shows(self))
            .then(|| self.docked_aside_width());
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
        let workstream = self.scripts_workstream(cx);
        let sessions = crate::features::session_extras::sessions::button(workstream.as_deref(), cx);
        let compact = self.compact();
        let thoughts =
            self.thoughts_sync_status(compact || !self.bar_shows(Drops::ThoughtsLabel), cx);
        let server_label = self.bar_shows(Drops::ServerLabel);
        // `SyncStatus`'s `divided`: the server item leads with a rule only when thoughts shows.
        let divider = thoughts
            .is_some()
            .then(|| div().flex_none().h(zpx(16.0)).w(zpx(1.0)).bg(t.edge));
        let server = tracked(
            "status",
            anchor(
                "status",
                bar_button("status")
                    .px(zpx(6.0))
                    .gap(zpx(6.0))
                    .on_click(cx.listener(|this, _, _, cx| {
                        // Disconnected, the server dialog says why and what to do.
                        if this.connection.read(cx).client().is_none() {
                            this.hosts.update(cx, |h, cx| h.show_dialog(cx));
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
                    .when(server_label, |el| el.child(label))
                    .child(div().size(zpx(6.0)).rounded_full().bg(tone.color(t))),
                cx,
            ),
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
        // Rendered flat into the status bar so only `status:model` shrinks while `effort` stays
        // `flex_none` and cannot spill onto `scripts-button`.
        let controls = {
            let props = self.session_controls_props(cx);
            let entity = self.session_controls.clone();
            entity.update(cx, |c, cx| {
                c.sync_props(props);
                c.render_items(self, cx)
            })
        };
        let popover = self
            .status_open
            .then(|| self.render_server_popover(window, cx));
        tracked(
            "status-bar",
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
                .children(controls.into_iter().flatten())
                // The Scripts toggle trails the session controls by 4px.
                .children(
                    self.scripts_button(cx)
                        .map(|b| div().flex_none().ml(zpx(-8.0)).child(b)),
                )
                .child(tracked(
                    "status-sync",
                    div()
                        .relative()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(zpx(8.0))
                        .pl(zpx(8.0))
                        .border_l_1()
                        .border_color(t.edge)
                        // The aside's width while the page has room. It shrinks ahead of everything
                        // to its left, down to its own content, before the branch gives anything up.
                        .when_some(floor, |el, w| {
                            el.flex_basis(zpx(w - 12.0)).flex_shrink(1000.)
                        })
                        .children(thoughts)
                        .children(divider)
                        // `SyncStatus` leads with the sessions button, flush against it.
                        .child(div().flex().items_center().children(sessions).child(server))
                        .children(update),
                ))
                .children(
                    popover.map(|p| {
                        hyprlayer_ui::popover::layer(hyprlayer_ui::popover::Layer::Page, p)
                    }),
                ),
        )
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
            let (body, remedy) = lost_copy(c.target(), error.as_ref());
            let own = matches!(c.target(), Target::Own);
            let retry = match (own, attempting) {
                (true, true) => "Starting…",
                (true, false) => "Start it now",
                (false, true) => "Reconnecting…",
                (false, false) => "Retry now",
            };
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
                                        .flex_1()
                                        .min_w_0()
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
                        .when_some(remedy, |card, remedy| {
                            card.child(tracked(
                                "recovery-remedy",
                                crate::features::hosts::widgets::remedy(&remedy, cx).relative(),
                            ))
                        })
                        .child(
                            div().flex().child(tracked(
                                "recovery-retry",
                                button("recovery-retry", retry, Variant::Subtle, Ground::Panel, cx)
                                    // Unoccluded, a click on Retry also lands on what sits beneath it.
                                    .occlude()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.connection.update(cx, |c, cx| c.connect(cx))
                                    })),
                            )),
                        ),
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

/// What a dropped link says about the server it reached, and what the person can do. A link to
/// this machine's server is a socket, so it drops only when that server ends; the client then
/// starts one. Over ssh only the link may have gone, and the host's server keeps running.
fn lost_copy(target: &Target, error: Option<&UiError>) -> (String, Option<String>) {
    match (error, target) {
        (Some(e), _) => (e.message.clone(), e.remedy.clone()),
        (None, Target::Own) => (
            "The server on this machine stopped. Hyprlayer is starting it again.".into(),
            None,
        ),
        (None, Target::LocalProfile(dir)) => (
            "That profile's server stopped, and this app doesn't start another profile's server."
                .into(),
            Some(format!(
                "Start it from the Hyprlayer that uses `{}`.",
                dir.display()
            )),
        ),
        (None, Target::Remote(_)) => (
            format!(
                "The link to {} dropped. Its sessions and terminals keep running there. Reconnecting…",
                target.name()
            ),
            None,
        ),
    }
}
