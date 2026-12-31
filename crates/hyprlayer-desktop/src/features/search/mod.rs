//! The search palette (`SearchPalette.tsx`, `useSearchSources.ts`, `fuzzy.ts`): actions,
//! workstreams, agents and documents, ranked per group and at most eight each. File hits are
//! left out: `SearchPalette.tsx` lists them but picking one does nothing.

use std::time::Duration;

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
};
use hyprlayer_core::index::indexer::{DocMeta, SortKey, ThoughtQuery};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{Harness, Session, SessionState, Stage};
use hyprlayer_ui::brand::{Brand, mark};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{tip, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::catalog;
use crate::format;
use crate::keymap;
use crate::navigation::{Navigation, Route};
use crate::tabs::tree::DOC;
use crate::tabs::tree::TabSpec;

const PER_GROUP: usize = 8;
const DEBOUNCE: Duration = Duration::from_millis(120);
const MIN_DOC_QUERY: usize = 3;

/// `fuzzy.ts`: greedy, case-insensitive; contiguous runs, word starts and a prefix score higher.
pub fn fuzzy(query: &str, text: &str) -> Option<f64> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0.0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut score, mut run, mut qi, mut last) = (0.0f64, 0.0f64, 0, None::<usize>);
    for (i, c) in t.iter().enumerate() {
        if qi == q.len() {
            break;
        }
        if *c != q[qi] {
            continue;
        }
        run = if last == Some(i.wrapping_sub(1)) {
            run + 1.0
        } else {
            0.0
        };
        score += 1.0 + run * 2.0;
        let boundary = i == 0 || !t[i - 1].is_alphanumeric() || t[i - 1] == '_';
        if boundary {
            score += 3.0;
        }
        last = Some(i);
        qi += 1;
    }
    if qi < q.len() {
        return None;
    }
    if text.to_lowercase().starts_with(&query.to_lowercase()) {
        score += 5.0;
    }
    Some(score - 0.01 * t.len() as f64)
}

fn score_fields(query: &str, fields: &[&str]) -> Option<f64> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() {
        return Some(0.0);
    }
    tokens.iter().try_fold(0.0, |sum, token| {
        let best = fields
            .iter()
            .filter(|f| !f.is_empty())
            .filter_map(|f| fuzzy(token, f))
            .max_by(f64::total_cmp)?;
        Some(sum + best)
    })
}

fn search_stage_color(stage: Stage, t: &Tokens) -> Hsla {
    match stage {
        Stage::General => t.ink_dim,
        other => format::stage_color(other, t),
    }
}

fn agent_brand(session: &Session) -> (Brand, &'static str) {
    if session.harness == Harness::Opencode
        && session
            .model
            .as_deref()
            .is_some_and(|m| m.starts_with("ollama/"))
    {
        (Brand::Ollama, "Ollama")
    } else {
        (
            format::harness_brand(session.harness.as_str()),
            format::harness_name(session.harness),
        )
    }
}

