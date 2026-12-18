use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, Global, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, anchored, canvas,
    div,
};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::gitops::ThoughtsRepoStatus;
use hyprlayer_ui::button::{self, Variant};
use hyprlayer_ui::icon::{Key, Size, fading, icon, spinner, spinning};
use hyprlayer_ui::popover::{self, Layer, Place, bar_panel};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::error::UiError;
use crate::events::Topic;
use crate::navigation::{Navigation, Route, ShellServices};
use crate::query::{Query, fetch};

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

#[derive(Default)]
struct Failures(HashMap<String, Failure>);
impl Global for Failures {}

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
    failures: Option<Subscription>,
    flash: Option<Task<()>>,
    hover: (bool, Option<Task<()>>),
    over: (bool, bool),
    _poll: Option<Task<()>>,
}

enum Mark {
    Count(String),
    Syncing,
    Done,
    Failed,
}

/// `syncView`: what both forms say.
struct View {
    no_remote: bool,
    pending: bool,
    title: String,
    label: String,
    line: String,
    chip: &'static str,
    tone: Hsla,
}

use crate::format::plural;

impl ThoughtsSync {
    pub fn new() -> Self {
        Self {
            path: None,
            status: None,
            syncable: false,
            syncing: false,
            failures: None,
            flash: None,
            hover: (false, None),
            over: (false, false),
            _poll: None,
        }
    }

