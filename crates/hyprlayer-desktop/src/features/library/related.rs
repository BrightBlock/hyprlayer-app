//! `RelatedField` and `RelatedPicker`: the related list resolved to docs, URLs and misses, and a
//! search that links another thought by the first written form that resolves back to it.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseDownEvent, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, anchored, div,
};
use gpui_component::Sizable as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::index::indexer::ThoughtQuery;
use hyprlayer_core::index::{DocMeta, QueryResult};
use hyprlayer_core::runtime::library::{RelatedLink, RelatedTarget};
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::note::dismissible;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value as Json, json};

use super::detail::DocDetail;
use super::draft::{Field, Value};
use super::model::{doc_title, type_icon};
use super::page::query;
use super::{anchor_point, probe};
use crate::error::UiError;
use crate::events::Topic;
use crate::features::search::fuzzy;
use crate::query::{Query, fetch};

const MAX_RESULTS: usize = 20;
const LINK: &str = "fm-related-link";

type Resolve = Entity<Query<(String, Vec<String>), Vec<RelatedLink>>>;

#[derive(Default)]
pub(super) struct Related {
    /// The resolution of exactly these values, so a pick or removal never shows a stale link.
    resolved: Option<(Vec<String>, Resolve)>,
    picker: Option<Picker>,
}

impl Related {
    pub(super) fn clear(&mut self) {
        self.resolved = None;
    }
}

struct Picker {
    input: Entity<InputState>,
    docs: Entity<Query<ThoughtQuery, QueryResult>>,
    active: usize,
    pending: bool,
    error: Option<UiError>,
    _sub: Subscription,
}

fn stem(meta: &DocMeta) -> String {
    let name = meta.rel_path.rsplit('/').next().unwrap_or(&meta.rel_path);
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".MD"))
        .unwrap_or(name)
        .to_string()
}

impl DocDetail {
    fn values(&self, cx: &App) -> Vec<String> {
        self.field(Field::Related, cx).list().to_vec()
    }

    /// The links for the shown values, once their own read has landed.
    fn links<'a>(&'a self, values: &[String], cx: &'a App) -> Option<&'a Vec<RelatedLink>> {
        self.related
            .resolved
            .as_ref()
            .filter(|(v, q)| v == values && q.read(cx).error().is_none())
            .and_then(|(_, q)| q.read(cx).last())
    }

    fn resolve(&mut self, values: &[String], cx: &mut Context<Self>) {
        let fresh = self
            .related
            .resolved
            .as_ref()
            .is_some_and(|(v, _)| v == values);
        if !fresh {
            let read = query(
                (self.id.clone(), values.to_vec()),
                &[Topic::Docs],
                fetch(
                    |c: Arc<RpcClient>, (id, v): (String, Vec<String>)| async move {
                        c.resolve_related_docs(id, v).await
                    },
                ),
                cx,
            );
            self.related.resolved = Some((values.to_vec(), read));
        }
    }

    fn remove_related(&mut self, raw: String, cx: &mut Context<Self>) {
        let rest = self.values(cx).into_iter().filter(|v| *v != raw).collect();
        self.set_field(Field::Related, Value::List(rest), cx);
    }

