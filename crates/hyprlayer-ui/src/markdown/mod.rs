//! Transcript markdown on gpui-base's TextView, styled as `MarkdownPreview`'s `.md` prose.
//! Every painted view joins one window selection in paint order; a row gpui `list` scrolls out of
//! view stops painting and leaves it (`tests.rs`).

use std::collections::HashMap;

use gpui::{
    App, AppContext as _, Entity, FontWeight, Overflow, Rems, StyleRefinement, Styled as _,
};
use gpui_base::{TextView, TextViewMotion, TextViewState, TextViewStyle};
use gpui_component::ActiveTheme as _;

use crate::fonts;
use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

mod fence;
mod tags;

pub use tags::every_word;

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

    pub fn reads(&self, id: &str, cx: &App) -> Option<String> {
        let shown = self.get(id)?.read(cx).rendered_text();
        Some(shown.as_str().trim().to_string())
    }

    /// Drops the states of items that left the transcript.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|id, _| keep(id));
    }
}

/// `state` as `MarkdownPreview` renders it: selectable `text-body-lg` prose, shown whole as it
/// streams. Only web and mail links stay links: `cx.open_url` hands anything else to the OS
/// opener (`ShellExecuteW` on Windows).
pub fn view(state: &Entity<TextViewState>, cx: &App) -> TextView {
    view_typed(state, Type::BodyLg, cx)
}

/// `view` with body text in `base`; inline code a token near `0.85em`, as `.md` sizes it.
pub fn view_typed(state: &Entity<TextViewState>, base: Type, cx: &App) -> TextView {
    let t = tokens(cx);
    TextView::new(state)
        .style(style(cx))
        .typed(base)
        .selectable(true)
        .motion(TextViewMotion::default())
        .markdown_extensions(tags::prose())
        .inline_code_style(
            StyleRefinement::default()
                .font_family(fonts::mono().family)
                .text_size(code_size(base).size())
                .bg(t.panel_2)
                .rounded(zpx(4.))
                .px(zpx(4.))
                .py(zpx(2.)),
        )
        // `pl-6`: the marker hangs in a 24px column, outside the text.
        .list_style(StyleRefinement::default().text_color(t.ink).min_w(zpx(24.)))
        .blockquote_style(
            StyleRefinement::default()
                .border_color(t.edge)
                .text_color(t.ink_dim)
                .pl(zpx(12.)),
        )
        .code_block_actions(|block, _, _| fence::Header::new(block.lang(), block.code()))
        .link(|link, _| openable(&link.url).then(|| link.clone()))
}

/// The `.md` style on the component theme's colours. Built whole rather than over the theme's
/// own, which lights a hovered table row. Fences keep the theme's highlighter, installed with it.
fn style(cx: &App) -> TextViewStyle {
    let (t, theme) = (tokens(cx), cx.theme());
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
    let edge = t.edge;
    TextViewStyle::default()
        .with_foreground(theme.foreground)
        .with_muted_foreground(theme.muted_foreground)
        .with_link(theme.link)
        .with_selection(theme.selection)
        .with_code_background(theme.muted)
        .with_border(t.edge)
        .with_dark(theme.is_dark())
        .with_heading(move |level| heading(level, edge))
        .with_code_block(code_block)
        .with_table(table)
        .with_table_head(
            StyleRefinement::default()
                .bg(t.panel_2)
                .text_color(t.ink)
                .font_weight(FontWeight::MEDIUM),
        )
        .with_table_cell(StyleRefinement::default().px(zpx(8.)).py(zpx(4.)))
        .with_inline_code(gpui::HighlightStyle {
            background_color: Some(t.panel_2),
            ..Default::default()
        })
}

