//! `Toast` (`lib/toast.ts`, `components/Toast.tsx`): one at a time, bottom right above every layer.
//! A plain one counts down five seconds; one with an action stays until dismissed unless `timed`.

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

/// `onClick`, whose task the button waits on as Tauri awaits its promise.
pub type Run = Rc<dyn Fn(&mut Window, &mut App) -> Task<()>>;
pub type Dismissed = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
pub struct ToastAction {
    pub label: SharedString,
    /// The label while the action runs.
    pub busy_label: Option<SharedString>,
    pub run: Run,
}

#[derive(Clone)]
pub struct Toast {
    pub title: SharedString,
    pub body: SharedString,
    pub tone: Tone,
    /// Leaves the toast up; the toast stays until dismissed.
    pub action: Option<ToastAction>,
    /// Counts down despite the action.
    pub timed: bool,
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
            timed: false,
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
        self.awaited_action(label, move |window, cx| {
            run(window, cx);
            Task::ready(())
        })
    }

    /// An action the button stays disabled through, until its task ends.
    pub fn awaited_action(
        self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) -> Task<()> + 'static,
    ) -> Self {
        Self {
            action: Some(ToastAction {
                label: label.into(),
                busy_label: None,
                run: Rc::new(run),
            }),
            ..self
        }
    }

    pub fn busy_label(self, label: impl Into<SharedString>) -> Self {
        Self {
            action: self.action.map(|a| ToastAction {
                busy_label: Some(label.into()),
                ..a
            }),
            ..self
        }
    }

    pub fn timed(self) -> Self {
        Self {
            timed: true,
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
        self.action.is_some() && !self.timed
    }
}

/// The shown toast and its countdown; dropping it stops the timer.
pub struct Shown {
    pub toast: Toast,
    left: u32,
    /// The action's task is running.
    acting: bool,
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
            dump["action"] = json!(self.label());
            dump["left"] = json!((!t.sticky()).then_some(self.left));
        }
        if self.acting {
            dump["busy"] = json!(true);
        }
        dump
    }

    fn label(&self) -> Option<&SharedString> {
        self.toast
            .action
            .as_ref()
            .map(|a| match (&a.busy_label, self.acting) {
                (Some(busy), true) => busy,
                _ => &a.label,
            })
    }
}

/// `show_toast` from outside a view.
pub fn show(toast: Toast, cx: &mut App) {
    if let Some(nav) = cx.try_global::<super::Services>().map(|s| s.nav.clone()) {
        let _ = nav.update(cx, |n, cx| n.show_toast(toast, cx));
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
            acting: false,
            _timer: timer,
        });
        cx.notify();
    }

    /// `runAction`: marks the toast acting and hands back its action, unless it already is.
    fn start_toast_action(&mut self, cx: &mut Context<Self>) -> Option<Run> {
        let shown = self.toast.as_mut().filter(|s| !s.acting)?;
        let run = shown.toast.action.as_ref()?.run.clone();
        shown.acting = true;
        cx.notify();
        Some(run)
    }

    /// A toast that replaced the acting one keeps its own state.
    fn end_toast_action(&mut self, run: &Run, cx: &mut Context<Self>) {
        if let Some(shown) = self.toast.as_mut().filter(|s| {
            s.toast
                .action
                .as_ref()
                .is_some_and(|a| Rc::ptr_eq(&a.run, run))
        }) {
            shown.acting = false;
            cx.notify();
        }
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
        let action = shown.label().cloned().map(|label| {
            let nav = cx.entity().downgrade();
            // Outside the update: an action may show a toast of its own.
            let act = move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                let Some(run) = nav
                    .update(cx, |n, cx| n.start_toast_action(cx))
                    .ok()
                    .flatten()
                else {
                    return;
                };
                let task = run(window, cx);
                let nav = nav.clone();
                cx.spawn(async move |cx| {
                    task.await;
                    let _ = nav.update(cx, |n, cx| n.end_toast_action(&run, cx));
                })
                .detach();
            };
            div().mt(zpx(10.0)).flex().child(
                Button::new("toast:action", label, Variant::Primary)
                    .small(true)
                    .enabled(!shown.acting)
                    .render(Some(Box::new(act)), cx),
            )
        });
        let aside = if self.route.item().is_some()
            && !crate::features::review::shown(self)
            && (crate::features::changes::shows(self)
                || self.drawer == Some(super::drawer::Drawer::Diff))
        {
            self.docked_aside_width()
        } else {
            0.0
        };
        let max_width = (self.viewport.0 - aside - RIGHT - 32.0).clamp(0.0, 384.0);
        // Tauri's card swallows clicks; unoccluded, a click also lands on what's beneath.
        let card = div()
            .occlude()
            .relative()
            .flex()
            .items_start()
            .gap(zpx(12.0))
            .min_w(zpx(max_width.min(288.0)))
            .max_w(zpx(max_width))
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
                    .right(zpx(RIGHT + aside))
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
