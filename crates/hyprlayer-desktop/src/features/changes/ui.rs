//! Shared UI helpers and formatters for the changes panel.

use std::ops::Range;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Div, FontWeight, HighlightStyle, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, StyledText, Window, div,
};
use hyprlayer_core::gitops::GitFileEntry;
use hyprlayer_core::pr::{PrLookup, PrLookupFailure};
use hyprlayer_models::FileChangeKind;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::note::error_note;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::Tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};

use super::ship;
use crate::error::UiError;

/// `glyphForStatus`.
pub(super) fn glyph(change: &str, t: &Tokens) -> (&'static str, gpui::Hsla) {
    match change {
        "conflict" => ("!", t.bad),
        change => match FileChangeKind::parse(change) {
            FileChangeKind::Added => ("+", t.ok),
            FileChangeKind::Modified => ("M", t.accent),
            FileChangeKind::Deleted => ("−", t.bad),
            FileChangeKind::Renamed => ("R", t.warn_ink),
            FileChangeKind::Copied => ("C", t.warn_ink),
            FileChangeKind::Typechange => ("T", t.warn_ink),
            FileChangeKind::Other => ("?", t.ink_dim),
        },
    }
}

/// `docKindForPath`: the docs card lists only these.
pub(super) fn doc_kind(path: &str) -> Option<&'static str> {
    let path = path.replace('\\', "/");
    if !path.ends_with(".md") {
        return None;
    }
    if path.contains("/research/") {
        Some("research")
    } else if path.contains("/plans/") || path.contains("/plan/") {
        Some("plan")
    } else if path.contains("/handoffs/") || path.contains("/handoff/") {
        Some("handoff")
    } else {
        None
    }
}

pub(super) use crate::format::{compact_age, relative_time};

/// `FileTypeIcon`: a glyph and tone by extension.
fn file_type(name: &str, t: &Tokens) -> (Key, Hsla) {
    let ext = name
        .rfind('.')
        .filter(|&dot| dot > 0)
        .map(|dot| name[dot + 1..].to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "ts" | "js" | "mjs" | "cjs" | "rs" | "py" | "go" | "rb" | "java" | "c" | "h" | "cpp"
        | "cc" | "cxx" | "hpp" | "cs" | "php" | "swift" | "kt" | "kts" | "sh" | "bash" | "zsh"
        | "sql" | "lua" => (Key::Code, t.brand),
        "tsx" | "jsx" | "html" | "htm" | "vue" | "svelte" | "xml" => (Key::Code, t.accent),
        "css" | "scss" | "sass" | "less" => (Key::Hash, t.brand_soft),
        "json" | "yaml" | "yml" | "toml" | "ini" | "env" | "lock" | "csv" => {
            (Key::Braces, t.warn_ink)
        }
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" | "avif" | "svg" => {
            (Key::Image, t.ok)
        }
        _ => (Key::File, t.ink_dim),
    }
}

pub(super) fn file_icon(name: &str, t: &Tokens) -> Div {
    let (key, tone) = file_type(name, t);
    div()
        .flex_none()
        .text_color(tone)
        .child(icon(key, IconSize::Xs))
}

pub(super) fn spinner(size: IconSize, t: &Tokens) -> Div {
    div()
        .flex_none()
        .child(hyprlayer_ui::icon::spinner(size, t.ink_dim))
}

/// A pane's first read: `flex justify-center p-6`.
pub(super) fn loading(t: &Tokens) -> AnyElement {
    div()
        .flex()
        .justify_center()
        .p(zpx(24.0))
        .child(spinner(IconSize::Md, t))
        .into_any_element()
}

pub(super) fn note_for(e: &UiError, cx: &App) -> Div {
    error_note(e.message.clone(), e.remedy.clone(), cx)
}

/// `TailFirst`: truncates from the start, keeping a branch name's end.
pub(super) fn tail_first(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_start()
        .child(text.into())
}

pub(super) fn short_branch(r: &str) -> &str {
    r.trim_prefix("origin/")
}

pub(super) fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

pub(super) fn fast_forward_label(upstream: &str, behind: u32) -> String {
    format!(
        "Pull {upstream}, fast-forwarding {behind} commit{} in",
        plural(behind as usize)
    )
}

pub(super) use hyprlayer_ui::track::tip;

/// `QuotaLow`.
pub(super) fn quota_low(text: String, t: &Tokens) -> AnyElement {
    div()
        .id("changes-quota-low")
        .flex_none()
        .text_color(t.warn_ink)
        .tooltip(tip(text))
        .child(icon(Key::QuotaLow, IconSize::Sm))
        .into_any_element()
}

pub(super) fn entry_key(e: &GitFileEntry) -> String {
    match &e.old_path {
        Some(old) => format!("{}:{}<-{old}", e.change, e.path),
        None => format!("{}:{}", e.change, e.path),
    }
}

/// `treeIndent(depth, base)`.
pub(super) fn indent(depth: usize, base: f32) -> gpui::Rems {
    zpx(base + depth as f32 * 14.)
}

pub(super) fn spanned(before: &str, part: &str, after: &str) -> (String, Range<usize>) {
    let at = before.len();
    (format!("{before}{part}{after}"), at..at + part.len())
}

/// A `<span className="font-mono">` inside running text.
pub(super) fn mono(before: &str, part: &str, after: &str) -> StyledText {
    let (text, at) = spanned(before, part, after);
    // An override reaches only a run inside its range, so the span gets runs of its own.
    StyledText::new(text)
        .with_highlights([(at.clone(), HighlightStyle::default())])
        .with_font_family_overrides([(at, fonts::mono().family.into())])
}

