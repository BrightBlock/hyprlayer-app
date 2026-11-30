//! The `diff` tab (`DiffTab.tsx`): a file's working-tree, staged or commit diff, unified or side
//! by side as last chosen, re-read when its worktree changes.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyView, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use hyprlayer_core::gitops::FileSides;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_ui::diff::{DiffView, Mode};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::{basename, renamed_label, rpc, short_sha};
use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::navigation::Services;
use crate::state::DiffMode;
use crate::tabs::kinds::{TabKind, TabPlace};
use crate::tabs::tree::TabSpec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum At {
    Working,
    Staged,
    Commit(String),
}

/// The tab key, `<working|staged|sha>:<path>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffKey {
    pub at: At,
    pub path: String,
}

impl DiffKey {
    pub fn parse(key: &str) -> Option<Self> {
        let (at, path) = key.split_once(':')?;
        let at = match at {
            "working" => At::Working,
            "staged" => At::Staged,
            sha => At::Commit(sha.to_string()),
        };
        Some(Self {
            at,
            path: path.to_string(),
        })
    }

    pub fn key(&self) -> String {
        let at = match &self.at {
            At::Working => "working",
            At::Staged => "staged",
            At::Commit(sha) => sha,
        };
        format!("{at}:{}", self.path)
    }

    /// `openDiff`'s title.
    pub fn spec(&self) -> TabSpec {
        let name = basename(&self.path);
        let title = match &self.at {
            At::Commit(sha) => format!("{name} @ {}", short_sha(sha)),
            _ => name.to_string(),
        };
        TabSpec {
            kind: super::DIFF.into(),
            key: Some(self.key()),
            title,
        }
    }

    fn badge(&self) -> &str {
        match &self.at {
            At::Working => "working",
            At::Staged => "staged",
            At::Commit(sha) => short_sha(sha),
        }
    }
}

fn same(a: &FileSides, b: &FileSides) -> bool {
    a.original == b.original
        && a.modified == b.modified
        && a.original_exists == b.original_exists
        && a.modified_exists == b.modified_exists
        && a.original_path == b.original_path
}

fn one_sided(sides: &FileSides) -> bool {
    !sides.original_exists || !sides.modified_exists
}

pub struct DiffTab {
    services: Services,
    workstream: String,
    key: Option<DiffKey>,
    sides: Option<FileSides>,
    view: Option<Entity<DiffView>>,
    error: Option<UiError>,
    reading: bool,
    again: bool,
    _notices: Subscription,
}

impl DiffTab {
    fn new(
        services: Services,
        place: &TabPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let notices = cx.subscribe_in(&services.connection, window, Self::on_notice);
        let mut this = Self {
            services,
            workstream: place.workstream.clone(),
            key: place.spec.key.as_deref().and_then(DiffKey::parse),
            sides: None,
            view: None,
            error: None,
            reading: false,
            again: false,
            _notices: notices,
        };
        this.read(window, cx);
        this
    }