    pub(super) fn render_related(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let values = self.values(cx);
        self.resolve(&values, cx);
        let links = self.links(&values, cx).cloned().unwrap_or_default();
        let rows: Vec<AnyElement> = values
            .iter()
            .map(|raw| {
                let target = links
                    .iter()
                    .find(|l| &l.raw == raw)
                    .map(|l| l.target.clone());
                self.related_row(raw, target, t, cx)
            })
            .collect();
        let list = if values.is_empty() {
            div()
                .typed(Type::Body)
                .text_color(t.ink_4)
                .child("—")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(zpx(2.0))
                .children(rows)
                .into_any_element()
        };
        let link = div()
            .relative()
            .mt(zpx(6.0))
            .flex()
            .child(probe(&self.anchors, LINK, 0.0))
            .child(tracked(
                LINK,
                div()
                    .id(LINK)
                    .relative()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_picker(window, cx)))
                    .child(icon(Key::LinkDoc, Size::Xs))
                    .child("Link a thought"),
            ));
        div()
            .flex()
            .flex_col()
            .child(list)
            .child(link)
            .into_any_element()
    }

    fn related_row(
        &self,
        raw: &str,
        target: Option<RelatedTarget>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row_id: SharedString = format!("fm-related:{raw}").into();
        let open_id: SharedString = format!("fm-related-open:{raw}").into();
        let group: SharedString = format!("fm-related-group:{raw}").into();
        let remove = {
            let remove_id: SharedString = format!("fm-related-remove:{raw}").into();
            let gone = raw.to_string();
            let unresolved = matches!(target, Some(RelatedTarget::Unresolved { .. }));
            tracked(
                remove_id.clone(),
                div()
                    .id(remove_id)
                    .relative()
                    .flex_none()
                    .rounded(zpx(4.0))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .when(!unresolved, |el| {
                        el.p(zpx(2.0))
                            .opacity(0.0)
                            .group_hover(group.clone(), |s| s.opacity(1.0))
                            .child(icon(Key::Close, Size::Xs))
                    })
                    .when(unresolved, |el| el.typed(Type::Ui).child("Remove"))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.remove_related(gone.clone(), cx)),
                    ),
            )
        };
        let base = div()
            .id(row_id.clone())
            .group(group)
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .px(zpx(4.0))
            .py(zpx(2.0))
            .rounded(zpx(4.0))
            .typed(Type::Body);
        let row = match target {
            Some(RelatedTarget::Doc {
                id,
                title,
                doc_type,
                ..
            }) => base.hover(move |s| s.bg(t.panel_2)).child(tracked(
                open_id.clone(),
                div()
                    .id(open_id)
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .text_color(t.ink)
                    .cursor_pointer()
                    // Outside this doc's update: the page reads it to decide whether to ask first.
                    .on_click({
                        let page = self.page.clone();
                        move |_, window, cx| {
                            let _ = page.update(cx, |p, cx| p.select(Some(id.clone()), window, cx));
                        }
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(icon(type_icon(doc_type.as_deref()), Size::Sm)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .children(doc_type.map(|d| {
                        div()
                            .flex_none()
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(d)
                    })),
            )),
            Some(RelatedTarget::External { url }) => {
                let open = url.clone();
                base.hover(move |s| s.bg(t.panel_2)).child(tracked(
                    open_id.clone(),
                    div()
                        .id(open_id)
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .text_color(t.info)
                        .underline()
                        .cursor_pointer()
                        .on_click(move |_, _, cx| crate::effects::open_link(open.clone(), cx))
                        .child(
                            div()
                                .flex_none()
                                .text_color(t.ink_dim)
                                .child(icon(Key::External, Size::Sm)),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(url)),
                ))
            }
            Some(RelatedTarget::Unresolved { .. }) => base
                .child(div().flex_none().size(zpx(6.0)).rounded_full().bg(t.warn))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink_4)
                        .child(raw.to_string()),
                ),
            None => base.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(t.ink_dim)
                    .child(raw.to_string()),
            ),
        };
        tracked(row_id, row.child(remove)).into_any_element()
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.related.picker.take().is_some() {
            cx.notify();
            return;
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search titles and paths…"));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => {
                    if let Some(p) = this.related.picker.as_mut() {
                        p.active = 0;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.pick_active(window, cx),
                _ => {}
            },
        );
        let docs = query(
            ThoughtQuery::default(),
            &[Topic::DocLists],
            fetch(|c: Arc<RpcClient>, q: ThoughtQuery| async move { c.query_docs(q).await }),
            cx,
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.related.picker = Some(Picker {
            input,
            docs,
            active: 0,
            pending: false,
            error: None,
            _sub: sub,
        });
        cx.notify();
    }

    /// Fuzzy over title and path, without this doc or what it already links.
    fn results(&self, cx: &App) -> Vec<DocMeta> {
        let Some(picker) = &self.related.picker else {
            return Vec::new();
        };
        let values = self.values(cx);
        let linked: Vec<&str> = self
            .links(&values, cx)
            .into_iter()
            .flatten()
            .filter_map(|l| match &l.target {
                RelatedTarget::Doc { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let q = picker.input.read(cx).value().to_string();
        let mut scored: Vec<(f64, &DocMeta)> = picker
            .docs
            .read(cx)
            .last()
            .map(|r| r.items.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|m| m.id != self.id && !linked.contains(&m.id.as_str()))
            .filter_map(|m| fuzzy(&q, &format!("{} {}", doc_title(m), m.rel_path)).map(|s| (s, m)))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored
            .into_iter()
            .take(MAX_RESULTS)
            .map(|(_, m)| m.clone())
            .collect()
    }

    fn pick_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.related.picker.as_ref().map_or(0, |p| p.active);
        let results = self.results(cx);
        if let Some(meta) = results
            .get(active.min(results.len().saturating_sub(1)))
            .cloned()
        {
            self.pick(meta, window, cx);
        }
    }

    /// `resolveWrittenValue`: the first of stem, path and id that resolves back to the pick.
    fn pick(&mut self, meta: DocMeta, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.related.picker.as_mut().filter(|p| !p.pending) else {
            return;
        };
        picker.pending = true;
        picker.error = None;
        let (id, want) = (self.id.clone(), meta.id.clone());
        let candidates = vec![stem(&meta), meta.rel_path.clone(), meta.id.clone()];
        self.services.call_in(
            move |c| async move { c.resolve_related_docs(id, candidates).await },
            move |this, result, _, cx| {
                match result {
                    Ok(links) => {
                        let written = links.into_iter().find_map(|l| match l.target {
                            RelatedTarget::Doc { id, .. } if id == want => Some(l.raw),
                            _ => None,
                        });
                        match written {
                            Some(raw) => {
                                let values = this.values(cx);
                                if !values.contains(&raw) {
                                    let next = values.into_iter().chain([raw]).collect();
                                    this.set_field(Field::Related, Value::List(next), cx);
                                }
                                this.related.picker = None;
                            }
                            None => {
                                if let Some(p) = this.related.picker.as_mut() {
                                    p.pending = false;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if let Some(p) = this.related.picker.as_mut() {
                            p.pending = false;
                            p.error = Some(e);
                        }
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn picker_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.results(cx).len();
        match e.keystroke.key.as_str() {
            "escape" => {
                self.related.picker = None;
                cx.stop_propagation();
            }
            "down" | "up" if count > 0 => {
                if let Some(p) = self.related.picker.as_mut() {
                    p.active = match e.keystroke.key.as_str() {
                        "down" => (p.active + 1) % count,
                        _ => (p.active + count - 1) % count,
                    };
                }
                cx.stop_propagation();
            }
            "enter" => self.pick_active(window, cx),
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn render_picker(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let picker = self.related.picker.as_ref()?;
        let at = anchor_point(&self.anchors, LINK, false)?;
        let t = tokens(cx);
        let (input, active, pending, error) = (
            picker.input.clone(),
            picker.active,
            picker.pending,
            picker.error.clone(),
        );
        let results = self.results(cx);
        let rows: Vec<AnyElement> = if results.is_empty() {
            vec![
                div()
                    .px(zpx(12.0))
                    .py(zpx(8.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("No matches")
                    .into_any_element(),
            ]
        } else {
            results
                .into_iter()
                .enumerate()
                .map(|(i, meta)| {
                    let row_id: SharedString = format!("fm-related-pick:{}", meta.id).into();
                    let on = i == active;
                    let title = doc_title(&meta);
                    let rel = meta.rel_path.clone();
                    tracked(
                        row_id.clone(),
                        div()
                            .id(row_id)
                            .relative()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .px(zpx(12.0))
                            .py(zpx(6.0))
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .when(on, |el| el.bg(t.edge.opacity(0.6)))
                            .when(!on, |el| el.hover(move |s| s.bg(t.edge.opacity(0.5))))
                            .when(pending, |el| el.opacity(0.6))
                            .cursor_pointer()
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if let Some(p) =
                                    this.related.picker.as_mut().filter(|p| p.active != i)
                                {
                                    p.active = i;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick(meta.clone(), window, cx)
                            }))
                            .child(div().flex_1().min_w_0().truncate().child(title))
                            .child(
                                div()
                                    .flex_none()
                                    .truncate()
                                    .typed(Type::Ui)
                                    .text_color(t.ink_dim.opacity(0.7))
                                    .child(rel),
                            ),
                    )
                    .into_any_element()
                })
                .collect()
        };
        let anchors = self.anchors.clone();
        let body = tracked(
            "fm-related-picker",
            div()
                .id("fm-related-picker")
                .relative()
                .w(zpx(320.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow(elevation::pop(cx))
                .occlude()
                .on_key_down(cx.listener(Self::picker_key))
                .on_mouse_down_out(cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    let on_link = anchors
                        .borrow()
                        .get(LINK)
                        .is_some_and(|b| b.contains(&e.position));
                    if !on_link {
                        this.related.picker = None;
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .p(zpx(8.0))
                        .border_b_1()
                        .border_color(t.edge)
                        .child(tracked(
                            "fm-related-search",
                            div()
                                .relative()
                                .h(zpx(28.0))
                                .px(zpx(8.0))
                                .flex()
                                .items_center()
                                .rounded(zpx(3.0))
                                .border_1()
                                .border_color(t.edge)
                                .bg(t.surface)
                                .when(pending, |el| el.opacity(0.6))
                                .child(
                                    Input::new(&input)
                                        .appearance(false)
                                        .bordered(false)
                                        .small()
                                        .p_0()
                                        .typed(Type::Ui),
                                ),
                        )),
                )
                .children(error.map(|e| {
                    div().p(zpx(8.0)).child(dismissible(
                        "fm-related-error",
                        e.message,
                        e.remedy,
                        cx.listener(|this, _, _, cx| {
                            if let Some(p) = this.related.picker.as_mut() {
                                p.error = None;
                            }
                            cx.notify();
                        }),
                        cx,
                    ))
                }))
                .child(
                    div()
                        .id("fm-related-results")
                        .max_h(zpx(256.0))
                        .overflow_y_scroll()
                        .py(zpx(4.0))
                        .children(rows),
                ),
        );
        Some(
            hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                anchored()
                    .anchor(gpui::Anchor::TopLeft)
                    .position(at)
                    .snap_to_window_with_margin(gpui::px(8.0))
                    .child(body),
            )
            .into_any_element(),
        )
    }

    pub(super) fn related_dump(&self, cx: &App) -> Json {
        let values = self.values(cx);
        let links = self.links(&values, cx);
        let rows: Vec<Json> = values
            .iter()
            .map(|raw| {
                match links
                    .and_then(|l| l.iter().find(|l| &l.raw == raw))
                    .map(|l| &l.target)
                {
                    Some(RelatedTarget::Doc { id, title, .. }) => {
                        json!({ "raw": raw, "kind": "doc", "id": id, "title": title })
                    }
                    Some(RelatedTarget::External { url }) => {
                        json!({ "raw": raw, "kind": "external", "url": url })
                    }
                    Some(RelatedTarget::Unresolved { ambiguous }) => {
                        json!({ "raw": raw, "kind": "unresolved", "ambiguous": ambiguous })
                    }
                    None => json!({ "raw": raw, "kind": "plain" }),
                }
            })
            .collect();
        json!(rows)
    }

    pub(super) fn picker_dump(&self, cx: &App) -> Json {
        self.related.picker.as_ref().map_or(Json::Null, |p| {
            let results: Vec<Json> = self
                .results(cx)
                .iter()
                .map(|m| json!({ "id": m.id, "title": doc_title(m) }))
                .collect();
            json!({
                "query": p.input.read(cx).value().to_string(),
                "results": results,
                "active": p.active,
                "pending": p.pending,
            })
        })
    }
}
