//! The review surfaces' buttons as data, so a dump lists exactly what a render draws, and
//! `Button size="sm"` and `IconButton` drawn from them.

use std::time::Duration;

use gpui::{
    div, percentage, Animation, AnimationExt as _, AnyElement, App, Context, Div, FontWeight,
    InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Transformation, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Ghost,
    Primary,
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

fn frame(btn_id: &str, look: Look, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let base = div()
        .id(SharedString::from(btn_id.to_string()))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(zpx(3.0));
    match look {
        Look::Ghost => base
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.ink)
            .hover(move |s| s.bg(t.edge.opacity(0.6))),
        Look::Primary => base
            .h(zpx(24.0))
            .px(zpx(8.0))
            .gap(zpx(6.0))
            .border_1()
            .border_color(t.accent)
            .bg(t.accent)
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.accent_ink)
            .hover(move |s| s.bg(t.accent_hover)),
        Look::Icon(_) => base
            .size(zpx(20.0))
            .text_color(t.ink_dim)
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink)),
    }
}

/// `Spinner size="xs"`, tracked as `<button id>:spinner`.
fn spinner(btn_id: &str, cx: &App) -> AnyElement {
    let id = format!("{btn_id}:spinner");
    tracked(
        id.clone(),
        div()
            .relative()
            .flex()
            .text_color(tokens(cx).ink_dim)
            .child(icon(Key::Loading, Size::Xs).with_animation(
                SharedString::from(id),
                Animation::new(Duration::from_secs(1)).repeat(),
                |icon, delta| icon.transform(Transformation::rotate(percentage(delta))),
            )),
    )
    .into_any_element()
}

/// `on` runs the button's act; a disabled or busy one draws at half strength and does nothing.
pub fn render<V: 'static, A: Clone + 'static>(
    b: &Btn<A>,
    on: fn(&mut V, &A, &mut Window, &mut Context<V>),
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let el = match b.look {
        Look::Icon(key) => frame(&b.id, b.look, cx).child(icon(key, Size::Xs)),
        _ => {
            let mark = b
                .icon
                .map(|key| icon(key, if b.trailing { Size::Xs } else { Size::Sm }));
            let busy = b.busy.then(|| spinner(&b.id, cx));
            let el = frame(&b.id, b.look, cx).children(busy);
            match b.trailing {
                false => el.children(mark).child(b.label.clone()),
                true => el.child(b.label.clone()).children(mark),
            }
        }
    };
    let el = match b.live() {
        true => {
            let act = b.act.clone();
            el.cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| on(this, &act, window, cx)))
        }
        false => el.opacity(0.5),
    };
    tracked(b.id.clone(), el)
}

/// `rounded-card`'s card shadow, `--elevation-card` in each mode.
pub fn card_shadow(cx: &App) -> Vec<gpui::BoxShadow> {
    let alpha = match hyprlayer_ui::theme::mode(cx) {
        hyprlayer_ui::theme::Mode::Dark => 0.45,
        hyprlayer_ui::theme::Mode::Light => 0.05,
    };
    vec![gpui::BoxShadow {
        color: gpui::hsla(0.0, 0.0, 0.0, alpha),
        offset: gpui::point(gpui::px(0.0), gpui::px(1.0)),
        blur_radius: gpui::px(3.0),
        spread_radius: gpui::px(0.0),
        inset: false,
    }]
}
