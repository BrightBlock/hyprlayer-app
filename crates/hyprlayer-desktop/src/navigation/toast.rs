//! `Toast` (`lib/toast.ts`, `components/Toast.tsx`): one at a time, bottom right above every layer,
//! raised over any composer it would cover.
//! A plain one counts down five seconds; one with an action stays until dismissed unless `timed`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, Context, Element, ElementId, FontWeight, Global, GlobalElementId,
    InspectorElementId, InteractiveElement as _, IntoElement, LayoutId, ParentElement, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled, Task, Window, canvas, div, point, px,
};
use hyprlayer_ui::button::{ActionButton as Button, Look as Variant};
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::Navigation;

/// `DURATION_MS`, counted in the whole seconds the dismiss pill shows.
const SECONDS: u32 = 5;
/// `STATUS_BAR_HEIGHT + 24` and `right-6`.
pub(crate) const BOTTOM: f32 = 58.0;
pub(crate) const RIGHT: f32 = 24.0;
/// Between a raised toast and the composer under it.
const CLEARANCE: f32 = 8.0;
const TOP: f32 = 48.0;

/// The composers painted this frame.
#[derive(Default)]
pub struct Composers {
    kept: Vec<Bounds<Pixels>>,
    asks: Vec<Bounds<Pixels>>,
}

impl Global for Composers {}

impl Composers {
    /// Called by the root view at the top of its render, before this frame's composers record.
    pub fn clear(cx: &mut App) {
        *cx.default_global::<Self>() = Self::default();
    }
}

/// A toast never covers `el`, which must be positioned: the probe fills its padding box.
pub fn keep_clear<E: ParentElement + Styled>(el: E) -> E {
    noted(el, |composers, bounds| composers.kept.push(bounds))
}

pub(crate) fn clear_of_cards<E: ParentElement + Styled>(el: E) -> E {
    noted(el, |composers, bounds| composers.asks.push(bounds))
}