/// `.md h1`-`h4`. The block before a heading already leaves the 12px paragraph gap, so `pt` is the
/// rest of its `mt`; `pb` is the next block's 12px `my-3`, which collapses over the heading's `mb`.
fn heading(level: u8, edge: gpui::Hsla) -> StyleRefinement {
    let (token, top) = match level {
        1 => (Type::H2, 12.),
        2 => (Type::H3, 12.),
        3 => (Type::Title, 4.),
        4 => (Type::Body, 4.),
        _ => return StyleRefinement::default(),
    };
    let el = StyleRefinement::default().typed(token).pt(zpx(top));
    match level {
        1 => el.pb(zpx(4.)).border_b_1().border_color(edge).mb(zpx(12.)),
        4 => el.font_weight(FontWeight::SEMIBOLD).pb(zpx(12.)),
        _ => el.pb(zpx(12.)),
    }
}

/// `first:mt-0`: a text that opens with a heading pulls the view up by that heading's `pt`.
pub fn lead(text: &str) -> Rems {
    let hashes = text.trim_start().bytes().take_while(|b| *b == b'#').count();
    let opens = text.trim_start()[hashes..].starts_with([' ', '\t']);
    zpx(match (hashes, opens) {
        (1 | 2, true) => 12.,
        (3 | 4, true) => 4.,
        _ => 0.,
    })
}

/// `0.85em` of `base`, as the nearest token.
fn code_size(base: Type) -> Type {
    match base {
        Type::BodyLg => Type::Ui,
        Type::Body | Type::Ui => Type::Meta,
        _ => Type::Tag,
    }
}

/// What the drive bridge reads of the prose style: whether streamed words fade in and whether a
/// hovered table row lights up.
pub fn dump(cx: &App) -> serde_json::Value {
    serde_json::json!({
        "streamFade": !TextViewMotion::default().stream_fade().is_zero(),
        "tableRowHover": style(cx).table_row_hover().is_some(),
    })
}

/// `text` as Markdown that renders as itself, so plain text (a prompt, thinking) joins the same
/// window selection as the prose around it: punctuation escaped, line breaks kept except
/// trailing ones, where a hard break would render as a literal `\`.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (i, paragraph) in text
        .trim_end_matches(['\r', '\n'])
        .split("\n\n")
        .enumerate()
    {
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

/// `text` as Markdown that keeps its line breaks, for a report or notice that may hold a screen or
/// a list of lines: each line outside a code fence ends in two spaces, a hard break that Markdown
/// drops at the end of a block.
pub fn keep_breaks(text: &str) -> String {
    text.lines()
        .scan(None::<(char, usize)>, |open, line| {
            let start = line.trim_start();
            let fence = fence_of(start);
            let code = open.is_some() || fence.is_some();
            *open = match (*open, fence) {
                (None, fence) => fence.map(|(mark, run, _)| (mark, run)),
                (Some((mark, run)), Some((m, r, bare))) if bare && m == mark && r >= run => None,
                (open, _) => open,
            };
            Some(if code || start.is_empty() {
                line.to_string()
            } else {
                format!("{}  ", keep_tags(line))
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn keep_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    let mut rest = line;
    while let Some(at) = rest.find(['`', '<', '\\']) {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        let taken = match tail.as_bytes()[0] {
            b'`' => code_span(tail),
            b'\\' => tail.chars().take(2).map(char::len_utf8).sum(),
            _ => {
                out.push('\\');
                1
            }
        };
        out.push_str(&tail[..taken]);
        rest = &tail[taken..];
    }
    out + rest
}

fn code_span(text: &str) -> usize {
    let run_at = |at: usize| text[at..].len() - text[at..].trim_start_matches('`').len();
    let run = run_at(0);
    std::iter::successors(Some(run), |&end| {
        let start = end + text[end..].find('`')?;
        Some(start + run_at(start))
    })
    .skip(1)
    .find(|&end| text[..end].len() - text[..end].trim_end_matches('`').len() == run)
    .unwrap_or(run)
}

/// A line that can fence code: its mark, the mark's run, and whether nothing follows the run.
fn fence_of(line: &str) -> Option<(char, usize, bool)> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let rest = line.trim_start_matches(mark);
    let run = line.len() - rest.len();
    (run >= 3).then(|| (mark, run, rest.trim().is_empty()))
}

fn openable(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}
