use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Render, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, div, svg,
};
use gpui_component::TitleBar;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::setup::{SetupStep, is_last_step, show_back, step_done};
use hyprlayer_core::Harness;
use hyprlayer_ui::art;
use hyprlayer_ui::blank::{self, Blank, Drawing};
use hyprlayer_ui::brand::Brand;
use hyprlayer_ui::button::{self as ui_button, ButtonFrame};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::Onboarding;
use crate::error::UiError;
use crate::features::terminal::TerminalView;
use crate::navigation::titlebar::left_inset;

pub(super) struct Shell {
    pub(super) title: &'static str,
    pub(super) body: AnyElement,
    pub(super) back: bool,
    pub(super) next: Option<(bool, &'static str)>,
    pub(super) footer: Option<AnyElement>,
    pub(super) show_hint: bool,
}

pub(super) fn brand_for(harness: Harness) -> Brand {
    match harness {
        Harness::Claude => Brand::Claude,
        Harness::Codex => Brand::OpenAi,
        Harness::Antigravity => Brand::Antigravity,
        Harness::Opencode => Brand::OpenCode,
    }
}

const PAGE_WIDTH: f32 = 592.0;

fn drawing(step: SetupStep, unsupported: bool) -> Drawing {
    match step {
        _ if unsupported => blank::TRAIN,
        SetupStep::Clis => blank::STATION,
        SetupStep::Lead => blank::TRACKS,
        SetupStep::Thoughts => blank::TRAIN,
    }
}

pub(super) fn card(t: Tokens) -> Div {
    div()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel.opacity(0.9))
        .px(zpx(20.0))
        .py(zpx(14.0))
        .flex()
        .flex_col()
}

