//! `ScriptEditor`: a numbered shell textarea, at least three rows tall, unwrapped, with
//! `highlightLine`'s colours laid over the text as decorations.

use std::sync::LazyLock;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Div, Entity, FontStyle, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Styled as _, Window,
    div,
};
use gpui_component::input::TextDecoration;
use hyprlayer_ui::input::{Textarea, TextareaState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use regex::Regex;

const MIN_ROWS: usize = 3;
const LINE_PX: f32 = 22.0;
const PAD_Y: f32 = 8.0;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"("[^"]*"|'[^']*'|\$\{?\w+\}?|%\w+%|\s+|[^\s]+)"#).expect("the token pattern")
});

pub fn state<T: 'static>(
    value: &str,
    placeholder: &str,
    t: &Tokens,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<TextareaState> {
    let (value, placeholder) = (value.to_string(), placeholder.to_string());
    let t = *t;
    cx.new(|cx| {
        let mut state = TextareaState::new(window, cx)
            .auto_grow(MIN_ROWS, 10_000)
            .soft_wrap(false)
            .placeholder(placeholder)
            .default_value(value);
        highlight(&mut state, &t, cx);
        state
    })
}

pub fn highlight(state: &mut TextareaState, t: &Tokens, cx: &mut Context<TextareaState>) {
    let text = state.value().to_string();
    state.set_decorations(decorations(&text, t), cx);
}

fn color(c: Hsla) -> HighlightStyle {
    HighlightStyle {
        color: Some(c),
        ..Default::default()
    }
}

/// `highlightLine` per line: a comment is dim italic; otherwise strings, variables, flags and the
/// command each take a tone.
fn decorations(text: &str, t: &Tokens) -> Vec<TextDecoration> {
    let comment = HighlightStyle {
        // A decoration's alpha blends over the text's own ink, so pre-blend `text-ink-dim/60` on the field.
        color: Some(t.surface.blend(t.ink_dim.opacity(0.6))),
        font_style: Some(FontStyle::Italic),
        ..Default::default()
    };
    let mut out = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        if line.trim_start().starts_with('#') {
            out.push(TextDecoration::new(start..end, comment));
        } else {
            let mut saw_command = false;
            for m in TOKEN.find_iter(line) {
                let token = m.as_str();
                let tone = if token.trim().is_empty() {
                    None
                } else if token.starts_with(['"', '\'']) {
                    Some(t.ship)
                } else if token.starts_with(['$', '%']) {
                    Some(t.commit)
                } else if token.starts_with('-') {
                    Some(t.warn_ink)
                } else if !saw_command {
                    saw_command = true;
                    Some(t.brand)
                } else {
                    Some(t.ink)
                };
                if let Some(tone) = tone {
                    out.push(TextDecoration::new(
                        start + m.start()..start + m.end(),
                        color(tone),
                    ));
                }
            }
        }
        start = end + 1;
    }
    out
}

fn rows(state: &Entity<TextareaState>, cx: &App) -> usize {
    MIN_ROWS.max(state.read(cx).value().split('\n').count())
}

/// The gutter and the field, framed as one `rounded-lg` box on the surface.
pub fn editor(id: String, state: &Entity<TextareaState>, read_only: bool, cx: &App) -> Div {
    let t = tokens(cx);
    let rows = rows(state, cx);
    // An empty script numbers no lines, so its placeholder never reads as saved content.
    let numbered = if state.read(cx).value().is_empty() {
        0
    } else {
        rows
    };
    let gutter = div()
        .flex_none()
        .min_w(zpx(36.0))
        .py(zpx(PAD_Y))
        .pl(zpx(8.0))
        .pr(zpx(10.0))
        .border_r_1()
        .border_color(t.edge)
        .bg(gpui::white().opacity(0.015))
        .text_color(t.ink_dim.opacity(0.5))
        .flex()
        .flex_col()
        .items_end()
        .children((1..=numbered).map(|n| div().h(zpx(LINE_PX)).child(n.to_string())));
    let field = Textarea::new(state)
        .appearance(false)
        .placeholder_alpha(0.35)
        .bordered(false)
        .px(zpx(2.0))
        .typed(Type::Meta)
        .line_height(zpx(LINE_PX))
        .text_color(t.ink)
        .h(zpx(rows as f32 * LINE_PX + PAD_Y * 2.0));
    tracked(
        id,
        div()
            .relative()
            .flex()
            .overflow_hidden()
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.surface)
            .typed(Type::Meta)
            .line_height(zpx(LINE_PX))
            .child(gutter)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(field.into_any_element()),
            )
            .when(read_only, |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                )
            }),
    )
}
