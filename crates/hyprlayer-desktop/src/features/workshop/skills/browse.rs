//! skills.sh (`SkillSourceBrowse.tsx`, `SkillSourceDetail.tsx`): the leaderboard, a search,
//! and a pick's preview with its add dialog. Nothing is fetched until this view shows.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::skill_sources::skills_sh::{SkillSearchResult, SkillsShView};
use hyprlayer_core::skill_sources::{SkillInstallPreview, SkillSourceInput};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use super::detail::{detail_frame, rail_row, rail_section, repo_link};
use super::install::{FlowEvent, InstallFlow, Mode, open_pick_dialog};
use super::widgets::{empty_note, preview_file_row, spinner};
use super::{Place, Refresh, grouped, short_sha, skill_folder};
use crate::error::UiError;
use crate::features::workshop::chrome::{
    Btn, Card, Segment, empty_state, error_note, frame, list_card_row, list_header, segmented,
    strip_tab, text_input,
};
use crate::format::{compact_count, format_bytes, plural};
use crate::services::Services;

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);

const VIEWS: [(SkillsShView, &str); 3] = [
    (SkillsShView::AllTime, "All time"),
    (SkillsShView::Trending, "Trending"),
    (SkillsShView::Hot, "Hot"),
];

/// One leaderboard's pages, as `useSkillLeaderboard` holds them.
#[derive(Default)]
struct Board {
    rows: Vec<SkillSearchResult>,
    pages: u32,
    has_more: bool,
    loading: bool,
    error: Option<UiError>,
}

/// A search's results; the last answered query's rows stay while the next one loads.
#[derive(Default)]
struct Search {
    shown: Vec<SkillSearchResult>,
    answered: Option<String>,
    loading: Option<String>,
    error: Option<UiError>,
}

/// The pick's preview: its token is what the add dialog installs.
enum PickPreview {
    Loading,
    Ready(Box<SkillInstallPreview>),
    Failed(UiError),
}

struct Pick {
    result: SkillSearchResult,
    preview: PickPreview,
    tab: Tab,
    /// Bumps per preview, so a slower one for an earlier pick is dropped.
    asked: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Instructions,
    Files,
}

fn same(a: &SkillSearchResult, b: &SkillSearchResult) -> bool {
    a.source == b.source && a.skill_id == b.skill_id
}

fn view_key(view: SkillsShView) -> &'static str {
    view.as_str()
}

pub struct SkillSourceBrowse {
    services: Services,
    place: Place,
    refresh: Refresh,
    wide: Entity<bool>,
    input: Entity<InputState>,
    /// The query after its pause; two characters or more searches.
    debounced: String,
    search: Search,
    view: SkillsShView,
    boards: HashMap<&'static str, Board>,
    pick: Option<Pick>,
    instructions: markdown::Store,
    asked: u64,
    adding: Option<(Entity<InstallFlow>, Subscription)>,
    _debounce: Option<Task<()>>,
    _skills_subscription: Subscription,
    _subscriptions: Vec<Subscription>,
}