pub(super) fn check_dot(t: Tokens) -> Div {
    div()
        .size(zpx(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(t.ok)
        .text_color(t.accent_ink)
        .child(icon(Key::Check, IconSize::Xs))
}

pub(super) fn empty_dot(t: Tokens) -> Div {
    div()
        .size(zpx(18.0))
        .flex_none()
        .rounded_full()
        .border_1()
        .border_color(t.line_strong)
}

pub(super) fn failed_dot(t: Tokens) -> Div {
    div()
        .size(zpx(18.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(t.bad)
        .text_color(t.bad)
        .child(icon(Key::Close, IconSize::Xs))
}

pub(super) fn spinner(t: Tokens) -> impl IntoElement {
    hyprlayer_ui::icon::spinner(IconSize::Sm, t.ink_dim)
}

pub(super) fn button(
    id: impl Into<ElementId>,
    primary: bool,
    enabled: bool,
    ground: Ground,
    t: Tokens,
) -> Stateful<Div> {
    let el = div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(8.0))
        .px(zpx(12.0))
        .py(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM);
    let (border, bg, ink, hover) = if primary && !enabled {
        (
            gpui::transparent_black(),
            hyprlayer_ui::theme::disabled_fill(&t),
            hyprlayer_ui::theme::disabled_ink(&t),
            t.accent_hover,
        )
    } else if primary {
        (t.accent, t.accent, t.accent_ink, t.accent_hover)
    } else {
        (t.edge, t.fill(ground), t.ink, t.edge.opacity(0.6))
    };
    let el = el.border_color(border).bg(bg).text_color(ink);
    if enabled {
        el.cursor_pointer()
            .tab_index(0)
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .focus_visible(move |s| s.bg(hover))
            .hover(move |s| s.bg(hover))
    } else if primary {
        el
    } else {
        el.opacity(0.5)
    }
}

pub(super) fn cta(id: &'static str, enabled: bool, cx: &App) -> ButtonFrame {
    ui_button::cta(id, enabled, cx)
}

pub(super) fn cta_straight(id: &'static str, enabled: bool, cx: &App) -> ButtonFrame {
    ui_button::cta_straight(id, enabled, cx)
}

pub(super) fn primary_action(
    id: impl Into<ElementId>,
    enabled: bool,
    height: f32,
    cx: &App,
) -> ButtonFrame {
    ButtonFrame::slanted(id, height, !enabled, cx)
        .relative()
        .h(zpx(height))
        .px(zpx(12.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
}

pub(super) fn skip_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    t: Tokens,
) -> Stateful<Div> {
    button(id, false, enabled, Ground::Surface, t)
        .h(zpx(38.0))
        .px(zpx(15.0))
        .py_0()
        .font_weight(FontWeight::SEMIBOLD)
        .bg(t.panel.opacity(0.7))
        .text_color(t.ink_2)
        .child(label)
}

pub(super) fn field(label: &'static str, t: Tokens) -> Div {
    div().flex().flex_col().child(
        div()
            .mb(zpx(4.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink_dim)
            .child(label),
    )
}

pub(super) fn error_note(error: &UiError, dismiss: Option<Stateful<Div>>, t: Tokens) -> Div {
    let dismissable = dismiss.is_some();
    div()
        .relative()
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.bad.opacity(0.3))
        .bg(t.bad.opacity(0.1))
        .p(zpx(12.0))
        .typed(Type::Body)
        .children(dismiss)
        .child(
            div()
                .text_color(t.bad_ink)
                .when(dismissable, |el| el.pr(zpx(20.0)))
                .child(error.message.clone()),
        )
        .children(
            error
                .remedy
                .clone()
                .map(|r| div().mt(zpx(4.0)).text_color(t.ink_dim).child(r)),
        )
}

pub(super) fn terminal_box(view: &Entity<TerminalView>, height: f32, t: Tokens) -> Div {
    div()
        .relative()
        .h(zpx(height))
        .overflow_hidden()
        .rounded(zpx(8.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.surface)
        .child(view.clone())
}

impl Onboarding {
    fn render_frame(&self, window: &Window, cx: &mut Context<Self>) -> TitleBar {
        let t = tokens(cx);
        let progress = (self.known() && !self.unsupported).then(|| {
            SetupStep::ALL.into_iter().map(|step| {
                let done = self
                    .status
                    .as_ref()
                    .is_some_and(|status| step_done(step, status));
                let active = step == self.step;
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0))
                    .text_color(match (active, done) {
                        (true, _) => t.ink,
                        (false, true) => t.ink_dim,
                        (false, false) => t.ink_4,
                    })
                    .child(
                        icon(Key::Check, IconSize::Xs).when(active || !done, |el| el.invisible()),
                    )
                    .child(
                        div()
                            .relative()
                            .child(
                                div()
                                    .invisible()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(step.label()),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                                    .child(step.label()),
                            ),
                    )
            })
        });
        let zoom = f32::from(window.rem_size()) / BASE_REM;
        let bar = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .children(progress.map(|items| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(zpx(22.0))
                    .typed(Type::UiSm)
                    .children(items)
            }))
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(svg().size(zpx(20.0)).path(art::MARK).text_color(t.accent))
                    .child(
                        div()
                            .typed(Type::Ui)
                            .font_family(fonts::WORDMARK)
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.ink)
                            .child("Hyprlayer"),
                    )
                    .child(tracked(
                        "setup-server-label",
                        div().relative().typed(Type::Ui).text_color(t.ink_4).child(
                            match self.services.connection.read(cx).target() {
                                Target::Remote(host) => format!("· {}", host.label),
                                Target::Own | Target::LocalProfile(_) => "· setup".into(),
                            },
                        ),
                    )),
            )
            .child(div().flex_1())
            .child(tracked(
                "setup-exit",
                div()
                    .id("setup-exit")
                    .relative()
                    .h_full()
                    .px(zpx(12.0))
                    .flex()
                    .items_center()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |s| s.text_color(t.ink))
                    .hover(move |s| s.text_color(t.ink))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|this, _, _, cx| this.exit(cx)))
                    .child("Exit setup"),
            ));
        TitleBar::new()
            .h(zpx(40.0))
            .pl(left_inset(zoom, window))
            .bg(t.panel)
            .border_color(t.edge)
            .on_close_window(|_, _, cx| cx.quit())
            .child(bar)
    }

    fn render_shell(&self, shell: Shell, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let next_el = match (shell.footer, shell.next) {
            (Some(footer), _) => Some(footer),
            (None, Some((enabled, label))) => {
                let next_slanted =
                    self.step != crate::features::onboarding::SetupStep::Clis || enabled;
                let btn = if next_slanted {
                    cta("setup-next", enabled, cx)
                } else {
                    cta_straight("setup-next", enabled, cx)
                };
                Some(
                    tracked(
                        "setup-next",
                        btn.when(enabled, |el| {
                            el.on_click(cx.listener(|this, _, window, cx| this.next(window, cx)))
                        })
                        .child(label)
                        .child(icon(Key::ArrowRight, IconSize::Sm)),
                    )
                    .into_any_element(),
                )
            }
            (None, None) => None,
        };
        let has_footer = shell.back || next_el.is_some();
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(zpx(18.0))
                    .typed(Type::Display)
                    .text_color(t.ink)
                    .child(shell.title),
            )
            .child(shell.body)
            .when(has_footer, |el| {
                el.child(
                    div()
                        .mt(zpx(16.0))
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .when(shell.back, |el| {
                            el.child(tracked(
                                "setup-back",
                                div()
                                    .id("setup-back")
                                    .relative()
                                    .h(zpx(38.0))
                                    .px(zpx(10.0))
                                    .flex()
                                    .items_center()
                                    .gap(zpx(8.0))
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink_dim)
                                    .cursor_pointer()
                                    .tab_index(0)
                                    .focus_visible(move |s| s.text_color(t.ink))
                                    .hover(move |s| s.text_color(t.ink))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.back(window, cx)),
                                    )
                                    .child(icon(Key::ArrowLeft, IconSize::Sm))
                                    .child("Back"),
                            ))
                        })
                        .child(div().flex_1())
                        .when(shell.show_hint, |el| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(6.0))
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_4)
                                    .child(
                                        div()
                                            .rounded(zpx(3.0))
                                            .border_1()
                                            .border_color(t.edge)
                                            .bg(t.panel.opacity(0.7))
                                            .px(zpx(6.0))
                                            .py(zpx(2.0))
                                            .typed(Type::Meta)
                                            .text_color(t.ink_dim)
                                            .child("↵"),
                                    )
                                    .child(div().min_w_0().child("to continue")),
                            )
                        })
                        .children(next_el),
                )
            })
    }

    fn update_server_screen(&self, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        let label = format!("{} is too old for setup", self.server_name(cx));
        let hosts = self.hosts.clone();
        let (updating, work, host_err) = {
            let h = self.hosts.read(cx);
            (h.updating, h.work_label(), h.update_error.clone())
        };
        let err = host_err.or_else(|| {
            self.update_server_error
                .as_ref()
                .map(|message| crate::error::UiError {
                    code: "update_server_failed".into(),
                    message: message.clone(),
                    remedy: None,
                })
        });
        let right = if updating {
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(spinner(t))
                .child(work.unwrap_or_else(|| "Updating server…".into()))
                .into_any_element()
        } else {
            tracked(
                "setup-update-server",
                primary_action("setup-update-server", true, 34.0, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_server_error = None;
                        hosts.update(cx, |h, cx| h.request_update(true, cx));
                        cx.notify();
                    }))
                    .child("Update server"),
            )
            .into_any_element()
        };
        Shell {
            title: "Update the server",
            body: card(t)
                .gap(zpx(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(icon(Key::Server, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .typed(Type::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                                .child(label),
                        )
                        .child(right),
                )
                .children(err.as_ref().map(|e| error_note(e, None, t)))
                .into_any_element(),
            back: false,
            next: None,
            footer: None,
            show_hint: false,
        }
    }

    pub(super) fn back_visible(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| show_back(self.start, self.step, status))
    }

    pub(super) fn lead_next_label(&self) -> &'static str {
        let skipped = self.skipped_vec();
        match &self.status {
            Some(status) if is_last_step(self.start, SetupStep::Lead, &skipped, status) => {
                "Open Hyprlayer"
            }
            _ => "Next",
        }
    }
}

impl gpui::Focusable for Onboarding {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus.clone()
    }
}

impl Render for Onboarding {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending(window, cx);
        let t = tokens(cx);
        let page = if self.known() {
            let shell = if self.unsupported {
                self.update_server_screen(cx)
            } else {
                match self.step {
                    SetupStep::Clis => self.clis_step(cx),
                    SetupStep::Lead => self.lead_step(cx),
                    SetupStep::Thoughts => self.thoughts_step(window, cx),
                }
            };
            let content = self.render_shell(shell, cx);
            Blank::new("setup-body", drawing(self.step, self.unsupported), content)
                .width(PAGE_WIDTH)
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(spinner(t))
                .into_any_element()
        };
        tracked(
            "setup",
            div()
                .id("setup")
                .key_context("Setup")
                .track_focus(&self.focus)
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .bg(t.surface)
                .child(self.render_frame(window, cx))
                .child(div().relative().flex_1().min_h_0().child(page)),
        )
    }
}
