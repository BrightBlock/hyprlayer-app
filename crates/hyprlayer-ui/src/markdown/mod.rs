//! Transcript markdown on gpui-component's TextView, styled as `MarkdownPreview`'s `.md` prose.
//! Every painted view joins one window selection in paint order; a row gpui `list` scrolls out of
//! view stops painting and leaves it (`tests.rs`).

use std::collections::HashMap;

use crate::scale::zpx;
use gpui::{App, AppContext as _, Entity, StyleRefinement, Styled as _};
use gpui_component::text::{TextView, TextViewState, TextViewStyle};

use crate::fonts;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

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

/// `state` as selectable transcript prose whose streamed words fade in. Only web and mail links
/// stay links: `cx.open_url` hands anything else to the OS opener (`ShellExecuteW` on Windows).
pub fn view(state: &Entity<TextViewState>, cx: &App) -> TextView {
    let t = tokens(cx);
    let code_block = StyleRefinement::default()
        .bg(t.panel)
        .border_color(t.edge)
        .rounded(zpx(6.))
        .font_family(fonts::mono().family)
        .text_size(Type::Meta.size());
    let style = TextViewStyle::default()
        .heading_font_size(|level, rem| {
            match level {
                1 => Type::H2,
                2 => Type::H3,
                3 => Type::Title,
                _ => Type::Body,
            }
            .size()
            .to_pixels(rem)
        })
        .code_block(code_block)
        .table_head(StyleRefinement::default().bg(t.panel_2))
        .inline_code(gpui::HighlightStyle {
            background_color: Some(t.panel_2),
            ..Default::default()
        });
    TextView::new(state)
        .style(style)
        .typed(Type::BodyLg)
        .selectable(true)
        .stream_fade(true)
        .inline_code_style(StyleRefinement::default().font_family(fonts::mono().family))
        .blockquote_style(
            StyleRefinement::default()
                .border_color(t.edge)
                .text_color(t.ink_dim),
        )
        .link(|link, _| openable(&link.url).then(|| link.clone()))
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
