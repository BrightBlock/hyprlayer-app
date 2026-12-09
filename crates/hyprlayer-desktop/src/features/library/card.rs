//! `FrontmatterCard`: a doc's type, status, scope and warnings, its fields, tags and related links.

use gpui::{div, AnyElement, App, IntoElement, ParentElement as _, Styled as _};
use hyprlayer_core::index::DocMeta;
use hyprlayer_ui::badge::{badge, Tone};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::list::status_pill;
use crate::features::settings::ui::card;

/// The `<dl>`'s label and value pairs, in Tauri's order.
pub(super) fn rows(meta: &DocMeta) -> Vec<(String, String)> {
    let fm = &meta.fm;
    let named = [
        ("Date", fm.date.clone()),
        ("Ticket", fm.ticket.clone()),
        (
            "Project",
            fm.project.clone().or_else(|| meta.project.clone()),
        ),
        ("Author", fm.author.clone()),
    ];
    named
        .into_iter()
        .filter_map(|(label, value)| {
            value
                .filter(|v| !v.is_empty())
                .map(|v| (label.to_string(), v))
        })
        .chain(fm.extra.iter().map(|(k, v)| (k.clone(), v.clone())))
        .collect()
}

pub(super) fn dump(meta: &DocMeta) -> Value {
    json!({
        "type": meta.fm.doc_type,
        "status": meta.fm.status,
        "scope": meta.scope,
        "warnings": meta.fm_warnings.len(),
        "rows": rows(meta).into_iter().map(|(l, v)| json!([l, v])).collect::<Vec<_>>(),
        "tags": meta.fm.tags,
        "related": meta.fm.related,
    })
}

pub(super) fn frontmatter_card(meta: &DocMeta, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let fm = &meta.fm;
    let warnings = meta.fm_warnings.len();
    let chips = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(zpx(8.0))
        .children(
            fm.doc_type
                .clone()
                .filter(|s| !s.is_empty())
                .map(|ty| badge(ty, Tone::Accent, cx)),
        )
        .children(
            fm.status
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| status_pill(s, cx)),
        )
        .child(badge(meta.scope.clone(), Tone::Dim, cx))
        .children((warnings > 0).then(|| {
            div()
                .flex()
                .items_center()
                .gap(zpx(4.0))
                .typed(Type::Ui)
                .text_color(t.warn_ink)
                .child(div().text_color(t.warn).child(icon(Key::Warning, Size::Xs)))
                .child(format!(
                    "{warnings} frontmatter warning{}",
                    if warnings == 1 { "" } else { "s" }
                ))
        }));
    let rows = rows(meta);
    // `grid-cols-[auto_minmax(0,1fr)]`: each label cell also holds every label at zero height, so all are as
    // wide as the widest, and a wrapped value moves the rows below it with their labels.
    let fields = (!rows.is_empty()).then(|| {
        let labels: Vec<String> = rows.iter().map(|(label, _)| label.clone()).collect();
        let cell = |label: String| {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .text_color(t.ink_dim)
                .child(label)
                .children(
                    labels
                        .iter()
                        .map(|l| div().h_0().overflow_hidden().child(l.clone())),
                )
        };
        div()
            .mt(zpx(12.0))
            .flex()
            .flex_col()
            .gap(zpx(8.0))
            .typed(Type::Ui)
            .children(rows.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .gap(zpx(16.0))
                    .child(cell(label))
                    .child(div().flex_1().min_w_0().text_color(t.ink).child(value))
            }))
    });
    let tags = (!fm.tags.is_empty()).then(|| {
        div()
            .mt(zpx(8.0))
            .flex()
            .flex_wrap()
            .gap(zpx(4.0))
            .children(fm.tags.iter().map(|tag| {
                div()
                    .rounded(zpx(4.0))
                    .bg(t.panel_2)
                    .px(zpx(6.0))
                    .py(zpx(2.0))
                    .typed(Type::UiSm)
                    .text_color(t.ink_dim)
                    .child(format!("#{tag}"))
            }))
    });
    let related = (!fm.related.is_empty()).then(|| {
        div()
            .mt(zpx(8.0))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(format!("Related: {}", fm.related.join(", ")))
    });
    tracked(
        "doc-tab-card",
        card(cx)
            .relative()
            .child(chips)
            .children(fields)
            .children(tags)
            .children(related),
    )
    .into_any_element()
}
