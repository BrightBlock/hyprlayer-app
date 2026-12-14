//! `WorkstreamDocsPanel` in "Attach context from library", from the composer's attach menu: the
//! project's docs by text and type. Attach puts a doc on the composer as a file chip; a row opens
//! the doc in the Library.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window, div, relative,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::vocab::DocType;
use hyprlayer_core::index::indexer::{SortKey, ThoughtQuery};
use hyprlayer_core::index::{DocMeta, QueryResult};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::button::{Look, Scale, web_button};
use hyprlayer_ui::dialog::{Size, sized, title};
use hyprlayer_ui::field::input;
use hyprlayer_ui::icon::{Size as IconSize, spinner};
use hyprlayer_ui::note::error_note;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::pick;
use hyprlayer_ui::select::{Choice, Menus, select};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::events::Topic;
use crate::features::library::model::doc_title;
use crate::features::session::composer::Composer;
use crate::navigation::ShellServices;
use crate::query::{Query, fetch};
use crate::tabs::kinds::TabPlace;

/// `MIN_DOC_TEXT_QUERY`.
const MIN_TEXT: usize = 3;

/// `chipLabel`: the file's stem without its date prefix.
pub fn chip_label(path: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = base
        .len()
        .checked_sub(3)
        .filter(|&at| {
            base.get(at..)
                .is_some_and(|ext| ext.eq_ignore_ascii_case(".md"))
        })
        .map_or(base, |at| &base[..at]);
    let dated = stem.len() >= 10
        && stem.char_indices().take(10).all(|(i, c)| {
            if i == 4 || i == 7 {
                c == '-'
            } else {
                c.is_ascii_digit()
            }
        });
    let rest = match dated {
        true => stem[10..].strip_prefix('-').unwrap_or(&stem[10..]),
        false => stem,
    };
    if rest.is_empty() { stem } else { rest }.to_string()
}

/// The query's inputs; `useDocs` keys on them.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    text: Option<String>,
    doc_type: String,
}

impl Key {
    fn query(&self, project: Option<&str>) -> ThoughtQuery {
        ThoughtQuery {
            text: self.text.clone(),
            types: (!self.doc_type.is_empty())
                .then(|| self.doc_type.clone())
                .into_iter()
                .collect(),
            projects: project.map(str::to_string).into_iter().collect(),
            sort: match self.text {
                Some(_) => SortKey::Relevance,
                None => SortKey::Date,
            },
            limit: Some(50),
            offset: Some(0),
            ..ThoughtQuery::default()
        }
    }
}

type Docs = Entity<Query<ThoughtQuery, QueryResult>>;

pub struct DocsPanel {
    composer: WeakEntity<Composer>,
    /// The project's `thoughtsProject`.
    project: Option<String>,
    /// Its repo path, the Library's `from`.
    project_path: String,
    target: Option<String>,
    search: Entity<InputState>,
    doc_type: String,
    menus: Entity<Menus>,
    docs: Option<(Key, Docs)>,
    /// The last list read, shown while a new key loads (`keepPreviousData`).
    shown: Option<QueryResult>,
    _subscriptions: Vec<Subscription>,
}

