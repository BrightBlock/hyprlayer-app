//! The search palette (`SearchPalette.tsx`, `useSearchSources.ts`, `fuzzy.ts`): actions,
//! workstreams, agents, files and documents, ranked per group and at most eight each.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, WeakEntity, Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use hyprlayer_core::index::indexer::{DocMeta, SortKey, ThoughtQuery};
use hyprlayer_models::SessionState;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::keymap;
use crate::navigation::{Navigation, Route};

const PER_GROUP: usize = 8;
const DEBOUNCE: Duration = Duration::from_millis(120);
const MIN_DOC_QUERY: usize = 3;

/// `fuzzy.ts`: greedy, case-insensitive; contiguous runs, word starts and a prefix score higher.
pub fn fuzzy(query: &str, text: &str) -> Option<f32> {
    let q: Vec<char> = query.to_lowercase().chars().collect();
    if q.is_empty() {
        return Some(0.0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut score, mut run, mut qi, mut last) = (0.0f32, 0.0f32, 0, None::<usize>);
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
    Some(score - 0.01 * t.len() as f32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Actions,
    Workstreams,
    Agents,
    Files,
    Documents,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::Actions => "Actions",
            Self::Workstreams => "Workstreams",
            Self::Agents => "Agents",
            Self::Files => "Files",
            Self::Documents => "Documents",
        }
    }

    fn icon(self) -> Key {
        match self {
            Self::Actions => Key::Run,
            Self::Workstreams => Key::Branch,
            Self::Agents => Key::Console,
            Self::Files => Key::Folder,
            Self::Documents => Key::Library,
        }
    }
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
        workstream: String,
        session: String,
        stage: String,
    },
    Doc,
    File,
}

#[derive(Clone, Debug)]
struct Hit {
    group: Group,
    key: String,
    title: String,
    subtitle: String,
    tag: Option<String>,
    score: f32,
    pick: Pick,
}

