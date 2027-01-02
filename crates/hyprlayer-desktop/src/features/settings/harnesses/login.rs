use std::borrow::Cow;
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
use crate::features::lead::harness::{LeadSignInStep, lead_sign_in_step};
use crate::features::terminal::{Kind, SetupCommand, TerminalView};
use crate::io::Io;

pub struct Spec {
    pub title: &'static str,
    pub command: &'static str,
    /// What follows "Runs `command`".
    pub tail: &'static str,
}

pub const CODEX: Spec = Spec {
    title: "Sign in to Codex",
    command: "codex login",
    tail: "in a terminal; it opens a browser to finish signing in.",
};

struct DialogSpec {
    title: Cow<'static, str>,
    command: &'static str,
    tail: &'static str,
}

impl From<Spec> for DialogSpec {
    fn from(spec: Spec) -> Self {
        Self {
            title: Cow::Borrowed(spec.title),
            command: spec.command,
            tail: spec.tail,
        }
    }
}

struct Login {
    view: Entity<TerminalView>,
    spec: DialogSpec,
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
        spec.into(),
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
    show(connection, io, CODEX.into(), command, signed_in, window, cx);
}

pub(crate) fn open_lead(
    harness: Harness,
    connection: &Entity<Connection>,
    io: &Io,
    signed_in: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let features = connection.read(cx).server_features();
    match lead_sign_in_step(harness, features.as_ref()) {
        LeadSignInStep::InAppFlow => {
            open_lead_codex(connection, io, signed_in, window, cx);
            true
        }
        LeadSignInStep::TerminalCommand(command) => {
            let spec = DialogSpec {
                title: Cow::Owned(format!(
                    "Sign in to {}",
                    crate::format::harness_name(harness)
                )),
                command,
                tail: "in a terminal.",
            };
            show(
                connection,
                io,
                spec,
                SetupCommand::Shell(command.into()),
                signed_in,
                window,
                cx,
            );
            true
        }
        LeadSignInStep::HarnessSettings => {
            if hyprlayer_core::agent::lead_support(harness).sign_in
                == hyprlayer_core::agent::LeadSignIn::InAppFlow
            {
                show(
                    connection,
                    io,
                    CODEX.into(),
                    SetupCommand::Shell(CODEX.command.into()),
                    signed_in,
                    window,
                    cx,
                );
                true
            } else {
                false
            }
        }
    }
}

fn show(
    connection: &Entity<Connection>,
    io: &Io,
    spec: DialogSpec,
    command: SetupCommand,
    signed_in: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (connection, io) = (connection.clone(), io.clone());
    let title = spec.title.to_string();
    let signed_in = Rc::new(signed_in);
    let view = cx
        .new(|cx| TerminalView::new(Kind::Setup(command), None, None, connection, io, window, cx));
    let login = cx.new(|cx| Login::new(view, spec, signed_in, window, cx));
    let focus = login.read(cx).view.read(cx).focus_handle(cx);
    hyprlayer_ui::dialog::open(window, cx, move |d, window, _| {
        sized(d, Size::X2, window)
            .title(hyprlayer_ui::dialog::title(title.clone()))
            .child(login.clone())
    });
    window.defer(cx, move |window, cx| focus.focus(window, cx));
}

impl Login {
    fn new(
        view: Entity<TerminalView>,
        spec: DialogSpec,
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
            // WHY: the focused terminal takes Escape, which closes the dialog before xterm sees it.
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
