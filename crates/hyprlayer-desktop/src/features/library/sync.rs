//! `useThoughtsSync` and its two forms: the Library's title-bar `ThoughtsSyncButton` and the status
//! bar's labelled `ThoughtsSyncStatus`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, AnyElement, App, AppContext as _, Context, Entity, Global, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::gitops::ThoughtsRepoStatus;
use hyprlayer_ui::icon::{icon, spinner, Key, Size};
use hyprlayer_ui::popover::bar_panel;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::error::UiError;
use crate::events::Topic;
use crate::navigation::ShellServices;
use crate::query::{fetch, Query};

/// Codes whose repo never syncs through git, so the control hides.
const HIDDEN: [&str; 3] = [
    "backend_not_git",
    "backend_not_filesystem",
    "config_missing",
];
const COOLDOWN: Duration = Duration::from_secs(60);
const FLASH: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_secs(30);
const SHOW_DELAY: Duration = Duration::from_millis(250);
const HIDE_DELAY: Duration = Duration::from_millis(200);

type StatusQuery = Entity<Query<String, ThoughtsRepoStatus>>;

/// `lastAutoSyncAt`, shared by every form.
#[derive(Default)]
struct LastAuto(Option<Instant>);
impl Global for LastAuto {}

/// The `["thoughts-git-status", path]` cache: one read per path, so a sync refreshes both forms.
#[derive(Default)]
struct Statuses(HashMap<String, WeakEntity<Query<String, ThoughtsRepoStatus>>>);
impl Global for Statuses {}

fn status_query<V: 'static>(path: &str, cx: &mut Context<V>) -> StatusQuery {
    let cached = cx
        .default_global::<Statuses>()
        .0
        .get(path)
        .and_then(WeakEntity::upgrade);
    cached.unwrap_or_else(|| {
        let services = cx.global::<ShellServices>();
        let (connection, io) = (services.connection.clone(), services.io.clone());
        let read = fetch(|c: Arc<RpcClient>, path: String| async move {
            c.get_thoughts_git_status(path).await
        });
        // A doc written under the root changes the counts, so it re-reads before the 30 s poll.
        let query =
            cx.new(|cx| Query::new(path.to_string(), &[Topic::Docs], read, connection, io, cx));
        cx.default_global::<Statuses>()
            .0
            .insert(path.to_string(), query.downgrade());
        query
    })
}

/// Every path's status, as `invalidateQueries(["thoughts-git-status"])` and a window refocus do.
pub(super) fn refetch_all(cx: &mut App) {
    let all: Vec<StatusQuery> = cx
        .default_global::<Statuses>()
        .0
        .values()
        .filter_map(WeakEntity::upgrade)
        .collect();
    all.iter()
        .for_each(|q| q.update(cx, |q, cx| q.invalidate(cx)));
}

#[derive(Clone, Debug)]
struct Failure {
    project: String,
    message: String,
    remedy: Option<String>,
}

pub struct ThoughtsSync {
    path: Option<String>,
    status: Option<(StatusQuery, Subscription)>,
    syncable: bool,
    syncing: bool,
    failure: Option<Failure>,
    flash: Option<Task<()>>,
    hover: (bool, Option<Task<()>>),
    _poll: Option<Task<()>>,
}

/// `syncView`: what both forms say.
struct View {
    no_remote: bool,
    pending: bool,
    title: String,
    label: String,
    tone: Hsla,
}

