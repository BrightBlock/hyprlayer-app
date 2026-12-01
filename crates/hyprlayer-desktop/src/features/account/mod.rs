//! The account button and popover (`AccountButton.tsx`, `AccountPopover.tsx`), last in the title
//! bar. The sign-in lives here rather than in the popover, so a pending one outlives it. The
//! server holds the session (ADR-0011); this side runs only the loopback and the browser.

use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, percentage, relative, Animation, AnimationExt as _, AnyElement, App, AppContext as _,
    Context, Div, Entity, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Transformation, Window,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::FocusTrapElement as _;
use hyprlayer_client::account::{browser_leg_on, SignInFlight};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_core::runtime::account::AccountStatus;
use hyprlayer_proto::WireError;
use hyprlayer_ui::brand::{hyprlayer_mark, mark, Brand};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::{bar_panel, end_aligned};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch};

use crate::connection::{Connection, Status};
use crate::effects::{self, Effect};
use crate::error::UiError;
use crate::events::Topic;
use crate::features::settings::ui::{click, error_note};
use crate::io::Io;
use crate::keymap::Dismiss;
use crate::query::{fetch, Query};

const ID: &str = "account";
const PANEL: &str = "account:panel";
const BUTTON: f32 = 26.0;
const CANCELLED: &str = "account_sign_in_cancelled";

/// One of the popover's mutations (`useMutation`): a failure stays until dismissed or retried.
enum Op {
    Idle,
    /// Dropping the task drops the answer.
    Pending {
        _task: Task<()>,
    },
    Failed(UiError),
}

impl Op {
    fn pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn dump(&self) -> Value {
        match self {
            Self::Idle => json!({ "state": "idle" }),
            Self::Pending { .. } => json!({ "state": "pending" }),
            Self::Failed(e) => json!({ "state": "failed", "code": e.code, "message": e.message }),
        }
    }
}

/// What the closed button shows: `letters` in an accent circle, else the muted mark.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Face {
    letters: Option<String>,
    label: String,
    title: String,
}

impl Face {
    fn of(status: Option<&AccountStatus>, failed: bool) -> Self {
        let (signed_in, name, email) = match status {
            Some(AccountStatus::SignedIn { name, email }) => {
                (true, filled(name), email.as_deref().and_then(filled))
            }
            _ => (false, None, None),
        };
        let letters = match name {
            Some(name) => initials(name),
            None => email
                .and_then(|e| e.chars().next())
                .map(|c| c.to_uppercase().collect()),
        };
        match (letters, name.or(email)) {
            (Some(letters), Some(who)) => Self {
                letters: Some(letters),
                label: format!("Account: {who}"),
                title: who.to_string(),
            },
            _ if signed_in || failed => Self {
                letters: None,
                label: "Account".into(),
                title: "Account".into(),
            },
            _ => Self {
                letters: None,
                label: "Sign in".into(),
                title: "Sign in with GitHub".into(),
            },
        }
    }
}

fn filled(s: &str) -> Option<&str> {
    Some(s.trim()).filter(|s| !s.is_empty())
}

