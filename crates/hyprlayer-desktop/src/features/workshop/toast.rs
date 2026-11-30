//! `Toast.tsx`: the Workshop's one toast, which every section posts to.

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

const SHOWN_FOR: Duration = Duration::from_millis(5000);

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
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOWN_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.shown == shown {
                    this.hide(cx);
                }
            });
        })
        .detach();
        // Repaints the countdown on the webview's 200ms tick.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let live = this.update(cx, |this, cx| {
                cx.notify();
                this.shown == shown && this.current.is_some()
            });
            if !live.unwrap_or(false) {
                break;
            }
        })
        .detach();
        cx.notify();
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        self.current = None;
        cx.notify();
    }

    pub fn dump(&self) -> Value {
        self.current.as_ref().map_or(Value::Null, |t| {
            json!({ "title": t.title, "message": t.message, "bad": t.bad, "shown": self.shown })
        })
    }
}

/// The card at the page's bottom right, left of the lost-link card while that shows.
pub fn card(toast: &Entity<Toast>, lost: bool, cx: &App) -> Option<AnyElement> {
    let shown = toast.read(cx).current.clone()?;
    let remaining = shown.remaining();
    let t = tokens(cx);
    let (glyph, bg) = if shown.bad {
        (Key::Close, t.bad)
    } else {
        (Key::Check, t.ok)
    };
    let toast = toast.downgrade();
    Some(
        tracked(
            "workshop-toast",
            div()
                .absolute()
                .right(px(if lost { BESIDE_RECOVERY } else { 24.0 }))
                .bottom(px(24.0))
                .flex()
                // Card first, chip second: the chip paints over the card's edge, as its `z-10` does.
                .flex_row_reverse()
                .items_start()
                .child(
                    div()
                        .min_w(px(288.0))
                        .max_w(px(384.0))
                        .flex()
                        .items_start()
                        .gap(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(px(16.0))
                        .py(px(14.0))
                        .shadow_md()
                        .child(
                            div()
                                .size(px(24.0))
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
                                            .mt(px(2.0))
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
                        .mr(px(-16.0))
                        .mt(px(8.0))
                        .h(px(24.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(px(8.0))
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(move |_, _, cx| {
                            let _ = toast.update(cx, |t, cx| t.hide(cx));
                        })
                        .gap(px(4.0))
                        .child(icon(Key::Close, Size::Xs))
                        .child(
                            div()
                                .typed(Type::UiSm)
                                .line_height(px(11.5))
                                .child(format!("{remaining}s")),
                        ),
                )),
        )
        .into_any_element(),
    )
}
