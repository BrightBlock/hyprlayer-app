//! `Toast` (`lib/toast.ts`, `components/Toast.tsx`): one at a time, bottom right above every layer.
//! A plain one counts down five seconds; one with an action stays until dismissed.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    div, AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover::pop_shadow;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::Navigation;
use crate::features::hosts::widgets::{Button, Variant};

/// `DURATION_MS`, counted in the whole seconds the dismiss pill shows.
const SECONDS: u32 = 5;
/// `STATUS_BAR_HEIGHT + 24` and `right-6`.
const BOTTOM: f32 = 58.0;
const RIGHT: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
}

impl Tone {
    fn id(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Bad => "bad",
        }
    }
}

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;
pub type Dismissed = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
pub struct ToastAction {
    pub label: SharedString,
    pub run: Run,
}

#[derive(Clone)]
pub struct Toast {
    pub title: SharedString,
    pub body: SharedString,
    pub tone: Tone,
    /// Leaves the toast up; the toast stays until dismissed.
    pub action: Option<ToastAction>,
    /// Runs on the × and on the timeout, never when another toast replaces this one.
    pub on_dismiss: Option<Dismissed>,
}

impl Toast {
    pub fn new(title: impl Into<SharedString>, tone: Tone) -> Self {
        Self {
            title: title.into(),
            body: SharedString::default(),
            tone,
            action: None,
            on_dismiss: None,
        }
    }

    pub fn body(self, body: impl Into<SharedString>) -> Self {
        Self {
            body: body.into(),
            ..self
        }
    }

    pub fn action(
        self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            action: Some(ToastAction {
                label: label.into(),
                run: Rc::new(run),
            }),
            ..self
        }
    }

    pub fn on_dismiss(self, f: impl Fn(&mut App) + 'static) -> Self {
        Self {
            on_dismiss: Some(Rc::new(f)),
            ..self
        }
    }

    fn sticky(&self) -> bool {
        self.action.is_some()
    }
}

/// The shown toast and its countdown; dropping it stops the timer.
pub struct Shown {
    pub toast: Toast,
    left: u32,
    _timer: Option<Task<()>>,
}

impl Shown {
    /// `message` is the title. A toast `fail` or `note` made keeps the shape older goldens pin.
    pub fn dump(&self) -> Value {
        let t = &self.toast;
        let mut dump = json!({ "message": t.title, "bad": t.tone == Tone::Bad });
        if !t.body.is_empty() || t.action.is_some() || t.tone == Tone::Warn {
            dump["body"] = json!(t.body);
            dump["tone"] = json!(t.tone.id());
            dump["action"] = json!(t.action.as_ref().map(|a| &a.label));
            dump["left"] = json!((!t.sticky()).then_some(self.left));
        }
        dump
    }
}

impl Navigation {
    /// `useToast.show`: replaces whatever is shown, without running its on-dismiss.
    pub fn show_toast(&mut self, toast: Toast, cx: &mut Context<Self>) {
        let timer = (!toast.sticky()).then(|| {
            cx.spawn(async move |this, cx| {
                for _ in 0..SECONDS {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let ticked = this.update(cx, |nav, cx| {
                        if let Some(shown) = &mut nav.toast {
                            shown.left = shown.left.saturating_sub(1);
                        }
                        cx.notify();
                    });
                    if ticked.is_err() {
                        return;
                    }
                }
                let _ = this.update(cx, |nav, cx| nav.hide_toast(cx));
            })
        });
        self.toast = Some(Shown {
            toast,
            left: SECONDS,
            _timer: timer,
        });
        cx.notify();
    }

    /// `useToast.hide`: the × and the timeout.
    pub fn hide_toast(&mut self, cx: &mut Context<Self>) {
        let Some(shown) = self.toast.take() else {
            return;
        };
        if let Some(dismissed) = shown.toast.on_dismiss {
            cx.defer(move |cx| dismissed(cx));
        }
        cx.notify();
    }

    pub(crate) fn render_toast_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.toast.as_ref()?;
        let toast = &shown.toast;
        let t = tokens(cx);
        let (glyph, fill) = match toast.tone {
            Tone::Ok => (Key::Check, t.ok),
            Tone::Warn => (Key::Warning, t.warn),
            Tone::Bad => (Key::Close, t.bad),
        };
        let sticky = toast.sticky();
        let pill = tracked(
            "toast:dismiss",
            div()
                .id("toast:dismiss")
                .occlude()
                .relative()
                .flex_none()
                .mt(zpx(8.0))
                .mr(zpx(-16.0))
                .h(zpx(24.0))
                .px(zpx(8.0))
                .flex()
                .items_center()
                .gap(zpx(4.0))
                .rounded_full()
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink))
                .on_click(cx.listener(|this, _, _, cx| this.hide_toast(cx)))
                .child(icon(Key::Close, Size::Xs))
                .children((!sticky).then(|| {
                    div()
                        .typed(Type::UiSm)
                        .tabular()
                        .line_height(gpui::relative(1.0))
                        .child(format!("{}s", shown.left))
                })),
        );
        let action = toast.action.clone().map(|a| {
            let run = a.run.clone();
            div().mt(zpx(10.0)).flex().child(
                Button::new("toast:action", a.label, Variant::Primary)
                    .small(true)
                    .render(Some(Box::new(move |_, window, cx| run(window, cx))), cx),
            )
        });
        // Tauri's card swallows clicks; unoccluded, a click also lands on what's beneath.
        let card = div()
            .occlude()
            .relative()
            .flex()
            .items_start()
            .gap(zpx(12.0))
            .min_w(zpx(288.0))
            .max_w(zpx(384.0))
            .px(zpx(16.0))
            .py(zpx(14.0))
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .shadow(pop_shadow(gpui_component::Theme::global(cx).is_dark()))
            .child(tracked(
                "toast:icon",
                div()
                    .relative()
                    .flex_none()
                    .size(zpx(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(fill)
                    .text_color(t.surface)
                    .child(icon(glyph, Size::Xs)),
            ))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(tracked(
                        "toast:title",
                        div()
                            .relative()
                            .typed(Type::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(toast.title.clone()),
                    ))
                    .children((!toast.body.is_empty()).then(|| {
                        tracked(
                            "toast:body",
                            div()
                                .relative()
                                .mt(zpx(2.0))
                                .typed(Type::Ui)
                                .text_color(t.ink_dim)
                                .child(toast.body.clone()),
                        )
                    }))
                    .children(action),
            );
        // Reversed so the pill, first in Tauri's row, paints over the card it overlaps.
        Some(
            tracked(
                "toast",
                div()
                    .absolute()
                    .right(zpx(RIGHT))
                    .bottom(zpx(BOTTOM))
                    .flex()
                    .flex_row_reverse()
                    .items_start()
                    .child(tracked("toast:card", card))
                    .child(pill),
            )
            .into_any_element(),
        )
    }
}
