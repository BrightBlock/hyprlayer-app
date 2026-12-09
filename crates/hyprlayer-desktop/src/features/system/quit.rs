//! `ConfirmQuitDialog`, `request_quit` and `quit_app`: with confirm-quit on, a quit asks first.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    actions, deferred, div, AnyElement, App, Context, ElementId, FocusHandle, Focusable as _,
    FontWeight, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::spinner::Spinner;
use gpui_component::tooltip::Tooltip;
use gpui_component::{FocusTrapElement as _, Sizable as _};
use hyprlayer_ui::dialog::{modal, Modal, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{self, tokens, Mode};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::System;
use crate::effects::{self, Effect};
use crate::error::UiError;
use crate::keymap::Dismiss;
use crate::settings_store as store;
use hyprlayer_ui::button::click;

const TITLE: &str = "Quit Hyprlayer?";
const BODY: &str = "Agents, terminals, and scripts keep running on the server. Notifications pause until you reopen Hyprlayer.";
/// Above the hosts layer's 30, under the toast's 40, as in Root.tsx.
const LAYER: usize = 35;

actions!(hyprlayer_quit, [TabNext, TabPrev]);

pub(super) fn register(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", TabNext, Some("QuitDialog")),
        KeyBinding::new("shift-tab", TabPrev, Some("QuitDialog")),
    ]);
}

struct Controls {
    dont_ask: FocusHandle,
    dismiss: FocusHandle,
    cancel: FocusHandle,
    confirm: FocusHandle,
}

impl Controls {
    fn new(cx: &App) -> Self {
        Self {
            dont_ask: cx.focus_handle(),
            dismiss: cx.focus_handle(),
            cancel: cx.focus_handle(),
            confirm: cx.focus_handle(),
        }
    }

    /// `useFocusTrap` over the tabbables in DOM order; the error note's Dismiss sits after the box.
    fn cycle(
        &self,
        backward: bool,
        error: bool,
        autofocus: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let order: Vec<&FocusHandle> = [&self.dont_ask]
            .into_iter()
            .chain(error.then_some(&self.dismiss))
            .chain([&self.cancel, &self.confirm])
            .collect();
        let len = order.len();
        let next = match (order.iter().position(|h| h.is_focused(window)), backward) {
            (Some(at), false) => (at + 1) % len,
            (Some(at), true) => (at + len - 1) % len,
            (None, false) => 0,
            // The container stands in for Quit's `autoFocus`.
            (None, true) if autofocus => len - 2,
            // `at === -1`: nothing holds focus, so Shift-Tab re-enters at the end.
            (None, true) => len - 1,
        };
        order[next].focus(window, cx);
    }
}

pub(super) struct Dialog {
    open: bool,
    dont_ask_again: bool,
    busy: bool,
    error: Option<UiError>,
    /// Set by a request; the next frame focuses the dialog container without a visible ring.
    focus_pending: bool,
    /// The focused container stands for Quit, until a focused Dismiss unmounts and leaves nothing.
    autofocus: bool,
    /// What held focus before, which gets it back on close, as `useFocusTrap` restores it.
    opener: Option<FocusHandle>,
    controls: Controls,
}