/// `initials` in `lib/format.ts`: two letters of one word, else the first and last words' first.
fn initials(handle: &str) -> Option<String> {
    let words: Vec<&str> = handle
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-'))
        .filter(|w| !w.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => return None,
        [one] => one.chars().take(2).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    Some(letters.to_uppercase())
}

pub struct AccountButton {
    connection: Entity<Connection>,
    io: Io,
    status: Entity<Query<(), AccountStatus>>,
    sign_in: Op,
    sign_out: Op,
    /// The browser leg in flight; Cancel ends it with `account_sign_in_cancelled`.
    flight: Arc<SignInFlight>,
    /// For the leg's finish, read on the io thread: a reconnect replaces the client.
    client: watch::Sender<Option<Arc<RpcClient>>>,
    open: bool,
    /// What the button last drew, so a closed popover redraws only when that changes.
    drawn: Option<Face>,
    button: FocusHandle,
    focus: FocusHandle,
    /// Focus when it opened, handed back when it closes.
    restore: Option<FocusHandle>,
    _subscriptions: Vec<Subscription>,
}

impl AccountButton {
    pub fn new(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let status = {
            let (connection, io) = (connection.clone(), io.clone());
            cx.new(|cx| {
                let read = fetch(|c: Arc<RpcClient>, ()| async move { c.account_status().await });
                Query::new((), &[Topic::Account], read, connection, io, cx)
            })
        };
        let subscriptions = vec![
            cx.observe(&connection, |this, _, cx| this.follow_connection(cx)),
            cx.observe(&status, |this, _, cx| this.redraw(cx)),
            cx.on_release(|this, _| this.flight.cancel()),
        ];
        let (client, _) = watch::channel(connection.read(cx).client());
        Self {
            connection,
            io,
            status,
            sign_in: Op::Idle,
            sign_out: Op::Idle,
            flight: Arc::default(),
            client,
            open: false,
            drawn: None,
            button: cx.focus_handle().tab_index(0).tab_stop(true),
            focus: cx.focus_handle(),
            restore: None,
            _subscriptions: subscriptions,
        }
    }

    fn connected(&self, cx: &App) -> bool {
        matches!(self.connection.read(cx).status(), Status::Connected { .. })
    }

    fn shown(&self, cx: &App) -> bool {
        self.open && self.connected(cx)
    }

    fn face(&self, cx: &App) -> Face {
        let status = self.status.read(cx);
        Face::of(status.last(), status.error().is_some())
    }

    /// Closed, only a change to the button's face draws a frame.
    fn redraw(&mut self, cx: &mut Context<Self>) {
        if self.open || self.drawn.as_ref() != Some(&self.face(cx)) {
            cx.notify();
        }
    }

    /// It needs the server, and a failed launch sits under the recovery screen.
    fn follow_connection(&mut self, cx: &mut Context<Self>) {
        self.client.send_replace(self.connection.read(cx).client());
        if self.open && !self.connected(cx) {
            self.open = false;
            cx.notify();
        }
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        }
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close(window, cx);
        } else if self.connected(cx) {
            self.open = true;
            self.restore = window.focused(cx).filter(|f| f != &self.button);
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        if self.focus.contains_focused(window, cx) {
            match self.restore.take() {
                Some(f) => f.focus(window, cx),
                // Navigation takes it back on its next render.
                None => window.blur(cx),
            }
        }
        cx.notify();
    }

    fn settle(&mut self, cx: &mut Context<Self>) {
        if self.open {
            cx.notify();
        }
    }

    fn start_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        if self.sign_in.pending() {
            return;
        }
        let ports = self.connection.read(cx).config().loopback_ports.clone();
        let flight = self.flight.clone();
        let cancel = flight.begin();
        let cancel_for_open = cancel.clone();
        let current = self.client.subscribe();
        let (url_tx, url_rx) = oneshot::channel::<String>();
        let leg = self.io.spawn(async move {
            let outcome = browser_leg_on(
                client,
                &ports,
                |url| {
                    url_tx
                        .send(url.to_string())
                        .map_err(|_| "the window closed".to_string())
                },
                move || {
                    current
                        .borrow()
                        .clone()
                        .ok_or_else(|| AppError::from(WireError::disconnected()))
                },
                &cancel,
            )
            .await;
            flight.end(&cancel);
            match &outcome {
                Ok(_) => log::info!("account sign-in finished"),
                Err(e) => log::info!("account sign-in ended: {}", e.code),
            }
            outcome
        });
        // The browser opens here, on the foreground, through the effects seam.
        let task = cx.spawn(async move |this, cx| {
            let mut open_error = None;
            if let Ok(url) = url_rx.await {
                if let Err(e) =
                    cx.update(|cx| effects::try_run(Effect::OpenUrl { url, browser: None }, cx))
                {
                    open_error = Some(e);
                    cancel_for_open.notify_one();
                }
            }
            let outcome = leg.await;
            let _ = this.update(cx, |this, cx| {
                this.sign_in = if let Some(e) = open_error {
                    Op::Failed(AppError::internal(format!("Couldn't open the browser: {e}")).into())
                } else {
                    match outcome {
                        Ok(Ok(status)) => {
                            this.status.update(cx, |q, cx| q.set(status, cx));
                            Op::Idle
                        }
                        // A cancel is the user's own doing, not a failure.
                        Ok(Err(e)) if e.code == CANCELLED => Op::Idle,
                        Ok(Err(e)) => Op::Failed(e.into()),
                        Err(_) => Op::Idle,
                    }
                };
                this.settle(cx);
            });
        });
        self.sign_in = Op::Pending { _task: task };
        self.settle(cx);
    }

    fn cancel_sign_in(&mut self) {
        self.flight.cancel();
    }

    fn start_sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        if self.sign_out.pending() {
            return;
        }
        let read = self
            .io
            .spawn(async move { client.account_sign_out().await });
        let task = cx.spawn(async move |this, cx| {
            let outcome = read.await;
            let _ = this.update(cx, |this, cx| {
                this.sign_out = match outcome {
                    Ok(Ok(status)) => {
                        this.status.update(cx, |q, cx| q.set(status, cx));
                        Op::Idle
                    }
                    Ok(Err(e)) => Op::Failed(e.into()),
                    Err(_) => Op::Idle,
                };
                this.settle(cx);
            });
        });
        self.sign_out = Op::Pending { _task: task };
        self.settle(cx);
    }

    fn on_dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            cx.propagate();
            return;
        }
        self.close(window, cx);
    }

    pub fn dump(&self, cx: &App) -> Value {
        let face = self.face(cx);
        let query = self.status.read(cx);
        let (status, name, email) = match (query.error(), query.last()) {
            (Some(_), _) => ("error", None, None),
            (None, None) => ("loading", None, None),
            (None, Some(AccountStatus::SignedOut)) => ("signedOut", None, None),
            (None, Some(AccountStatus::SignedIn { name, email })) => {
                ("signedIn", Some(name), email.as_ref())
            }
        };
        let shown = self.shown(cx);
        json!({
            "open": shown,
            "expanded": shown,
            "status": status,
            "name": name,
            "email": email,
            "letters": face.letters,
            "label": face.label,
            "title": face.title,
            "signIn": self.sign_in.dump(),
            "signOut": self.sign_out.dump(),
            "error": self.shown_error(cx).map(|e| json!({ "code": e.code, "message": e.message })),
            "fetches": query.fetches(),
        })
    }

    /// The one note the popover shows: the status read's, else the open state's mutation's.
    fn shown_error(&self, cx: &App) -> Option<UiError> {
        let query = self.status.read(cx);
        let failed = |op: &Op| match op {
            Op::Failed(e) => Some(e.clone()),
            _ => None,
        };
        match (query.error(), query.last()) {
            (Some(e), _) => Some(e.clone()),
            (None, Some(AccountStatus::SignedIn { .. })) => failed(&self.sign_out),
            (None, Some(AccountStatus::SignedOut)) => failed(&self.sign_in),
            (None, None) => None,
        }
    }
}

