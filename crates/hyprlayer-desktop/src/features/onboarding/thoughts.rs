use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Div, Entity, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::input::InputState;
use hyprlayer_core::runtime::setup::{FolderProblem, ThoughtsStatus};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::input::Input;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::view::{Shell, button, card, cta, error_note, field, skip_button, spinner};
use super::{Mode, Onboarding};
use crate::error::UiError;

fn drive_label(path: &str) -> Option<String> {
    let trimmed = path.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()));
    }
    if trimmed.starts_with(r"\\") {
        return Some("That path".into());
    }
    None
}

impl Onboarding {
    fn path_field(
        &self,
        input: &Entity<InputState>,
        id: &'static str,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let busy = self.thoughts.busy;
        let target = input.clone();
        div()
            .flex()
            .gap(zpx(8.0))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(input)
                        .text_size(Type::Meta.size())
                        .font_family(Type::Meta.spec().family),
                ),
            )
            .child(tracked(
                id,
                button(id, false, !busy, Ground::Panel, t)
                    .h(zpx(32.0))
                    .py_0()
                    .bg(t.panel_2)
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _, window, cx| {
                            this.browse(target.clone(), title, window, cx)
                        }))
                    })
                    .child("Browse"),
            ))
    }

    fn render_folder_warning(
        &self,
        problem: FolderProblem,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let default_loc = self.default_location();
        let active_path = self.active_folder_path(cx).unwrap_or_default();
        let drive = drive_label(&active_path);
        let local = self.is_local_server(cx);
        let server_name = self.server_name(cx);

        let message = match problem {
            FolderProblem::NotFound => "That folder could not be found.".into(),
            FolderProblem::NeedsDeveloperMode { can_turn_on } if local && can_turn_on => {
                match drive {
                    Some(prefix) => format!(
                        "{prefix} is a network drive. Windows links to it only with Developer Mode on."
                    ),
                    None => {
                        "That folder is on a network drive. Windows links to it only with Developer Mode on."
                            .into()
                    }
                }
            }
            FolderProblem::NeedsDeveloperMode { .. } if local => {
                "Developer Mode is blocked by policy on this computer. Choose a folder on a local drive."
                    .into()
            }
            FolderProblem::NeedsDeveloperMode { .. } => match drive {
                Some(prefix) => format!(
                    "{prefix} is a network drive. Turn on Developer Mode on {server_name}, in Windows Settings."
                ),
                None => format!(
                    "That folder is on a network drive. Turn on Developer Mode on {server_name}, in Windows Settings."
                ),
            },
        };

        let primary_action = match problem {
            FolderProblem::NeedsDeveloperMode { can_turn_on } if local && can_turn_on => {
                Some(tracked(
                    "setup-dev-mode",
                    button("setup-dev-mode", false, true, Ground::Panel, t)
                        .h(zpx(28.0))
                        .py_0()
                        .typed(Type::Ui)
                        .bg(t.panel_2)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_developer_mode_dialog(window, cx);
                        }))
                        .child("Turn on Developer Mode…"),
                ))
            }
            FolderProblem::NeedsDeveloperMode { .. } if !local => Some(tracked(
                "setup-check-folder",
                button(
                    "setup-check-folder",
                    false,
                    !self.thoughts.checking_path,
                    Ground::Panel,
                    t,
                )
                .h(zpx(28.0))
                .py_0()
                .typed(Type::Ui)
                .bg(t.panel_2)
                .when(!self.thoughts.checking_path, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| {
                        this.check_active_folder(cx);
                        this.refresh_status(window, cx);
                    }))
                })
                .child(icon(Key::Retry, IconSize::Sm))
                .child("Check again"),
            )),
            _ => None,
        };

        let use_default = tracked(
            "setup-use-default",
            div()
                .id("setup-use-default")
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
                .on_click(cx.listener(|this, _, window, cx| this.use_default_location(window, cx)))
                .child(format!("Use {default_loc}")),
        );

        div()
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.warn.opacity(0.3))
            .bg(t.warn.opacity(0.08))
            .p(zpx(12.0))
            .flex()
            .items_start()
            .gap(zpx(10.0))
            .child(
                div()
                    .flex_none()
                    .mt(zpx(1.0))
                    .text_color(t.warn_ink)
                    .child(icon(Key::Warning, IconSize::Sm)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(zpx(4.0))
                    .child(
                        div()
                            .typed(Type::Body)
                            .text_color(t.warn_ink)
                            .child(message),
                    )
                    .child(
                        div()
                            .mt(zpx(8.0))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(zpx(8.0))
                            .children(primary_action)
                            .child(use_default),
                    ),
            )
    }

    pub(super) fn open_developer_mode_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.entity().downgrade();
        let weak_window = window.window_handle();
        let io = self.services.io.clone();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let entity = entity.clone();
            let io = io.clone();
            hyprlayer_ui::dialog::sized(dialog, hyprlayer_ui::dialog::Size::Md, window)
                .title(hyprlayer_ui::dialog::title("Turn on Developer Mode?"))
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink_2)
                        .child("It changes a setting for the whole computer: any app can make links without an administrator. Windows will ask for permission."),
                )
                .footer(hyprlayer_ui::dialog::confirm_footer(
                    gpui_component::WindowExt::close_dialog,
                    "setup-dev-mode-confirm",
                    "Turn on",
                    hyprlayer_ui::button::Variant::Primary,
                    move |window, cx| {
                        gpui_component::WindowExt::close_dialog(window, cx);
                        let recording = matches!(
                            cx.try_global::<crate::effects::Effects>(),
                            Some(crate::effects::Effects::Record { .. })
                        );
                        if recording {
                            if let Some(entity) = entity.upgrade() {
                                entity.update(cx, |this, cx| {
                                    this.check_active_folder(cx);
                                    this.refresh_status(window, cx);
                                });
                            }
                            return;
                        }
                        let entity = entity.clone();
                        let handle = io.handle().clone();
                        cx.spawn(async move |cx| {
                            let outcome = handle
                                .spawn_blocking(hyprlayer_client::developer_mode::turn_on)
                                .await
                                .unwrap_or_else(|e| {
                                    hyprlayer_client::developer_mode::Outcome::Failed(
                                        e.to_string(),
                                    )
                                });
                            let _ = weak_window.update(cx, |_, window, cx| {
                                if let Some(entity) = entity.upgrade() {
                                    entity.update(cx, |this, cx| {
                                        match outcome {
                                            hyprlayer_client::developer_mode::Outcome::TurnedOn => {
                                                this.check_active_folder(cx);
                                                this.refresh_status(window, cx);
                                            }
                                            hyprlayer_client::developer_mode::Outcome::Declined => {}
                                            hyprlayer_client::developer_mode::Outcome::Failed(msg) => {
                                                this.thoughts.error = Some(UiError {
                                                    code: "developer_mode_failed".into(),
                                                    message: msg,
                                                    remedy: None,
                                                });
                                                this.check_active_folder(cx);
                                            }
                                        }
                                        cx.notify();
                                    });
                                }
                            });
                        })
                        .detach();
                    },
                    cx,
                ))
        });
    }

    pub(super) fn thoughts_step(&self, window: &Window, cx: &mut Context<Self>) -> Shell {
        let t = tokens(cx);
        if let Some(ThoughtsStatus::ConfigError { message, remedy }) =
            self.status.as_ref().map(|s| &s.thoughts)
        {
            let err = UiError {
                code: "config_error".into(),
                message: message.clone(),
                remedy: remedy.clone(),
            };
            let footer = div()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .child(tracked(
                    "setup-skip",
                    skip_button("setup-skip", "Skip for now", true, t)
                        .on_click(cx.listener(|this, _, window, cx| this.skip(window, cx))),
                ))
                .into_any_element();
            return Shell {
                title: "Thoughts repository",
                body: card(t).child(error_note(&err, None, t)).into_any_element(),
                back: self.back_visible(),
                next: None,
                footer: Some(footer),
                show_hint: false,
            };
        }

        let th = &self.thoughts;
        let configured = self.thoughts_ready();
        let name_input = hyprlayer_ui::field::input(&self.name, window, cx);
        let warning = th
            .folder_problem
            .map(|problem| self.render_folder_warning(problem, t, cx));

        let picker = match th.mode {
            None => card(t)
                .items_center()
                .justify_center()
                .py(zpx(32.0))
                .child(spinner(t))
                .into_any_element(),
            Some(mode) => {
                let cards = [
                    (Mode::Create, "create", "Create new", Key::CirclePlus),
                    (Mode::Clone, "clone", "Clone from GitHub", Key::Github),
                    (Mode::Disk, "disk", "Open existing folder", Key::Folder),
                ]
                .into_iter()
                .map(|(m, name, label, glyph)| {
                    let key = format!("setup-mode:{name}");
                    let selected = m == mode;
                    tracked(
                        key.clone(),
                        div()
                            .id(SharedString::from(key))
                            .relative()
                            .flex_1()
                            .min_w(Type::Body.size() * 13.5)
                            .h(zpx(44.0))
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .rounded(zpx(5.0))
                            .typed(Type::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .when(selected, |el| {
                                el.border_2().border_color(t.ink).bg(t.panel).px(zpx(11.0))
                            })
                            .when(!selected, |el| {
                                el.border_1()
                                    .border_color(t.edge)
                                    .bg(t.panel.opacity(0.9))
                                    .px(zpx(12.0))
                                    .hover(move |s| s.bg(t.panel))
                            })
                            .when(th.busy, |el| el.opacity(0.5))
                            .when(!th.busy, |el| {
                                el.cursor_pointer()
                                    .tab_index(0)
                                    .focus_visible(move |s| s.bg(t.accent_soft))
                                    .on_mouse_down(MouseButton::Left, |_, window, _| {
                                        window.prevent_default()
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.set_mode(m, window, cx)
                                    }))
                            })
                            .child(div().flex_none().child(icon(glyph, IconSize::Sm)))
                            .child(div().min_w_0().truncate().child(label)),
                    )
                })
                .collect::<Vec<_>>();

                let form_card = match mode {
                    Mode::Create => card(t)
                        .gap(zpx(12.0))
                        .child(field("Location", t).child(self.path_field(
                            &th.create,
                            "setup-browse",
                            "Choose where to create the repo",
                            cx,
                        )))
                        .children(warning)
                        .child(
                            div()
                                .w(zpx(320.0))
                                .max_w_full()
                                .child(field("Your name", t).child(name_input)),
                        ),
                    Mode::Clone => card(t)
                        .gap(zpx(12.0))
                        .child(field("Repository URL", t).child(Input::new(&th.url)))
                        .child(field("Location", t).child(self.path_field(
                            &th.location,
                            "setup-browse",
                            "Choose where to clone",
                            cx,
                        )))
                        .children(warning)
                        .child(
                            div()
                                .w(zpx(320.0))
                                .max_w_full()
                                .child(field("Your name", t).child(name_input)),
                        ),
                    Mode::Disk => card(t)
                        .gap(zpx(12.0))
                        .child(field("Local repository", t).child(self.path_field(
                            &th.disk,
                            "setup-browse",
                            "Select a git repository",
                            cx,
                        )))
                        .children(warning)
                        .child(
                            div()
                                .w(zpx(320.0))
                                .max_w_full()
                                .child(field("Your name", t).child(name_input)),
                        ),
                };

                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .child(div().flex().flex_wrap().gap(zpx(8.0)).children(cards))
                    .child(form_card)
                    .into_any_element()
            }
        };

        let error = th.error.as_ref().map(|e| {
            let dismiss = tracked(
                "setup-error-dismiss",
                div()
                    .id("setup-error-dismiss")
                    .absolute()
                    .right(zpx(6.0))
                    .top(zpx(6.0))
                    .size(zpx(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.0))
                    .text_color(t.bad.opacity(0.7))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.thoughts.error = None;
                        cx.notify();
                    }))
                    .child(icon(Key::Close, IconSize::Xs)),
            );
            error_note(e, Some(dismiss), t)
        });

        let can_submit = self.can_submit_thoughts(cx);
        let skip_label = if configured {
            "Keep current setup"
        } else {
            "Skip for now"
        };
        let footer = div()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .child(tracked(
                "setup-skip",
                skip_button("setup-skip", skip_label, !th.busy, t).when(!th.busy, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| this.skip(window, cx)))
                }),
            ))
            .child(tracked(
                "setup-submit",
                cta("setup-submit", can_submit, cx)
                    .when(can_submit, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.set_up(cx)))
                    })
                    .when(th.busy, |el| el.child(spinner(t)))
                    .child(if th.busy { "Setting up…" } else { "Set up" }),
            ))
            .into_any_element();

        Shell {
            title: "Thoughts repository",
            body: div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(picker)
                .children(error)
                .into_any_element(),
            back: self.back_visible(),
            next: None,
            footer: Some(footer),
            show_hint: false,
        }
    }
}
