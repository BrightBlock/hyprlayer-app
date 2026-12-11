//! The CLI sign-in dialog: `claude auth login` or `codex login` in a `SetupTerminal`.

use std::rc::Rc;

use gpui::{
    div, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;

use super::super::ui;
use super::super::Ctx;
use crate::features::terminal::{Kind, SetupCommand, TerminalView};

pub struct Spec {
    pub title: &'static str,
    pub command: &'static str,
    /// What follows "Runs `command`".
    pub tail: &'static str,
}

struct Login {
    view: Entity<TerminalView>,
    spec: Spec,
    _subs: Vec<Subscription>,
}

/// `signed_in` runs once the command exits 0, after the dialog closed.
pub fn open(
    ctx: &Ctx,
    spec: Spec,
    signed_in: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let ctx = ctx.clone();
    let title = spec.title;
    let signed_in = Rc::new(signed_in);
    let login = cx.new(|cx| Login::new(&ctx, spec, signed_in, window, cx));
    let focus = login.read(cx).view.read(cx).focus_handle(cx);
    hyprlayer_ui::dialog::open(window, cx, move |d, window, _| {
        sized(d, Size::X2, window)
            .title(hyprlayer_ui::dialog::title(title))
            .child(login.clone())
    });
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

impl Login {
    fn new(
        ctx: &Ctx,
        spec: Spec,
        signed_in: Rc<impl Fn(&mut App) + 'static>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (connection, io) = (ctx.connection.clone(), ctx.io.clone());
        let command = Kind::Setup(SetupCommand::Shell(spec.command.into()));
        let view = cx.new(|cx| TerminalView::new(command, None, None, connection, io, window, cx));
        let subs = vec![
            cx.observe_in(&view, window, move |_, view, window, cx| {
                if view.read(cx).exited() == Some(Some(0)) {
                    window.close_dialog(cx);
                    let signed_in = signed_in.clone();
                    cx.defer(move |cx| signed_in(cx));
                }
            }),
            cx.on_release(|this, cx| this.view.update(cx, |v, cx| v.close(cx))),
        ];
        Self {
            view,
            spec,
            _subs: subs,
        }
    }
}

impl Render for Login {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            // The focused terminal takes Escape, which closes the web dialog before xterm sees it.
            .capture_key_down(|e, window, cx| {
                if e.keystroke.key == "escape" {
                    window.close_dialog(cx);
                    cx.stop_propagation();
                }
            })
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x(zpx(4.0))
                    .child(ui::copy("Runs", cx))
                    .child(ui::copy(self.spec.command, cx).font_family(hyprlayer_ui::fonts::MONO))
                    .child(ui::copy(self.spec.tail, cx)),
            )
            .child(tracked(
                "settings:harness:login:terminal",
                div()
                    .relative()
                    .h(zpx(320.0))
                    .overflow_hidden()
                    .rounded(zpx(8.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.surface)
                    .child(self.view.clone()),
            ))
    }
}
