//! The status bar (`StatusBar.tsx`): the workstream's branch and diff, the live sessions, and the
//! server item. The bar says a word and a dot; versions and reasons live in its popover, and a
//! dropped link gets a toast, never a modal (`feedback_server_status_ux`).

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, TextRun,
    Window, div,
};
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::{tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

const BRANCH_RESERVE: f32 = 120.0;
const BRANCH_MIN_PROTECT: f32 = 44.0;
const BREATHING_ROOM: f32 = 24.0;
const BRANCH_COPIED_FOR: Duration = Duration::from_millis(1500);

use crate::connection::Status;
use crate::error::UiError;
use crate::navigation::Navigation;
use hyprlayer_client::hosts::Target;

mod breakdown;
mod cluster;
pub mod controls;
mod goal_chip;
mod server;

pub use cluster::SessionControls;
pub use goal_chip::GoalChip;
pub use server::{ServerPopover, ServerStatus, ServerStatusProps};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Ok,
    Warn,
    Bad,
}

impl Tone {
    pub(super) fn color(self, t: Tokens) -> Hsla {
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
    Context,
    ServerLabel,
    Effort,
}

impl Drops {
    /// The page width, in CSS px, below which the bar drops it.
    fn below(self) -> f32 {
        match self {
            Self::Diff => 960.,
            Self::Context => 780.,
            Self::ServerLabel => 660.,
            Self::Effort => 500.,
        }
    }
}

pub(super) fn measure_text(
    text: &str,
    token: Type,
    weight: Option<FontWeight>,
    window: &Window,
) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let spec = token.spec();
    let font = gpui::Font {
        weight: weight.unwrap_or(spec.weight),
        ..gpui::font(spec.family)
    };
    let size = token.size().to_pixels(window.rem_size());
    let run = TextRun {
        len: text.len(),
        font,
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let width = window
        .text_system()
        .shape_line(SharedString::from(text.to_string()), size, &[run], None)
        .width;
    let css_px = f32::from(zpx(1.0).to_pixels(window.rem_size())).max(0.001);
    (f32::from(width) / css_px).ceil()
}

/// "offline · 12s", then a compact age past a minute.
pub(super) fn age(secs: u64) -> String {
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

    fn copy_branch(&mut self, branch: String, cx: &mut Context<Self>) {
        crate::effects::run(
            crate::effects::Effect::Copy {
                text: branch.clone(),
            },
            cx,
        );
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BRANCH_COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.branch_copied = None;
                cx.notify();
            });
        });
        self.branch_copied = Some((branch, timer));
        cx.notify();
    }

    fn branch_copied_shown(&self, cx: &App) -> bool {
        let Some((copied, _)) = &self.branch_copied else {
            return false;
        };
        self.route
            .item()
            .and_then(|id| self.workstream(id, cx))
            .filter(|w| {
                w.item.worktree_mode != hyprlayer_models::WorktreeMode::Folder && w.git.exists
            })
            .is_some_and(|w| w.git.branch.as_deref().unwrap_or("detached") == copied)
    }

    /// `RepoStatus`: a git workstream's branch and its uncommitted diff, as two items of the bar's
    /// row: the branch truncates down to its icon, the counts keep their width.
    fn render_repo(&self, cx: &Context<Self>) -> Vec<AnyElement> {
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
        let copied = self
            .branch_copied
            .as_ref()
            .is_some_and(|(copied, _)| copied == &branch);
        let tip_branch = branch.clone();
        let copy_text = branch.clone();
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
                    .id("status-branch")
                    .relative()
                    .h(zpx(24.0))
                    .px(zpx(6.0))
                    .min_w(zpx(30.0))
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .rounded(zpx(3.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.panel_2))
                    .when(!copied, |el| el.tooltip(tip(tip_branch)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_branch(copy_text.clone(), cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .text_color(if copied { t.ok } else { t.ink_dim })
                            .child(icon(
                                if copied { Key::Check } else { Key::Branch },
                                Size::Xs,
                            )),
                    )
                    .child(div().min_w_0().truncate().text_color(t.ink_2).child(branch)),
            )
            .into_any_element(),
        )
        .chain(diff)
        .collect()
    }

    fn server_budget(
        &self,
        window: &Window,
        practice: bool,
        outdated: bool,
        workstream: Option<&str>,
        cx: &App,
    ) -> (u32, f32, f32) {
        let gap = 12.0;
        let inner = (self.page_width() - 24.0).max(0.0);
        let mut left = gap + BREATHING_ROOM;
        let mut left_min = gap;
        if !practice
            && let Some(w) = (self.route.item())
                .and_then(|id| self.workstream(id, cx))
                .filter(|w| {
                    w.item.worktree_mode != hyprlayer_models::WorktreeMode::Folder && w.git.exists
                })
        {
            let branch = w.git.branch.as_deref().unwrap_or("detached");
            let natural = 30.0 + measure_text(branch, Type::Meta, None, window);
            left += natural.min(BRANCH_RESERVE) + gap;
            left_min += natural.min(BRANCH_MIN_PROTECT) + gap;
            if self.bar_shows(Drops::Diff) {
                let diff_w = measure_text(
                    &format!("+{}", compact(w.git.additions)),
                    Type::Meta,
                    None,
                    window,
                ) + 6.0
                    + measure_text(
                        &format!("−{}", compact(w.git.deletions)),
                        Type::Meta,
                        None,
                        window,
                    );
                left += diff_w + gap;
                left_min += diff_w + gap;
            }
        }
        if let Some(step) = self
            .tour
            .as_ref()
            .and_then(|t| t.upgrade())
            .and_then(|t| crate::features::tour::Tour::resume_step_label(&t, cx))
        {
            let tour_w = 16.0
                + 12.0
                + 6.0
                + measure_text("Resume tour", Type::Meta, None, window)
                + 6.0
                + measure_text(&step, Type::Meta, None, window);
            left += tour_w + gap;
            left_min += tour_w + gap;
        }
        if !practice {
            let controls_w = self
                .session_controls
                .read(cx)
                .reserved_width(self, window, cx);
            left += controls_w;
            left_min += controls_w;
            if self.scripts_workstream(cx).is_some() {
                left += 30.0;
                left_min += 30.0;
            }
        }
        let mut sync_chrome = 9.0;
        if !practice {
            sync_chrome += crate::features::session_extras::sessions::button_width(
                self,
                workstream,
                cx,
                |text| measure_text(text, Type::Meta, None, window),
            );
        }
        if outdated && !practice {
            sync_chrome += 8.0
                + 14.0
                + 12.0
                + 6.0
                + measure_text(
                    "Update server",
                    Type::Meta,
                    Some(FontWeight::SEMIBOLD),
                    window,
                );
        }
        let budget = (inner - left - sync_chrome).max(0.0).floor() as u32;
        (budget, inner, left_min + sync_chrome)
    }

    pub fn render_status_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let practice = self.in_practice(cx);
        let t = tokens(cx);
        let floor =
            (!practice && self.route.item().is_some() && crate::features::changes::shows(self))
                .then(|| self.docked_aside_width());
        let outdated = {
            let h = self.hosts.read(cx);
            !h.updating && h.link(cx).is_some_and(|l| l.outdated)
        };
        let workstream = (!practice).then(|| self.scripts_workstream(cx)).flatten();
        let sessions = (!practice)
            .then(|| {
                crate::features::session_extras::sessions::button(self, workstream.as_deref(), cx)
            })
            .flatten();
        let mut control_props = (!practice).then(|| self.session_controls_props(cx));
        if let Some(props) = control_props.clone() {
            self.session_controls.update(cx, |c, _| c.sync_props(props));
        }
        let stats_enabled = self.toggles().server_stats;
        let (budget, inner, min_left_for_model) = if !practice {
            self.server_budget(window, practice, outdated, workstream.as_deref(), cx)
        } else {
            (0, 0.0, 0.0)
        };
        let server_props = ServerStatusProps {
            show_label: self.bar_shows(Drops::ServerLabel),
            compact: self.compact(),
            stats_enabled,
            status_open: self.status_open,
            practice,
            lost_at: self.lost_at,
            tab_activity_rev: self.tab_activity_rev,
            budget,
        };
        let server_entity = self.server_status.clone();
        let (stats_shown, server_used_w) =
            server_entity.update(cx, |s, cx| s.sync_and_plan(self, server_props, window, cx));
        let protect_model =
            !practice && (stats_shown || min_left_for_model + server_used_w + 4.0 <= inner);
        let controls = control_props.take().map(|mut props| {
            props.protect_model = protect_model;
            let entity = self.session_controls.clone();
            entity.update(cx, |c, cx| {
                c.sync_props(props);
                c.render_items(self, cx)
            })
        });
        let server = self.server_status.clone();
        let branch_copied_tip = (!practice && self.branch_copied_shown(cx)).then(|| {
            hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                div()
                    .absolute()
                    .left(zpx(12.0))
                    .bottom(zpx(38.0))
                    .child(tracked(
                        "tooltip:Copied",
                        div()
                            .relative()
                            .bg(t.panel)
                            .border_1()
                            .border_color(t.edge)
                            .rounded(zpx(4.0))
                            .shadow_md()
                            .px(zpx(8.0))
                            .py(zpx(2.0))
                            .typed(Type::UiSm)
                            .text_color(t.ink)
                            .whitespace_nowrap()
                            .child("Copied"),
                    )),
            )
        });
        let repo = if practice {
            Vec::new()
        } else {
            self.render_repo(cx)
        };
        // A pending update runs to the bar's right edge.
        let update = (outdated && !practice).then(|| {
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
        let popover = self.status_open.then(|| {
            let stats_shown = stats_enabled && !practice;
            let rev = self.tab_activity_rev;
            self.server_popover
                .update(cx, |p, cx| p.sync(stats_shown, rev, cx));
            self.server_popover.clone()
        });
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
                .children(repo)
                .children(
                    self.tour
                        .as_ref()
                        .and_then(|t| t.upgrade())
                        .and_then(|t| crate::features::tour::Tour::resume_button(&t, cx)),
                )
                .child(div().flex_1().when(stats_shown, |el| el.min_w(zpx(12.0))))
                .children(controls.into_iter().flatten().flatten())
                // The Scripts toggle trails the session controls by 4px.
                .children(
                    (!practice)
                        .then(|| self.scripts_button(cx))
                        .flatten()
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
                        // `SyncStatus` leads with the sessions button, flush against it.
                        .child(div().flex().items_center().children(sessions).child(server))
                        .children(update),
                ))
                .children(branch_copied_tip)
                .children(popover.map(|p| {
                    hyprlayer_ui::popover::layer(
                        hyprlayer_ui::popover::Layer::Page,
                        div().absolute().right(zpx(8.0)).bottom(zpx(38.0)).child(p),
                    )
                })),
        )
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
