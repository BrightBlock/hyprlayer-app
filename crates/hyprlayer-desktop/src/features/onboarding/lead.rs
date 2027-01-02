use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_client::setup::{
    self, first_available_method, harness_kind, lead_need_for, lead_show_skip,
    supported_lead_harnesses, tool_link, tool_name,
};
use hyprlayer_core::Harness;
use hyprlayer_core::process::binaries::BinaryState;
use hyprlayer_core::runtime::setup::{LeadNeed, SetupStatus};
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::Onboarding;
use super::view::{Shell, button, cta, error_note, skip_button, spinner};
use crate::format::harness_brand;

fn bare_version(version: Option<&str>) -> String {
    version
        .map(|v| v.strip_prefix('v').unwrap_or(v).to_string())
        .unwrap_or_default()
}

impl Onboarding {
    pub(super) fn lead_step(&self, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        let Some(status) = self.status.clone() else {
            return Shell {
                title: "Choose your Lead",
                body: div()
                    .flex()
                    .justify_center()
                    .py(zpx(48.0))
                    .child(spinner(t))
                    .into_any_element(),
                back: self.back_visible(),
                next: Some((false, self.lead_next_label())),
                footer: None,
                show_hint: false,
            };
        };

        let cli_methods = self
            .clis
            .cli_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let tool_methods = self
            .clis
            .tool_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let can_tools = self.can_install_tools(cx);
        let features = self.server_features(cx);

        let cards: Vec<AnyElement> = supported_lead_harnesses(&features)
            .into_iter()
            .map(|harness| {
                self.render_lead_card(
                    harness,
                    &status,
                    &cli_methods,
                    &tool_methods,
                    can_tools,
                    t,
                    cx,
                )
                .into_any_element()
            })
            .collect();
        let cols = cards.len() as u16;

        let notice = self
            .lead
            .selected
            .and_then(|harness| self.render_lead_notice(harness, &status, t, cx));

        let install_err = self.lead.install_error.as_ref().map(|(_, msg)| {
            div()
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.bad.opacity(0.3))
                .bg(t.bad.opacity(0.08))
                .p(zpx(12.0))
                .typed(Type::Body)
                .text_color(t.bad_ink)
                .child(msg.clone())
        });
        let save_err = self
            .lead
            .save_error
            .as_ref()
            .map(|e| error_note(e, None, t));

        let can_next = self.can_continue(cx);
        let show_skip = lead_show_skip(self.lead.selected, &status, &features);
        let back = self.back_visible();
        let next_label = self.lead_next_label();
        let busy = self.lead.saving || self.lead.installing.is_some();

        let footer =
            show_skip.then(|| self.render_lead_skip_footer(can_next, next_label, busy, t, cx));

