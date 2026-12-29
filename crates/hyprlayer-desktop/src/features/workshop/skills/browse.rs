//! skills.sh (`SkillSourceBrowse.tsx`, `SkillSourceDetail.tsx`): the leaderboard, a search,
//! and a pick's preview with its add dialog. Nothing is fetched until this view shows.

use std::collections::{BTreeMap, BTreeSet};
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
use hyprlayer_core::skill_sources::skills_sh::{SkillSearchResult, SkillsShTopic, SkillsShView};
use hyprlayer_core::skill_sources::{SkillInstallPreview, SkillSourceInput};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::icon::Size as IconSize;
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use super::detail::{detail_frame, rail_row, rail_section, repo_link};
use super::filter::{self, FilterMenu, FilterMenuEvent, SkillsShFilter};
use super::install::{FlowEvent, InstallFlow, Mode, open_pick_dialog};
use super::widgets::{empty_note, preview_file_row, spinner};
use super::{Place, Refresh, grouped, short_sha, skill_folder};
use crate::error::UiError;
use crate::features::workshop::chrome::{
    Btn, Card, empty_state, error_note, frame, list_card_row, list_header, strip_tab, text_input,
};
use crate::format::{compact_count, format_bytes, plural};
use crate::services::Services;

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(300);
const OFFICIAL_AUTO_PAGES: u32 = 4;

/// One leaderboard's pages, as `useSkillLeaderboard` holds them.
#[derive(Default)]
struct Board {
    rows: Vec<SkillSearchResult>,
    pages: u32,
    has_more: bool,
    loading: bool,
    error: Option<UiError>,
    official_budget: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RemoteKey {
    Search(String),
    Topic(SkillsShTopic),
    Owner { owner: String, query: String },
}

impl RemoteKey {
    fn same_scope(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Search(_), Self::Search(_)) => true,
            (Self::Topic(a), Self::Topic(b)) => a == b,
            (Self::Owner { owner: a, .. }, Self::Owner { owner: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// A search's results; the last answered query's rows stay while the next one loads.
#[derive(Default)]
struct RemoteList {
    shown: Vec<SkillSearchResult>,
    answered: Option<RemoteKey>,
    loading: Option<RemoteKey>,
    error: Option<UiError>,
    seq: u64,
}

struct ListView<'a> {
    rows: Vec<SkillSearchResult>,
    error: Option<&'a UiError>,
    loading_list: bool,
    refreshing: bool,
    more: bool,
    loading_more: bool,
    empty: bool,
    board_backed: bool,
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

pub struct SkillSourceBrowse {
    services: Services,
    place: Place,
    refresh: Refresh,
    wide: Entity<bool>,
    input: Entity<InputState>,
    /// The query after its pause; two characters or more searches.
    debounced: String,
    filter: Option<SkillsShFilter>,
    filter_menu: Entity<FilterMenu>,
    topic_cache: BTreeMap<SkillsShTopic, Vec<SkillSearchResult>>,
    remote: RemoteList,
    board: Board,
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
        let filter_menu = cx.new(|cx| FilterMenu::new(window, cx));
        let connection = services.connection.clone();
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    match &this.filter {
                        Some(SkillsShFilter::Official) => this.on_official_query_change(cx),
                        Some(SkillsShFilter::Topic(_)) => {
                            this._debounce = None;
                            this.debounced = this.input.read(cx).value().trim().to_string();
                        }
                        None | Some(SkillsShFilter::Owner(_)) => this.schedule(cx),
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(
                &filter_menu,
                |this, _, event: &FilterMenuEvent, cx| match event {
                    FilterMenuEvent::Apply(filter) => this.set_filter(Some(filter.clone()), cx),
                    FilterMenuEvent::Clear => this.set_filter(None, cx),
                },
            ),
            cx.observe(&connection, |this, _, cx| {
                if !this.filters_supported(cx) && this.filter.is_some() {
                    this.set_filter(None, cx);
                }
                cx.notify();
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
            filter: None,
            filter_menu,
            topic_cache: BTreeMap::new(),
            remote: RemoteList::default(),
            board: Board::default(),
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

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        self.filter_menu.update(cx, |m, cx| m.dismiss(cx))
    }

    pub fn set_place(&mut self, place: Place, refresh: Refresh, cx: &mut Context<Self>) {
        self._skills_subscription = cx.observe(&refresh.skills, |_, _, cx| cx.notify());
        self.place = place;
        self.refresh = refresh;
        // A pick's preview carries the old scope's conflicts.
        if let Some(result) = self.pick.as_ref().map(|p| p.result.clone()) {
            self.choose(result, true, cx);
        }
        cx.notify();
    }

    fn filters_supported(&self, cx: &App) -> bool {
        self.services
            .connection
            .read(cx)
            .skills_sh_filters_supported()
    }

    fn local_filter_active(&self) -> bool {
        matches!(
            self.filter,
            Some(SkillsShFilter::Official | SkillsShFilter::Topic(_))
        )
    }

    fn searching(&self) -> bool {
        self.debounced.chars().count() >= 2
    }

    fn set_filter(&mut self, next: Option<SkillsShFilter>, cx: &mut Context<Self>) {
        self._debounce = None;
        self.debounced = self.input.read(cx).value().trim().to_string();
        if self.filter == next {
            cx.notify();
            return;
        }
        self.filter = next.clone();
        self.filter_menu.update(cx, |m, cx| m.set_active(next, cx));
        self.board.official_budget = 0;
        self.remote.shown.clear();
        self.remote.answered = None;
        self.sync_for_state(false, cx);
        cx.notify();
    }

    fn schedule(&mut self, cx: &mut Context<Self>) {
        self._debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.debounced = this.input.read(cx).value().trim().to_string();
                this.sync_for_state(false, cx);
                cx.notify();
            });
        }));
    }