fn noted<E: ParentElement + Styled>(el: E, note: fn(&mut Composers, Bounds<Pixels>)) -> E {
    el.child(
        canvas(
            move |bounds, window, cx| {
                let visible = bounds.intersect(&window.content_mask().bounds);
                if !visible.is_empty() {
                    note(cx.default_global(), visible);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

/// How far up `toast` moves to overlap none of `kept`, taken lowest first so that clearing one
/// can raise it into the next. It stops at the window's top.
fn rise(toast: Bounds<Pixels>, mut kept: Vec<Bounds<Pixels>>, clearance: Pixels) -> Pixels {
    kept.sort_by(|a, b| f32::from(b.bottom()).total_cmp(&f32::from(a.bottom())));
    kept.iter()
        .fold(px(0.0), |up, k| {
            let raised = Bounds::new(toast.origin - point(px(0.0), up), toast.size);
            if raised.intersects(k) {
                toast.bottom() - k.top() + clearance
            } else {
                up
            }
        })
        .min(toast.top())
}

/// Places its child at prepaint: the toast is deferred, so every composer has recorded by then,
/// in this same frame.
pub(crate) struct Raised {
    pub el: AnyElement,
    pub above: Above,
}

pub(crate) enum Above {
    Composers,
    Asks { dock: Rc<Cell<f32>> },
}

impl Element for Raised {
    type RequestLayoutState = ();
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.el.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let rem = window.rem_size();
        let clearance = zpx(CLEARANCE).to_pixels(rem);
        let Composers { kept, asks } = cx.default_global();
        let (up, fits) = match &self.above {
            Above::Composers => (rise(bounds, kept.clone(), clearance), true),
            Above::Asks { dock } => {
                let dock = px(dock.get());
                let lifted = Bounds::new(bounds.origin - point(px(0.0), dock), bounds.size);
                let up = dock + rise(lifted, [&kept[..], &asks[..]].concat(), clearance);
                (up, bounds.top() - up >= zpx(TOP).to_pixels(rem))
            }
        };
        if fits {
            window.with_element_offset(point(px(0.0), -up), |window| self.el.prepaint(window, cx));
        }
        fits
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        fits: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *fits {
            self.el.paint(window, cx);
        }
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Keep,
    Close,
}

pub type Run = Rc<dyn Fn(&mut Window, &mut App) -> Task<After>>;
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
            Task::ready(After::Keep)
        })
    }

    /// An action the button stays disabled through, until its task ends.
    pub fn awaited_action(
        self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) -> Task<After> + 'static,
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

    pub fn retry(self, worked: impl Fn(&mut Window, &mut App) -> bool + 'static) -> Self {
        self.awaited_action("Try again", move |window, cx| {
            Task::ready(match worked(window, cx) {
                true => After::Close,
                false => After::Keep,
            })
        })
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
    if let Some(nav) = cx
        .try_global::<super::ShellServices>()
        .map(|s| s.nav.clone())
    {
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
    fn end_toast_action(&mut self, run: &Run, after: After, cx: &mut Context<Self>) {
        let Some(shown) = self.toast.as_mut() else {
            return;
        };
        let action = shown.toast.action.as_ref();
        if !action.is_some_and(|a| Rc::ptr_eq(&a.run, run)) {
            return;
        }
        match after {
            After::Keep => shown.acting = false,
            After::Close => self.toast = None,
        }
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
        let left = (!toast.sticky()).then_some(shown.left);
        let pill = dismiss_pill(
            "toast:dismiss",
            left,
            cx.listener(|this, _, _, cx| this.hide_toast(cx)),
            cx,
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
                    let after = task.await;
                    let _ = nav.update(cx, |n, cx| n.end_toast_action(&run, after, cx));
                })
                .detach();
            };
            div().mt(zpx(10.0)).flex().child(
                Button::new("toast:action", label, Variant::Ghost)
                    .small(true)
                    .tab_stop(true)
                    .enabled(!shown.acting)
                    .render(Some(Box::new(act)), cx),
            )
        });
        let aside = self.toast_aside_width();
        let max_width = (self.viewport.0 - aside - RIGHT - 32.0).clamp(0.0, 384.0);
        let text = div()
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
            .children(action);
        let card = card(toast.tone, max_width, text, pill, cx);
        let placed = tracked(
            "toast",
            div()
                .absolute()
                .right(zpx(RIGHT + aside))
                .bottom(zpx(BOTTOM))
                .child(tracked("toast:card", card)),
        );
        let raised = Raised {
            el: placed.into_any_element(),
            above: Above::Composers,
        };
        Some(raised.into_any_element())
    }
}

/// Every toast's card: the tone's glyph, the caller's text, and the dismiss pill inside its edge.
pub(crate) fn card(
    tone: Tone,
    max_width: f32,
    text: gpui::Div,
    pill: impl IntoElement,
    cx: &App,
) -> gpui::Div {
    let t = tokens(cx);
    let (glyph, fill) = match tone {
        Tone::Ok => (Key::Check, t.ok),
        Tone::Warn => (Key::Warning, t.warn),
        Tone::Bad => (Key::Close, t.bad),
    };
    div()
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
        .shadow(elevation::pop(cx))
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
        .child(text.flex_1().min_w_0().flex().flex_col())
        .child(pill)
}

/// The × pill, with the seconds left when the toast times out.
pub(crate) fn dismiss_pill(
    id: &'static str,
    left: Option<u32>,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let t = tokens(cx);
    tracked(
        id,
        div()
            .id(id)
            .occlude()
            .relative()
            .flex_none()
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
            .on_click(on_click)
            .child(icon(Key::Close, Size::Xs))
            .children(left.map(|left| {
                div()
                    .typed(Type::UiSm)
                    .tabular()
                    .line_height(gpui::relative(1.0))
                    .child(format!("{left}s"))
            })),
    )
}
