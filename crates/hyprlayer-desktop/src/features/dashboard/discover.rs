//! `DiscoverDialog`: the user's GitHub repositories (`list_recent_repos`) by owner, filtered, each
//! marked when a project's origin already is it. A pick hands its URL to the Add project seam.

use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::DateTime;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, percentage, uniform_list, Animation, AnimationExt as _, AnyElement, App, AppContext as _,
    Context, CursorStyle, Div, Entity, FocusHandle, Focusable as _, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollStrategy,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, Subscription,
    TextRun, Transformation, UniformListScrollHandle, WeakEntity, Window,
};
use gpui_component::{FocusableExt as _, WindowExt as _};
use hyprlayer_core::repos::GithubRepo;
use hyprlayer_core::runtime::projects::{BootstrapResult, ProjectView};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::rows::Tier;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};

use super::{add_project, model, now_ms, Mode};
use crate::connection::{Connection, Focused};
use crate::io::Io;
use crate::navigation::Navigation;
use crate::query::Query;

/// `useRecentRepos`' `staleTime`.
const STALE_MS: f64 = 5.0 * 60_000.0;

/// `github.ts`'s `URL_REF` and `BARE_REF`, ASCII-only as JS's `\w` is.
static URL_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i-u)(?:^|[@/])github\.com[/:]([\w.-]+)/([\w.-]+?)(?:\.git)?/?$")
        .expect("URL_REF")
});
static BARE_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)^([\w.-]+)/([\w.-]+)$").expect("BARE_REF"));

/// `githubRepoRef` as a lowercased `owner/name`.
fn github_ref(source: &str) -> Option<String> {
    let s = source.trim();
    let caps = URL_REF.captures(s).or_else(|| BARE_REF.captures(s))?;
    Some(format!("{}/{}", &caps[1], &caps[2]).to_lowercase())
}