impl Dialog {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            open: false,
            dont_ask_again: false,
            busy: false,
            error: None,
            focus_pending: false,
            autofocus: true,
            opener: None,
            controls: Controls::new(cx),
        }
    }

    fn reset(&mut self, opener: Option<FocusHandle>) {
        self.open = true;
        self.dont_ask_again = false;
        self.busy = false;
        self.error = None;
        self.focus_pending = true;
        self.autofocus = true;
        self.opener = opener;
    }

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
        let opener = self.quit.opener.take();
        self.quit.reset(opener);
        self.quit_signal.update(cx, |_, cx| cx.notify());
        cx.activate(true);
        cx.notify();
    }

    /// A focused Dismiss unmounts, so the container keeps the trap's keys with nothing to press.
    fn clear_quit_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quit.error = None;
        if self.quit.controls.dismiss.is_focused(window) {
            self.quit.autofocus = false;
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn close_quit(&mut self, cx: &mut Context<Self>) {
        if !self.quit.busy {
            self.quit.open = false;
            self.quit_signal.update(cx, |_, cx| cx.notify());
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
                self.quit_signal.update(cx, |_, cx| cx.notify());
            }
            Err(e) => {
                self.quit.error = Some(e);
                self.quit.busy = false;
            }
        }
        cx.notify();
    }

    pub(super) fn sync_quit_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.focus_syncs += 1;
        }
        if !self.quit.open {
            // In this transition, so a key pressed before the next frame still reaches the shell.
            if self.focus.contains_focused(window, cx) {
                let shell = self.nav.upgrade().map(|nav| nav.read(cx).focus_handle(cx));
                if let Some(back) = self.quit.opener.take().or(shell) {
                    back.focus(window, cx);
                }
            }
            return;
        }
        if std::mem::take(&mut self.quit.focus_pending) {
            if !self.focus.contains_focused(window, cx) {
                self.quit.opener = window.focused(cx);
            }
            self.focus.focus(window, cx);
            window.activate_window();
        }
    }

    pub(super) fn render_quit(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.quit.open {
            return div().into_any_element();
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
        let controls = &self.quit.controls;
        let checkbox = div()
            .id("quit:dont-ask")
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .track_focus(&controls.dont_ask)
            .when(!busy, |el| el.tab_index(0))
            .hover(move |s| s.text_color(t.ink))
            .focus(move |s| s.text_color(t.ink))
            .tooltip(|window, cx| Tooltip::new(tooltip()).build(window, cx))
            .on_click(tick)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if !this.quit.busy && matches!(e.keystroke.key.as_str(), "space" | "enter") {
                    this.quit.dont_ask_again = !this.quit.dont_ask_again;
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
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
            let clear = {
                let this = this.clone();
                click(move |window, cx| this.update(cx, |s, cx| s.clear_quit_error(window, cx)))
            };
            let dismiss = crate::error::dismiss_error("quit:error:dismiss".into(), clear, cx)
                .track_focus(&controls.dismiss)
                .tab_index(0)
                .focus(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                        this.clear_quit_error(window, cx);
                        cx.stop_propagation();
                    }
                }));
            crate::error::error_note_with("quit:error", &e, dismiss, cx)
        });
        let cancel = {
            let this = this.clone();
            hyprlayer_ui::button::ghost_button(
                "quit:cancel",
                "Cancel",
                busy,
                click(move |_, cx| this.update(cx, |s, cx| s.close_quit(cx))),
                cx,
            )
            .track_focus(&controls.cancel)
            .when(!busy, |el| {
                el.tab_index(0)
                    .focus(move |s| s.border_color(t.accent).bg(t.panel_2))
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                            this.close_quit(cx);
                            cx.stop_propagation();
                        }
                    }))
            })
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
            .track_focus(&controls.confirm)
            .when(!busy, |el| {
                el.tab_index(0)
                    .focus(move |s| s.border_color(t.bad_ink).bg(t.bad.opacity(0.15)))
                    .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                            this.confirm_quit(cx);
                            cx.stop_propagation();
                        }
                    }))
            })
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
                .id("quit:dialog-host")
                .absolute()
                .inset_0()
                .key_context("QuitDialog")
                .focus_trap("quit-dialog:trap", &self.focus)
                // Escape reaches the shell as `Dismiss`; the dialog takes it first.
                .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close_quit(cx)))
                .on_action(cx.listener(|this, _: &TabNext, window, cx| {
                    if !this.quit.busy {
                        let (error, autofocus) = (this.quit.error.is_some(), this.quit.autofocus);
                        this.quit
                            .controls
                            .cycle(false, error, autofocus, window, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &TabPrev, window, cx| {
                    if !this.quit.busy {
                        let (error, autofocus) = (this.quit.error.is_some(), this.quit.autofocus);
                        this.quit.controls.cycle(true, error, autofocus, window, cx);
                    }
                }))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                    let pressed = matches!(e.keystroke.key.as_str(), "enter" | "space");
                    if pressed && this.quit.autofocus && this.focus.is_focused(window) {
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::AppContext as _;
    use hyprlayer_client::client::RpcClient;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme;

    use super::*;
    use crate::appearance::{self, ThemeMode};
    use crate::config::Config;
    use crate::connection::Connection;
    use crate::events::Topic;
    use crate::io::Io;
    use crate::query::{fetch, Query};
    use crate::settings_store::Settings;

    #[gpui::test]
    fn quit_dialog_focus_sync_runs_on_transitions_not_render(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("hl-quit-dialog-test-{}", std::process::id()));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look = appearance::look(ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let bootstrap = cx.new(|cx| {
            Query::new(
                (),
                &[Topic::Bootstrap],
                fetch(|c: Arc<RpcClient>, ()| async move { c.get_bootstrap().await }),
                connection.clone(),
                io.clone(),
                cx,
            )
        });
        let settings =
            cx.new(|cx| Settings::new(bootstrap, connection.clone(), io.clone(), cx));

        let (system, vcx) = cx.add_window_view(|window, cx| {
            System::new(
                gpui::WeakEntity::new_invalid(),
                connection.clone(),
                io.clone(),
                settings.clone(),
                window,
                cx,
            )
        });
        vcx.refresh().unwrap();
        assert_eq!(system.read_with(vcx, |s, _| s.focus_syncs), 0);

        // Opening the quit dialog syncs focus via the observer, before any render.
        system.update(vcx, |s, cx| s.ask(cx));
        assert_eq!(system.read_with(vcx, |s, _| s.focus_syncs), 1);
        assert!(system.read_with(vcx, |s, _| !s.quit.focus_pending));

        for _ in 0..4 {
            vcx.refresh().unwrap();
        }
        assert_eq!(
            system.read_with(vcx, |s, _| s.focus_syncs),
            1,
            "rendering System must not re-run quit dialog focus sync"
        );

        // Closing the dialog runs focus restoration once via the observer, not render.
        system.update(vcx, |s, cx| s.close_quit(cx));
        assert_eq!(system.read_with(vcx, |s, _| s.focus_syncs), 2);
        for _ in 0..4 {
            vcx.refresh().unwrap();
        }
        assert_eq!(system.read_with(vcx, |s, _| s.focus_syncs), 2);
    }
}
