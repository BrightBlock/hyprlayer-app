//! `OpenCodeSignInDialog`: signs a provider in through Hyprlayer's own OpenCode server. The browser
//! opens here; a remote server's loopback is out of its reach, so a pasted address or code can
//! finish the attempt too. Closing the dialog mid-attempt cancels it.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::WindowExt as _;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::opencode::config::{
    OpencodeAuthEntry, OpencodeSignInAttempt, OpencodeSignInMethod, OpencodeSignInStatus,
};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::super::ui;
use super::super::Ctx;
use super::super::HarnessTab;
use super::{call_in, error_note, on, primary, Op};
use crate::error::UiError;
use crate::query::Query;

const POLL: Duration = Duration::from_millis(1500);
const ID: &str = "settings:harness:opencode:sign-in";

/// The reads a finished sign-in changes.
#[derive(Clone)]
pub struct Settles {
    pub auth: Entity<Query<(), Vec<OpencodeAuthEntry>>>,
    pub catalog: Entity<Query<(), OpencodeCatalog>>,
}

pub struct SignIn {
    ctx: Ctx,
    provider: String,
    methods: Vec<OpencodeSignInMethod>,
    settles: Settles,
    /// Dialogs to close once signed in: this one, and the provider picker it may sit on.
    closes: usize,
    beginning: Option<String>,
    begin_error: Option<UiError>,
    attempt: Option<OpencodeSignInAttempt>,
    status: Option<OpencodeSignInStatus>,
    status_error: Option<UiError>,
    checking: bool,
    poll: Option<Task<()>>,
    code: Entity<InputState>,
    complete: Op,
    _subs: Vec<Subscription>,
}

pub fn open(
    ctx: &Ctx,
    provider: String,
    methods: Vec<OpencodeSignInMethod>,
    settles: Settles,
    closes: usize,
    window: &mut Window,
    cx: &mut App,
) -> WeakEntity<SignIn> {
    let title = format!("Sign in to {provider}");
    let dialog = cx.new(|cx| SignIn::new(ctx, provider, methods, settles, closes, window, cx));
    let weak = dialog.downgrade();
    window.open_dialog(cx, move |d, window, _| {
        sized(d, Size::Md, window)
            .title(title.clone())
            .child(dialog.clone())
    });
    weak
}

