//! The CLI sign-in dialog: `claude auth login` or `codex login` in a `SetupTerminal`.

use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div,
};
use gpui_component::WindowExt as _;
use hyprlayer_models::Harness;
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;

use super::super::Ctx;
use super::super::ui;
use crate::connection::Connection;
use crate::features::terminal::{Kind, SetupCommand, TerminalView};
use crate::io::Io;

pub struct Spec {
    pub title: &'static str,
    pub command: &'static str,
    /// What follows "Runs `command`".
    pub tail: &'static str,
}

pub const CLAUDE: Spec = Spec {
    title: "Sign in to Claude Code",
    command: "claude auth login",
    tail: "in a terminal.",
};

pub const CODEX: Spec = Spec {
    title: "Sign in to Codex",
    command: "codex login",
    tail: "in a terminal; it opens a browser to finish signing in.",
};

pub const ANTIGRAVITY: Spec = Spec {
    title: "Sign in to Antigravity",
    command: "agy login",
    tail: "in a terminal; it opens a browser to finish signing in.",
};

struct Login {
    view: Entity<TerminalView>,
    spec: Spec,
    settled: bool,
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
    let command = SetupCommand::Shell(spec.command.into());
    show(
        &ctx.connection,
        &ctx.io,
        spec,
        command,
        signed_in,
        window,
        cx,
    );
}

pub(crate) fn open_lead_codex(
    connection: &Entity<Connection>,
    io: &Io,
    signed_in: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let command = SetupCommand::LeadCodexSignIn;
    show(connection, io, CODEX, command, signed_in, window, cx);
}

pub(crate) fn open_lead(
    harness: Harness,
    connection: &Entity<Connection>,
    io: &Io,
    signed_in: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    match harness {
        Harness::Codex => open_lead_codex(connection, io, signed_in, window, cx),
        Harness::Antigravity => show(
            connection,
            io,
            ANTIGRAVITY,
            SetupCommand::Shell(ANTIGRAVITY.command.into()),
            signed_in,
            window,
            cx,
        ),
        Harness::Claude => show(
            connection,
            io,
            CLAUDE,
            SetupCommand::Shell(CLAUDE.command.into()),
            signed_in,
            window,
            cx,
        ),
        Harness::Opencode => {}
    }
}

fn show(
    connection: &Entity<Connection>,
    io: &Io,
    spec: Spec,
    command: SetupCommand,
    signed_in: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (connection, io) = (connection.clone(), io.clone());
    let title = spec.title;
    let signed_in = Rc::new(signed_in);
    let view = cx
        .new(|cx| TerminalView::new(Kind::Setup(command), None, None, connection, io, window, cx));
    let login = cx.new(|cx| Login::new(view, spec, signed_in, window, cx));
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
        view: Entity<TerminalView>,
        spec: Spec,
        signed_in: Rc<impl Fn(&mut App) + 'static>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.observe_in(&view, window, move |this, view, window, cx| {
                if !this.settled && view.read(cx).exited() == Some(Some(0)) {
                    this.settled = true;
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
            settled: false,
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
                    .child(
                        ui::copy(self.spec.command, cx)
                            .font_family(hyprlayer_ui::fonts::mono().family),
                    )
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
