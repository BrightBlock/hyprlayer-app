//! Text, meta, bordered, and numeric fields over `Input` / `Textarea`.

use gpui::{
    div, App, AppContext as _, Context, Div, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::input::{
    Input as BaseInput, InputState as BaseInputState, Textarea as BaseTextarea,
    TextareaState as BaseTextareaState,
};
use serde_json::{json, Value};

use crate::icon::{icon, Key, Size};
use crate::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use crate::scale::zpx;
use crate::theme::tokens;
use crate::track::tracked;
use crate::type_scale::{Type, Typed as _};

/// A field committed on Enter, blur or an arrow step when its text differs from the saved value.
pub struct Committed(pub String);

pub struct Field {
    pub input: Entity<InputState>,
    saved: String,
    _events: Subscription,
}

impl EventEmitter<Committed> for Field {}

impl Field {
    pub fn new(
        saved: &str,
        placeholder: &str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder.to_string())
                .masked(masked)
                .default_value(saved.to_string())
        });
        let events = cx.subscribe(&input, |this: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit(cx);
            }
        });
        Self {
            input,
            saved: saved.to_string(),
            _events: events,
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn commit(&self, cx: &mut Context<Self>) {
        if self.dirty(cx) {
            cx.emit(Committed(self.text(cx)));
        }
    }

    /// One arrow press from the draft, else the saved value, committed at once.
    fn step(&mut self, spin: Spin, way: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.input.focus_handle(cx).focus(window, cx);
        let number = |text: &str| text.trim().parse::<f64>().ok().filter(|n| n.is_finite());
        let next = number(&self.text(cx))
            .or_else(|| number(&self.saved))
            .and_then(|from| spin.stepped(from, way));
        if let Some(next) = next {
            self.input
                .update(cx, |i, cx| i.set_value(next.to_string(), window, cx));
            self.commit(cx);
        }
    }

    /// The draft differs from the saved value.
    pub fn dirty(&self, cx: &App) -> bool {
        self.text(cx).trim() != self.saved.trim()
    }

    /// Follows a saved value that changed elsewhere, unless the user has a draft.
    pub fn sync(&mut self, saved: &str, window: &mut Window, cx: &mut Context<Self>) {
        if saved == self.saved {
            return;
        }
        let draft = self.dirty(cx);
        self.saved = saved.to_string();
        if !draft {
            let saved = saved.to_string();
            self.input
                .update(cx, |i, cx| i.set_value(saved, window, cx));
        }
    }

    /// After a failed commit: back to the saved value.
    pub fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.saved.clone();
        self.input
            .update(cx, |i, cx| i.set_value(saved, window, cx));
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({ "saved": self.saved, "text": self.text(cx) })
    }
}

impl Render for Field {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().w_full().child(input(&self.input, window, cx))
    }
}

/// `TextInput`'s box over `Input`: focus is `focus:border-ink-dim/70`, never a ring (ADR-0006).
pub fn input(state: &Entity<InputState>, window: &Window, cx: &App) -> Input {
    let t = tokens(cx);
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    Input::new(state)
        .focus_bordered(false)
        .rounded(zpx(3.0))
        .bg(t.panel_2)
        .border_color(if focused {
            t.ink_dim.opacity(0.7)
        } else {
            t.edge
        })
        .px(zpx(10.0))
        .text_size(Type::Body.size())
}

/// `TextInput className="text-meta"` on its own: py-1.5 and a border around one Meta line.
pub fn meta_input(state: &Entity<InputState>, window: &Window, cx: &App) -> Input {
    let meta = Type::Meta.spec();
    // `Input::h` sizes only a multi-line input; the box's height is `Styled`'s.
    <Input as gpui::Styled>::h(
        input(state, window, cx).typed(Type::Meta),
        zpx(meta.size * meta.line_height + 14.0),
    )
}

/// `TextInput`: `text-body` on `panel-2` inside an `edge` border, 3px round (workshop/library style).
pub fn text_input(state: &Entity<BaseInputState>, cx: &App) -> BaseInput {
    let t = tokens(cx);
    BaseInput::new(state)
        .typed(Type::Body)
        .bg(t.panel_2)
        .border_color(t.edge)
        .rounded(zpx(3.0))
}

/// A `<textarea>` on `panel-2` in `token`.
pub fn text_area(state: &Entity<BaseTextareaState>, token: Type, cx: &App) -> BaseTextarea {
    let t = tokens(cx);
    BaseTextarea::new(state)
        .typed(token)
        .bg(t.panel_2)
        .border_color(t.edge)
}

/// A tracked wrapper so the bridge can focus a `Field` by id.
pub fn field(id: impl Into<SharedString>, field: &Entity<Field>, width: f32) -> Div {
    tracked(id, div().relative().w(zpx(width)).child(field.clone()))
}

/// A number field's bounds and arrow step, in the units its text shows.
#[derive(Clone, Copy)]
pub struct Spin {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    /// Only whole numbers are stored, so a fractional draft steps to its neighbour.
    pub whole: bool,
}

impl Spin {
    pub fn holds(self, n: f64) -> bool {
        (self.min..=self.max).contains(&n)
    }

    /// `from` moved one step `way` (1 or -1) and stopped at the bounds; `None` unless that
    /// moves it that way, as HTML's `stepUp` and `stepDown` do.
    fn stepped(self, from: f64, way: f64) -> Option<f64> {
        let to = match self.whole && from.fract() != 0.0 {
            true if way > 0.0 => from.ceil(),
            true => from.floor(),
            false => from + way * self.step,
        };
        // Rounded to millionths so repeated cents don't drift.
        let next = ((to * 1e6).round() / 1e6).clamp(self.min, self.max);
        ((next - from) * way > 0.0).then_some(next)
    }
}

/// `NumberField`: 96px, or 140 when `wide`. The halves of the spinner glyph and the Up/Down keys
/// step the value.
pub fn number(
    id: impl Into<SharedString>,
    field: &Entity<Field>,
    spin: Spin,
    wide: bool,
    cx: &App,
) -> Div {
    let id = id.into();
    let t = tokens(cx);
    let width = if wide { 140.0 } else { 96.0 };
    let step = |way: f64| {
        let field = field.clone();
        move |window: &mut Window, cx: &mut App| {
            field.update(cx, |f, cx| f.step(spin, way, window, cx))
        }
    };
    let arrow = |name: &str, way: f64| {
        let id = SharedString::from(format!("{id}:{name}"));
        let press = step(way);
        tracked(
            id.clone(),
            div()
                .id(id)
                .relative()
                .flex_1()
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| press(window, cx)),
        )
    };
    let arrows = div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .flex_col()
        .child(arrow("up", 1.0))
        .child(arrow("down", -1.0));
    let (up, down) = (step(1.0), step(-1.0));
    self::field(id.clone(), field, width)
        .capture_action(move |_: &MoveUp, window, cx| {
            cx.stop_propagation();
            up(window, cx)
        })
        .capture_action(move |_: &MoveDown, window, cx| {
            cx.stop_propagation();
            down(window, cx)
        })
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .px(zpx(8.0))
                .flex()
                .items_center()
                .text_color(t.ink_dim)
                .child(icon(Key::Stepper, Size::Xs))
                .child(arrows),
        )
}
