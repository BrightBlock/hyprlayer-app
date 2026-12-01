//! `ConfirmQuitDialog`, `request_quit` and `quit_app`: with confirm-quit on, a quit asks first.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    deferred, div, AnyElement, App, Context, ElementId, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::spinner::Spinner;
use gpui_component::tooltip::Tooltip;
use gpui_component::Sizable as _;
use hyprlayer_ui::dialog::Size;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{self, tokens, Mode};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::System;
use crate::effects::{self, Effect};
use crate::error::UiError;
use crate::features::hosts::widgets::{modal, Modal};
use crate::features::settings::store;
use crate::features::settings::ui::{self, click};
use crate::keymap::Dismiss;

const TITLE: &str = "Quit Hyprlayer?";
const BODY: &str = "Agents, terminals, and scripts keep running on the server. Notifications pause until you reopen Hyprlayer.";
/// Above the hosts layer's 30, under the toast's 40, as in Root.tsx.
const LAYER: usize = 35;

#[derive(Default)]
pub(super) struct Dialog {
    open: bool,
    dont_ask_again: bool,
    busy: bool,
    error: Option<UiError>,
    /// Set by a request; the next frame focuses Quit, which `autoFocus` does.
    focus_pending: bool,
    /// What held focus before, which gets it back on close, as `useFocusTrap` restores it.
    opener: Option<FocusHandle>,
}

impl Dialog {
    pub(super) fn dump(&self) -> Value {
        json!({
            "open": self.open,
            "title": self.open.then_some(TITLE),
            "body": self.open.then_some(BODY),
            "dontAskAgain": self.dont_ask_again,
            "busy": self.busy,
            "error": self.error.as_ref().map(|e| &e.message),
        })
    }
}

fn tooltip() -> String {
    let what = if cfg!(target_os = "macos") {
        "⌘Q"
    } else {
        "Closing the window"
    };
    format!("{what} quits immediately. Re-enable in Settings → General.")
}

impl System {
    /// No client, or settings that can't be read, quit without asking.
    pub(super) fn request_quit(&mut self, cx: &mut Context<Self>) {
        store::call(
            &self.connection,
            &self.io,
            |c| async move { c.get_app_settings().await },
            |this: &mut Self, settings, cx| match settings {
                Ok(s) if s.quit.confirm => this.ask(cx),
                Ok(_) => effects::run(Effect::Quit, cx),
                Err(e) => {
                    log::warn!(
                        "quitting without confirmation: settings unavailable: {}",
                        e.message
                    );
                    effects::run(Effect::Quit, cx);
                }
            },
            cx,
        );
    }

    fn ask(&mut self, cx: &mut Context<Self>) {
        self.quit = Dialog {
            open: true,
            focus_pending: true,
            opener: self.quit.opener.take(),
            ..Default::default()
        };
        cx.activate(true);
        cx.notify();
    }

    fn close_quit(&mut self, cx: &mut Context<Self>) {
        if !self.quit.busy {
            self.quit.open = false;
            cx.notify();
        }
    }

    /// `quit_app(dontAskAgain)`: the setting is saved first, and a failed save keeps the app.
    fn confirm_quit(&mut self, cx: &mut Context<Self>) {
        if self.quit.busy {
            return;
        }
        self.quit.busy = true;
        self.quit.error = None;
        cx.notify();
        if !self.quit.dont_ask_again {
            return self.quitted(Ok(()), cx);
        }
        // The store's queue waits for a link; a quit must not.
        if self.connection.read(cx).client().is_none() {
            return self.quitted(Err(store::disconnected()), cx);
        }
        store::write(
            &self.settings,
            |c| async move { c.set_quit_confirm(false).await },
            |this: &mut Self, saved, cx| this.quitted(saved, cx),
            cx,
        );
    }

    /// The recorder returns from a quit, so the dialog closes as the app would have.
    fn quitted(&mut self, saved: Result<(), UiError>, cx: &mut Context<Self>) {
        match saved {
            Ok(()) => {
                effects::run(Effect::Quit, cx);
                self.quit.open = false;
                self.quit.busy = false;
            }
            Err(e) => {
                self.quit.error = Some(e);
                self.quit.busy = false;
            }
        }
        cx.notify();
    }

