//! The `diff` tab (`DiffTab.tsx`): a file's working-tree, staged or commit diff, unified or side
//! by side as last chosen, re-read when its worktree changes.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div,
};
use hyprlayer_core::gitops::FileSides;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_ui::diff::{DiffView, Mode};
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::{basename, renamed_label, short_sha};
use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::navigation::ShellServices;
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

    /// `openDiff`'s title, named apart from the file's own tab.
    pub fn spec(&self) -> TabSpec {
        let name = basename(&self.path);
        let title = match &self.at {
            At::Commit(sha) => format!("{name} @ {}", short_sha(sha)),
            At::Working => format!("{name} · diff"),
            At::Staged => format!("{name} · staged diff"),
        };
        TabSpec::keyed(super::DIFF, self.key(), title)
    }

    fn badge(&self) -> &str {
        match &self.at {
            At::Working => "working",
            At::Staged => "staged",
            At::Commit(sha) => short_sha(sha),
        }
    }
}

/// The review's caps, which its server reads apply; this tab's sides come uncapped.
const MAX_SIDE_BYTES: usize = 2 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Text,
    Binary,
    TooLarge,
}

fn shown(sides: &FileSides) -> Shown {
    let sides = [sides.original.as_bytes(), sides.modified.as_bytes()];
    if sides.iter().any(|s| s.len() > MAX_SIDE_BYTES) {
        Shown::TooLarge
    } else if sides
        .iter()
        .any(|s| s[..s.len().min(BINARY_SNIFF_BYTES)].contains(&0))
    {
        Shown::Binary
    } else {
        Shown::Text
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
    services: ShellServices,
    workstream: String,
    key: Option<DiffKey>,
    /// The latest sides read; a diff built for older ones is dropped.
    sides: Option<Arc<FileSides>>,
    view: Option<Entity<DiffView>>,
    error: Option<UiError>,
    mode: DiffMode,
    reading: bool,
    again: bool,
    _notices: Subscription,
    _nav: Option<Subscription>,
}

impl DiffTab {
    fn new(
        services: ShellServices,
        place: &TabPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let notices = cx.subscribe_in(&services.connection, window, Self::on_notice);
        // A tab opened inside the shell's render can't read `nav` until `adopt` or an observe tick.
        let nav = services.nav.upgrade().map(|nav| {
            cx.observe(&nav, |this, nav, cx| {
                let mode = nav.read(cx).state.diff_mode;
                this.sync_mode(mode, cx);
            })
        });
        let mut this = Self {
            services,
            workstream: place.workstream.clone(),
            key: place.spec.key.as_deref().and_then(DiffKey::parse),
            sides: None,
            view: None,
            error: None,
            mode: DiffMode::default(),
            reading: false,
            again: false,
            _notices: notices,
            _nav: nav,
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
        self.services.call_in(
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
        let sides = Arc::new(sides);
        self.sides = Some(sides.clone());
        if shown(&sides) != Shown::Text {
            self.view = None;
            return;
        }
        let asked = sides.clone();
        let path = self.key.as_ref().map(|k| k.path.clone());
        let built = cx.background_executor().spawn(async move {
            hyprlayer_ui::diff::prepare(&asked.original, &asked.modified, path.as_deref())
        });
        cx.spawn(async move |this, cx| {
            let built = built.await;
            let _ = this.update(cx, |this, cx| this.adopt(&sides, built, cx));
        })
        .detach();
    }

    fn adopt(
        &mut self,
        sides: &Arc<FileSides>,
        built: hyprlayer_ui::diff::PreparedDiff,
        cx: &mut Context<Self>,
    ) {
        if !self.sides.as_ref().is_some_and(|s| Arc::ptr_eq(s, sides)) {
            return;
        }
        self.mode = self.wanted(cx);
        match &self.view {
            // A watcher tick with new text keeps the file's view; only its opened regions reset.
            Some(view) => view.update(cx, |v, cx| v.set_prepared(built, cx)),
            None => {
                let mode = self.mode.into();
                self.view =
                    Some(cx.new(|cx| DiffView::from_prepared(built, mode, Ground::Panel, cx)));
            }
        }
        cx.notify();
    }

    /// Unified and split need two text sides.
    fn toggles(&self) -> bool {
        self.sides
            .as_deref()
            .is_some_and(|s| !one_sided(s) && shown(s) == Shown::Text)
    }

    fn wanted(&self, cx: &App) -> DiffMode {
        self.services
            .nav
            .upgrade()
            .map(|n| n.read(cx).state.diff_mode)
            .unwrap_or_default()
    }

    fn sync_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        if let Some(view) = &self.view {
            view.update(cx, |v, cx| v.set_mode(mode.into(), cx));
        }
        cx.notify();
    }

    fn choose(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if !self.toggles() {
            return;
        }
        self.sync_mode(mode, cx);
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, cx| {
                if n.state.diff_mode != mode {
                    n.state.diff_mode = mode;
                    n.save();
                    cx.notify();
                }
            });
        }
    }

    fn painted_mode(&self, cx: &App) -> Option<Mode> {
        self.view.as_ref().map(|v| v.read(cx).mode())
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "key": self.key.as_ref().map(DiffKey::key),
            "heading": self.heading(),
            "badge": self.key.as_ref().map(DiffKey::badge),
            "oneSided": self.sides.as_deref().map(one_sided),
            "shown": self.sides.as_deref().map(|s| match shown(s) {
                Shown::Text => "text",
                Shown::Binary => "binary",
                Shown::TooLarge => "tooLarge",
            }),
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

const PATH_BASIS: f32 = 120.0;

impl Render for DiffTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let disabled = !self.toggles();
        let painted = self.painted_mode(cx);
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
            let on = painted == Some(mode.into());
            tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .px(zpx(8.0))
                    .py(zpx(2.0))
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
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
            .min_h(zpx(36.0))
            .flex_none()
            .px(zpx(16.0))
            .py(zpx(4.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(zpx(8.0))
            .gap_y(zpx(4.0))
            .border_b_1()
            .border_color(t.edge)
            .child(tracked(
                "diff-path",
                div()
                    .relative()
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .flex_basis(zpx(PATH_BASIS))
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(self.heading().unwrap_or_default()),
            ))
            .children(self.key.as_ref().map(|k| {
                div()
                    .px(zpx(6.0))
                    .py(zpx(2.0))
                    .rounded(zpx(3.0))
                    .bg(t.edge.opacity(0.6))
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::MEDIUM)
                    .when(matches!(k.at, At::Commit(_)), |el| {
                        el.font_family(fonts::mono().family)
                    })
                    .text_color(t.ink_dim)
                    .child(k.badge().to_string())
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.edge)
                    .overflow_hidden()
                    .children(toggle),
            );
        let centered = |text: &'static str, token: Type, color| {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .typed(token)
                .text_color(color)
                .child(text)
                .into_any_element()
        };
        let empty = |title| centered(title, Type::Title, t.ink);
        let body = match (&self.view, &self.error, self.sides.as_deref().map(shown)) {
            (_, Some(e), _) => div()
                .p(zpx(16.0))
                .typed(Type::Body)
                .text_color(t.bad_ink)
                .child(e.message.clone())
                .into_any_element(),
            (_, None, Some(Shown::Binary)) => empty("Binary file"),
            (_, None, Some(Shown::TooLarge)) => empty("File too large to diff"),
            (Some(view), None, _) => tracked(
                "diff-view",
                div().relative().flex_1().min_h_0().child(view.clone()),
            )
            .into_any_element(),
            (None, None, _) => centered("Loading…", Type::Ui, t.ink_4),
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
        let services = cx.global::<ShellServices>().clone();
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