fn agent_hit_title(a: &ActiveSession, is_lead: bool) -> String {
    if is_lead {
        return "Lead Engineer".into();
    }
    a.session
        .title
        .as_deref()
        .or(a.session.preview.as_deref())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(&a.workstream.title)
        .to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Actions,
    Workstreams,
    Agents,
    Documents,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::Actions => "Actions",
            Self::Workstreams => "Workstreams",
            Self::Agents => "Agents",
            Self::Documents => "Documents",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Leading {
    Icon(Key),
    Brand(Brand, &'static str),
}

#[derive(Clone, Debug)]
enum Pick {
    Command(&'static str),
    Workstream {
        project: String,
        id: String,
    },
    Agent {
        project: String,
        session: Box<Session>,
    },
    Doc {
        id: String,
        title: String,
    },
}

#[derive(Clone, Debug)]
struct Hit {
    group: Group,
    leading: Leading,
    key: String,
    title: String,
    stage: Option<Stage>,
    detail: Option<String>,
    project: Option<String>,
    score: f64,
    pick: Pick,
}

pub struct SearchPalette {
    nav: WeakEntity<Navigation>,
    input: Entity<InputState>,
    index: usize,
    scroll: ScrollHandle,
    docs: Vec<DocMeta>,
    _debounce: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// `ActiveSession` state as `useSearchSources`' activity rank; needs-you first.
fn rank(state: SessionState, working: bool) -> f64 {
    match state {
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion => 5.0,
        _ if working => 4.0,
        SessionState::SpawnFailed | SessionState::Crashed => 3.0,
        _ => 0.0,
    }
}

fn child_showing(hits: &[Hit], index: usize) -> usize {
    match index {
        0 => 0,
        _ => index + hits[..=index].chunk_by(|a, b| a.group == b.group).count(),
    }
}

impl SearchPalette {
    pub fn new(nav: WeakEntity<Navigation>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search workstreams, documents, agents…")
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.index = 0;
                    this.scroll.scroll_to_item(0);
                    this.schedule(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.choose(window, cx),
                _ => {}
            },
        );
        Self {
            nav,
            input,
            index: 0,
            scroll: ScrollHandle::new(),
            docs: Vec::new(),
            _debounce: None,
            _subscriptions: vec![subscription],
        }
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    /// Documents read the input after a 120 ms pause.
    fn schedule(&mut self, cx: &mut Context<Self>) {
        self._debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.read_remote(cx));
        }));
    }

    fn read_remote(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let Some(nav) = self.nav.upgrade() else {
            return;
        };
        let (client, io) = {
            let n = nav.read(cx);
            (n.connection.read(cx).client(), n.io.clone())
        };
        let Some(client) = client else { return };
        let docs = (query.chars().count() >= MIN_DOC_QUERY).then(|| {
            let (client, text) = (client.clone(), query.clone());
            io.spawn(async move {
                let query = ThoughtQuery {
                    text: Some(text),
                    sort: SortKey::Relevance,
                    limit: Some(12),
                    ..Default::default()
                };
                client
                    .query_docs(query)
                    .await
                    .map(|r| r.items)
                    .unwrap_or_default()
            })
        });
        cx.spawn(async move |this, cx| {
            let docs = match docs {
                Some(rx) => rx.await.unwrap_or_default(),
                None => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                // An older query's reply that lands late is dropped.
                if this.query(cx) != query {
                    return;
                }
                this.docs = docs;
                cx.notify();
            });
        })
        .detach();
    }

    fn hits(&self, cx: &App) -> Vec<Hit> {
        let query = self.query(cx);
        let Some(nav) = self.nav.upgrade() else {
            return Vec::new();
        };
        let nav = nav.read(cx);
        let projects = nav.projects(cx).unwrap_or(&[]);
        let leads = nav.leads.read(cx).last().map_or(&[][..], Vec::as_slice);
        let top = |mut group: Vec<Hit>| {
            group.sort_by(|a, b| b.score.total_cmp(&a.score));
            group.truncate(PER_GROUP);
            group
        };
        let actions = if query.is_empty() {
            Vec::new()
        } else {
            let lead_project = nav
                .route
                .project_path()
                .filter(|p| nav.lead_for(p, cx).is_some_and(|l| l.session_id.is_some()))
                .map(|p| format::project_name(projects, p));
            ["help.tour", "help.whatsNew"]
                .into_iter()
                .chain(lead_project.is_some().then_some("lead.open"))
                .filter_map(|id| {
                    let cmd = keymap::command(id)?;
                    let (project, detail, score) = if id == "lead.open" {
                        let name = lead_project.clone()?;
                        let score = score_fields(&query, &[cmd.label, "lead", &name])?;
                        (Some(name), None, score)
                    } else {
                        let score = score_fields(&query, &[cmd.label, "help"])?;
                        (None, Some("Help".into()), score)
                    };
                    Some(Hit {
                        group: Group::Actions,
                        leading: Leading::Icon(Key::Run),
                        key: format!("search:command:{id}"),
                        title: cmd.label.into(),
                        stage: None,
                        detail,
                        project,
                        score,
                        pick: Pick::Command(id),
                    })
                })
                .collect()
        };
        let workstreams = nav
            .workstreams
            .read(cx)
            .last()
            .into_iter()
            .flatten()
            .filter_map(|w| {
                let project = format::project_name(projects, &w.item.project_path);
                let stage = format::stage_label(w.item.stage);
                let score = if query.is_empty() {
                    Some(-w.item.updated_at / 1e13)
                } else {
                    score_fields(&query, &[&w.item.title, &project, &w.item.branch, stage])
                }?;
                Some(Hit {
                    group: Group::Workstreams,
                    leading: Leading::Icon(Key::Branch),
                    key: format!("search:workstream:{}", w.item.id),
                    title: w.item.title.clone(),
                    stage: Some(w.item.stage),
                    detail: (!w.item.branch.is_empty()).then(|| w.item.branch.clone()),
                    project: Some(project),
                    score,
                    pick: Pick::Workstream {
                        project: w.item.project_path.clone(),
                        id: w.item.id.clone(),
                    },
                })
            })
            .collect();
        let agents = nav
            .sessions
            .read(cx)
            .last()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let project = format::project_name(projects, &a.workstream.project_path);
                let stage = format::stage_label(a.session.stage);
                let is_lead = a.session.lead
                    || leads.iter().any(|l| {
                        l.session_id.as_deref() == Some(a.session.id.as_str())
                            || l.replaced.iter().any(|r| r == &a.session.id)
                    });
                let title = agent_hit_title(a, is_lead);
                let (brand, provider) = agent_brand(&a.session);
                let model_raw = a.session.model.as_deref().unwrap_or("");
                let model_short = a
                    .session
                    .model
                    .as_deref()
                    .and_then(catalog::model_display_name)
                    .unwrap_or_default();
                let score = if query.is_empty() {
                    Some(
                        rank(a.session.state, a.session.working) * 100.0
                            - a.session.started_at / 1e13,
                    )
                } else {
                    score_fields(
                        &query,
                        &[
                            &title,
                            &project,
                            &a.workstream.title,
                            stage,
                            provider,
                            &model_short,
                            model_raw,
                        ],
                    )
                }?;
                Some(Hit {
                    group: Group::Agents,
                    leading: Leading::Brand(brand, provider),
                    key: format!("search:agent:{}", a.session.id),
                    title,
                    stage: Some(a.session.stage),
                    detail: None,
                    project: Some(project),
                    score,
                    pick: Pick::Agent {
                        project: a.workstream.project_path.clone(),
                        session: Box::new(a.session.clone()),
                    },
                })
            })
            .collect();
        let documents = self
            .docs
            .iter()
            .take(PER_GROUP)
            .enumerate()
            .map(|(i, doc)| {
                let kind = doc.fm.doc_type.clone();
                let title = doc.fm.title.clone().unwrap_or_else(|| doc.rel_path.clone());
                Hit {
                    group: Group::Documents,
                    leading: Leading::Icon(Key::Library),
                    key: format!("search:doc:{}", doc.id),
                    title: title.clone(),
                    stage: None,
                    detail: kind,
                    project: doc.project.clone(),
                    score: 1000.0 - i as f64,
                    pick: Pick::Doc {
                        id: doc.id.clone(),
                        title,
                    },
                }
            })
            .collect();
        [top(actions), top(workstreams), top(agents), documents]
            .into_iter()
            .flatten()
            .collect()
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let hits = self.hits(cx);
        if hits.is_empty() {
            return;
        }
        self.index = (self.index as isize + delta).rem_euclid(hits.len() as isize) as usize;
        self.scroll.scroll_to_item(child_showing(&hits, self.index));
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hits = self.hits(cx);
        let at = self.index.min(hits.len().saturating_sub(1));
        let Some(hit) = hits.into_iter().nth(at) else {
            return;
        };
        self.pick(hit.pick, window, cx);
    }

    fn pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(nav) = self.nav.upgrade() else {
            return;
        };
        nav.update(cx, |nav, cx| {
            nav.close_overlay(window, cx);
            match pick {
                Pick::Command(id) => {
                    if let Some(cmd) = keymap::command(id) {
                        window.dispatch_action((cmd.action)(), cx);
                    }
                }
                Pick::Workstream { project, id } => nav.go(Route::workstream(&project, &id), cx),
                Pick::Agent { project, session } => nav.open_listed_session(&session, &project, cx),
                // `openDocPreviewTab` in the shown workstream; anywhere else the Library opens it.
                Pick::Doc { id, title } => match nav.route.item().map(str::to_string) {
                    Some(ws) => {
                        nav.tabs(&ws).open(TabSpec::keyed(DOC, id, title));
                        nav.save();
                        cx.notify();
                    }
                    None => nav.show_doc(id, None, window, cx),
                },
            }
        });
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            "escape" => {
                if let Some(nav) = self.nav.upgrade() {
                    nav.update(cx, |n, cx| n.close_overlay(window, cx));
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    pub fn dump(&self, cx: &App) -> Value {
        let hits = self.hits(cx);
        let keys: Vec<String> = hits.iter().map(|h| h.key.clone()).collect();
        let rows: Vec<Value> = hits
            .into_iter()
            .map(|h| {
                let provider = match h.leading {
                    Leading::Brand(_, name) => Some(name),
                    Leading::Icon(_) => None,
                };
                json!({
                    "key": h.key,
                    "group": h.group.label(),
                    "title": h.title,
                    "stage": h.stage.map(format::stage_label),
                    "detail": h.detail,
                    "project": h.project,
                    "provider": provider,
                })
            })
            .collect();
        json!({ "kind": "search", "index": self.index, "hits": keys, "rows": rows })
    }
}

impl Render for SearchPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let hits = self.hits(cx);
        let active = self.index.min(hits.len().saturating_sub(1));
        let mut list = div()
            .id("search-results")
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col();
        let mut group = None;
        for (i, hit) in hits.iter().enumerate() {
            if group != Some(hit.group) {
                group = Some(hit.group);
                list = list.child(
                    div()
                        .px(zpx(10.0))
                        .pt(zpx(8.0))
                        .pb(zpx(2.0))
                        .typed(Type::Label)
                        .text_color(t.ink_4)
                        .child(hit.group.label().to_uppercase()),
                );
            }
            let pick = hit.pick.clone();
            let stage_tint = hit.stage.map_or(t.ink_dim, |s| search_stage_color(s, &t));
            let leading = match hit.leading {
                Leading::Icon(key) => div()
                    .flex_none()
                    .text_color(stage_tint)
                    .child(icon(key, Size::Sm))
                    .into_any_element(),
                Leading::Brand(brand, name) => div()
                    .id(SharedString::from(format!("{}:brand", hit.key)))
                    .flex_none()
                    .text_color(stage_tint)
                    .tooltip(tip(name))
                    .child(mark(brand, Size::Sm))
                    .into_any_element(),
            };
            list = list.child(tracked(
                hit.key.clone(),
                hyprlayer_ui::rows::row(
                    SharedString::from(hit.key.clone()),
                    hyprlayer_ui::rows::Tier::Standard,
                    cx,
                )
                .gap(zpx(8.0))
                .typed(Type::Body)
                .when(i == active, |el| el.bg(t.edge.opacity(0.5)))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.pick(pick.clone(), window, cx)),
                )
                .child(leading)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(hit.title.clone()),
                )
                .children(hit.stage.map(|stage| {
                    tracked_with(
                        || format!("{}:stage", hit.key),
                        div()
                            .relative()
                            .flex_none()
                            .whitespace_nowrap()
                            .typed(Type::Ui)
                            .text_color(stage_tint)
                            .child(format::stage_label(stage)),
                    )
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .children(hit.detail.clone()),
                )
                .children(hit.project.clone().map(|project| {
                    tracked_with(
                        || format!("{}:project", hit.key),
                        div()
                            .relative()
                            .flex_none()
                            .whitespace_nowrap()
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(project),
                    )
                })),
            ));
        }
        if hits.is_empty() {
            list = list.child(
                div()
                    .p(zpx(12.0))
                    .typed(Type::Body)
                    .text_color(t.ink_4)
                    .child("Type to search workstreams, documents, and agents"),
            );
        }
        let nav = self.nav.clone();
        let rem = window.rem_size();
        let top = zpx(80.0).to_pixels(rem);
        let room = (window.viewport_size().height - top - zpx(16.0).to_pixels(rem))
            .min(zpx(420.0).to_pixels(rem));
        div()
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .pt(top)
            .bg(gpui::black().opacity(0.25))
            .id("search-backdrop")
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                if let Some(nav) = nav.upgrade() {
                    nav.update(cx, |n, cx| n.close_overlay(window, cx));
                }
            })
            .child(tracked(
                "search",
                div()
                    .id("search")
                    .relative()
                    .w(zpx(560.0))
                    .h_auto()
                    .max_h(room)
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(Self::on_key))
                    .child(
                        div()
                            .p(zpx(8.0))
                            .flex()
                            .items_center()
                            .gap(zpx(6.0))
                            .border_b_1()
                            .border_color(t.edge)
                            .text_color(t.ink_dim)
                            .child(icon(Key::Search, Size::Sm))
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.input)
                                        .appearance(false)
                                        .placeholder_alpha(0.5)
                                        .typed(Type::Body),
                                ),
                            ),
                    )
                    .child(list),
            ))
    }
}