    pub(super) fn render_quit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.quit.open {
            // In this frame, so a key pressed before the next one still reaches the shell.
            if self.focus.is_focused(window) {
                let shell = self.nav.upgrade().map(|nav| nav.read(cx).focus_handle(cx));
                if let Some(back) = self.quit.opener.take().or(shell) {
                    back.focus(window, cx);
                }
            }
            return div().into_any_element();
        }
        if std::mem::take(&mut self.quit.focus_pending) {
            if !self.focus.is_focused(window) {
                self.quit.opener = window.focused(cx);
            }
            self.focus.focus(window, cx);
            window.activate_window();
        }
        let t = tokens(cx);
        let busy = self.quit.busy;
        let ticked = self.quit.dont_ask_again;
        let this = cx.entity();
        let tick = {
            let this = this.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                this.update(cx, |s, cx| {
                    if !s.quit.busy {
                        s.quit.dont_ask_again = !s.quit.dont_ask_again;
                        cx.notify();
                    }
                })
            }
        };
        let checkbox = div()
            .id("quit:dont-ask")
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.text_color(t.ink))
            .tooltip(|window, cx| Tooltip::new(tooltip()).build(window, cx))
            .on_click(tick)
            .child(tracked(
                "quit:dont-ask:box",
                div()
                    .relative()
                    .flex_none()
                    .size(zpx(12.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.0))
                    .when(ticked, |el| {
                        el.border_1()
                            .border_color(t.accent)
                            .bg(t.accent)
                            .text_color(t.accent_ink)
                            .child(icon(Key::Check, IconSize::Xs).size(zpx(10.0)))
                    })
                    .when(!ticked, |el| {
                        let (ring, fill) = native_box(theme::mode(cx));
                        el.border(zpx(1.5)).border_color(ring).bg(fill)
                    })
                    .when(busy, |el| el.opacity(0.5)),
            ))
            .child("Don't ask again");
        let error = self.quit.error.clone().map(|e| {
            let this = this.clone();
            ui::error_note(
                "quit:error",
                &e,
                Some(click(move |_, cx| {
                    this.update(cx, |s, cx| {
                        s.quit.error = None;
                        cx.notify();
                    })
                })),
                cx,
            )
        });
        let cancel = {
            let this = this.clone();
            ui::button(
                "quit:cancel",
                "Cancel",
                busy,
                click(move |_, cx| this.update(cx, |s, cx| s.close_quit(cx))),
                cx,
            )
        };
        let confirm = {
            let this = this.clone();
            danger_button(
                "quit:confirm",
                "Quit",
                busy,
                move |cx| this.update(cx, |s, cx| s.confirm_quit(cx)),
                cx,
            )
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(tracked(
                "quit:body",
                div()
                    .relative()
                    .typed(Type::Body)
                    .line_height(gpui::relative(1.65))
                    .text_color(t.ink_dim)
                    .child(BODY),
            ))
            .child(tracked("quit:dont-ask", checkbox))
            .children(error)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(zpx(8.0))
                    .child(cancel)
                    .child(confirm),
            );
        let dismiss = this.clone();
        let dialog = modal(
            Modal {
                id: "quit-dialog",
                size: Size::Md,
                top: false,
                seams: false,
                title: Some(
                    tracked("quit-dialog-title", div().relative().child(TITLE)).into_any_element(),
                ),
                on_close: Some(Box::new(move |_, _, cx| {
                    dismiss.update(cx, |s, cx| s.close_quit(cx))
                })),
                closable: false,
                body: tracked("quit:content", body.relative()).into_any_element(),
                footer: None,
            },
            window,
            cx,
        );
        deferred(
            div()
                .absolute()
                .inset_0()
                .track_focus(&self.focus)
                // Escape reaches the shell as `Dismiss`; the dialog takes it first.
                .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close_quit(cx)))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    let pressed = matches!(e.keystroke.key.as_str(), "enter" | "space");
                    if pressed && this.focus.is_focused(window) {
                        this.confirm_quit(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(dialog),
        )
        .with_priority(LAYER)
        .into_any_element()
    }
}

/// `Button variant="danger"` at md, with `busy`'s spinner. Autofocus shows no focus-visible fill.
fn danger_button(
    id: &'static str,
    label: &'static str,
    busy: bool,
    on: impl Fn(&mut App) + 'static,
    cx: &App,
) -> Stateful<gpui::Div> {
    let t = tokens(cx);
    tracked(
        id,
        div()
            .id(ElementId::Name(SharedString::from(id)))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.25))
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.bad_ink)
            .when(busy, |el| {
                el.opacity(0.5)
                    .child(Spinner::new().small().color(t.ink_dim))
            })
            .child(label)
            .when(!busy, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.bad.opacity(0.1)))
                    .on_click(move |_, _, cx| on(cx))
            }),
    )
}

/// WebKit's own unticked checkbox, which ignores the theme's tokens.
fn native_box(mode: Mode) -> (gpui::Rgba, gpui::Rgba) {
    match mode {
        Mode::Dark => (gpui::rgb(0x9a9a9a), gpui::rgb(0x1e1e1e)),
        Mode::Light => (gpui::rgb(0x808080), gpui::rgb(0xffffff)),
    }
}
