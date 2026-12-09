//! `Toast.tsx`: the Workshop's one toast, which every section posts to.

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::connection::{Connection, Status};

const SHOWN_FOR: Duration = Duration::from_millis(5000);
const COUNTDOWN_TICK: Duration = Duration::from_secs(1);

/// The lost-link card's right inset and width, which the toast sits left of while it shows.
const BESIDE_RECOVERY: f32 = 12.0 + 340.0 + 12.0;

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
                self.tick = Some(cx.spawn(async move |this, cx| loop {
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
        let remaining = shown.remaining();
        let t = tokens(cx);
        let (glyph, bg) = if shown.bad {
            (Key::Close, t.bad)
        } else {
            (Key::Check, t.ok)
        };
        let toast = self.toast.downgrade();
        tracked(
            "workshop-toast",
            div()
                .absolute()
                .right(zpx(if lost { BESIDE_RECOVERY } else { 24.0 }))
                .bottom(zpx(24.0))
                .flex()
                // Card first, chip second: the chip paints over the card's edge, as its `z-10` does.
                .flex_row_reverse()
                .items_start()
                .child(
                    div()
                        .min_w(zpx(288.0))
                        .max_w(zpx(384.0))
                        .flex()
                        .items_start()
                        .gap(zpx(12.0))
                        .rounded(zpx(8.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(zpx(16.0))
                        .py(zpx(14.0))
                        .shadow_md()
                        .child(
                            div()
                                .size(zpx(24.0))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(bg)
                                .text_color(t.surface)
                                .child(icon(glyph, Size::Xs)),
                        )
                        .child(
                            div()
                                .min_w_0()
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
                                }),
                        ),
                )
                .child(tracked(
                    "workshop-toast-dismiss",
                    div()
                        .id("workshop-toast-dismiss")
                        .relative()
                        .mr(zpx(-16.0))
                        .mt(zpx(8.0))
                        .h(zpx(24.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(zpx(8.0))
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(move |_, _, cx| {
                            let _ = toast.update(cx, |t, cx| t.hide(cx));
                        })
                        .gap(zpx(4.0))
                        .child(icon(Key::Close, Size::Xs))
                        .child(
                            div()
                                .typed(Type::UiSm)
                                .line_height(zpx(11.5))
                                .child(format!("{remaining}s")),
                        ),
                )),
        )
        .into_any_element()
    }
}