fn plural(n: u32, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

impl ThoughtsSync {
    pub fn new() -> Self {
        Self {
            path: None,
            status: None,
            syncable: false,
            syncing: false,
            failure: None,
            flash: None,
            hover: (false, None),
            _poll: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// The project whose thoughts repo this follows; a change re-reads, and may auto-sync.
    pub fn follow(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if path == self.path {
            return;
        }
        self.path = path.clone();
        self.syncable = false;
        self.status = path.map(|p| {
            let query = status_query(&p, cx);
            let observed = cx.observe(&query, |this, _, cx| this.on_status(cx));
            (query, observed)
        });
        self.on_status(cx);
    }

    fn sync_poll(&mut self, cx: &mut Context<Self>) {
        // Only poll while attached to a path and not in an error state (e.g. non-git backend).
        let want = self.status.is_some() && self.error(cx).is_none();
        if !want {
            self._poll = None;
            return;
        }
        if self._poll.is_some() {
            return;
        }
        self._poll = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL).await;
            let alive = this.update(cx, |this, cx| {
                if let Some((q, _)) = &this.status {
                    if q.read(cx).error().is_none() {
                        q.update(cx, |q, cx| q.invalidate(cx));
                    } else {
                        this._poll = None;
                    }
                }
            });
            if alive.is_err() {
                break;
            }
        }));
    }

    /// A fresh visit runs the auto-sync check again, as the remounted button's effect does.
    pub fn revisit(&mut self, cx: &mut Context<Self>) {
        self.syncable = false;
        self.on_status(cx);
    }

    fn query(&self) -> Option<&StatusQuery> {
        self.status.as_ref().map(|(q, _)| q)
    }

    fn data<'a>(&self, cx: &'a App) -> Option<&'a ThoughtsRepoStatus> {
        self.query().and_then(|q| q.read(cx).last())
    }

    fn error<'a>(&self, cx: &'a App) -> Option<&'a UiError> {
        self.query().and_then(|q| q.read(cx).error())
    }

    /// The auto-sync effect: once per path each time its status first reads.
    fn on_status(&mut self, cx: &mut Context<Self>) {
        let syncable = self.data(cx).is_some() && self.error(cx).is_none();
        if syncable && !self.syncable {
            let last = cx.default_global::<LastAuto>().0;
            if last.is_none_or(|at| at.elapsed() >= COOLDOWN) {
                cx.set_global(LastAuto(Some(Instant::now())));
                self.fire(cx);
            }
        }
        self.syncable = syncable;
        self.sync_poll(cx);
        cx.notify();
    }

    pub fn hidden(&self, cx: &App) -> bool {
        let pending = self.data(cx).is_none() && self.error(cx).is_none();
        self.path.is_none()
            || pending
            || self
                .error(cx)
                .is_some_and(|e| HIDDEN.contains(&e.code.as_str()))
    }

    /// `syncNow`.
    pub fn sync_now(&mut self, cx: &mut Context<Self>) {
        if self.syncing {
            return;
        }
        cx.set_global(LastAuto(Some(Instant::now())));
        self.fire(cx);
    }

    fn fire(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.syncing = true;
        self.failure = None;
        let services = cx.global::<ShellServices>();
        let client = services.connection.read(cx).client();
        let call = path.clone();
        let landed = services.io.spawn(async move {
            match client {
                Some(c) => c.sync_thoughts(call, None).await.map_err(UiError::from),
                None => Err(UiError::disconnected()),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = landed.await.unwrap_or_else(|_| Err(UiError::cancelled()));
            let _ = this.update(cx, |this, cx| {
                this.syncing = false;
                match result {
                    Ok(_) => this.show_flash(cx),
                    Err(e) => {
                        this.failure = Some(Failure {
                            project: path,
                            message: e.message,
                            remedy: e.remedy,
                        })
                    }
                }
                refetch_all(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show_flash(&mut self, cx: &mut Context<Self>) {
        self.flash = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            let _ = this.update(cx, |this, cx| {
                this.flash = None;
                cx.notify();
            });
        }));
    }

    /// A failure inside the cooldown would otherwise follow a project switch.
    fn failure(&self) -> Option<&Failure> {
        self.failure
            .as_ref()
            .filter(|f| Some(&f.project) == self.path.as_ref())
    }

    /// `useHoverIntent`: the trigger and the card share one hover.
    fn hovered(&mut self, over: bool, cx: &mut Context<Self>) {
        let delay = match (over, self.hover.0) {
            (true, true) => Duration::ZERO,
            (true, false) => SHOW_DELAY,
            (false, _) => HIDE_DELAY,
        };
        self.hover.1 = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.hover.0 = over;
                cx.notify();
            });
        }));
    }

    fn view(&self, cx: &App) -> View {
        let t = tokens(cx);
        let status = self.data(cx);
        let failed = self.failure();
        let flash = self.flash.is_some();
        let no_remote = status.is_some_and(|s| !s.has_remote);
        let to_push = status.map_or(0, |s| s.dirty + s.ahead);
        let to_pull = status.map_or(0, |s| s.behind);
        let parts: Vec<String> = [
            (to_push > 0).then(|| format!("{} to push", plural(to_push, "local change"))),
            (to_pull > 0).then(|| format!("{} to pull", plural(to_pull, "commit"))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let pending = !self.syncing && failed.is_none() && !flash && !parts.is_empty();
        let title = match () {
            _ if self.syncing => "Syncing thoughts…".to_string(),
            _ if flash => "Thoughts synced".into(),
            _ if failed.is_some() => format!(
                "Thoughts sync failed: {}",
                failed.map(|f| f.message.as_str()).unwrap_or_default()
            ),
            _ if status.is_none() => "Sync thoughts".into(),
            _ if no_remote => "Thoughts repo has no remote to sync with".into(),
            _ if !parts.is_empty() => format!("{}. Click to sync", parts.join(" · ")),
            _ => "Thoughts synced. Click to sync now".into(),
        };
        let label = match () {
            _ if self.syncing => "syncing thoughts".to_string(),
            _ if failed.is_some() => "sync failed".into(),
            _ if no_remote => "thoughts · no remote".into(),
            _ if pending && to_push > 0 => format!("{to_push} unsynced"),
            _ if pending => format!("{to_pull} to pull"),
            _ if status.is_some() || flash => "thoughts synced".into(),
            _ => "thoughts".into(),
        };
        let tone = match () {
            _ if failed.is_some() => t.bad,
            _ if flash => t.ok,
            _ => t.ink_dim,
        };
        View {
            no_remote,
            pending,
            title,
            label,
            tone,
        }
    }

    fn glyph(&self, cx: &App) -> AnyElement {
        match () {
            // `<Spinner>` keeps its own `text-ink-dim`, even inside the flash's green.
            _ if self.syncing => spinner(Size::Sm, tokens(cx).ink_dim).into_any_element(),
            _ if self.flash.is_some() => icon(Key::Check, Size::Sm).into_any_element(),
            _ => icon(Key::Sync, Size::Sm).into_any_element(),
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        let v = self.view(cx);
        json!({
            "path": self.path,
            "hidden": self.hidden(cx),
            "syncing": self.syncing,
            "flash": self.flash.is_some(),
            "label": v.label,
            "title": v.title,
            "pending": v.pending,
            "noRemote": v.no_remote,
            "tone": match () {
                _ if self.failure().is_some() => "bad",
                _ if self.flash.is_some() => "ok",
                _ => "dim",
            },
            "error": self.failure().map(|f| json!({ "message": f.message, "remedy": f.remedy })),
            "card": self.failure().is_some() && self.hover.0,
            "status": self.data(cx).map(|s| json!({
                "dirty": s.dirty, "ahead": s.ahead, "behind": s.behind, "hasRemote": s.has_remote,
            })),
        })
    }
}

impl Default for ThoughtsSync {
    fn default() -> Self {
        Self::new()
    }
}

fn pending_dot(t: Tokens) -> gpui::Div {
    div().absolute().size(zpx(6.0)).rounded_full().bg(t.warn)
}

/// `FailureCard` in a `BAR_POPOVER`, `align="end"` ten points off the trigger: below it, or above.
fn failure_card(sync: &Entity<ThoughtsSync>, id: &str, up: bool, cx: &App) -> Option<AnyElement> {
    let s = sync.read(cx);
    let f = s.failure().filter(|_| s.hover.0)?.clone();
    let t = tokens(cx);
    let name = crate::plan_doc::basename(&f.project).to_string();
    let text = f.message.trim().to_string();
    let output = (!text.is_empty()).then(|| {
        div()
            .id(SharedString::from(format!("{id}-output")))
            .mt(zpx(8.0))
            .max_h(zpx(160.0))
            .overflow_y_scroll()
            .p(zpx(10.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .typed(Type::Meta)
            .text_color(t.ink_dim)
            .child(text)
    });
    let weak = sync.downgrade();
    let card = tracked(
        SharedString::from(format!("{id}-card")),
        bar_panel(cx)
            .id(SharedString::from(format!("{id}-card")))
            .relative()
            .on_hover(move |over, _, cx| {
                let _ = weak.update(cx, |s, cx| s.hovered(*over, cx));
            })
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(zpx(8.0))
                    .px(zpx(6.0))
                    .pt(zpx(2.0))
                    .child(
                        div()
                            .flex_none()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("SYNC FAILED"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(name),
                    ),
            )
            .children(output)
            .children(f.remedy.map(|r| {
                div()
                    .mt(zpx(6.0))
                    .px(zpx(6.0))
                    .typed(Type::UiSm)
                    .text_color(t.ink_2)
                    .child(r)
            })),
    );
    // `sideOffset={10}` as padding: anchored's offset is in pixels, and this keeps the zoom.
    let anchor = if up {
        gpui::Anchor::BottomRight
    } else {
        gpui::Anchor::TopRight
    };
    let placed = div()
        .when(up, |d| d.pb(zpx(10.0)))
        .when(!up, |d| d.pt(zpx(10.0)))
        .child(card);
    Some(
        div()
            .absolute()
            .right_0()
            .when(up, |d| d.top_0())
            .when(!up, |d| d.bottom_0())
            .child(deferred(
                anchored().anchor(anchor).snap_to_window().child(placed),
            ))
            .into_any_element(),
    )
}

/// `SyncHoverTarget` around one form: the title as a tooltip, or the failure card on hover.
fn hover_target(
    sync: &Entity<ThoughtsSync>,
    id: &str,
    up: bool,
    trigger: gpui::Stateful<gpui::Div>,
    cx: &App,
) -> AnyElement {
    let s = sync.read(cx);
    let title = s.view(cx).title;
    let failed = s.failure().is_some();
    let weak = sync.downgrade();
    let card = failure_card(sync, id, up, cx);
    div()
        .relative()
        .flex()
        .flex_none()
        .child(
            trigger
                .on_hover(move |over, _, cx| {
                    let _ = weak.update(cx, |s, cx| s.hovered(*over, cx));
                })
                .when(!failed, |el| {
                    el.tooltip(move |window, cx| Tooltip::new(title.clone()).build(window, cx))
                }),
        )
        .children(card)
        .into_any_element()
}

/// `ThoughtsSyncButton`: 24 square, the glyph and the pending dot.
pub fn button(sync: &Entity<ThoughtsSync>, cx: &App) -> Option<AnyElement> {
    let s = sync.read(cx);
    if s.hidden(cx) {
        return None;
    }
    let t = tokens(cx);
    let v = s.view(cx);
    let enabled = !(s.syncing || v.no_remote);
    let target = sync.clone();
    let el = div()
        .id("library-sync")
        .relative()
        .size(zpx(24.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(4.0))
        .text_color(v.tone)
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .on_click(move |_, _, cx| target.update(cx, |s, cx| s.sync_now(cx)))
        })
        .child(s.glyph(cx))
        .when(v.pending, |el| {
            el.child(pending_dot(t).right(zpx(2.0)).top(zpx(2.0)))
        });
    Some(hover_target(
        sync,
        "library-sync",
        false,
        tracked("library-sync", el),
        cx,
    ))
}

/// `ThoughtsSyncStatus`: the status bar's form, labelled unless `compact`.
pub fn status(sync: &Entity<ThoughtsSync>, compact: bool, cx: &App) -> Option<AnyElement> {
    let s = sync.read(cx);
    if s.hidden(cx) {
        return None;
    }
    let t = tokens(cx);
    let v = s.view(cx);
    let enabled = !(s.syncing || v.no_remote);
    let target = sync.clone();
    let el = div()
        .id("status-thoughts")
        .relative()
        .h(zpx(24.0))
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .rounded(zpx(3.0))
        .px(zpx(6.0))
        .text_color(v.tone)
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                .on_click(move |_, _, cx| target.update(cx, |s, cx| s.sync_now(cx)))
        })
        .child(
            div()
                .relative()
                .flex()
                .child(s.glyph(cx))
                .when(v.pending, |el| {
                    el.child(pending_dot(t).right(zpx(-2.0)).top(zpx(-2.0)))
                }),
        )
        .when(!compact, |el| {
            el.child(div().whitespace_nowrap().child(v.label))
        });
    Some(hover_target(
        sync,
        "status-thoughts",
        true,
        tracked("status-thoughts", el),
        cx,
    ))
}