impl DocsPanel {
    fn new(
        composer: &Entity<Composer>,
        project: Option<String>,
        project_path: String,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search project docs…"));
        let subscriptions = vec![
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.sync(cx);
                }
            }),
            cx.observe(composer, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            composer: composer.downgrade(),
            project,
            project_path,
            target,
            search,
            doc_type: String::new(),
            menus: cx.new(|_| Menus::default()),
            docs: None,
            shown: None,
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this
    }

    fn key(&self, cx: &App) -> Key {
        let text = self.search.read(cx).value().trim().to_string();
        Key {
            text: (text.chars().count() >= MIN_TEXT).then_some(text),
            doc_type: self.doc_type.clone(),
        }
    }

    /// A new key reads anew; a folder project's panel reads nothing (`enabled`).
    fn sync(&mut self, cx: &mut Context<Self>) {
        let key = self.key(cx);
        if self.project.is_none() || self.docs.as_ref().is_some_and(|(k, _)| *k == key) {
            return cx.notify();
        }
        let services = cx.global::<ShellServices>().clone();
        let query = key.query(self.project.as_deref());
        let docs = cx.new(|cx| {
            let read =
                fetch(|c: Arc<RpcClient>, q: ThoughtQuery| async move { c.query_docs(q).await });
            Query::new(
                query,
                &[Topic::DocLists],
                read,
                services.connection,
                services.io,
                cx,
            )
        });
        cx.observe(&docs, |this, docs, cx| {
            if let Some(result) = docs.read(cx).last() {
                this.shown = Some(result.clone());
            }
            cx.notify();
        })
        .detach();
        self.docs = Some((key, docs));
        cx.notify();
    }

    fn attached(&self, cx: &App) -> Vec<String> {
        self.composer
            .upgrade()
            .map(|c| c.read(cx).attached().map(str::to_string).collect())
            .unwrap_or_default()
    }

    fn toggle(&self, path: &str, cx: &mut App) {
        let (path, name) = (path.to_string(), chip_label(path));
        let _ = self
            .composer
            .update(cx, |c, cx| c.toggle_doc(&path, name, cx));
    }

    /// `openDoc`: the Library with the doc open and this project to go back to.
    fn open_doc(&self, id: String, window: &mut Window, cx: &mut App) {
        window.close_dialog(cx);
        let from = Some(self.project_path.clone());
        if let Some(nav) = cx.global::<ShellServices>().nav.upgrade() {
            nav.update(cx, |n, cx| n.show_doc(id, from, window, cx));
        }
    }

    fn loading(&self, cx: &App) -> bool {
        self.shown.is_none()
            && self
                .docs
                .as_ref()
                .is_some_and(|(_, d)| d.read(cx).error().is_none())
    }

    pub fn dump(&self, cx: &App) -> Value {
        let attached = self.attached(cx);
        json!({
            "query": self.search.read(cx).value().to_string(),
            "type": self.doc_type,
            "target": self.target,
            "loading": self.loading(cx),
            "rows": self.shown.as_ref().map(|r| r.items.iter().map(|d| json!({
                "id": d.id,
                "title": doc_title(d),
                "relPath": d.rel_path,
                "attached": attached.contains(&d.id),
            })).collect::<Vec<_>>()),
        })
    }

    fn row(&self, doc: &DocMeta, attached: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let id = doc.id.clone();
        let open_id: SharedString = format!("ws-docs-row:{id}").into();
        let attach_id: SharedString = format!("ws-docs-attach:{id}").into();
        let open = {
            let id = id.clone();
            cx.listener(move |this, _, window, cx| this.open_doc(id.clone(), window, cx))
        };
        let toggle = cx.listener(move |this, _, _, cx| this.toggle(&id, cx));
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(12.0))
            .px(zpx(16.0))
            .py(zpx(12.0))
            .hover(move |s| s.bg(t.edge.opacity(0.5)))
            .child(tracked(
                open_id.clone(),
                div()
                    .id(open_id)
                    .relative()
                    .min_w_0()
                    .flex_1()
                    .cursor_pointer()
                    .on_click(open)
                    .child(
                        div()
                            .truncate()
                            .typed(Type::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(doc_title(doc)),
                    )
                    .child(
                        div()
                            .mt(zpx(2.0))
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(doc.rel_path.clone()),
                    ),
            ))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .children(
                        doc.fm
                            .doc_type
                            .clone()
                            .filter(|s| !s.is_empty())
                            .map(|ty| badge(ty, Tone::Accent, cx)),
                    )
                    .children(
                        doc.fm
                            .status
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(|s| crate::features::library::status_pill(s, cx)),
                    )
                    .child(tracked(
                        attach_id.clone(),
                        web_button(
                            attach_id,
                            if attached { "Detach" } else { "Attach" },
                            Look::Ghost,
                            Scale::Md,
                            cx,
                        )
                        .px(zpx(8.0))
                        .py(zpx(4.0))
                        .typed(Type::Ui)
                        // `text-ui` swaps the size only; Button's `font-medium` stays.
                        .font_weight(FontWeight::MEDIUM)
                        .on_click(toggle),
                    )),
            )
            .into_any_element()
    }
}