    fn cancel_remote(&mut self) {
        self.remote.seq += 1;
        self.remote.loading = None;
        self.remote.error = None;
    }

    fn sync_for_state(&mut self, force: bool, cx: &mut Context<Self>) {
        match self.filter.clone() {
            None => {
                if self.searching() {
                    self.fetch_remote(RemoteKey::Search(self.debounced.clone()), force, cx);
                } else {
                    self.cancel_remote();
                    self.load_board(cx);
                }
            }
            Some(SkillsShFilter::Official) => {
                self.cancel_remote();
                self.ensure_official(cx);
            }
            Some(SkillsShFilter::Topic(topic)) => {
                if !force && self.topic_cache.contains_key(&topic) {
                    self.cancel_remote();
                } else {
                    self.fetch_remote(RemoteKey::Topic(topic), force, cx);
                }
            }
            Some(SkillsShFilter::Owner(owner)) => {
                let query = if self.searching() {
                    self.debounced.clone()
                } else {
                    String::new()
                };
                self.fetch_remote(RemoteKey::Owner { owner, query }, force, cx);
            }
        }
    }

    fn official_matches(&self, row: &SkillSearchResult) -> bool {
        row.is_official && filter::matches_query(row, &self.debounced)
    }

    fn on_official_query_change(&mut self, cx: &mut Context<Self>) {
        self.debounced = self.input.read(cx).value().trim().to_string();
        self.board.official_budget = 0;
        if self.board.rows.iter().any(|r| self.official_matches(r)) || !self.board.has_more {
            self._debounce = None;
            return;
        }
        self._debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this._debounce = None;
                if this.filter == Some(SkillsShFilter::Official) {
                    this.ensure_official(cx);
                }
                cx.notify();
            });
        }));
    }

    fn ensure_official(&mut self, cx: &mut Context<Self>) {
        if self.board.rows.iter().any(|r| self.official_matches(r)) {
            return;
        }
        if self.board.pages == 0 {
            self.board.official_budget = OFFICIAL_AUTO_PAGES.saturating_sub(1);
            self.load_board(cx);
        } else if self.board.loading {
            self.board.official_budget = OFFICIAL_AUTO_PAGES.saturating_sub(1);
        } else if self.board.has_more {
            self.board.official_budget = OFFICIAL_AUTO_PAGES.saturating_sub(1);
            self.load_page(cx);
        }
    }

    fn fetch_remote(&mut self, key: RemoteKey, force: bool, cx: &mut Context<Self>) {
        self.remote.seq += 1;
        let seq = self.remote.seq;
        if !force && self.remote.answered.as_ref() == Some(&key) && self.remote.error.is_none() {
            self.remote.loading = None;
            return;
        }
        if !self
            .remote
            .answered
            .as_ref()
            .is_some_and(|prev| prev.same_scope(&key))
        {
            self.remote.shown.clear();
            self.remote.answered = None;
        }
        self.remote.loading = Some(key.clone());
        self.remote.error = None;
        let asked = key.clone();
        cx.notify();
        self.services.call(
            move |c| async move {
                match key {
                    RemoteKey::Search(query) => c.search_skill_source(query).await,
                    RemoteKey::Topic(topic) => {
                        if !c.server_features().skills_sh_filters {
                            return Err(hyprlayer_proto::WireError::unsupported_command());
                        }
                        // server-compat: gated on skills_sh_filters
                        c.skill_topic_list(topic).await
                    }
                    RemoteKey::Owner { owner, query } => {
                        if !c.server_features().skills_sh_filters {
                            return Err(hyprlayer_proto::WireError::unsupported_command());
                        }
                        // server-compat: gated on skills_sh_filters
                        c.skill_owner_search(owner, query).await
                    }
                }
            },
            move |this: &mut Self, result, cx| {
                if this.remote.seq != seq {
                    return;
                }
                this.remote.loading = None;
                match result {
                    Ok(rows) => {
                        if let RemoteKey::Topic(topic) = asked {
                            this.topic_cache.insert(topic, rows.clone());
                        }
                        this.remote.shown = rows;
                        this.remote.answered = Some(asked);
                        this.remote.error = None;
                    }
                    Err(e) => {
                        if this.remote.answered.as_ref() != Some(&asked) {
                            this.remote.shown.clear();
                            this.remote.answered = None;
                        }
                        this.remote.error = Some(e);
                    }
                }
                cx.notify();
            },
            cx,
        );
    }

    /// The first page of the shown view, unless it's read or reading.
    fn load_board(&mut self, cx: &mut Context<Self>) {
        if self.board.pages > 0 || self.board.loading {
            return;
        }
        self.load_page(cx);
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        self.board.official_budget = if self.filter == Some(SkillsShFilter::Official) {
            OFFICIAL_AUTO_PAGES.saturating_sub(1)
        } else {
            0
        };
        self.load_page(cx);
    }

    fn load_page(&mut self, cx: &mut Context<Self>) {
        if self.board.loading {
            return;
        }
        self.board.loading = true;
        self.board.error = None;
        let page = self.board.pages;
        cx.notify();
        self.services.call(
            move |c| async move { c.skill_leaderboard(SkillsShView::AllTime, page).await },
            move |this: &mut Self, result, cx| {
                this.board.loading = false;
                if this.board.pages != page {
                    return;
                }
                match result {
                    Ok(next) => {
                        let mut seen: BTreeSet<(String, String)> = this
                            .board
                            .rows
                            .iter()
                            .map(|r| (r.source.clone(), r.skill_id.clone()))
                            .collect();
                        let before_matching = this
                            .board
                            .rows
                            .iter()
                            .filter(|r| this.official_matches(r))
                            .count();
                        this.board.rows.extend(
                            next.skills
                                .into_iter()
                                .filter(|r| seen.insert((r.source.clone(), r.skill_id.clone()))),
                        );
                        let added_matching = this
                            .board
                            .rows
                            .iter()
                            .filter(|r| this.official_matches(r))
                            .count()
                            .saturating_sub(before_matching);
                        this.board.pages = page + 1;
                        this.board.has_more = next.has_more;
                        if this.filter == Some(SkillsShFilter::Official)
                            && added_matching == 0
                            && this.board.has_more
                            && this.board.official_budget > 0
                        {
                            this.board.official_budget -= 1;
                            this.load_page(cx);
                            return;
                        }
                        this.board.official_budget = 0;
                    }
                    Err(e) => {
                        this.board.official_budget = 0;
                        this.board.error = Some(e);
                    }
                }
                cx.notify();
            },
            cx,
        );
    }

    fn current_list(&self) -> ListView<'_> {
        match &self.filter {
            None if !self.searching() => {
                let rows = self.board.rows.clone();
                let error = self.board.error.as_ref();
                let loading_list = self.board.loading && self.board.pages == 0;
                ListView {
                    empty: self.board.pages > 0
                        && rows.is_empty()
                        && error.is_none()
                        && !self.board.loading,
                    more: self.board.has_more,
                    loading_more: self.board.loading && self.board.pages > 0,
                    rows,
                    error,
                    loading_list,
                    refreshing: false,
                    board_backed: true,
                }
            }
            None | Some(SkillsShFilter::Owner(_)) => {
                let rows = self.remote.shown.clone();
                let error = self.remote.error.as_ref();
                let loading_list = self.remote.loading.is_some() && rows.is_empty();
                let refreshing = self.remote.loading.is_some() && !rows.is_empty();
                ListView {
                    empty: rows.is_empty()
                        && error.is_none()
                        && self.remote.loading.is_none()
                        && self.remote.answered.is_some()
                        && !loading_list,
                    rows,
                    error,
                    loading_list,
                    refreshing,
                    more: false,
                    loading_more: false,
                    board_backed: false,
                }
            }
            Some(SkillsShFilter::Official) => {
                let rows: Vec<SkillSearchResult> = self
                    .board
                    .rows
                    .iter()
                    .filter(|r| self.official_matches(r))
                    .cloned()
                    .collect();
                let error = self.board.error.as_ref();
                let pending = self._debounce.is_some() && rows.is_empty() && self.board.has_more;
                let loading_list = (self.board.loading || pending) && rows.is_empty();
                ListView {
                    empty: self.board.pages > 0
                        && rows.is_empty()
                        && error.is_none()
                        && !self.board.loading
                        && !pending,
                    more: self.board.has_more && !loading_list,
                    loading_more: self.board.loading && !rows.is_empty(),
                    rows,
                    error,
                    loading_list,
                    refreshing: false,
                    board_backed: true,
                }
            }
            Some(SkillsShFilter::Topic(topic)) => match self.topic_cache.get(topic) {
                Some(cached) => {
                    let rows: Vec<SkillSearchResult> = cached
                        .iter()
                        .filter(|r| filter::matches_query(r, &self.debounced))
                        .cloned()
                        .collect();
                    ListView {
                        empty: rows.is_empty(),
                        rows,
                        error: None,
                        loading_list: false,
                        refreshing: false,
                        more: false,
                        loading_more: false,
                        board_backed: false,
                    }
                }
                None => ListView {
                    rows: Vec::new(),
                    error: self.remote.error.as_ref(),
                    loading_list: self.remote.loading.is_some(),
                    refreshing: false,
                    more: false,
                    loading_more: false,
                    empty: false,
                    board_backed: false,
                },
            },
        }
    }

    fn installed(&self, r: &SkillSearchResult, cx: &App) -> bool {
        self.refresh.skills.read(cx).last().is_some_and(|all| {
            all.iter().any(|s| {
                s.origin
                    .as_ref()
                    .is_some_and(|o| o.repo.eq_ignore_ascii_case(&r.source))
                    && skill_folder(s) == r.skill_id
            })
        })
    }

    fn choose(&mut self, result: SkillSearchResult, force: bool, cx: &mut Context<Self>) {
        if !force
            && self.pick.as_ref().is_some_and(|p| {
                same(&p.result, &result) && !matches!(p.preview, PickPreview::Failed(_))
            })
        {
            return;
        }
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
            self.choose(result, true, cx);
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
        let closed = move |spent: bool, _: &mut Window, cx: &mut App| {
            let _ = browse.update(cx, |b, cx| {
                if b.adding.take().is_some() {
                    if spent {
                        b.preview_again(cx);
                    } else {
                        cx.notify();
                    }
                }
            });
        };
        open_pick_dialog(flow, closed, window, cx);
        cx.notify();
    }

    fn empty_text(&self) -> String {
        let empty_query = if self.local_filter_active() || self.searching() {
            self.debounced.as_str()
        } else {
            ""
        };
        let partial_read = (self.filter == Some(SkillsShFilter::Official)
            && self.board.has_more
            && !self.board.rows.is_empty())
        .then_some(self.board.rows.len());
        filter::empty_text(self.filter.as_ref(), empty_query, partial_read)
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let view = self.current_list();
        let top_error = (!view.board_backed || view.rows.is_empty())
            .then_some(view.error)
            .flatten();
        let bottom_error = (view.board_backed && !view.rows.is_empty())
            .then_some(view.error)
            .flatten();
        let retry_board = view.board_backed;
        let top_note = top_error.map(|e| {
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap(zpx(8.0))
                .child(error_note("skills-sh-error", e, None, cx))
                .when(!view.loading_list, |el| {
                    el.child(
                        Btn::new("skills-sh-list-retry", "Try again")
                            .small()
                            .render(
                                cx.listener(move |this, _, _, cx| {
                                    if retry_board {
                                        this.load_more(cx);
                                    } else {
                                        this.sync_for_state(true, cx);
                                    }
                                }),
                                cx,
                            ),
                    )
                })
        });
        let bottom_note = bottom_error.map(|e| {
            div()
                .mt(zpx(8.0))
                .child(error_note("skills-sh-error", e, None, cx))
        });
        let picked = self.pick.as_ref().map(|p| p.result.clone());
        let cards: Vec<AnyElement> = view
            .rows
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
                    list_card_row(SharedString::from(id), card, on, cx).on_click(
                        cx.listener(move |this, _, _, cx| this.choose(pick.clone(), false, cx)),
                    ),
                )
                .into_any_element()
            })
            .collect();
        let empty_text = self.empty_text();
        let has_filter = self.filter.is_some();
        let header_title = if has_filter {
            "skills.sh"
        } else if self.searching() {
            "skills.sh · Search"
        } else {
            "skills.sh · All time"
        };
        let filters_supported = self.filters_supported(cx);
        let header_trailing = (view.refreshing || filters_supported).then(|| {
            div()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .when(view.refreshing, |el| {
                    el.child(tracked(
                        "skills-sh-searching",
                        div()
                            .relative()
                            .flex()
                            .items_center()
                            .child(hyprlayer_ui::icon::spinner(IconSize::Xs, t.ink_dim)),
                    ))
                })
                .when(filters_supported, |el| el.child(self.filter_menu.clone()))
                .into_any_element()
        });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(list_header(header_title, header_trailing, cx))
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(t.edge)
                    .p(zpx(12.0))
                    .child(tracked(
                        "skills-sh-search",
                        div().relative().child(text_input(&self.input, cx)),
                    )),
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
                    .children(top_note)
                    .when(view.loading_list, |el| {
                        el.child(tracked("skills-sh-loading", spinner(cx).relative()))
                    })
                    .children(cards)
                    .when(view.empty, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(zpx(8.0))
                                .child(empty_note(empty_text, cx))
                                .when(has_filter, |el| {
                                    el.child(
                                        div().ml(zpx(2.0)).flex().child(
                                            Btn::new("skills-sh-clear-filter", "Clear filter")
                                                .small()
                                                .render(
                                                    cx.listener(|this, _, _, cx| {
                                                        this.set_filter(None, cx)
                                                    }),
                                                    cx,
                                                ),
                                        ),
                                    )
                                }),
                        )
                    })
                    .children(bottom_note)
                    .when(view.more, |el| {
                        el.child(
                            div().mt(zpx(8.0)).flex().child(
                                Btn::new("skills-sh-more", "Load more")
                                    .small()
                                    .busy(view.loading_more)
                                    .render(cx.listener(|this, _, _, cx| this.load_more(cx)), cx)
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
                                .flex_wrap()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(
                                    div()
                                        .min_w_0()
                                        .max_w_full()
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
            PickPreview::Loading => {
                tracked("skills-sh-preview-loading", spinner(cx).relative()).into_any_element()
            }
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
        let view = self.current_list();
        let rows: Vec<String> = view
            .rows
            .iter()
            .map(|r| format!("{}/{}", r.source, r.skill_id))
            .collect();
        let loading = view.loading_list || view.refreshing || view.loading_more;
        let error = view.error.map(|e| {
            json!({
                "code": e.code,
                "message": e.message,
                "remedy": e.remedy,
            })
        });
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
            "searching": self.searching(),
            "view": SkillsShView::AllTime.as_str(),
            "filter": self.filter.as_ref().map(SkillsShFilter::dump),
            "filterSupported": self.filters_supported(cx),
            "filterMenu": self.filter_menu.read(cx).dump(cx),
            "loading": loading,
            "error": error,
            "rows": rows,
            "hasMore": view.more,
            "emptyText": view.empty.then(|| self.empty_text()),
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
