//! Transcript markdown on gpui-component's TextView, styled as `MarkdownPreview`'s `.md` prose.
//! Every painted view joins one window selection in paint order; a row gpui `list` scrolls out of
//! view stops painting and leaves it (`tests.rs`).

use std::collections::HashMap;

use gpui::{
    App, AppContext as _, Entity, FontWeight, Overflow, Rems, StyleRefinement, Styled as _,
};
use gpui_component::text::{TextView, TextViewState, TextViewStyle};

use crate::fonts;
use crate::scale::{zpx, BASE_REM};
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

mod fence;
#[cfg(test)]
mod tests;

/// One parsed state per transcript item, kept while its row is unmounted and grown in place as
/// the item streams.
#[derive(Default)]
pub struct Store(HashMap<String, Entity<TextViewState>>);

impl Store {
    /// The state for `id` holding `text`; text that extends the last is appended, not re-parsed.
    pub fn sync(&mut self, id: &str, text: &str, cx: &mut App) -> Entity<TextViewState> {
        if let Some(state) = self.0.get(id) {
            state.update(cx, |state, cx| state.set_text(text, cx));
            return state.clone();
        }
        let state = cx.new(|cx| TextViewState::markdown(text, cx));
        self.0.insert(id.to_owned(), state.clone());
        state
    }

    pub fn get(&self, id: &str) -> Option<&Entity<TextViewState>> {
        self.0.get(id)
    }

    /// Drops the states of items that left the transcript.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|id, _| keep(id));
    }
}

/// `state` as `MarkdownPreview` renders it: selectable `text-body-lg` prose whose streamed words
/// fade in. Only web and mail links stay links: `cx.open_url` hands anything else to the OS opener
/// (`ShellExecuteW` on Windows).
pub fn view(state: &Entity<TextViewState>, cx: &App) -> TextView {
    view_typed(state, Type::BodyLg, cx)
}

/// `view` with body text in `base`; inline code follows it at `0.85em`, as `.md` sizes it.
pub fn view_typed(state: &Entity<TextViewState>, base: Type, cx: &App) -> TextView {
    let t = tokens(cx);
    let code_block = StyleRefinement::default()
        .typed(Type::Meta)
        .bg(t.panel)
        .border_color(t.edge)
        .rounded(zpx(6.))
        .overflow_hidden()
        .px(zpx(12.))
        .pt(zpx(fence::HEIGHT + 8.))
        .pb(zpx(8.));
    let mut table = StyleRefinement::default()
        .typed(Type::Body)
        .bg(gpui::transparent_black())
        .rounded(gpui::px(0.));
    table.overflow.x = Some(Overflow::Scroll);
    let style = TextViewStyle::default()
        // The second argument is the 14px heading base, not the rem size; the compat style takes
        // only pixels, so headings don't follow zoom.
        .heading_font_size(|level, _| {
            match level {
                1 => Type::H2,
                2 => Type::H3,
                3 => Type::Title,
                _ => Type::Body,
            }
            .size()
            .to_pixels(gpui::px(BASE_REM))
        })
        .code_block(code_block)
        .table(table)
        .table_head(
            StyleRefinement::default()
                .bg(t.panel_2)
                .text_color(t.ink)
                .font_weight(FontWeight::MEDIUM),
        )
        .table_cell(StyleRefinement::default().px(zpx(8.)).py(zpx(4.)))
        .inline_code(gpui::HighlightStyle {
            background_color: Some(t.panel_2),
            ..Default::default()
        });
    TextView::new(state)
        .style(style)
        .typed(base)
        .selectable(true)
        .stream_fade(STREAM_FADE)
        .inline_code_style(
            StyleRefinement::default()
                .font_family(fonts::mono().family)
                .text_size(Rems(base.size().0 * 0.85))
                .bg(t.panel_2)
                .rounded(zpx(4.))
                .px(zpx(4.))
                .py(zpx(2.)),
        )
        .list_style(StyleRefinement::default().text_color(t.ink))
        .blockquote_style(
            StyleRefinement::default()
                .border_color(t.edge)
                .text_color(t.ink_dim)
                .pl(zpx(12.)),
        )
        .code_block_actions(|block, _, _| fence::Header::new(block.lang(), block.code()))
        .link(|link, _| openable(&link.url).then(|| link.clone()))
}

const STREAM_FADE: bool = true;

/// What the drive bridge reads of the prose style: whether streamed words fade in and whether a
/// hovered table row lights up (gpui-component's theme always sets one).
pub fn dump() -> serde_json::Value {
    serde_json::json!({ "streamFade": STREAM_FADE, "tableRowHover": true })
}

/// `text` as Markdown that renders as itself, so plain text (a prompt, thinking) joins the same
/// window selection as the prose around it: punctuation escaped, every line break kept.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (i, paragraph) in text.split("\n\n").enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        for (j, line) in paragraph.split('\n').enumerate() {
            if j > 0 {
                out.push_str("\\\n");
            }
            let body = line.trim_start_matches([' ', '\t']);
            // A leading space would make an indented code block.
            for _ in 0..line.len() - body.len() {
                out.push('\u{a0}');
            }
            for c in body.chars() {
                if c.is_ascii_punctuation() {
                    out.push('\\');
                }
                out.push(c);
            }
        }
    }
    out
}

fn openable(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}