/// `ROW`: `flex items-center gap-2.5 px-3 py-2 text-ui text-ink-2`.
fn row(cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap(zpx(10.0))
        .px(zpx(12.0))
        .py(zpx(8.0))
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_2)
}

/// `BAR_POPOVER_ROW w-full` as a button.
fn bar_row(id: &'static str, cx: &App) -> gpui::Stateful<Div> {
    let hover = tokens(cx).edge.opacity(0.5);
    row(cx)
        .id(id)
        .relative()
        .rounded(zpx(3.0))
        .cursor_pointer()
        .tab_index(0)
        .hover(move |s| s.bg(hover))
        .focus_visible(move |s| s.bg(hover))
}

/// `Spinner size="sm"`: `animate-spin`, one linear turn a second.
fn spinner(cx: &App) -> impl IntoElement {
    icon(Key::Loading, Size::Sm)
        .text_color(tokens(cx).ink_dim)
        .with_animation(
            "account:spin",
            Animation::new(Duration::from_secs(1)).repeat(),
            |i, delta| i.transform(Transformation::rotate(percentage(delta))),
        )
}

impl AccountButton {
    fn heading(&self, cx: &App) -> impl IntoElement {
        tracked(
            "account:heading",
            div()
                .relative()
                .px(zpx(12.0))
                .pt(zpx(4.0))
                .pb(zpx(6.0))
                // A `lbl` span in a block sits on the body text's 18px line box.
                .child(
                    div().h(zpx(18.0)).pt(zpx(4.5)).child(
                        // GPUI has no text transform, so it is written in capitals.
                        div()
                            .typed(Type::Label)
                            .text_color(tokens(cx).ink_dim)
                            .child("ACCOUNT"),
                    ),
                ),
        )
    }

    fn body(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (error, last) = {
            let query = self.status.read(cx);
            (query.error().cloned(), query.last().cloned())
        };
        if let Some(e) = error {
            return vec![error_note("account:status-error", &e, None, cx).into_any_element()];
        }
        match last {
            None => vec![
                tracked("account:loading", row(cx).relative().child(spinner(cx)))
                    .into_any_element(),
            ],
            Some(AccountStatus::SignedIn { name, email }) => self.signed_in(name, email, cx),
            Some(AccountStatus::SignedOut) => self.signed_out(cx),
        }
    }

    fn signed_in(
        &self,
        name: String,
        email: Option<String>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let who = div()
            .relative()
            .px(zpx(12.0))
            .py(zpx(6.0))
            .child(div().typed(Type::Ui).text_color(t.ink).child(name))
            .when_some(email, |el, email| {
                el.child(div().typed(Type::Meta).text_color(t.ink_dim).child(email))
            });
        let sign_out = bar_row("account:sign-out", cx)
            .child("Sign out")
            .on_click(cx.listener(|this, _, window, cx| {
                this.start_sign_out(cx);
                this.focus.focus(window, cx);
            }));
        let error = self.failure(
            "account:sign-out-error",
            &self.sign_out,
            |a| a.sign_out = Op::Idle,
            cx,
        );
        [
            tracked("account:who", who).into_any_element(),
            // `MenuSeparator`.
            div().my(zpx(4.0)).h(zpx(1.0)).bg(t.edge).into_any_element(),
            tracked("account:sign-out", sign_out).into_any_element(),
        ]
        .into_iter()
        .chain(error)
        .collect()
    }