/// `splitRef`: at the first slash; with none, it is all name.
fn split_ref(name_with_owner: &str) -> (&str, &str) {
    name_with_owner
        .split_once('/')
        .unwrap_or(("", name_with_owner))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Owner {
    pub name: String,
    pub count: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    pub name_with_owner: String,
    pub owner: String,
    pub name: String,
    pub description: Option<String>,
    pub private: bool,
    pub url: String,
    pub cloned: bool,
    /// The last push as `formatCompactAge`; empty when gh gave none.
    pub age: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Body {
    Loading,
    /// gh found nothing, or isn't signed in.
    Empty,
    NoMatch {
        filter: String,
    },
    Rows {
        repos: Vec<Repo>,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub total: usize,
    pub owners: Vec<Owner>,
    /// `None` is All.
    pub owner: Option<String>,
    pub body: Body,
    /// The owner's repos before the filter, which the footer counts.
    pub scoped: usize,
    pub cloned: usize,
    pub fetching: bool,
    pub sync: String,
}

pub struct Inputs<'a> {
    /// `None` until the first read lands.
    pub repos: Option<&'a [GithubRepo]>,
    pub fetching: bool,
    pub synced: Option<f64>,
    pub projects: &'a [ProjectView],
    pub owner: Option<&'a str>,
    pub filter: &'a str,
    pub now: f64,
}

/// Count-descending; a tie keeps first appearance, as `Array.prototype.sort` is stable.
fn owners(all: &[GithubRepo]) -> Vec<Owner> {
    let mut owners = all.iter().map(|r| split_ref(&r.name_with_owner).0).fold(
        Vec::<Owner>::new(),
        |mut out, name| {
            match out.iter_mut().find(|o| o.name == name) {
                Some(seen) => seen.count += 1,
                None => out.push(Owner {
                    name: name.to_string(),
                    count: 1,
                }),
            }
            out
        },
    );
    owners.sort_by_key(|o| std::cmp::Reverse(o.count));
    owners
}

fn repo(r: &GithubRepo, cloned: bool, now: f64) -> Repo {
    let (owner, name) = split_ref(&r.name_with_owner);
    let pushed = (r.pushed_at.as_deref())
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp_millis() as f64);
    Repo {
        name_with_owner: r.name_with_owner.clone(),
        owner: owner.to_string(),
        name: name.to_string(),
        description: r.description.clone(),
        private: r.private,
        url: r.url.clone(),
        cloned,
        age: pushed.map_or_else(String::new, |at| model::compact_age(at, now)),
    }
}

/// What the dialog shows. An owner a refresh retired comes back `None`, which the caller stores.
pub fn listing(i: &Inputs) -> Listing {
    let all = i.repos.unwrap_or_default();
    let cloned: HashSet<String> = (i.projects.iter())
        .filter_map(|p| p.origin_url.as_deref())
        .filter_map(github_ref)
        .collect();
    let is_cloned = |r: &GithubRepo| cloned.contains(&r.name_with_owner.to_lowercase());
    let owners = owners(all);
    let owner = i.owner.filter(|o| owners.iter().any(|x| x.name == *o));
    let scoped: Vec<&GithubRepo> = all
        .iter()
        .filter(|r| owner.is_none_or(|o| split_ref(&r.name_with_owner).0 == o))
        .collect();
    let needle = i.filter.trim().to_lowercase();
    let matches = |r: &&&GithubRepo| {
        needle.is_empty()
            || r.name_with_owner.to_lowercase().contains(&needle)
            || (r.description.as_deref().unwrap_or_default())
                .to_lowercase()
                .contains(&needle)
    };
    let body = if i.repos.is_none() && i.fetching {
        Body::Loading
    } else if all.is_empty() {
        Body::Empty
    } else {
        let repos: Vec<Repo> = (scoped.iter())
            .filter(matches)
            .map(|r| repo(r, is_cloned(r), i.now))
            .collect();
        if repos.is_empty() {
            Body::NoMatch {
                filter: i.filter.to_string(),
            }
        } else {
            Body::Rows { repos }
        }
    };
    let sync = match (i.fetching, i.synced) {
        (true, _) => "Syncing…".to_string(),
        (false, Some(at)) => format!("Synced {}", model::relative_time(at, i.now)),
        (false, None) => "Never synced".to_string(),
    };
    Listing {
        total: all.len(),
        owner: owner.map(str::to_string),
        body,
        scoped: scoped.len(),
        cloned: scoped.iter().filter(|r| is_cloned(r)).count(),
        fetching: i.fetching,
        sync,
        owners,
    }
}

/// Signed out and a failed `gh` call both read as an empty list, so an empty one is never fresh.
fn fresh(repos: Option<&[GithubRepo]>, synced: Option<f64>, now: f64) -> bool {
    repos.is_some_and(|r| !r.is_empty()) && synced.is_some_and(|at| now - at < STALE_MS)
}

/// `useRecentRepos`' cache: kept across opens, read again once older than its `staleTime`.
pub struct Recents {
    connection: Entity<Connection>,
    io: Io,
    repos: Option<Vec<GithubRepo>>,
    /// `dataUpdatedAt`.
    synced: Option<f64>,
    fetching: bool,
    /// A read asked for with no server connected (its `force`); the next connection runs it.
    waiting: Option<bool>,
    fetches: u64,
    _connection: Subscription,
}

impl Recents {
    pub fn new(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let _connection = cx.observe(&connection, |this: &mut Self, connection, cx| {
            if connection.read(cx).client().is_some() {
                if let Some(force) = this.waiting.take() {
                    this.want(force, cx);
                }
            }
        });
        Self {
            _connection,
            waiting: None,
            connection,
            io,
            repos: None,
            synced: None,
            fetching: false,
            fetches: 0,
        }
    }

    /// Reads unless one is in flight or, short of `force` (Refresh), the last read is fresh.
    pub fn want(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.fetching || (!force && fresh(self.repos.as_deref(), self.synced, now_ms())) {
            return;
        }
        let Some(client) = self.connection.read(cx).client() else {
            self.waiting = Some(force);
            return cx.notify();
        };
        self.fetching = true;
        self.fetches += 1;
        let landed = self
            .io
            .spawn(async move { client.list_recent_repos().await });
        cx.spawn(async move |this, cx| {
            let read = landed.await;
            let _ = this.update(cx, |this, cx| {
                this.fetching = false;
                // A failed refresh keeps the list and its time, as react-query does.
                if let Ok(Ok(repos)) = read {
                    this.repos = Some(repos);
                    this.synced = Some(now_ms());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn dump(&self) -> Value {
        json!({
            "fetches": self.fetches,
            "fetching": self.fetching,
            "waiting": self.waiting.is_some(),
            "repos": self.repos.as_ref().map(Vec::len),
        })
    }
}

pub struct Discover {
    nav: WeakEntity<Navigation>,
    recents: Entity<Recents>,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    filter: Entity<InputState>,
    /// Takes a click outside the filter, so Escape still reaches the dialog as `useEscape` does.
    focus: FocusHandle,
    /// Focus sat inside the dialog at the last frame, for the dump.
    focus_within: bool,
    owner: Option<String>,
    /// The row under the pointer, which trades its age for "Clone…".
    hovered: Option<String>,
    /// What the last frame painted, for the dump and memoized across hover re-renders.
    shown: Option<Rc<Listing>>,
    shown_filter: String,
    shown_minute: u64,
    listing_rev: u64,
    shown_rev: u64,
    owners_scroll: UniformListScrollHandle,
    repos_scroll: UniformListScrollHandle,
    #[cfg(test)]
    now_override: Option<f64>,
    #[cfg(test)]
    listing_computes: u64,
    #[cfg(test)]
    built_repo_rows: Cell<usize>,
    _subscriptions: Vec<Subscription>,
}

/// Opens the dialog; a fresh one each time, so the filter and owner start over as `close()` resets them.
pub fn open(nav: &mut Navigation, window: &mut Window, cx: &mut Context<Navigation>) {
    let (recents, bootstrap) = {
        let d = nav.dashboard.read(cx);
        (d.recents.clone(), d.bootstrap.clone())
    };
    recents.update(cx, |r, cx| r.want(false, cx));
    let me = cx.weak_entity();
    let view = cx.new(|cx| Discover::new(me, recents, bootstrap, window, cx));
    nav.dashboard
        .update(cx, |d, _| d.discover = Some(view.downgrade()));
    let first = Rc::new(Cell::new(true));
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            let focus = view.read(cx).filter.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        sized(dialog, Size::X4, window)
            .centered()
            .close_button(false)
            .p_0()
            .h(zpx(600.0))
            .rounded(zpx(5.0))
            .bg(tokens(cx).panel)
            // `content`, not `child`: children sit in a scroll box that lets a long list grow the
            // panel, where Tauri's `scroll={false}` scrolls the list alone.
            .content({
                let view = view.clone();
                move |content, _, _| content.min_h_0().child(view.clone())
            })
    });
}

impl Discover {
    fn new(
        nav: WeakEntity<Navigation>,
        recents: Entity<Recents>,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter repositories…"));
        let connection = recents.read(cx).connection.clone();
        let subscriptions = vec![
            cx.subscribe(&connection, |this: &mut Self, _, _: &Focused, cx| {
                this.recents.update(cx, |r, cx| r.want(false, cx))
            }),
            cx.subscribe(&filter, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.listing_rev += 1;
                    this.repos_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            }),
            cx.observe(&recents, |this, _, cx| {
                this.listing_rev += 1;
                cx.notify();
            }),
            cx.observe(&bootstrap, |this, _, cx| {
                this.listing_rev += 1;
                cx.notify();
            }),
        ];
        Self {
            nav,
            recents,
            bootstrap,
            filter,
            focus: cx.focus_handle(),
            focus_within: false,
            owner: None,
            hovered: None,
            shown: None,
            shown_filter: String::new(),
            shown_minute: 0,
            listing_rev: 1,
            shown_rev: 0,
            owners_scroll: UniformListScrollHandle::new(),
            repos_scroll: UniformListScrollHandle::new(),
            #[cfg(test)]
            now_override: None,
            #[cfg(test)]
            listing_computes: 0,
            #[cfg(test)]
            built_repo_rows: Cell::new(0),
            _subscriptions: subscriptions,
        }
    }

    fn clock_ms(&self) -> f64 {
        #[cfg(test)]
        if let Some(now) = self.now_override {
            return now;
        }
        now_ms()
    }

    fn ensure_listing(&mut self, cx: &App) -> Rc<Listing> {
        let filter = self.filter.read(cx).value().to_string();
        let now = self.clock_ms();
        let minute = (now.max(0.0) / 60_000.0) as u64;
        if self.shown_rev == self.listing_rev
            && self.shown_filter == filter
            && self.shown_minute == minute
        {
            if let Some(shown) = &self.shown {
                return shown.clone();
            }
        }
        let l = {
            let recents = self.recents.read(cx);
            let boot = self.bootstrap.read(cx).last();
            listing(&Inputs {
                repos: recents.repos.as_deref(),
                fetching: recents.fetching || recents.waiting.is_some(),
                synced: recents.synced,
                projects: boot.map_or(&[][..], |b| b.projects.as_slice()),
                owner: self.owner.as_deref(),
                filter: &filter,
                now,
            })
        };
        // Stored, so a later refresh that brings the owner back doesn't select it again.
        self.owner = l.owner.clone();
        let shown = Rc::new(l);
        self.shown = Some(shown.clone());
        self.shown_filter = filter;
        self.shown_minute = minute;
        self.shown_rev = self.listing_rev;
        #[cfg(test)]
        {
            self.listing_computes += 1;
        }
        shown
    }

    pub fn dump(&self) -> Value {
        let mut dump = json!(self.shown.as_deref());
        dump["focusWithin"] = json!(self.focus_within);
        dump
    }

    fn rail(&self, l: &Rc<Listing>, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let listing = l.clone();
        let count = 1 + l.owners.len();
        let owners = uniform_list(
            "discover:owners",
            count,
            cx.processor(move |_this, range: Range<usize>, _, cx| {
                let t = tokens(cx);
                let org = |owner: Option<String>,
                           active: bool,
                           count: usize,
                           lead: AnyElement,
                           name: String| {
                    // A login can't start with `-`, so All's id can't collide with an owner's.
                    let key = format!("discover:owner:{}", owner.as_deref().unwrap_or("-all"));
                    let el = keeps_focus(div().id(SharedString::from(key.clone())))
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(zpx(8.0))
                        .rounded(zpx(6.0))
                        .px(zpx(10.0))
                        .py(zpx(6.0))
                        .typed(Type::Body)
                        .cursor_pointer()
                        .map(|el| {
                            if active {
                                el.bg(t.panel_2)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.ink)
                            } else {
                                el.text_color(t.ink_dim).hover(move |s| s.bg(t.panel_2))
                            }
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.owner != owner {
                                this.owner = owner.clone();
                                this.listing_rev += 1;
                                this.repos_scroll.scroll_to_item(0, ScrollStrategy::Top);
                                cx.notify();
                            }
                        }))
                        .child(lead)
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .child(
                            div()
                                .flex_none()
                                .typed(Type::UiSm)
                                .when(active, |el| el.font_weight(FontWeight::MEDIUM))
                                .text_color(t.ink_dim)
                                .child(count.to_string()),
                        );
                    div().pb(zpx(2.0)).child(tracked(key, el))
                };
                range
                    .filter_map(|ix| {
                        if ix == 0 {
                            Some(org(
                                None,
                                listing.owner.is_none(),
                                listing.total,
                                icon(Key::Globe, IconSize::Md).into_any_element(),
                                "All".into(),
                            ))
                        } else {
                            let o = listing.owners.get(ix - 1)?;
                            Some(org(
                                Some(o.name.clone()),
                                listing.owner.as_deref() == Some(o.name.as_str()),
                                o.count,
                                avatar(&o.name, 16.0, t).into_any_element(),
                                o.name.clone(),
                            ))
                        }
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .track_scroll(&self.owners_scroll);
        let recents = self.recents.clone();
        let refresh = keeps_focus(div().id("discover:refresh"))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(6.0))
            .rounded(zpx(3.0))
            .px(zpx(10.0))
            .py(zpx(6.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .map(|el| {
                if l.fetching {
                    el.child(spinner(t, cx))
                } else {
                    el.cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(move |_, _, cx| recents.update(cx, |r, cx| r.want(true, cx)))
                        .child(icon(Key::Sync, IconSize::Sm))
                }
            })
            .child(l.sync.clone());
        div()
            .flex()
            .flex_none()
            .flex_col()
            .w(zpx(208.0))
            .border_r_1()
            .border_color(t.edge)
            .bg(t.surface)
            .px(zpx(12.0))
            .py(zpx(16.0))
            .child(tracked(
                "discover:title",
                div()
                    .relative()
                    .px(zpx(10.0))
                    .pt(zpx(4.0))
                    .pb(zpx(14.0))
                    .typed(Type::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .child("Discover repositories"),
            ))
            .child(
                div()
                    .px(zpx(10.0))
                    .pb(zpx(6.0))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child("ORGANIZATIONS"),
            )
            .child(owners)
            .child(tracked("discover:refresh", refresh))
    }

    fn header(&self, t: Tokens, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.filter.read(cx).focus_handle(cx).is_focused(window);
        let input = Input::new(&self.filter)
            .focus_ring(false)
            .rounded(zpx(3.0))
            .bg(t.panel_2)
            .border_color(if focused {
                t.ink_dim.opacity(0.7)
            } else {
                t.edge
            })
            .px(zpx(10.0))
            .pl(zpx(32.0))
            .text_size(Type::Body.size());
        let glass = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(zpx(10.0))
            .flex()
            .items_center()
            .text_color(if focused { t.ink } else { t.ink_dim })
            .child(icon(Key::Search, IconSize::Sm));
        let close = keeps_focus(div().id("discover:close"))
            .relative()
            .flex()
            .flex_none()
            .size(zpx(32.0))
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
            .on_click(|_, window, cx| window.close_dialog(cx))
            .child(icon(Key::Close, IconSize::Sm));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .px(zpx(20.0))
            .py(zpx(16.0))
            .child(tracked(
                "discover:filter",
                div().relative().flex_1().child(input).child(glass),
            ))
            .child(tracked("discover:close", close))
    }

    fn list(&self, l: &Rc<Listing>, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        let note = |id: &'static str, el: AnyElement| {
            div()
                .id("discover:list")
                .flex()
                .flex_1()
                .min_h_0()
                .flex_col()
                .overflow_y_scroll()
                .px(zpx(12.0))
                .py(zpx(8.0))
                .child(tracked(
                    id,
                    div()
                        .relative()
                        .px(zpx(10.0))
                        .py(zpx(24.0))
                        .typed(Type::Body)
                        .text_color(t.ink_dim)
                        .child(el),
                ))
                .into_any_element()
        };
        match &l.body {
            Body::Loading => note(
                "discover:loading",
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(spinner(t, cx))
                    .child("Loading your GitHub repositories…")
                    .into_any_element(),
            ),
            Body::Empty => note("discover:empty", signed_out(t)),
            Body::NoMatch { filter } => note(
                "discover:no-match",
                div()
                    .text_center()
                    .child(format!("No repositories match “{filter}”."))
                    .into_any_element(),
            ),
            Body::Rows { repos } => {
                let listing = l.clone();
                uniform_list(
                    "discover:list",
                    repos.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        let t = tokens(cx);
                        let Body::Rows { repos } = &listing.body else {
                            return Vec::new();
                        };
                        #[cfg(test)]
                        this.built_repo_rows
                            .set(this.built_repo_rows.get() + range.len());
                        range
                            .filter_map(|ix| repos.get(ix))
                            .map(|r| div().pb(zpx(2.0)).child(this.repo_row(r, t, cx)))
                            .collect()
                    }),
                )
                .flex_1()
                .min_h_0()
                .px(zpx(12.0))
                .py(zpx(8.0))
                .track_scroll(&self.repos_scroll)
                .into_any_element()
            }
        }
    }

    fn repo_row(&self, r: &Repo, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("discover:repo:{}", r.name_with_owner);
        let at = r.owner.len() + 1;
        let name = StyledText::new(format!("{}/{}", r.owner, r.name)).with_highlights([(
            at..at + r.name.len(),
            HighlightStyle {
                color: Some(t.ink),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )]);
        let title = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_baseline()
            .gap(zpx(8.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .child(
                div()
                    .flex_none()
                    .typed(Type::Body)
                    .text_color(t.ink_dim)
                    .child(name),
            )
            .when_some(r.description.clone().filter(|d| !d.is_empty()), |el, d| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(d),
                )
            });
        let meta = |text: String| {
            div()
                .flex_none()
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .child(text)
        };
        // Off `rows::row`: its hover can't be withdrawn from a disabled row.
        let el = keeps_focus(div().id(SharedString::from(key.clone())))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(Tier::Standard.height())
            .gap(zpx(12.0))
            .rounded(zpx(6.0))
            .px(zpx(12.0))
            .child(avatar(&r.owner, 22.0, t))
            .child(title)
            .when(r.private, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Lock, IconSize::Xs)),
                )
            });
        let el = if r.cloned {
            el.opacity(0.6)
                .cursor(CursorStyle::OperationNotAllowed)
                .child(meta("Cloned".into()))
        } else {
            let (nav, url) = (self.nav.clone(), r.url.clone());
            let name = r.name_with_owner.clone();
            let trail = if self.hovered.as_deref() == Some(r.name_with_owner.as_str()) {
                tracked(
                    format!("{key}:clone"),
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(zpx(6.0))
                        .typed(Type::Ui)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink)
                        .child(icon(Key::Download, IconSize::Xs))
                        .child("Clone…"),
                )
            } else {
                tracked(format!("{key}:age"), meta(r.age.clone()).relative())
            };
            el.cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.5)))
                // State, not `group_hover`: a hidden child can't be tracked, and the swap reflows the row.
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    match (*hovered, &this.hovered) {
                        (true, _) => this.hovered = Some(name.clone()),
                        // A leave that lands after the next row's enter clears nothing.
                        (false, Some(h)) if *h == name => this.hovered = None,
                        _ => return,
                    }
                    cx.notify();
                }))
                // Discover closes first: `close_dialog` takes the topmost, which would be Add project.
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let _ = nav.update(cx, |n, cx| {
                        add_project(n, Mode::Clone, Some(url.clone()), window, cx)
                    });
                })
                .child(trail)
        };
        tracked(key, el).into_any_element()
    }
}

