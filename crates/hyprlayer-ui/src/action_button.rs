//! Data-driven buttons (`Btn<A>`) so a view's `dump()` lists the exact buttons a render draws.

use gpui::{
    AnyElement, App, Context, FontWeight, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::icon::{Key, Size, icon, spinner};
use crate::scale::zpx;
use crate::slanted::{ButtonFrame, faded_ink};
use crate::theme::tokens;
use crate::track::{tracked, tracked_with};
use crate::type_scale::{Type, Typed as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Ghost,
    Primary,
    Accent,
    /// `IconButton`, 20px, the label its title.
    Icon(Key),
}

#[derive(Clone, Debug)]
pub struct Btn<A> {
    pub id: String,
    pub label: String,
    pub look: Look,
    pub icon: Option<Key>,
    /// After the label at `xs`, as Open PR's external mark; before it at `sm` otherwise.
    pub trailing: bool,
    pub enabled: bool,
    pub busy: bool,
    pub act: A,
}

impl<A> Btn<A> {
    pub fn new(id: impl Into<String>, label: impl Into<String>, act: A) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            look: Look::Ghost,
            icon: None,
            trailing: false,
            enabled: true,
            busy: false,
            act,
        }
    }

    pub fn primary(self) -> Self {
        Self {
            look: Look::Primary,
            ..self
        }
    }

    pub fn accent(self) -> Self {
        Self {
            look: Look::Accent,
            ..self
        }
    }

    pub fn icon(self, key: Key) -> Self {
        Self {
            icon: Some(key),
            ..self
        }
    }

    pub fn trailing(self, key: Key) -> Self {
        Self {
            icon: Some(key),
            trailing: true,
            ..self
        }
    }

    pub fn only_icon(self, key: Key) -> Self {
        Self {
            look: Look::Icon(key),
            ..self
        }
    }

    pub fn enabled(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }

    pub fn busy(self, busy: bool) -> Self {
        Self { busy, ..self }
    }

    /// Clickable: `disabled || busy` stops it, as the webview's button does.
    pub fn live(&self) -> bool {
        self.enabled && !self.busy
    }
}

fn frame(btn_id: &str, look: Look, live: bool, cx: &App) -> ButtonFrame {
    let t = tokens(cx);
    let id = SharedString::from(btn_id.to_string());
    if look == Look::Primary {
        return ButtonFrame::slanted(id, 24.0, !live, cx)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::SEMIBOLD);
    }
    match look {
        Look::Ghost => ButtonFrame::square_tab(id, !live, t.edge.opacity(0.6))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink),
        Look::Accent => ButtonFrame::square_accent(id, !live, cx)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .border_1()
            .typed(Type::Ui)
            .font_weight(FontWeight::SEMIBOLD),
        Look::Icon(_) => ButtonFrame::square(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .size(zpx(20.0))
            .text_color(t.ink_dim)
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
            .focus_visible(move |s| s.bg(t.panel_2).text_color(t.ink)),
        Look::Primary => unreachable!(),
    }
}

/// `Spinner size="xs"`, tracked as `<button id>:spinner`.
fn tracked_spinner(btn_id: &str, look: Look, size: Size, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let color = match look {
        Look::Primary | Look::Accent => faded_ink(&t),
        _ => t.ink_dim,
    };
    tracked_with(
        || format!("{btn_id}:spinner"),
        div().relative().flex().child(spinner(size, color)),
    )
    .into_any_element()
}

/// `on` runs the button's act; a disabled or busy one draws at half strength and does nothing.
pub fn render<V: 'static, A: Clone + 'static>(
    b: &Btn<A>,
    on: fn(&mut V, &A, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> ButtonFrame {
    let live = b.live();
    let el = match b.look {
        Look::Icon(key) => frame(&b.id, b.look, live, cx).child(icon(key, Size::Xs)),
        _ => {
            let replaces_lead = b.busy && !b.trailing && b.icon.is_some();
            let mark = (!replaces_lead)
                .then_some(b.icon)
                .flatten()
                .map(|key| icon(key, if b.trailing { Size::Xs } else { Size::Sm }));
            let spin_size = if replaces_lead { Size::Sm } else { Size::Xs };
            let busy = b
                .busy
                .then(|| tracked_spinner(&b.id, b.look, spin_size, cx));
            let el = frame(&b.id, b.look, live, cx).children(busy);
            match b.trailing {
                false => el.children(mark).child(b.label.clone()),
                true => el.child(b.label.clone()).children(mark),
            }
        }
    };
    let el = match (live, matches!(b.look, Look::Icon(_))) {
        (true, false) => {
            let act = b.act.clone();
            el.on_click(cx.listener(move |this, _, window, cx| on(this, &act, window, cx)))
        }
        (true, true) => {
            let act = b.act.clone();
            el.cursor_pointer()
                .tab_index(0)
                // A press keeps focus where it was, as WebKit's buttons do; Tab reaches them.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(move |this, _, window, cx| on(this, &act, window, cx)))
        }
        (false, false) => el,
        (false, true) => el.opacity(0.5),
    };
    tracked(b.id.clone(), el)
}