impl SkillSourceBrowse {
    pub fn new(
        services: Services,
        place: Place,
        refresh: Refresh,
        wide: Entity<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        input.read(cx).focus_handle(cx).focus(window, cx);
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.schedule(cx);
                    cx.notify();
                }
            }),
            cx.observe(&wide, |_, _, cx| cx.notify()),
        ];
        let skills_subscription = cx.observe(&refresh.skills, |_, _, cx| cx.notify());
        let mut this = Self {
            services,
            place,
            refresh,
            wide,
            input,
            debounced: String::new(),
            search: Search::default(),
            view: SkillsShView::AllTime,
            boards: HashMap::new(),
            pick: None,
            instructions: markdown::Store::default(),
            asked: 0,
            adding: None,
            _debounce: None,
            _skills_subscription: skills_subscription,
            _subscriptions: subscriptions,
        };
        this.load_board(cx);
        this
    }

    pub fn set_place(&mut self, place: Place, refresh: Refresh, cx: &mut Context<Self>) {
        self._skills_subscription = cx.observe(&refresh.skills, |_, _, cx| cx.notify());
        self.place = place;
        self.refresh = refresh;
        // A pick's preview carries the old scope's conflicts.
        if let Some(result) = self.pick.as_ref().map(|p| p.result.clone()) {
            self.choose(result, cx);
        }
        cx.notify();
    }

    fn searching(&self) -> bool {
        self.debounced.chars().count() >= 2
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        self._debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.debounced = this.input.read(cx).value().trim().to_string();
                if this.searching() {
                    this.run_search(cx);
                } else {
                    this.load_board(cx);
                }
                cx.notify();
            });
        }));
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let query = self.debounced.clone();
        if self.search.answered.as_deref() == Some(query.as_str()) && self.search.error.is_none() {
            self.search.loading = None;
            return;
        }
        self.search.loading = Some(query.clone());
        let asked = query.clone();
        self.services.call(
            move |c| async move { c.search_skill_source(query).await },
            move |this: &mut Self, result, cx| {
                if this.search.loading.as_deref() != Some(asked.as_str()) {
                    return;
                }
                this.search.loading = None;
                match result {
                    Ok(rows) => {
                        this.search.shown = rows;
                        this.search.answered = Some(asked);
                        this.search.error = None;
                    }
                    Err(e) => this.search.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    /// The first page of the shown view, unless it's read or reading.
    fn load_board(&mut self, cx: &mut Context<Self>) {
        let board = self.boards.entry(view_key(self.view)).or_default();
        if board.pages > 0 || board.loading {
            return;
        }
        self.load_page(cx);
    }

    fn load_page(&mut self, cx: &mut Context<Self>) {
        let view = self.view;
        let board = self.boards.entry(view_key(view)).or_default();
        if board.loading {
            return;
        }
        board.loading = true;
        board.error = None;
        let page = board.pages;
        cx.notify();
        self.services.call(
            move |c| async move { c.skill_leaderboard(view, page).await },
            move |this: &mut Self, result, cx| {
                let board = this.boards.entry(view_key(view)).or_default();
                board.loading = false;
                if board.pages != page {
                    return;
                }
                match result {
                    Ok(next) => {
                        let mut seen: BTreeSet<(String, String)> = board
                            .rows
                            .iter()
                            .map(|r| (r.source.clone(), r.skill_id.clone()))
                            .collect();
                        board.rows.extend(
                            next.skills
                                .into_iter()
                                .filter(|r| seen.insert((r.source.clone(), r.skill_id.clone()))),
                        );
                        board.pages = page + 1;
                        board.has_more = next.has_more;
                    }
                    Err(e) => board.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
    }

    fn set_view(&mut self, view: SkillsShView, cx: &mut Context<Self>) {
        self.view = view;
        self.load_board(cx);
        cx.notify();
    }

    fn installed(&self, r: &SkillSearchResult, cx: &App) -> bool {
        self.refresh.skills.read(cx).last().is_some_and(|all| {
            all.iter().any(|s| {
                s.origin.as_ref().is_some_and(|o| o.repo == r.source)
                    && skill_folder(s) == r.skill_id
            })
        })
    }

    fn choose(&mut self, result: SkillSearchResult, cx: &mut Context<Self>) {
        self.asked += 1;
        let asked = self.asked;
        let tab = match &self.pick {
            Some(p) if same(&p.result, &result) => p.tab,
            _ => Tab::Instructions,
        };
        self.pick = Some(Pick {
            result: result.clone(),
            preview: PickPreview::Loading,
            tab,
            asked,
        });
        cx.notify();
        let project = self.place.project.clone();
        let source = SkillSourceInput::SkillsSh {
            source: result.source,
            skill_id: result.skill_id,
        };
        self.services.call(
            move |c| async move { c.preview_skill_install(project, source).await },
            move |this: &mut Self, result, cx| {
                let Some(pick) = this.pick.as_mut().filter(|p| p.asked == asked) else {
                    return;
                };
                pick.preview = match result {
                    Ok(preview) => PickPreview::Ready(Box::new(preview)),
                    Err(e) => PickPreview::Failed(e),
                };
                cx.notify();
            },
            cx,
        );
    }

    fn preview_again(&mut self, cx: &mut Context<Self>) {
        if let Some(result) = self.pick.as_ref().map(|p| p.result.clone()) {
            self.choose(result, cx);
        }
    }

    /// "Add skill": the install flow on the pick's preview.
    fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(PickPreview::Ready(preview)) = self.pick.as_ref().map(|p| &p.preview) else {
            return;
        };
        let flow = {
            let (services, place, refresh, preview) = (
                self.services.clone(),
                self.place.clone(),
                self.refresh.clone(),
                (**preview).clone(),
            );
            cx.new(|cx| InstallFlow::new(services, place, refresh, preview, Mode::Add, cx))
        };
        let events =
            cx.subscribe_in(
                &flow,
                window,
                |this, _, event: &FlowEvent, window, cx| match event {
                    FlowEvent::Installed => cx.notify(),
                    FlowEvent::PreviewAgain => {
                        this.adding = None;
                        window.close_dialog(cx);
                        this.preview_again(cx);
                    }
                },
            );
        self.adding = Some((flow.clone(), events));
        let browse = cx.entity().downgrade();
        // The token is spent; a fresh preview lets the person install it again elsewhere.
        let done = move |_: &mut Window, cx: &mut App| {
            let _ = browse.update(cx, |b, cx| {
                b.adding = None;
                b.preview_again(cx);
            });
        };
        open_pick_dialog(flow, done, window, cx);
        cx.notify();
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let searching = self.searching();
        let board = self.boards.get(view_key(self.view));
        let rows: Vec<SkillSearchResult> = if searching {
            self.search.shown.clone()
        } else {
            board.map(|b| b.rows.clone()).unwrap_or_default()
        };
        let error = if searching {
            self.search.error.as_ref()
        } else {
            board.and_then(|b| b.error.as_ref())
        };
        let note = error.map(|e| error_note("skills-sh-error", e, None, cx));
        let board_loading = !searching && board.is_none_or(|b| b.loading && b.pages == 0);
        let more = !searching && board.is_some_and(|b| b.has_more);
        let loading_more = board.is_some_and(|b| b.loading && b.pages > 0);
        let segments = VIEWS
            .into_iter()
            .map(|(view, label)| Segment {
                id: format!("skills-sh-view:{}", view_key(view)).into(),
                label: label.into(),
                on: self.view == view,
                disabled: false,
                on_click: Some(Box::new(
                    cx.listener(move |this, _, _, cx| this.set_view(view, cx)),
                )),
            })
            .collect();
        let picked = self.pick.as_ref().map(|p| p.result.clone());
        let cards: Vec<AnyElement> = rows
            .iter()
            .map(|r| {
                let id = format!("skills-sh-row:{}/{}", r.source, r.skill_id);
                let card = Card {
                    title: r.name.clone().into(),
                    badges: self
                        .installed(r, cx)
                        .then(|| badge("Installed", Tone::Dim, cx).into_any_element()),
                    meta: Some(div().child(r.source.clone()).into_any_element()),
                    trailing: r
                        .installs
                        .map(|n| div().child(compact_count(n)).into_any_element()),
                    ..Default::default()
                };
                let on = picked.as_ref().is_some_and(|p| same(p, r));
                let pick = r.clone();
                tracked(
                    id.clone(),
                    list_card_row(SharedString::from(id), card, on, cx)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(pick.clone(), cx))),
                )
                .into_any_element()
            })
            .collect();
        let none = searching
            && rows.is_empty()
            && self.search.error.is_none()
            && self.search.loading.is_none()
            && self.search.answered.is_some();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(list_header("skills.sh", None, cx))
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(t.edge)
                    .p(zpx(12.0))
                    .child(tracked(
                        "skills-sh-search",
                        div().relative().child(text_input(&self.input, cx)),
                    ))
                    .when(!searching, |el| {
                        el.child(
                            div()
                                .mt(zpx(8.0))
                                .w_full()
                                .flex()
                                .child(segmented(segments, true, Ground::Panel, cx).flex_1()),
                        )
                    }),
            )
            .child(
                div()
                    .id("skills-sh-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(zpx(8.0))
                    .pt(zpx(8.0))
                    .pb(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .children(note)
                    .when(board_loading, |el| el.child(spinner(cx)))
                    .children(cards)
                    .when(none, |el| {
                        el.child(empty_note(
                            format!("No skills match “{}”", self.debounced),
                            cx,
                        ))
                    })
                    .when(more, |el| {
                        el.child(
                            div().mt(zpx(8.0)).flex().child(
                                Btn::new("skills-sh-more", "Load more")
                                    .small()
                                    .busy(loading_more)
                                    .render(cx.listener(|this, _, _, cx| this.load_page(cx)), cx)
                                    .flex_1()
                                    .justify_center(),
                            ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some(pick) = &self.pick else {
            return empty_state("Select a skill", cx).into_any_element();
        };
        let result = pick.result.clone();
        let installed = self.installed(&result, cx);
        let preview = match &pick.preview {
            PickPreview::Ready(p) => Some((**p).clone()),
            _ => None,
        };
        let scripts = preview.as_ref().is_some_and(|p| p.flags.scripts);
        let badges = [
            Some(badge("skills.sh", Tone::Dim, cx)),
            installed.then(|| badge("Installed", Tone::Accent, cx)),
            scripts.then(|| badge("Runs scripts", Tone::Warn, cx)),
        ]
        .into_iter()
        .flatten();
        let header =
            div()
                .flex()
                .items_start()
                .gap(zpx(16.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::H3)
                                        .text_color(t.ink)
                                        .child(result.name.clone()),
                                )
                                .children(badges),
                        )
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(result.source.clone()),
                        )
                        .children(preview.as_ref().filter(|p| !p.description.is_empty()).map(
                            |p| {
                                div()
                                    .mt(zpx(4.0))
                                    .max_w(zpx(640.0))
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .typed(Type::Body)
                                    .line_height(Type::Body.leading(PROSE))
                                    .text_color(t.ink_2)
                                    .child(p.description.clone())
                            },
                        )),
                )
                .child(
                    Btn::new("skills-sh-add", "Add skill")
                        .primary()
                        .small()
                        .disabled(preview.is_none())
                        .render(
                            cx.listener(|this, _, window, cx| this.open_add(window, cx)),
                            cx,
                        ),
                )
                .into_any_element();
        let on = pick.tab;
        let files = preview.as_ref().map(|p| p.files.len());
        let tabs = vec![
            strip_tab(
                "skills-sh-tab:instructions",
                div().child("Instructions"),
                on == Tab::Instructions,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.pick {
                    p.tab = Tab::Instructions;
                }
                cx.notify();
            }))
            .into_any_element(),
            strip_tab(
                "skills-sh-tab:files",
                div()
                    .flex()
                    .gap(zpx(4.0))
                    .child("Files")
                    .children(files.map(|n| div().text_color(t.ink_dim).child(n.to_string()))),
                on == Tab::Files,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.pick {
                    p.tab = Tab::Files;
                }
                cx.notify();
            }))
            .into_any_element(),
        ];
        let body = match &pick.preview {
            PickPreview::Failed(e) => div()
                .flex()
                .flex_col()
                .items_start()
                .gap(zpx(8.0))
                .child(error_note("skills-sh-preview-error", e, None, cx))
                .child(
                    Btn::new("skills-sh-retry", "Try again")
                        .small()
                        .render(cx.listener(|this, _, _, cx| this.preview_again(cx)), cx),
                )
                .into_any_element(),
            PickPreview::Loading => spinner(cx).into_any_element(),
            PickPreview::Ready(p) if on == Tab::Files => div()
                .flex()
                .flex_col()
                .children(p.files.iter().enumerate().map(|(i, f)| {
                    preview_file_row(&f.rel_path, f.bytes, f.script || f.executable, true, cx)
                        .when(i > 0, |el| {
                            el.border_t_1().border_color(t.edge.opacity(0.6))
                        })
                }))
                .into_any_element(),
            PickPreview::Ready(p) if !p.instructions.trim().is_empty() => {
                let state = self.instructions.sync("body", p.instructions.trim(), cx);
                tracked(
                    "skills-sh-instructions",
                    div().relative().flex().flex_col().text_color(t.ink).child(
                        markdown::view(&state, cx).mt(-markdown::lead(p.instructions.trim())),
                    ),
                )
                .into_any_element()
            }
            PickPreview::Ready(_) => div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child("SKILL.md has no instructions")
                .into_any_element(),
        };
        let rail = self.render_rail(&result, preview.as_ref(), cx);
        let id = format!("skills-sh-detail:{}/{}", result.source, result.skill_id);
        tracked(
            id,
            div().relative().size_full().child(detail_frame(
                header, tabs, body, rail, &self.wide, window, cx,
            )),
        )
        .into_any_element()
    }

    fn render_rail(
        &self,
        result: &SkillSearchResult,
        preview: Option<&SkillInstallPreview>,
        cx: &App,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let popularity = result.installs.map(|n| {
            rail_section(
                "Popularity",
                vec![rail_row("Installs", grouped(n), false, cx)],
                cx,
            )
        });
        let source = [
            Some(rail_row(
                "Repository",
                repo_link(&result.source, cx),
                true,
                cx,
            )),
            preview
                .filter(|p| !p.path.is_empty())
                .map(|p| rail_row("Path", p.path.clone(), true, cx)),
            preview.map(|p| {
                rail_row(
                    "Commit",
                    div()
                        .flex()
                        .gap(zpx(4.0))
                        .child(short_sha(&p.commit).to_string())
                        .child(div().text_color(t.ink_dim).child(p.git_ref.clone())),
                    true,
                    cx,
                )
            }),
        ];
        let contents = preview.map(|p| {
            let bytes: f64 = p.files.iter().map(|f| f.bytes).sum();
            let yes_no = |on: bool| if on { "Yes" } else { "No" };
            rail_section(
                "Contents",
                vec![
                    rail_row(
                        "Bundled",
                        format!(
                            "{} · {}",
                            plural(p.files.len(), "file"),
                            format_bytes(bytes)
                        ),
                        false,
                        cx,
                    ),
                    rail_row("Scripts", yes_no(p.flags.scripts), false, cx),
                    rail_row("Executables", yes_no(p.flags.executables), false, cx),
                    rail_row(
                        "Bash",
                        if p.flags.bash_allowed {
                            "Pre-approved"
                        } else {
                            "Asks"
                        },
                        false,
                        cx,
                    ),
                ],
                cx,
            )
        });
        [
            popularity,
            Some(rail_section(
                "Source",
                source.into_iter().flatten().collect(),
                cx,
            )),
            contents,
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let searching = self.searching();
        let shown = if searching {
            Some(&self.search.shown)
        } else {
            self.boards.get(view_key(self.view)).map(|b| &b.rows)
        };
        let rows: Vec<String> = shown
            .into_iter()
            .flatten()
            .map(|r| format!("{}/{}", r.source, r.skill_id))
            .collect();
        let pick = self.pick.as_ref().map(|p| {
            let (preview, name, files) = match &p.preview {
                PickPreview::Loading => ("loading", None, None),
                PickPreview::Ready(pr) => ("ready", Some(pr.name.clone()), Some(pr.files.len())),
                PickPreview::Failed(_) => ("failed", None, None),
            };
            json!({
                "id": format!("{}/{}", p.result.source, p.result.skill_id),
                "preview": preview,
                "name": name,
                "files": files,
                "installed": self.installed(&p.result, cx),
                "tab": if p.tab == Tab::Files { "files" } else { "instructions" },
            })
        });
        json!({
            "query": self.debounced,
            "searching": searching,
            "view": view_key(self.view),
            "rows": rows,
            "hasMore": !searching && self.boards.get(view_key(self.view)).is_some_and(|b| b.has_more),
            "pick": pick,
            "add": self.adding.as_ref().map(|(f, _)| f.read(cx).dump(cx)),
        })
    }
}

impl Render for SkillSourceBrowse {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self.render_list(cx);
        let detail = self.render_detail(window, cx);
        tracked("skills-sh", frame(list, detail, cx).relative())
    }
}
