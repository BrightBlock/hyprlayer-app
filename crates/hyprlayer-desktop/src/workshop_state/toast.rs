//! `Toast.tsx`: the Workshop's one toast, which every section posts to.

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Subscription, Task,
    Window, div,
};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::connection::{Connection, Status};
use crate::navigation::toast::{Tone, card, dismiss_pill};

const SHOWN_FOR: Duration = Duration::from_millis(5000);
const COUNTDOWN_TICK: Duration = Duration::from_secs(1);

/// The lost-link card's right inset and width, which the toast sits left of while it shows.
const BESIDE_RECOVERY: f32 = 12.0 + 340.0 + 12.0;
/// `max-w-sm`.
const MAX_WIDTH: f32 = 384.0;

#[derive(Clone, Debug)]
struct Shown {
    title: String,
    message: String,
    bad: bool,
    at: Instant,
}

impl Shown {
    /// The dismiss chip's countdown, in whole seconds as `Toast.tsx` rounds it.
    fn remaining(&self) -> u64 {
        let left = SHOWN_FOR.saturating_sub(self.at.elapsed());
        left.as_millis().div_ceil(1000) as u64
    }
}

/// `useToast`: the last `show` until it times out, is dismissed or is replaced.
#[derive(Default)]
pub struct Toast {
    current: Option<Shown>,
    /// Which `show` this is, so an older timer never hides a newer toast.
    shown: u64,
    hide_task: Option<Task<()>>,
}

impl Toast {
    pub fn show(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        bad: bool,
        cx: &mut Context<Self>,
    ) {
        self.shown += 1;
        let shown = self.shown;
        self.current = Some(Shown {
            title: title.into(),
            message: message.into(),
            bad,
            at: Instant::now(),
        });
        self.hide_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOWN_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.shown == shown {
                    this.hide(cx);
                }
            });
        }));
        cx.notify();
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        self.current = None;
        self.hide_task = None;
        cx.notify();
    }

    pub fn dump(&self) -> Value {
        self.current.as_ref().map_or(Value::Null, |t| {
            json!({ "title": t.title, "message": t.message, "bad": t.bad, "shown": self.shown })
        })
    }
}

/// Child view that renders the Workshop toast and ticks its countdown once per second without
/// re-rendering `WorkshopPage`.
pub struct ToastView {
    toast: Entity<Toast>,
    connection: Entity<Connection>,
    tick: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl ToastView {
    pub fn new(
        toast: Entity<Toast>,
        connection: Entity<Connection>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = [
            cx.observe(&toast, |this, _, cx| {
                this.retick(cx);
                cx.notify();
            }),
            cx.observe(&connection, |this, _, cx| {
                if this.toast.read(cx).current.is_some() {
                    cx.notify();
                }
            }),
        ];
        let mut this = Self {
            toast,
            connection,
            tick: None,
            _subscriptions: subscriptions,
        };
        this.retick(cx);
        this
    }

    fn retick(&mut self, cx: &mut Context<Self>) {
        let shown = self.toast.read(cx).current.is_some();
        match (shown, self.tick.is_some()) {
            (true, false) => {
                self.tick = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(COUNTDOWN_TICK).await;
                        let live = this.update(cx, |this, cx| {
                            let shown = this.toast.read(cx).current.is_some();
                            if shown {
                                cx.notify();
                            } else {
                                this.tick = None;
                            }
                            shown
                        });
                        if !live.unwrap_or(false) {
                            return;
                        }
                    }
                }));
            }
            (false, true) => self.tick = None,
            _ => {}
        }
    }
}

impl Render for ToastView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = self.toast.read(cx).current.clone() else {
            return div().absolute().size_0().into_any_element();
        };
        let lost = matches!(self.connection.read(cx).status(), Status::Lost { .. });
        let left = u32::try_from(shown.remaining()).unwrap_or(u32::MAX);
        let tone = if shown.bad { Tone::Bad } else { Tone::Ok };
        let t = tokens(cx);
        let text = div()
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child(shown.title),
            )
            .when(!shown.message.is_empty(), |el| {
                el.child(
                    div()
                        .mt(zpx(2.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(shown.message),
                )
            });
        let toast = self.toast.downgrade();
        let pill = dismiss_pill(
            "workshop-toast-dismiss",
            Some(left),
            move |_, _, cx| {
                let _ = toast.update(cx, |t, cx| t.hide(cx));
            },
            cx,
        );
        tracked(
            "workshop-toast",
            div()
                .absolute()
                .right(zpx(if lost { BESIDE_RECOVERY } else { 24.0 }))
                .bottom(zpx(24.0))
                .child(card(tone, MAX_WIDTH, text, pill, cx)),
        )
        .into_any_element()
    }
}
