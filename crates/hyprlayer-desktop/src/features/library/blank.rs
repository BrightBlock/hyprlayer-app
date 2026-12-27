//! `LibraryBlank` over `BlankState`: the empty shelf.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_ui::art::{self, blank_art};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::nav::kbd;
use super::page::LibraryPage;
use crate::keymap::{command, effective_chord, format_chord};
use crate::navigation::Route;

/// `BLANK_CTA` and `BLANK_CTA_SECONDARY`.
fn cta(id: impl Into<SharedString>, primary: bool, t: Tokens) -> gpui::Stateful<gpui::Div> {
    let id: SharedString = id.into();
    div()
        .id(id)
        .relative()
        .h(zpx(38.0))
        .px(zpx(if primary { 16.0 } else { 15.0 }))
        .flex()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .rounded(zpx(3.0))
        .border_1()
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .map(|el| {
            if primary {
                el.border_color(t.accent)
                    .bg(t.accent)
                    .text_color(t.accent_ink)
                    .hover(move |s| s.bg(t.accent_hover))
            } else {
                el.border_color(t.edge)
                    .bg(t.panel.opacity(0.7))
                    .text_color(t.ink_2)
                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
            }
        })
}

impl LibraryPage {
    pub(super) fn render_blank(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let configured = self.configured(cx);
        let target = self.target_project(cx);
        let actions = if configured {
            let prompts = target.into_iter().flat_map(|path| {
                ["/research_codebase", "/create_plan"].map(|command| {
                    let path = path.clone();
                    tracked_with(
                        || format!("library-blank:{command}"),
                        cta(format!("library-blank:{command}"), false, t)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let (nav, path) = (this.nav.clone(), path.clone());
                                // Leaving reads this page, so it waits for this update to end.
                                window.defer(cx, move |window, cx| {
                                    let _ = nav.update(cx, |n, cx| {
                                        n.go(Route::project(&path), cx);
                                        n.new_workstream(window, cx);
                                    });
                                });
                            }))
                            .child(
                                div()
                                    .typed(Type::UiSm)
                                    .font_family(hyprlayer_ui::fonts::MONO)
                                    .child(command),
                            ),
                    )
                    .into_any_element()
                })
            });
            [tracked(
                "library-blank-new",
                cta("library-blank-new", true, t)
                    .on_click(cx.listener(|this, _, window, cx| this.new_doc(window, cx)))
                    .child(icon(Key::File, Size::Sm))
                    .child("New thought"),
            )
            .into_any_element()]
            .into_iter()
            .chain(prompts)
            .collect::<Vec<_>>()
        } else {
            vec![
                tracked(
                    "library-blank-setup",
                    cta("library-blank-setup", true, t).child("Set up thoughts"),
                )
                .into_any_element(),
            ]
        };
        let chord = command("doc.new")
            .and_then(|c| {
                let overrides = self
                    .nav
                    .upgrade()
                    .and_then(|n| {
                        n.read(cx)
                            .services
                            .settings
                            .read(cx)
                            .view()
                            .map(|s| s.keybindings.overrides.clone())
                    })
                    .unwrap_or_default();
                effective_chord(c, &overrides, cfg!(target_os = "macos"))
            })
            .map(|c| format_chord(&c, cfg!(target_os = "macos")));
        let hint = configured.then(|| {
            div()
                .mt(zpx(26.0))
                .flex()
                .items_center()
                .justify_center()
                .gap(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .map(|el| match chord {
                    Some(chord) => el.child(kbd(&chord, t)).child(
                        "new thought · files live in thoughts/ and are yours without the app",
                    ),
                    None => el.child("files live in thoughts/ and are yours without the app"),
                })
        });
        tracked(
            "library-blank",
            div()
                .relative()
                .size_full()
                .overflow_hidden()
                .bg(t.surface)
                .child(blank_art("library-blank-art", art::LIBRARY, t))
                .child(
                    div()
                        .id("library-blank-scroll")
                        .relative()
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .child(
                    div()
                        .m_auto()
                        .flex_none()
                        .w_full()
                        .max_w(zpx(680.0))
                        .px(zpx(40.0))
                        .flex()
                        .flex_col()
                        .child(tracked(
                            "library-blank-title",
                            div()
                                .relative()
                                .w_full()
                                .mb(zpx(18.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .typed(Type::Display)
                                .text_color(t.ink)
                                .child("An empty")
                                .child("shelf."),
                        ))
                        .child(
                            div()
                                .mx_auto()
                                .mb(zpx(30.0))
                                .max_w(zpx(520.0))
                                .text_center()
                                .typed(Type::BodyLg)
                                .text_color(t.ink_dim)
                                .child("Research, plans, handoffs and notes land here as markdown the moment an agent writes one."),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_center()
                                .gap(zpx(10.0))
                                .children(actions),
                        )
                        .children(hint),
                ),
                ),
        )
        .into_any_element()
    }
}
