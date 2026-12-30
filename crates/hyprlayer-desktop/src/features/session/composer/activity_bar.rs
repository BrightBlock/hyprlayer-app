use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, App, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task as GpuiTask, Window,
    div,
};
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::popover::Popover;
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::models::TurnKind;
use hyprlayer_ui::button::{ButtonFrame, Look, Scale, web_button_state};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon, spinner, work_pulse};
use hyprlayer_ui::popover::{popover, trigger as menu_tile};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::super::activity::{self, Activity};
use super::super::background::{Task, TaskStatus};
use super::super::store::Timing;
use super::super::sync::{SyncPhase, SyncState};
use super::super::tools::Naming;
use super::super::transcript::harness_label;
use super::menus::Popup;
use super::{Composer, ComposerEvent};
use crate::format;
use crate::services::agent_title;

/// `syncNotice` without the no-sync fallback.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Notice {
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
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Notice::Behind { .. } => "behind",
            Notice::Retry { .. } => "retry",
            Notice::Syncing { .. } => "syncing",
            Notice::Synced { .. } => "synced",
            Notice::Guard { .. } => "guard",
        }
    }

    pub(super) fn count(&self) -> Option<u64> {
        match self {
            Notice::Behind { count, .. }
            | Notice::Retry { count, .. }
            | Notice::Syncing { count }
            | Notice::Guard { count, .. } => Some(*count),
            Notice::Synced { .. } => None,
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
    let pending = sync.behind() || sync.flushable;
    let count = sync
        .pending_turns
        .iter()
        .filter(|turn| turn.kinds.contains(&TurnKind::User))
        .count() as u64;
    let device = sync.device_label().to_string();
    // A pull started from the guard keeps the card, so the draft's warning doesn't flicker away.
    if sync.phase == SyncPhase::Guard || (sync.phase == SyncPhase::Syncing && sync.draft && pending)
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
        SyncPhase::Syncing if pending => Some(Notice::Syncing { count }),
        _ => sync
            .synced_with
            .clone()
            .map(|device| Notice::Synced { device }),
    }
}

fn noun(n: u64) -> &'static str {
    if n == 1 { "turn" } else { "turns" }
}

fn turns(n: u64) -> String {
    format!("{n} {}", noun(n))
}

/// Child view for the activity bar above the composer so its 1s elapsed timer re-renders
/// only this strip, not `Composer` or `SessionTab`.
#[derive(Default)]
pub(super) struct ActivityBarView {
    activity: Option<Activity>,
    tick: Option<GpuiTask<()>>,
}

impl ActivityBarView {
    pub(super) fn set(&mut self, next: Option<Activity>, cx: &mut Context<Self>) {
        if self.activity == next {
            return;
        }
        let ticking = next.as_ref().is_some_and(|a| a.since.is_some());
        self.activity = next;
        match (ticking, self.tick.is_some()) {
            (true, false) => {
                self.tick = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }));
            }
            (false, true) => self.tick = None,
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn is_shown(&self) -> bool {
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

impl Composer {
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

    pub(super) fn activity(&self, cx: &App) -> Option<Activity> {
        let entry = self.entry(cx);
        let harness = entry.and_then(|e| e.harness).or(self.harness);
        let titles = |id: &str| agent_title(id, cx);
        let ctx = activity::Ctx {
            harness: harness.map_or("the agent", |h| harness_label(Some(h))),
            naming: Naming {
                harness,
                mcp_servers: entry.map_or(&[][..], |e| e.view.mcp_servers.as_slice()),
                cwd: Some(self.workstream.worktree_path.as_str()),
                titles: Some(&titles),
            },
            started: self.session.is_some() || self.starting,
        };
        activity::status(entry, &self.clock, ctx)
    }

    pub(super) fn sync_notice(&self, cx: &App) -> Option<Notice> {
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
    pub(super) fn background(&self, cx: &App) -> &[(Task, f64)] {
        match self
            .entry(cx)
            .is_some_and(|e| e.live && !is_terminal(e.view.state))
        {
            true => &self.clock.tasks,
            false => &[],
        }
    }

    pub(super) fn sync_activity(&self, cx: &mut Context<Self>) {
        let next = self.activity(cx);
        self.activity_bar.update(cx, |bar, cx| bar.set(next, cx));
    }

    /// The task list's tick and a held notice's age, only while one shows; the activity bar
    /// ticks inside its own `ActivityBarView` child entity.
    pub(super) fn retick(&mut self, cx: &mut Context<Self>) {
        let ticking = (self.open == Popup::Background && !self.background(cx).is_empty())
            || matches!(
                self.sync_notice(cx),
                Some(Notice::Behind { at: Some(_), .. })
            );
        match (ticking, self._tick.is_some()) {
            (true, false) => {
                self._tick = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }))
            }
            (false, true) => self._tick = None,
            _ => {}
        }
    }

    /// `BackgroundTasksIndicator`: the count chip, and a popover listing what still runs.
    pub(super) fn background_popover(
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

    pub(super) fn notice_view(
        &self,
        notice: &Notice,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let t = tokens(cx);
        let model = self.session.clone();
        let pull =
            move |label: &str, primary: bool, disabled: bool, cx: &App| -> gpui::AnyElement {
                let model = model.clone();
                if primary {
                    let b = ButtonFrame::slanted("composer:pull", 24.0, disabled, cx)
                        .relative()
                        .h(zpx(24.0))
                        .px(zpx(8.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .gap(zpx(6.0))
                        .typed(Type::Ui)
                        .font_weight(FontWeight::MEDIUM)
                        .child(icon(Key::ArrowDown, Size::Xs))
                        .child(label.to_string())
                        .when(!disabled, |b| {
                            b.on_click(move |_, _, cx| {
                                if let Some(model) = &model {
                                    model.update(cx, |m, cx| m.pull_now(cx));
                                }
                            })
                        });
                    return tracked("composer:pull", b).into_any_element();
                }
                let b = web_button_state(
                    "composer:pull",
                    label.to_string(),
                    Look::Ghost,
                    Scale::Sm,
                    false,
                    disabled,
                    cx,
                )
                .when(!disabled, |b| {
                    b.tab_index(0)
                        .focus_visible(move |s| s.bg(t.edge.opacity(0.6)))
                        .on_click(move |_, _, cx| {
                            if let Some(model) = &model {
                                model.update(cx, |m, cx| m.pull_now(cx));
                            }
                        })
                });
                tracked("composer:pull", b).into_any_element()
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
            Notice::Syncing { count } => {
                let what = if *count > 0 {
                    turns(*count)
                } else {
                    "new turns".into()
                };
                line()
                    .child(icon(Key::Loading, Size::Xs))
                    .child(format!("Syncing {what} · keep typing, send waits"))
                    .into_any_element()
            }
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
                                        this.send(Timing::NextStep, false, window, cx)
                                    })),
                            )),
                    )
                    .into_any_element()
            }
        }
    }
}