        Shell {
            title: "Choose your Lead",
            body: div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(div().grid().grid_cols(cols).gap(zpx(8.0)).children(cards))
                .children(notice)
                .children(install_err)
                .children(save_err)
                .into_any_element(),
            back,
            next: (!show_skip).then_some((can_next, next_label)),
            footer,
            show_hint: !show_skip && can_next && back,
        }
    }

    fn render_lead_skip_footer(
        &self,
        can_next: bool,
        next_label: &'static str,
        busy: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(tracked(
                "setup-skip",
                skip_button("setup-skip", "Skip for now", !busy, t).when(!busy, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| this.skip(window, cx)))
                }),
            ))
            .child(tracked(
                "setup-next",
                cta("setup-next", can_next, cx)
                    .when(can_next, |el| {
                        el.on_click(cx.listener(|this, _, window, cx| this.next(window, cx)))
                    })
                    .child(next_label)
                    .child(icon(Key::ArrowRight, IconSize::Sm)),
            ))
            .into_any_element()
    }

    fn render_missing_lead_action(
        &self,
        harness: Harness,
        has_installer: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = harness_kind(harness);
        if self.lead.installing == Some(harness) {
            return div()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(spinner(t))
                .child("Installing…")
                .into_any_element();
        }
        if self.clis.methods_loading {
            return div().into_any_element();
        }
        if has_installer {
            let id = format!("setup-lead-install:{}", harness.as_str());
            return tracked(
                id.clone(),
                button(
                    SharedString::from(id),
                    false,
                    self.lead.installing.is_none(),
                    Ground::Panel,
                    t,
                )
                .h(zpx(26.0))
                .px(zpx(10.0))
                .py_0()
                .typed(Type::Ui)
                .bg(gpui::transparent_black())
                .text_color(t.ink_2)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.install_lead_provider(harness, window, cx);
                }))
                .child("Install"),
            )
            .into_any_element();
        }
        let id = format!("setup-lead-get:{}", harness.as_str());
        let url = tool_link(kind).url.to_string();
        tracked(
            id.clone(),
            button(SharedString::from(id), false, true, Ground::Panel, t)
                .h(zpx(26.0))
                .px(zpx(10.0))
                .py_0()
                .typed(Type::Ui)
                .bg(gpui::transparent_black())
                .text_color(t.ink_2)
                .on_click(move |_, _, cx| {
                    crate::effects::open_link(url.clone(), cx);
                })
                .child("Get")
                .child(icon(Key::External, IconSize::Xs)),
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_lead_card(
        &self,
        harness: Harness,
        status: &SetupStatus,
        cli_methods: &[hyprlayer_core::runtime::settings_service::CliInstallMethod],
        tool_methods: &[hyprlayer_core::runtime::settings_service::ToolInstallMethods],
        can_tools: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = harness_kind(harness);
        let agent = status.agents.iter().find(|a| a.harness == harness);
        let found = agent.is_some_and(|a| a.binary.state != BinaryState::Missing);
        let selected = found && self.lead.selected == Some(harness);
        let card_id = format!("setup-lead:{}", harness.as_str());
        let box_id = format!("setup-lead-card:{}", harness.as_str());

        if found {
            let ver = bare_version(agent.and_then(|a| a.binary.version.as_deref()));
            let el = div()
                .id(SharedString::from(card_id.clone()))
                .relative()
                .w_full()
                .min_w_0()
                .h(zpx(60.0))
                .px(zpx(12.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .rounded(zpx(5.0))
                .border_1()
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(move |s| s.bg(t.accent_soft))
                .when(selected, |el| el.border_color(t.accent).bg(t.panel_2))
                .when(!selected, |el| {
                    el.border_color(t.edge)
                        .bg(t.panel)
                        .hover(move |s| s.bg(t.panel_2))
                })
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |this, _, _, cx| this.select_lead(harness, cx)))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink)
                        .child(mark(harness_brand(harness.as_str()), IconSize::Sm)),
                )
                .child(
                    div()
                        .typed(Type::Body)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink)
                        .truncate()
                        .child(tool_name(kind)),
                )
                .child(div().flex_1())
                .child(div().typed(Type::Meta).text_color(t.ink_dim).child(ver));
            return tracked(box_id, div().w_full().min_w_0().child(tracked(card_id, el)));
        }

        let has_installer =
            first_available_method(kind, cli_methods, tool_methods, can_tools).is_some();
        let action = self.render_missing_lead_action(harness, has_installer, t, cx);

        let missing_el = div()
            .w_full()
            .min_w_0()
            .h(zpx(60.0))
            .px(zpx(12.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(mark(harness_brand(harness.as_str()), IconSize::Sm)),
            )
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_dim)
                    .truncate()
                    .child(tool_name(kind)),
            )
            .child(div().flex_1())
            .child(action);
        tracked(box_id, div().w_full().min_w_0().child(missing_el))
    }

    fn render_lead_notice(
        &self,
        harness: Harness,
        status: &SetupStatus,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let need = lead_need_for(harness, status)?;
        let kind = harness_kind(harness);
        let box_base = div()
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .min_h(zpx(50.0))
            .pl(zpx(14.0))
            .pr(zpx(12.0))
            .py(zpx(8.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(10.0));

        match need {
            LeadNeed::SignIn if self.lead.signing_in => Some(
                box_base
                    .child(spinner(t))
                    .child(
                        div()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child("Waiting for sign-in"),
                    )
                    .child(div().flex_1())
                    .child(tracked(
                        "setup-lead-sign-in-cancel",
                        div()
                            .id("setup-lead-sign-in-cancel")
                            .relative()
                            .h(zpx(28.0))
                            .px(zpx(12.0))
                            .flex()
                            .items_center()
                            .rounded(zpx(3.0))
                            .typed(Type::Ui)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink_dim)
                            .cursor_pointer()
                            .tab_index(0)
                            .focus_visible(move |s| s.text_color(t.ink))
                            .hover(move |s| s.text_color(t.ink))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_lead_sign_in(cx)))
                            .child("Cancel"),
                    ))
                    .child(tracked(
                        "setup-lead-sign-in-again",
                        button("setup-lead-sign-in-again", false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .bg(t.panel_2)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_lead_sign_in(harness, window, cx);
                            }))
                            .child("Open again"),
                    )),
            ),
            LeadNeed::SignIn => Some(
                box_base
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(mark(harness_brand(harness.as_str()), IconSize::Sm)),
                    )
                    .child(
                        div()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(format!("Sign in to {} for your Lead", tool_name(kind))),
                    )
                    .child(div().flex_1())
                    .child(tracked(
                        "setup-lead-sign-in",
                        button("setup-lead-sign-in", false, true, Ground::Panel, t)
                            .h(zpx(28.0))
                            .py_0()
                            .typed(Type::Ui)
                            .bg(t.panel_2)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_lead_sign_in(harness, window, cx);
                            }))
                            .child("Sign in")
                            .child(icon(Key::External, IconSize::Xs)),
                    )),
            ),
            LeadNeed::Update { min } => {
                let url = setup::tool_link(kind).url.to_string();
                Some(
                    box_base
                        .child(
                            div()
                                .flex_none()
                                .text_color(t.warn_ink)
                                .child(icon(Key::Warning, IconSize::Sm)),
                        )
                        .child(
                            div()
                                .typed(Type::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(format!(
                                    "The Lead needs {} {min} or later",
                                    tool_name(kind)
                                )),
                        )
                        .child(div().flex_1())
                        .child(tracked(
                            "setup-lead-update",
                            button("setup-lead-update", false, true, Ground::Panel, t)
                                .h(zpx(28.0))
                                .py_0()
                                .typed(Type::Ui)
                                .bg(t.panel_2)
                                .on_click(move |_, _, cx| {
                                    crate::effects::open_link(url.clone(), cx);
                                })
                                .child("Get update")
                                .child(icon(Key::External, IconSize::Xs)),
                        )),
                )
            }
            LeadNeed::Install => None,
        }
    }
}