impl SignIn {
    fn new(
        ctx: &Ctx,
        provider: String,
        methods: Vec<OpencodeSignInMethod>,
        settles: Settles,
        closes: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let code = cx.new(|cx| InputState::new(window, cx));
        let subs = vec![
            cx.subscribe_in(
                &code,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter { .. } => this.finish(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.on_release(|this, cx| this.cancel(cx)),
        ];
        Self {
            ctx: ctx.clone(),
            provider,
            methods,
            settles,
            closes,
            beginning: None,
            begin_error: None,
            attempt: None,
            status: None,
            status_error: None,
            checking: false,
            poll: None,
            code,
            complete: Op::default(),
            _subs: subs,
        }
    }

    fn pending(&self) -> bool {
        self.attempt.is_some() && matches!(self.status, None | Some(OpencodeSignInStatus::Pending))
    }

    fn cancel(&mut self, cx: &mut App) {
        if !self.pending() {
            return;
        }
        let (Some(a), Some(client)) = (self.attempt.take(), self.ctx.connection.read(cx).client())
        else {
            return;
        };
        drop(self.ctx.io.spawn(async move {
            let _ = client
                .opencode_cancel_sign_in(a.provider, a.attempt_id)
                .await;
        }));
    }

    fn begin(
        &mut self,
        method: &OpencodeSignInMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.beginning.is_some() || self.attempt.is_some() {
            return;
        }
        self.beginning = Some(method.method_id.clone());
        self.begin_error = None;
        let (provider, id) = (method.provider.clone(), method.method_id.clone());
        call_in(
            &self.ctx,
            move |c| async move { c.opencode_begin_sign_in(provider, id).await },
            |this: &mut Self, result, window, cx| {
                this.beginning = None;
                match result {
                    Ok(attempt) => {
                        if !attempt.url.is_empty() {
                            crate::effects::open_link(attempt.url.clone(), cx);
                        }
                        this.attempt = Some(attempt);
                        this.check(window, cx);
                    }
                    Err(e) => this.begin_error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// One status read at a time; the next is scheduled when it lands.
    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.checking || !self.pending() {
            return;
        }
        let Some(a) = self.attempt.clone() else {
            return;
        };
        self.checking = true;
        call_in(
            &self.ctx,
            move |c| async move { c.opencode_sign_in_status(a.provider, a.attempt_id).await },
            |this: &mut Self, result, window, cx| {
                this.checking = false;
                // A reply that crossed a finished attempt's last one changes nothing.
                if this.attempt.is_some() && !this.pending() {
                    return;
                }
                match result {
                    Ok(status) => {
                        this.status = Some(status);
                        this.status_error = None;
                    }
                    Err(e) => this.status_error = Some(e),
                }
                this.advance(window, cx);
            },
            window,
            cx,
        );
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.status {
            Some(OpencodeSignInStatus::Complete) => {
                self.poll = None;
                self.settles.auth.update(cx, |q, cx| q.invalidate(cx));
                self.settles.catalog.update(cx, |q, cx| q.invalidate(cx));
                super::reauth::succeeded(&self.ctx, HarnessTab::Opencode, cx);
                for _ in 0..self.closes {
                    window.close_dialog(cx);
                }
            }
            Some(OpencodeSignInStatus::Failed { .. }) => self.poll = None,
            Some(OpencodeSignInStatus::Pending) | None => {
                self.poll = Some(cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(POLL).await;
                    let _ = this.update_in(cx, |this, window, cx| this.check(window, cx));
                }));
            }
        }
        cx.notify();
    }

    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.code.read(cx).value().trim().to_string();
        let Some(a) = self.attempt.clone() else {
            return;
        };
        if code.is_empty() || !self.complete.start() {
            return;
        }
        call_in(
            &self.ctx,
            move |c| async move {
                c.opencode_complete_sign_in(a.provider, a.attempt_id, code)
                    .await
            },
            |this: &mut Self, result, window, cx| {
                let status = this.complete.land(result);
                if let Some(status) = status.filter(|_| this.pending()) {
                    this.status = Some(status);
                    this.advance(window, cx);
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "provider": self.provider,
            "methods": self.methods.iter().map(|m| &m.method_id).collect::<Vec<_>>(),
            "beginning": self.beginning,
            "beginError": self.begin_error.as_ref().map(|e| &e.message),
            "attempt": self.attempt,
            "status": self.status,
            "statusError": self.status_error.as_ref().map(|e| &e.message),
            "checking": self.checking,
            "polling": self.poll.is_some(),
            "code": { "draft": !self.code.read(cx).value().is_empty() },
            "complete": self.complete.dump(),
        })
    }
}

impl Render for SignIn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let Some(attempt) = self.attempt.clone() else {
            let methods = self.methods.clone().into_iter().map(|m| {
                ui::button(
                    format!("{ID}:method:{}", m.method_id),
                    m.label.clone(),
                    self.beginning.is_some(),
                    on(&this, move |s, window, cx| s.begin(&m, window, cx)),
                    cx,
                )
                .justify_center()
            });
            return div()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(ui::copy(
                    "The sign-in opens in your browser. Its credential stays with Hyprlayer's OpenCode server.",
                    cx,
                ))
                .children(methods)
                .children(error_note(self.begin_error.as_ref(), cx));
        };
        let failed = match &self.status {
            Some(OpencodeSignInStatus::Failed { message }) => Some(message.clone()),
            _ => None,
        };
        let takes_input = attempt.needs_code || attempt.accepts_paste;
        let blank = self.code.read(cx).value().trim().is_empty();
        let url = attempt.url.clone();
        div()
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .when(!attempt.instructions.is_empty(), |el| {
                el.child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(attempt.instructions.clone()),
                )
            })
            .when(!url.is_empty(), |el| {
                el.child(ui::button(
                    format!("{ID}:reopen"),
                    "Open the sign-in page again",
                    false,
                    ui::click(move |_, cx| crate::effects::open_link(url.clone(), cx)),
                    cx,
                ))
            })
            .map(|el| match failed.clone() {
                Some(message) => el.child(ui::note(message, true, cx)),
                None => el.child(ui::copy("Waiting for the sign-in to finish", cx)),
            })
            .when(takes_input && failed.is_none(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(4.0))
                        .child(ui::copy(
                            if attempt.needs_code {
                                "Code from the sign-in page"
                            } else {
                                "If the browser ends on a page that won't load, paste its address here"
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .gap(zpx(8.0))
                                .child(tracked(
                                    format!("{ID}:code"),
                                    div().relative().flex_1().child(ui::input(&self.code, window, cx)),
                                ))
                                .child(primary(
                                    format!("{ID}:finish"),
                                    "Finish",
                                    blank || self.complete.busy,
                                    on(&this, |s, window, cx| s.finish(window, cx)),
                                    cx,
                                )),
                        ),
                )
            })
            .children(error_note(self.complete.error.as_ref(), cx))
            .children(error_note(self.status_error.as_ref(), cx))
    }
}