    fn on_notice(
        &mut self,
        _: &Entity<Connection>,
        notice: &Notice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A commit's sides never change.
        let live = matches!(
            self.key.as_ref().map(|k| &k.at),
            Some(At::Working | At::Staged)
        );
        let wanted = match notice {
            Notice::Connected | Notice::EventsMissed => self.sides.is_none() || live,
            Notice::Runtime(event) => {
                live && matches!(&**event, RuntimeEvent::WorktreeChanged { workstream_id } if *workstream_id == self.workstream)
            }
            Notice::Lost => false,
        };
        if wanted {
            self.read(window, cx);
        }
    }

    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.key.clone() else {
            return;
        };
        if self.reading {
            self.again = true;
            return;
        }
        self.reading = true;
        let ws = self.workstream.clone();
        rpc(
            self,
            &self.services.clone(),
            move |c| async move {
                match key.at {
                    At::Commit(sha) => c.worktree_commit_file_sides(ws, sha, key.path).await,
                    At::Working => c.worktree_file_sides(ws, key.path, false).await,
                    At::Staged => c.worktree_file_sides(ws, key.path, true).await,
                }
            },
            |this, result, window, cx| {
                this.reading = false;
                match result {
                    Ok(sides) => this.show(sides, cx),
                    Err(e) => this.error = Some(e),
                }
                if std::mem::take(&mut this.again) {
                    this.read(window, cx);
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn show(&mut self, sides: FileSides, cx: &mut Context<Self>) {
        self.error = None;
        if self.sides.as_ref().is_some_and(|s| same(s, &sides)) {
            return;
        }
        match &self.view {
            // A watcher tick with new text keeps the file's view; only its opened regions reset.
            Some(view) => view.update(cx, |v, cx| {
                v.set_sides(&sides.original, &sides.modified, cx)
            }),
            None => {
                let mode = self.wanted(cx).into();
                let path = self.key.as_ref().map(|k| k.path.clone());
                self.view = Some(cx.new(|cx| {
                    DiffView::new(&sides.original, &sides.modified, path.as_deref(), mode, cx)
                }));
            }
        }
        self.sides = Some(sides);
    }

    fn wanted(&self, cx: &App) -> DiffMode {
        self.services
            .nav
            .upgrade()
            .map(|n| n.read(cx).state.diff_mode)
            .unwrap_or_default()
    }

    fn choose(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.sides.as_ref().is_none_or(one_sided) {
            return;
        }
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, _| {
                n.state.diff_mode = mode;
                n.save();
            });
        }
        if let Some(view) = &self.view {
            view.update(cx, |v, cx| v.set_mode(mode.into(), cx));
        }
        cx.notify();
    }

    fn painted_mode(&self, cx: &App) -> Option<Mode> {
        self.view.as_ref().map(|v| v.read(cx).mode())
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "key": self.key.as_ref().map(DiffKey::key),
            "heading": self.heading(),
            "badge": self.key.as_ref().map(DiffKey::badge),
            "oneSided": self.sides.as_ref().map(one_sided),
            "error": self.error.as_ref().map(|e| &e.code),
            "view": self.view.as_ref().map(|v| v.read(cx).dump()),
        })
    }

    fn heading(&self) -> Option<String> {
        let key = self.key.as_ref()?;
        let old = self.sides.as_ref().and_then(|s| s.original_path.as_deref());
        Some(renamed_label(&key.path, old, false))
    }
}

impl Render for DiffTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let disabled = self.sides.as_ref().is_none_or(one_sided);
        let shown = self.painted_mode(cx);
        let toggle = [
            (DiffMode::Unified, "Unified"),
            (DiffMode::Split, "Side by side"),
        ]
        .into_iter()
        .map(|(mode, label)| {
            let id = match mode {
                DiffMode::Unified => "diff-mode:unified",
                DiffMode::Split => "diff-mode:split",
            };
            let on = shown == Some(mode.into());
            tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .px(px(8.0))
                    .py(px(2.0))
                    .typed(Type::Ui)
                    .text_color(if on { t.ink } else { t.ink_dim })
                    .when(on, |el| el.bg(t.panel_2))
                    .when(disabled, |el| el.opacity(0.4))
                    .when(!disabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(t.panel_2))
                            .on_click(cx.listener(move |this, _, _, cx| this.choose(mode, cx)))
                    })
                    .child(label),
            )
        });
        let header = div()
            .h(px(36.0))
            .flex_none()
            .px(px(16.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(self.heading().unwrap_or_default()),
            )
            .children(self.key.as_ref().map(|k| {
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .bg(t.edge.opacity(0.6))
                    .typed(if matches!(k.at, At::Commit(_)) {
                        Type::Meta
                    } else {
                        Type::UiSm
                    })
                    .text_color(t.ink_dim)
                    .child(k.badge().to_string())
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(t.edge)
                    .overflow_hidden()
                    .children(toggle),
            );
        let body = match (&self.view, &self.error) {
            (_, Some(e)) => div()
                .p(px(16.0))
                .typed(Type::Body)
                .text_color(t.bad_ink)
                .child(e.message.clone())
                .into_any_element(),
            (Some(view), None) => tracked(
                "diff-view",
                div().relative().flex_1().min_h_0().child(view.clone()),
            )
            .into_any_element(),
            (None, None) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .typed(Type::Ui)
                .text_color(t.ink_4)
                .child("Loading…")
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }
}

pub struct Kind;

impl TabKind for Kind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let services = cx.global::<Services>().clone();
        cx.new(|cx| DiffTab::new(services, place, window, cx))
            .into()
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<DiffTab>()
            .map(|d| d.read(cx).dump(cx))
            .unwrap_or(Value::Null)
    }
}