impl Render for DocsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let types = std::iter::once(Choice::new("", "All types"))
            .chain(
                DocType::ALL
                    .iter()
                    .map(|d| Choice::new(d.as_str(), d.as_str())),
            )
            .collect();
        let filter = select(
            "ws-docs-type",
            &self.doc_type,
            types,
            false,
            &self.menus,
            pick(move |v, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.doc_type = v.to_string();
                    this.sync(cx);
                });
            }),
            cx,
        )
        // `w-36` without `shrink-0`: it gives the input width down to its own content.
        .w(zpx(144.0))
        .flex_shrink(1.);
        let target = self.target.clone().map(|title| {
            tracked(
                "ws-docs-target",
                div()
                    .relative()
                    .flex()
                    .flex_wrap()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child("Attachments become context for\u{a0}")
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink)
                            .child(title),
                    )
                    .child("."),
            )
        });
        let error = self
            .docs
            .as_ref()
            .and_then(|(_, d)| d.read(cx).error().cloned())
            .map(|e| error_note(e.message, e.remedy, cx));
        let attached = self.attached(cx);
        let list = self.shown.clone().map(|result| {
            match result.items.is_empty() {
                true => tracked(
                    "ws-docs-empty",
                    div()
                        .relative()
                        .rounded(zpx(8.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .p(zpx(16.0))
                        .typed(Type::Body)
                        .text_color(t.ink_dim)
                        .child(
                            "No documents yet. Research and plan docs created in this workstream's \
                         worktree will appear here.",
                        ),
                )
                .into_any_element(),
                false => {
                    let rows: Vec<AnyElement> = result
                        .items
                        .iter()
                        .enumerate()
                        .map(|(i, doc)| {
                            let row = self.row(doc, attached.contains(&doc.id), cx);
                            // `divide-y divide-edge/60`.
                            div()
                                .when(i > 0, |d| d.border_t_1().border_color(t.edge.opacity(0.6)))
                                .child(row)
                                .into_any_element()
                        })
                        .collect();
                    tracked(
                        "ws-docs-list",
                        div()
                            .id("ws-docs-list")
                            .relative()
                            .max_h(window.viewport_size().height * 0.6)
                            .overflow_y_scroll()
                            .rounded(zpx(8.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel)
                            .children(rows),
                    )
                    .into_any_element()
                }
            }
        });
        let loading = self.loading(cx).then(|| {
            div()
                .flex()
                .justify_center()
                .p(zpx(40.0))
                .child(spinner(IconSize::Md, t.ink_dim))
        });
        tracked(
            "ws-docs",
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "ws-docs-search",
                            div().relative().w_full().min_w_0().child(input(
                                &self.search,
                                window,
                                cx,
                            )),
                        ))
                        .child(filter),
                )
                .children(target)
                .children(error)
                .children(loading)
                .children(list)
                .w(relative(1.)),
        )
    }
}

/// Opens the dialog for `composer`, the tab at `place`, as `setDocsModalShellId` does.
pub fn open(composer: Entity<Composer>, place: &TabPlace, window: &mut Window, cx: &mut App) {
    let nav = cx.global::<ShellServices>().nav.upgrade();
    let (project, target) = nav.map_or((None, None), |nav| {
        let n = nav.read(cx);
        let project = n
            .project(&place.project, cx)
            .and_then(|p| p.thoughts_project);
        let target = n
            .state
            .tabs
            .get(&place.workstream)
            .and_then(|t| t.tabs.iter().find(|tab| tab.id == place.tab))
            .map(|tab| tab.spec.title.clone());
        (project, target)
    });
    let project_path = place.project.clone();
    let panel = cx.new(|cx| DocsPanel::new(&composer, project, project_path, target, window, cx));
    let weak = panel.downgrade();
    composer.update(cx, |c, _| {
        c.library = Some(std::rc::Rc::new(move |cx| {
            weak.upgrade().map(|p| p.read(cx).dump(cx))
        }));
    });
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, _| {
        sized(dialog, Size::X2, window)
            .title(title("Attach context from library"))
            .child(panel.clone())
    });
}