/// `GitPanel`'s Commit and Ship buttons.
pub(super) fn git_button(
    id: &'static str,
    key: Key,
    label: impl Into<SharedString>,
    primary: bool,
    disabled: bool,
    t: &Tokens,
    cx: &gpui::App,
) -> hyprlayer_ui::button::ButtonFrame {
    if primary {
        return hyprlayer_ui::button::ButtonFrame::slanted(id, 36.0, disabled, cx)
            .relative()
            .flex_1()
            .h(zpx(36.0))
            .px(zpx(12.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(zpx(8.0))
            .typed(Type::Body)
            .font_weight(FontWeight::SEMIBOLD)
            .child(icon(key, IconSize::Md))
            .child(label.into());
    }
    let (bg, ink, hover) = (t.panel_2, t.ink, t.edge.opacity(0.5));
    hyprlayer_ui::button::ButtonFrame::square(id)
        .relative()
        .flex_1()
        .h(zpx(36.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(zpx(8.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(t.edge)
        .bg(bg)
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .when(!disabled, |b| {
            b.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .when(disabled, |b| b.opacity(0.6))
        .child(icon(key, IconSize::Md))
        .child(label.into())
}

/// `AheadBehind`.
pub(super) fn ahead_behind(ahead: u32, behind: u32, against: &str, t: &Tokens) -> Div {
    let count = |id: &'static str, n: u32, sign: &str, on: Hsla, title: String| {
        div()
            .id(id)
            .text_color(if n > 0 { on } else { t.ink_dim.opacity(0.6) })
            .tooltip(tip(title))
            .child(format!("{sign}{n}"))
    };
    tracked(
        "changes-ahead-behind",
        div()
            .relative()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .typed(Type::Meta)
            .tabular()
            .child(count(
                "changes-ahead",
                ahead,
                "↑",
                t.accent,
                format!("{ahead} commit(s) ahead of {against}"),
            ))
            .child(count(
                "changes-behind",
                behind,
                "↓",
                t.warn_ink,
                format!("{behind} commit(s) behind {against}"),
            )),
    )
}

pub(super) fn busy_glyph(busy: bool, key: Key, size: IconSize, t: &Tokens) -> AnyElement {
    match busy {
        true => spinner(size, t).into_any_element(),
        false => icon(key, size).into_any_element(),
    }
}

/// `DOC_TONE`.
pub(super) fn doc_tone(kind: &str, t: &Tokens) -> (Hsla, Hsla) {
    let tone = |c: Hsla| (c.opacity(0.1), c);
    match kind {
        "research" => tone(t.stages.research),
        "plan" => tone(t.stages.plan),
        "handoff" => tone(t.stages.handoff),
        _ => (t.panel_2, t.ink_dim),
    }
}

/// `PrUnknown`.
pub(super) fn pr_unknown(lookup: &PrLookup, t: &Tokens) -> AnyElement {
    let text = |s: String| {
        div()
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(s)
            .into_any_element()
    };
    match lookup {
        PrLookup::Failed {
            cause: cause @ PrLookupFailure::RateLimited { .. },
            ..
        } => quota_low(ship::failure_text(cause), t),
        PrLookup::Failed { cause, .. } => {
            text(format!("PR status unknown: {}", ship::failure_text(cause)))
        }
        _ => text("PR status unknown".into()),
    }
}

pub(super) fn pr_pill(id: impl Into<SharedString>) -> Stateful<Div> {
    let id = id.into();
    div()
        .id(id)
        .relative()
        .flex()
        .h(zpx(28.0))
        .flex_none()
        .items_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .border_1()
        .px(zpx(10.0))
        .typed(Type::Body)
        .font_weight(FontWeight::MEDIUM)
}

pub(super) fn pr_face(number: u32, t: &Tokens) -> Stateful<Div> {
    pr_pill("changes-pr")
        .border_color(t.edge)
        .bg(t.edge.opacity(0.4))
        .text_color(t.ink)
        .child(icon(Key::PullRequest, IconSize::Sm))
        .child(format!("PR #{number}"))
        .child(
            div()
                .text_color(t.ink_dim)
                .child(icon(Key::External, IconSize::Xs)),
        )
}

/// A tinted `PillButton`: `border-<tint>/40 bg-<tint>/10 text-<tint> hover:bg-<tint>/20`.
pub(super) fn tinted(
    id: &'static str,
    label: &'static str,
    title: &'static str,
    (tint, ink): (Hsla, Hsla),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    tracked(
        id,
        pr_pill(id)
            .border_color(tint.opacity(0.4))
            .bg(tint.opacity(0.1))
            .text_color(ink)
            .cursor_pointer()
            .hover(move |s| s.bg(tint.opacity(0.2)))
            .tooltip(tip(title))
            .on_click(on_click)
            .child(label),
    )
    .into_any_element()
}

pub(super) fn card(
    title: &'static str,
    tone: Hsla,
    body: impl IntoElement,
    t: &Tokens,
) -> AnyElement {
    div()
        .rounded(zpx(8.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2)
        .p(zpx(12.0))
        .child(
            div()
                .typed(Type::Body)
                .font_weight(FontWeight::MEDIUM)
                .text_color(tone)
                .child(title),
        )
        .child(
            div()
                .mt(zpx(4.0))
                .typed(Type::Ui)
                .line_height(Type::Ui.leading(PROSE))
                .text_color(t.ink_dim)
                .child(body),
        )
        .into_any_element()
}
