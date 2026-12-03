//! A drop target's highlight, painted only while files from the OS are over it.

use gpui::{
    div, App, ExternalPaths, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
};

use crate::icon::{icon, Key, Size};
use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

/// Fills its `relative` parent; `label` says what the drop does.
pub fn zone(glyph: Key, label: &'static str, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .absolute()
        .inset_0()
        .p(zpx(8.))
        .invisible()
        .drag_over::<ExternalPaths>(|s, _, _, _| s.visible())
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(12.))
                .border_2()
                .border_dashed()
                .border_color(t.accent)
                .bg(t.accent.opacity(0.1))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.))
                        .rounded(zpx(8.))
                        .bg(t.panel)
                        .px(zpx(14.))
                        .py(zpx(8.))
                        .shadow_lg()
                        .typed(Type::Body)
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(icon(glyph, Size::Sm))
                        .child(label),
                ),
        )
}