pub struct SearchPalette {
    nav: WeakEntity<Navigation>,
    input: Entity<InputState>,
    index: usize,
    docs: Vec<DocMeta>,
    files: Vec<String>,
    _debounce: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// `ActiveSession` state as `useSearchSources`' activity rank; needs-you first.
fn rank(state: SessionState, working: bool) -> f32 {
    match state {
        SessionState::AwaitingPermission | SessionState::AwaitingQuestion => 5.0,
        _ if working => 4.0,
        SessionState::SpawnFailed | SessionState::Crashed => 3.0,
        _ => 0.0,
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
            docs: Vec::new(),
            files: Vec::new(),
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

    /// Documents and files read the input after a 120 ms pause.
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
        let (client, io, workstream) = {
            let n = nav.read(cx);
            (
                n.connection.read(cx).client(),
                n.io.clone(),
                n.route.item().map(str::to_string),
            )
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
        let files = workstream.filter(|_| !query.is_empty()).map(|id| {
            let text = query.clone();
            io.spawn(async move {
                client
                    .worktree_search_files(id, text, 12)
                    .await
                    .unwrap_or_default()
            })
        });
        cx.spawn(async move |this, cx| {
            let docs = match docs {
                Some(rx) => rx.await.unwrap_or_default(),
                None => Vec::new(),
            };
            let files = match files {
                Some(rx) => rx.await.unwrap_or_default(),
                None => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                // An older query's reply that lands late is dropped.
                if this.query(cx) != query {
                    return;
                }
                this.docs = docs;
                this.files = files;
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
        let mut hits = Vec::new();
        if !query.is_empty() {
            let lead = nav
                .route
                .project_path()
                .and_then(|p| nav.lead_for(p, cx))
                .is_some_and(|l| l.session_id.is_some());
            let commands = ["help.tour", "help.whatsNew"]
                .into_iter()
                .chain(lead.then_some("lead.open"));
            for id in commands {
                let Some(cmd) = keymap::command(id) else {
                    continue;
                };
                let area = if id == "lead.open" { "Lead" } else { "Help" };
                if let Some(score) =
                    fuzzy(&query, &format!("{} {}", cmd.label, area.to_lowercase()))
                {
                    hits.push(Hit {
                        group: Group::Actions,
                        key: format!("search:command:{id}"),
                        title: cmd.label.into(),
                        subtitle: area.into(),
                        tag: None,
                        score,
                        pick: Pick::Command(id),
                    });
                }
            }
        }
        for w in nav.workstreams.read(cx).last().into_iter().flatten() {
            let text = format!("{} {} {}", w.item.title, w.item.branch, w.item.project_path);
            let score = if query.is_empty() {
                Some(-(w.item.updated_at as f32) / 1e13)
            } else {
                fuzzy(&query, &text)
            };
            if let Some(score) = score {
                hits.push(Hit {
                    group: Group::Workstreams,
                    key: format!("search:workstream:{}", w.item.id),
                    title: w.item.title.clone(),
                    subtitle: w.item.branch.clone(),
                    tag: Some(w.item.stage.as_str().into()),
                    score,
                    pick: Pick::Workstream {
                        project: w.item.project_path.clone(),
                        id: w.item.id.clone(),
                    },
                });
            }
        }
        for a in nav.sessions.read(cx).last().into_iter().flatten() {
            let model = a.session.model.clone().unwrap_or_default();
            let text = format!(
                "{} {} {model}",
                a.workstream.title,
                a.session.stage.as_str()
            );
            let score = if query.is_empty() {
                Some(
                    rank(a.session.state, a.session.working) * 100.0
                        - (a.session.started_at as f32) / 1e13,
                )
            } else {
                fuzzy(&query, &text)
            };
            if let Some(score) = score {
                hits.push(Hit {
                    group: Group::Agents,
                    key: format!("search:agent:{}", a.session.id),
                    title: a.workstream.title.clone(),
                    subtitle: a.session.stage.as_str().into(),
                    tag: a.session.model.clone(),
                    score,
                    pick: Pick::Agent {
                        project: a.workstream.project_path.clone(),
                        workstream: a.workstream.id.clone(),
                        session: a.session.id.clone(),
                        stage: a.session.stage.as_str().into(),
                    },
                });
            }
        }
        for (i, path) in self.files.iter().enumerate() {
            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
            hits.push(Hit {
                group: Group::Files,
                key: format!("search:file:{path}"),
                title: name.into(),
                subtitle: dir.into(),
                tag: None,
                score: 1000.0 - i as f32,
                pick: Pick::File,
            });
        }
        for (i, doc) in self.docs.iter().enumerate() {
            let kind = doc.fm.doc_type.clone();
            hits.push(Hit {
                group: Group::Documents,
                key: format!("search:doc:{}", doc.id),
                title: doc.fm.title.clone().unwrap_or_else(|| doc.rel_path.clone()),
                subtitle: [doc.project.clone(), kind.clone()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · "),
                tag: kind,
                score: 1000.0 - i as f32,
                pick: Pick::Doc,
            });
        }
        let mut out = Vec::new();
        for group in [
            Group::Actions,
            Group::Workstreams,
            Group::Agents,
            Group::Files,
            Group::Documents,
        ] {
            let mut mine: Vec<Hit> = hits.iter().filter(|h| h.group == group).cloned().collect();
            mine.sort_by(|a, b| b.score.total_cmp(&a.score));
            out.extend(mine.into_iter().take(PER_GROUP));
        }
        out
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.hits(cx).len();
        if n == 0 {
            return;
        }
        self.index = (self.index as isize + delta).rem_euclid(n as isize) as usize;
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hits = self.hits(cx);
        let Some(hit) = hits
            .get(self.index.min(hits.len().saturating_sub(1)))
            .cloned()
        else {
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
                Pick::Agent {
                    project,
                    workstream,
                    session,
                    stage,
                } => {
                    nav.go(Route::workstream(&project, &workstream), cx);
                    nav.select_agent_tab(&workstream, &session, &stage, cx);
                }
                Pick::Doc => nav.go(Route::Library, cx),
                Pick::File => {}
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

    pub fn dump(&self) -> Value {
        json!({ "kind": "search", "index": self.index })
    }

    pub fn dump_hits(&self, cx: &App) -> Value {
        json!(self
            .hits(cx)
            .iter()
            .map(|h| h.key.clone())
            .collect::<Vec<_>>())
    }
}

impl Render for SearchPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let hits = self.hits(cx);
        let active = self.index.min(hits.len().saturating_sub(1));
        let mut list = div()
            .id("search-results")
            .max_h(px(320.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let mut group = None;
        for (i, hit) in hits.iter().enumerate() {
            if group != Some(hit.group) {
                group = Some(hit.group);
                list = list.child(
                    div()
                        .px(px(10.0))
                        .pt(px(8.0))
                        .pb(px(2.0))
                        .typed(Type::Label)
                        .text_color(t.ink_4)
                        .child(hit.group.label().to_uppercase()),
                );
            }
            let pick = hit.pick.clone();
            list = list.child(tracked(
                hit.key.clone(),
                hyprlayer_ui::rows::row(
                    SharedString::from(hit.key.clone()),
                    hyprlayer_ui::rows::Tier::Standard,
                    cx,
                )
                .gap(px(8.0))
                .typed(Type::Ui)
                .when(i == active, |el| el.bg(t.edge.opacity(0.5)))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.pick(pick.clone(), window, cx)),
                )
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(hit.group.icon(), Size::Sm)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink)
                        .child(hit.title.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink_dim)
                        .child(hit.subtitle.clone()),
                )
                .children(hit.tag.clone().map(|tag| {
                    div()
                        .typed(Type::Tag)
                        .px(px(5.0))
                        .py(px(2.0))
                        .rounded(px(3.0))
                        .bg(t.panel_2)
                        .text_color(t.ink_dim)
                        .child(tag.to_uppercase())
                })),
            ));
        }
        if hits.is_empty() {
            list = list.child(
                div()
                    .p(px(12.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_4)
                    .child("Type to search workstreams, documents, and agents"),
            );
        }
        let nav = self.nav.clone();
        div()
            .size_full()
            .flex()
            .justify_center()
            .pt(px(80.0))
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
                    .w(px(560.0))
                    .h_auto()
                    .max_h(px(420.0))
                    .rounded(px(5.0))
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
                            .p(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .border_b_1()
                            .border_color(t.edge)
                            .text_color(t.ink_dim)
                            .child(icon(Key::Search, Size::Sm))
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.input).appearance(false)),
                            ),
                    )
                    .child(list),
            ))
    }
}
