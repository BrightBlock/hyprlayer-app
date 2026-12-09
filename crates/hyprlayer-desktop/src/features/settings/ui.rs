//! Settings-specific controls (`nav_group_heading`, `note`, `stepper`), re-exporting shared
//! `hyprlayer-ui` primitives for settings sections.

use gpui::{div, App, Div, ParentElement as _, SharedString, Styled as _};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

pub use crate::error::{dismiss_error, error_note, error_note_with};
pub use hyprlayer_ui::button::{
    click, ghost_button as button, icon_label_button, inline_icon_button as icon_button,
    primary_button as primary, small_button as small, Click,
};
pub use hyprlayer_ui::card::{
    card, card_desc, card_head, card_title, copy, divided, labeled, row, row_with, rows,
};
pub use hyprlayer_ui::field::{field, input, meta_input, number, Committed, Field, Spin};
pub use hyprlayer_ui::segmented::{pick, segmented, segmented_with, Pick};
pub use hyprlayer_ui::select::{select, select_as, Choice, Menus};
pub use hyprlayer_ui::switch::{switch, track};

/// `SettingsNav`'s group heading: the label token in bold ink, uppercased, with the first group's
/// shorter top padding (the rest sit under a divider).
pub fn nav_group_heading(id: impl Into<SharedString>, label: &str, first: bool, cx: &App) -> Div {
    tracked(
        id,
        div()
            .relative()
            .px(zpx(10.0))
            .pt(zpx(if first { 14.0 } else { 16.0 }))
            .pb(zpx(6.0))
            .typed(Type::Label)
            .font_weight(gpui::FontWeight::BOLD)
            .text_color(tokens(cx).ink)
            .child(label.to_uppercase()),
    )
}

pub fn note(text: impl Into<SharedString>, bad: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .typed(Type::Ui)
        .text_color(if bad { t.bad_ink } else { t.ink_dim })
        .child(text.into())
}

/// `− value +  Reset`, ids `id:dec`, `id:inc`, `id:reset`.
pub fn stepper(
    id: &str,
    display: impl Into<SharedString>,
    (can_dec, can_inc, is_default): (bool, bool, bool),
    on: Pick,
    cx: &App,
) -> Div {
    let step = |which: &'static str, key: Key, enabled: bool| {
        let on = on.clone();
        icon_button(
            format!("{id}:{which}"),
            key,
            !enabled,
            click(move |window, cx| on(which, window, cx)),
            cx,
        )
    };
    let reset = on.clone();
    div()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .child(step("dec", Key::Decrease, can_dec))
        .child(
            div()
                .w(zpx(48.0))
                .flex()
                .justify_center()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink)
                .child(display.into()),
        )
        .child(step("inc", Key::Increase, can_inc))
        .child(div().ml(zpx(8.0)).child(small(button(
            format!("{id}:reset"),
            "Reset",
            is_default,
            click(move |window, cx| reset("reset", window, cx)),
            cx,
        ))))
}