    /// The project whose thoughts repo this follows; a change re-reads, and may auto-sync.
    pub fn follow(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if path == self.path {
            return;
        }
        self.path = path.clone();
        if self.failures.is_none() {
            self.failures = Some(cx.observe_global::<Failures>(|_, cx| cx.notify()));
        }
        self.syncable = false;
        self.over = (false, false);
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
        self._poll = Some(cx.spawn(async move |this, cx| {
            loop {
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
        self.flash = None;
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
                    Ok(_) => {
                        cx.default_global::<Failures>().0.remove(&path);
                        this.show_flash(cx);
                    }
                    Err(e) => {
                        let failure = Failure {
                            project: path.clone(),
                            message: e.message,
                            remedy: e.remedy,
                        };
                        cx.default_global::<Failures>().0.insert(path, failure);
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

    fn failure<'a>(&self, cx: &'a App) -> Option<&'a Failure> {
        let path = self.path.as_ref()?;
        cx.try_global::<Failures>()?.0.get(path)
    }

    pub(crate) fn open_card(&mut self, cx: &mut Context<Self>) {
        self.hover = (true, None);
        cx.notify();
    }

    pub(crate) fn close_card(&mut self, cx: &mut Context<Self>) {
        self.hover = (false, None);
        self.over = (false, false);
        cx.notify();
    }

    pub(crate) fn card_open(&self, cx: &App) -> bool {
        self.hover.0 && !self.hidden(cx)
    }

    pub(crate) fn rail_dim(&self, cx: &App) -> bool {
        !self.hidden(cx) && self.data(cx).is_some_and(|s| !s.has_remote)
    }

    pub(crate) fn rail_syncing(&self, cx: &App) -> bool {
        self.syncing && !self.hidden(cx)
    }

    fn mark(&self, cx: &App) -> Option<Mark> {
        let status = self.data(cx).filter(|_| !self.hidden(cx))?;
        match () {
            _ if self.syncing => Some(Mark::Syncing),
            _ if self.failure(cx).is_some() => Some(Mark::Failed),
            _ if self.flash.is_some() => Some(Mark::Done),
            _ if !status.has_remote => None,
            _ => match status.dirty + status.ahead + status.behind {
                0 => None,
                n if n > 99 => Some(Mark::Count("99+".into())),
                n => Some(Mark::Count(n.to_string())),
            },
        }
    }

    pub(crate) fn hover_trigger(&mut self, over: bool, cx: &mut Context<Self>) {
        self.over.0 = over;
        self.hovered(self.over.0 || self.over.1, cx);
    }

    fn hover_card(&mut self, over: bool, cx: &mut Context<Self>) {
        self.over.1 = over;
        self.hovered(self.over.0 || self.over.1, cx);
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
        let failed = self.failure(cx);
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
        let line = match () {
            _ if self.syncing => "Syncing thoughts…".to_string(),
            _ if failed.is_some() => "Thoughts sync failed".into(),
            _ if flash => "Thoughts synced".into(),
            _ if status.is_none() => "Reading the thoughts repo…".into(),
            _ if no_remote => "The thoughts repo has no remote to sync with".into(),
            _ if !parts.is_empty() => parts.join(" · "),
            _ => "Everything is synced".into(),
        };
        let chip = match () {
            _ if self.syncing => "syncing",
            _ if failed.is_some() => "failed",
            _ if flash => "synced",
            _ if no_remote => "no remote",
            _ if pending => "pending",
            _ => "synced",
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
            line,
            chip,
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
                _ if self.failure(cx).is_some() => "bad",
                _ if self.flash.is_some() => "ok",
                _ => "dim",
            },
            "error": self.failure(cx).map(|f| json!({ "message": f.message, "remedy": f.remedy })),
            "card": self.failure(cx).is_some() && self.hover.0,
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

fn output_box(id: String, text: String, bg: Hsla, edge: Hsla, ink: Hsla) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .mt(zpx(8.0))
        .max_h(zpx(160.0))
        .overflow_y_scroll()
        .p(zpx(10.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .typed(Type::Meta)
        .text_color(ink)
        .child(text)
}

fn failure_card(sync: &Entity<ThoughtsSync>, id: &str, cx: &App) -> Option<AnyElement> {
    let s = sync.read(cx);
    let f = s.failure(cx).filter(|_| s.hover.0)?.clone();
    let t = tokens(cx);
    let name = crate::plan_doc::basename(&f.project).to_string();
    let text = f.message.trim().to_string();
    let output = (!text.is_empty())
        .then(|| output_box(format!("{id}-output"), text, t.panel_2, t.edge, t.ink_dim));
    let weak = sync.downgrade();
    let run = sync.downgrade();
    let retry_id = SharedString::from(format!("{id}-retry"));
    let retry = tracked(
        retry_id.clone(),
        button::button(retry_id, "Retry sync", Variant::Primary, Ground::Panel, cx).on_click(
            move |_, _, cx| {
                let _ = run.update(cx, |s, cx| s.sync_now(cx));
            },
        ),
    );
    let card = tracked(
        SharedString::from(format!("{id}-card")),
        bar_panel(cx)
            .id(SharedString::from(format!("{id}-card")))
            .relative()
            .on_hover(move |over, _, cx| {
                let _ = weak.update(cx, |s, cx| s.hover_card(*over, cx));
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
            }))
            .child(div().mt(zpx(10.0)).px(zpx(6.0)).pb(zpx(4.0)).child(retry)),
    );
    // `sideOffset={10}` as padding: anchored's offset is in pixels, and this keeps the zoom.
    let placed = div().pt(zpx(10.0)).child(card);
    Some(
        div()
            .absolute()
            .right_0()
            .bottom_0()
            .child(hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                anchored()
                    .anchor(gpui::Anchor::TopRight)
                    .snap_to_window()
                    .child(placed),
            ))
            .into_any_element(),
    )
}

/// `SyncHoverTarget` around one form: the title as a tooltip, or the failure card on hover.
fn hover_target(
    sync: &Entity<ThoughtsSync>,
    id: &str,
    trigger: gpui::Stateful<gpui::Div>,
    cx: &App,
) -> AnyElement {
    let s = sync.read(cx);
    let title = s.view(cx).title;
    let failed = s.failure(cx).is_some();
    let weak = sync.downgrade();
    let card = failure_card(sync, id, cx);
    div()
        .relative()
        .flex()
        .flex_none()
        .child(
            trigger
                .on_hover(move |over, _, cx| {
                    let _ = weak.update(cx, |s, cx| s.hover_trigger(*over, cx));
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
        tracked("library-sync", el),
        cx,
    ))
}

pub(crate) fn rail_glyph(sync: &Entity<ThoughtsSync>, cx: &App) -> AnyElement {
    match sync.read(cx).rail_syncing(cx) {
        true => fading(Key::Library, Size::Lg).into_any_element(),
        false => icon(Key::Library, Size::Lg).into_any_element(),
    }
}

pub(crate) fn rail_badge(
    sync: &Entity<ThoughtsSync>,
    shell: impl FnOnce(Hsla) -> gpui::Div,
    cx: &App,
) -> Option<AnyElement> {
    let t = tokens(cx);
    let mark = sync.read(cx).mark(cx)?;
    let badge = match mark {
        Mark::Count(n) => shell(t.ink).text_color(t.surface).child(n),
        Mark::Syncing => shell(t.ink).child(spinning(Key::Sync, Size::Xs, t.surface)),
        Mark::Done => shell(t.ok)
            .text_color(t.surface)
            .child(icon(Key::Check, Size::Xs)),
        Mark::Failed => shell(t.bad).text_color(gpui::white()).child("!"),
    };
    Some(tracked("rail-library-sync", badge.id("rail-library-sync")).into_any_element())
}

pub(crate) fn rail_card(
    sync: &Entity<ThoughtsSync>,
    nav: WeakEntity<Navigation>,
    cx: &App,
) -> Option<AnyElement> {
    let s = sync.read(cx);
    if !s.card_open(cx) {
        return None;
    }
    let t = tokens(cx);
    let v = s.view(cx);
    let failed = s.failure(cx).cloned();
    let syncing = s.syncing;
    let can_sync = !syncing && !v.no_remote;
    let output = failed
        .as_ref()
        .map(|f| f.message.trim().to_string())
        .filter(|m| !m.is_empty())
        .map(|m| {
            output_box(
                "rail-library-output".into(),
                m,
                t.tints.fail_card_bg,
                t.tints.fail_card_border,
                t.bad_ink,
            )
        });
    let remedy = failed.and_then(|f| f.remedy).map(|r| {
        div()
            .mt(zpx(6.0))
            .typed(Type::UiSm)
            .text_color(t.ink_2)
            .child(r)
    });
    let label = if s.failure(cx).is_some() {
        "Retry sync"
    } else {
        "Sync now"
    };
    let (run, hold, open) = (sync.downgrade(), sync.downgrade(), sync.downgrade());
    let anchor: Rc<Cell<Bounds<gpui::Pixels>>> = Rc::default();
    let measured = anchor.clone();
    let sync_button = can_sync.then(|| {
        tracked(
            "rail-library-sync-now",
            button::button(
                "rail-library-sync-now",
                label,
                Variant::Primary,
                Ground::Panel,
                cx,
            )
            .on_click(move |_, _, cx| {
                let _ = run.update(cx, |s, cx| s.sync_now(cx));
            }),
        )
    });
    let open_button = tracked(
        "rail-library-open",
        button::button(
            "rail-library-open",
            "Open Library",
            Variant::Ghost,
            Ground::Panel,
            cx,
        )
        .on_click(move |_, _, cx| {
            let _ = nav.update(cx, |n, cx| n.go(Route::Library, cx));
            let _ = open.update(cx, |s, cx| s.close_card(cx));
        }),
    );
    let panel = tracked(
        "rail-library-card",
        popover::panel(cx)
            .id("rail-library-card")
            .relative()
            .w(zpx(280.0))
            .p(zpx(12.0))
            .on_hover(move |over, _, cx| {
                let _ = hold.update(cx, |s, cx| s.hover_card(*over, cx));
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .typed(Type::Label)
                            .text_color(t.ink_dim)
                            .child("THOUGHTS"),
                    )
                    .child(
                        div()
                            .px(zpx(6.0))
                            .rounded(zpx(3.0))
                            .border_1()
                            .border_color(t.edge)
                            .typed(Type::Meta)
                            .text_color(v.tone)
                            .child(v.chip),
                    ),
            )
            .child(
                div()
                    .mt(zpx(6.0))
                    .typed(Type::Ui)
                    .text_color(t.ink)
                    .child(v.line),
            )
            .children(output)
            .children(remedy)
            .child(
                div()
                    .mt(zpx(12.0))
                    .flex()
                    .gap(zpx(8.0))
                    .children(sync_button)
                    .child(open_button),
            )
            .child(popover::caret_beside(anchor, t.panel, t.edge)),
    );
    Some(
        div()
            .absolute()
            .inset_0()
            .child(
                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(popover::float(
                Layer::Page,
                Place::AfterEnd,
                zpx(12.0),
                panel,
            ))
            .into_any_element(),
    )
}