impl Render for Discover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let l = self.ensure_listing(cx);
        let noun = if l.scoped == 1 {
            "repository"
        } else {
            "repositories"
        };
        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(t.edge)
            .px(zpx(20.0))
            .py(zpx(10.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(tracked(
                "discover:count",
                div().relative().child(format!("{} {noun}", l.scoped)),
            ))
            .when(l.cloned > 0, |el| {
                el.child(tracked(
                    "discover:cloned",
                    div()
                        .relative()
                        .child(format!("{} already cloned", l.cloned)),
                ))
            });
        let list = self.list(&l, t, cx);
        let page = div()
            .id("discover")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(t.panel)
            .child(self.rail(&l, t, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .child(self.header(t, window, cx))
                    .child(list)
                    .child(footer),
            );
        self.focus_within = self.focus.contains_focused(window, cx);
        tracked("discover", page)
    }
}

/// WebKit's buttons take no focus on a click, so the filter keeps it; elsewhere the root takes it.
fn keeps_focus(el: Stateful<Div>) -> Stateful<Div> {
    el.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}

/// `RepoAvatar`'s letter tile; GPUI fetches no owner picture.
fn avatar(name: &str, size: f32, t: Tokens) -> impl IntoElement {
    let letter = (name.trim().chars().next())
        .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
    div()
        .flex_none()
        .size(zpx(size))
        .rounded(zpx(4.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(t.edge)
        .text_size(zpx((size * 0.5).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink_dim)
        .child(letter)
}

/// `Spinner size="sm"`: `animate-spin`, a turn a second, still under reduced motion.
fn spinner(t: Tokens, cx: &App) -> impl IntoElement {
    let glyph = icon(Key::Loading, IconSize::Sm);
    div()
        .flex()
        .text_color(t.ink_dim)
        .child(if cx.reduce_motion() {
            glyph.into_any_element()
        } else {
            glyph
                .with_animation(
                    "spin",
                    Animation::new(Duration::from_secs(1)).repeat(),
                    |icon, turn| icon.transform(Transformation::rotate(percentage(turn))),
                )
                .into_any_element()
        })
}

/// One centred paragraph with `gh auth login` in mono.
fn signed_out(t: Tokens) -> AnyElement {
    let parts = [
        ("No repositories found. Sign in with ", fonts::SANS),
        ("gh auth login", fonts::MONO),
        (" to browse yours here, then refresh.", fonts::SANS),
    ];
    let runs = (parts.iter())
        .map(|(text, family)| TextRun {
            len: text.len(),
            font: gpui::font(*family),
            color: t.ink_dim,
            background_color: None,
            underline: None,
            strikethrough: None,
        })
        .collect();
    let text: String = parts.iter().map(|(text, _)| *text).collect();
    div()
        .text_center()
        .child(StyledText::new(text).with_runs(runs))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size, TestAppContext};
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;

    #[test]
    fn only_a_recent_list_with_repositories_is_served_without_a_read() {
        let listed = [GithubRepo {
            name_with_owner: "e2e/aurora".into(),
            description: None,
            url: "https://github.com/e2e/aurora".into(),
            pushed_at: None,
            private: false,
        }];
        assert!(fresh(Some(&listed), Some(0.0), STALE_MS - 1.0));
        assert!(!fresh(Some(&listed), Some(0.0), STALE_MS));
        assert!(!fresh(Some(&[]), Some(0.0), 1.0));
        assert!(!fresh(None, None, 1.0));
    }

    fn many_repos(n: usize) -> Vec<GithubRepo> {
        (0..n)
            .map(|i| GithubRepo {
                name_with_owner: format!("org-{}/repo-{i:03}", i % 5),
                description: Some(format!("Repository number {i}")),
                url: format!("https://github.com/org-{}/repo-{i:03}", i % 5),
                pushed_at: Some("2026-01-15T12:00:00Z".into()),
                private: i % 3 == 0,
            })
            .collect()
    }

    struct EmptyRoot;
    impl Render for EmptyRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn setup_discover(
        repos: Vec<GithubRepo>,
        cx: &mut TestAppContext,
    ) -> (Entity<Discover>, &mut gpui::VisualTestContext) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hl-discover-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let (_, vcx) = cx.add_window_view(|_, _| EmptyRoot);
        let view = vcx.update(|window, cx| {
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let recents = cx.new(|cx| {
                let mut r = Recents::new(connection.clone(), io.clone(), cx);
                r.repos = Some(repos);
                r.synced = Some(now_ms());
                r
            });
            let bootstrap = cx.new(|cx| {
                Query::new(
                    (),
                    &[],
                    crate::query::fetch(
                        |c: std::sync::Arc<hyprlayer_client::client::RpcClient>, ()| async move {
                            c.get_bootstrap().await
                        },
                    ),
                    connection,
                    io,
                    cx,
                )
            });
            cx.new(|cx| Discover::new(WeakEntity::new_invalid(), recents, bootstrap, window, cx))
        });
        (view, vcx)
    }

    #[gpui::test]
    fn hovering_does_not_recompute_listing(cx: &mut TestAppContext) {
        let (view, cx) = setup_discover(many_repos(500), cx);
        let draw = |cx: &mut gpui::VisualTestContext, view: &Entity<Discover>| {
            cx.update(|_, cx| Tracker::clear(cx));
            cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
                div().size_full().flex().child(view.clone())
            });
        };

        // Pin the clock inside a single minute so the test never flakes across a boundary.
        let base_ms = 1_750_000_020_000.0;
        view.update(cx, |v, cx| {
            v.now_override = Some(base_ms);
            v.recents.update(cx, |r, _| r.synced = Some(base_ms));
        });

        draw(cx, &view);
        assert_eq!(view.read_with(cx, |v, _| v.listing_computes), 1);
        assert_eq!(
            view.read_with(cx, |v, _| v.dump()["sync"].as_str().map(str::to_string)),
            Some("Synced just now".to_string())
        );

        // Simulate hovering across rows within the same minute: listing must stay memoized.
        for name in [Some("org-0/repo-000"), Some("org-1/repo-001"), None] {
            view.update(cx, |v, cx| {
                v.hovered = name.map(str::to_string);
                cx.notify();
            });
            draw(cx, &view);
            assert_eq!(
                view.read_with(cx, |v, _| v.listing_computes),
                1,
                "hovering {name:?} must not recompute Listing"
            );
        }

        // Advancing into the next minute invalidates the memo and refreshes relative ages.
        view.update(cx, |v, cx| {
            v.now_override = Some(base_ms + 60_000.0);
            cx.notify();
        });
        draw(cx, &view);
        assert_eq!(view.read_with(cx, |v, _| v.listing_computes), 2);
        assert_eq!(
            view.read_with(cx, |v, _| v.dump()["sync"].as_str().map(str::to_string)),
            Some("Synced 1m ago".to_string())
        );

        // Changing the filter invalidates and recomputes once.
        cx.update(|window, cx| {
            let filter = view.read(cx).filter.clone();
            filter.update(cx, |input, cx| {
                input.set_value("repo-042", window, cx);
            });
        });
        draw(cx, &view);
        assert_eq!(view.read_with(cx, |v, _| v.listing_computes), 3);
    }

    #[gpui::test]
    fn virtualizes_five_hundred_repos_to_visible_rows_only(cx: &mut TestAppContext) {
        let (view, cx) = setup_discover(many_repos(500), cx);
        cx.update(|_, cx| Tracker::clear(cx));
        view.update(cx, |v, _| v.built_repo_rows.set(0));
        cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
            div().size_full().flex().child(view.clone())
        });

        let built = view.read_with(cx, |v, _| v.built_repo_rows.get());
        assert!(
            built > 0 && built < 25,
            "expected only visible rows to be built for 500 repos, got {built}"
        );
        let dumped_len = view.read_with(cx, |v, _| {
            v.dump()["body"]["repos"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0)
        });
        assert_eq!(dumped_len, 500, "dump() must still enumerate all 500 repos");

        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "discover:repo:org-0/repo-000").is_some());
            assert!(Tracker::find(cx, "discover:repo:org-4/repo-499").is_none());
        });

        // Scrolling to the bottom brings the 500th row into view and drops the first.
        view.update(cx, |v, cx| {
            v.built_repo_rows.set(0);
            v.repos_scroll.scroll_to_item(499, ScrollStrategy::Bottom);
            cx.notify();
        });
        cx.update(|_, cx| Tracker::clear(cx));
        cx.draw(point(px(0.), px(0.)), size(px(900.), px(600.)), |_, _| {
            div().size_full().flex().child(view.clone())
        });

        let built_after = view.read_with(cx, |v, _| v.built_repo_rows.get());
        assert!(
            built_after > 0 && built_after < 25,
            "expected only visible rows after scroll, got {built_after}"
        );
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "discover:repo:org-4/repo-499").is_some());
            assert!(Tracker::find(cx, "discover:repo:org-0/repo-000").is_none());
        });
    }
}