    /// A failed mutation's note; Dismiss resets it, as `mutation.reset` does.
    fn failure(
        &self,
        id: &'static str,
        op: &Op,
        reset: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Op::Failed(e) = op else {
            return None;
        };
        let this = cx.entity().downgrade();
        let dismiss = click(move |window, cx| {
            let _ = this.update(cx, |this, cx| {
                reset(this);
                this.focus.focus(window, cx);
                cx.notify();
            });
        });
        Some(error_note(id, e, Some(dismiss), cx).into_any_element())
    }

    fn signed_out(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let action = match &self.sign_in {
            Op::Pending { .. } => {
                let hover = t.edge.opacity(0.5);
                // `ROW_ACTION`.
                let cancel = div()
                    .id("account:cancel")
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(zpx(24.0))
                    .px(zpx(8.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink_2)
                    .cursor_pointer()
                    .tab_index(0)
                    .hover(move |s| s.bg(hover))
                    .focus_visible(move |s| s.bg(hover))
                    .child("Cancel")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_sign_in();
                        this.focus.focus(window, cx);
                    }));
                tracked(
                    "account:waiting",
                    row(cx)
                        .relative()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(10.0))
                                .child(spinner(cx))
                                .child("Waiting for GitHub…"),
                        )
                        .child(tracked("account:cancel", cancel)),
                )
                .into_any_element()
            }
            Op::Idle | Op::Failed(_) => tracked(
                "account:sign-in",
                bar_row("account:sign-in", cx)
                    .child(mark(Brand::GitHub, Size::Sm))
                    .child("Sign in with GitHub")
                    // The clicked row goes away; focus stays in the panel, where Escape binds.
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.start_sign_in(cx);
                        this.focus.focus(window, cx);
                    })),
            )
            .into_any_element(),
        };
        let error = self.failure("account:error", &self.sign_in, |a| a.sign_in = Op::Idle, cx);
        std::iter::once(action).chain(error).collect()
    }

    fn render_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = self.heading(cx);
        let body = self.body(cx);
        tracked(
            PANEL,
            bar_panel(cx)
                .id(PANEL)
                .relative()
                .occlude()
                .child(heading)
                .children(body),
        )
        .focus_trap("account:trap", &self.focus)
    }

    fn render_button(&self, face: &Face, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let shown = self.shown(cx);
        let title: SharedString = face.title.clone().into();
        let content = match &face.letters {
            Some(letters) => div()
                .size(zpx(20.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(t.accent)
                .typed(Type::UiSm)
                .line_height(relative(1.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.accent_ink)
                .child(letters.clone()),
            None => div()
                .flex()
                .child(hyprlayer_mark(zpx(20.0), t.ink_dim, false)),
        };
        tracked(
            ID,
            div()
                .id(ID)
                .relative()
                .size(zpx(BUTTON))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(zpx(3.0))
                .track_focus(&self.button)
                .map(|el| {
                    if shown {
                        el.bg(t.accent_soft)
                    } else {
                        el.hover(move |s| s.bg(t.edge.opacity(0.6)))
                            .focus_visible(move |s| s.bg(t.edge.opacity(0.6)))
                    }
                })
                .child(content)
                .tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
                // The title bar would turn a press that moves into a window drag.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
        )
    }
}

impl Render for AccountButton {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown(cx);
        // A drop closed it with focus inside.
        if !shown && self.focus.contains_focused(window, cx) {
            let restore = self.restore.take();
            window.defer(cx, move |window, cx| match restore {
                Some(f) => f.focus(window, cx),
                None => window.blur(cx),
            });
        }
        let face = self.face(cx);
        let button = self.render_button(&face, cx);
        self.drawn = Some(face);
        let panel = shown.then(|| {
            let this = cx.entity().downgrade();
            let dismiss = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |a, cx| a.close(window, cx));
            };
            let panel = self.render_panel(cx);
            end_aligned(ID, Some(zpx(BUTTON)), zpx(10.0), panel, dismiss, window, cx)
        });
        // Its own `Desktop` scope: focus inside sits outside Navigation's, where Escape binds.
        div()
            .relative()
            .key_context("Desktop")
            .on_action(cx.listener(Self::on_dismiss))
            .child(button)
            .children(panel)
    }
}
