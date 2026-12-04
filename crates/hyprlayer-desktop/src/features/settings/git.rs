//! Git (`GitSettings.tsx`, `BranchPrefixEditor.tsx`): the branch name prefix, the branch types a
//! workstream can pick, and what archiving and merging do.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Div, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::InputEvent;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::settings::{AppSettings, GitSettings, DEFAULT_BRANCH_PREFIX};
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::branch_types::{BranchTypes, Commit, Look, Scope};
use super::ui::{self, click, Committed, Field};
use super::{Ctx, Tab};
use crate::query::{fetch, sign_in_stale, Query};

const SAMPLE_SLUG: &str = "add-login";
const CUSTOM_SEED: &str = "feature/";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Default,
    Github,
    Custom,
}

impl Mode {
    fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Github => "github",
            Self::Custom => "custom",
        }
    }
}

pub struct Git {
    ctx: Ctx,
    this: WeakEntity<Self>,
    username: Entity<Query<(), Option<String>>>,
    custom: Entity<Field>,
    seeded: bool,
    types: Entity<BranchTypes>,
    _subscriptions: Vec<Subscription>,
}

fn mode(git: &GitSettings, gh: Option<&str>) -> Mode {
    match git.branch_prefix.as_deref() {
        None => Mode::Default,
        Some(p) if gh == Some(p) => Mode::Github,
        Some(_) => Mode::Custom,
    }
}

impl Git {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let username = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.github_username().await }),
                ctx.connection.clone(),
                ctx.io.clone(),
                cx,
            )
        });
        username.update(cx, |q, cx| {
            q.reread_on_focus(|login| sign_in_stale(login.is_some()), cx)
        });
        let custom = cx.new(|cx| Field::new(CUSTOM_SEED, CUSTOM_SEED, false, window, cx));
        let input = custom.read(cx).input.clone();
        let types = cx.new(|cx| {
            BranchTypes::new(
                Scope {
                    id: "settings:git:types",
                    description: "Picking one replaces the prefix above for that workstream.",
                    look: Look::Settings,
                },
                cx,
            )
        });
        let subscriptions = vec![
            cx.observe_in(&ctx.settings, window, |this, _, window, cx| {
                this.follow(window, cx);
                cx.notify();
            }),
            cx.observe(&username, |_, _, cx| cx.notify()),
            cx.subscribe(&custom, |this, _, Committed(text), cx| {
                this.set_prefix(Some(text.clone()), cx)
            }),
            cx.subscribe(&input, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Focus) && this.mode(cx) != Some(Mode::Custom) {
                    let text = this.custom.read(cx).text(cx);
                    this.set_prefix(Some(text), cx);
                }
            }),
            cx.subscribe(&types, |this, _, Commit(records), cx| {
                let records = records.clone();
                this.save(
                    move |a| a.git.prefixes = (!records.is_empty()).then(|| records.clone()),
                    cx,
                );
            }),
        ];
        let mut this = Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            username,
            custom,
            seeded: false,
            types,
            _subscriptions: subscriptions,
        };
        this.follow(window, cx);
        this
    }

    fn gh_prefix(&self, cx: &App) -> Option<String> {
        self.username
            .read(cx)
            .last()
            .cloned()
            .flatten()
            .map(|login| format!("{login}/"))
    }

    fn mode(&self, cx: &App) -> Option<Mode> {
        let view = self.ctx.settings.read(cx).view()?;
        Some(mode(&view.git, self.gh_prefix(cx).as_deref()))
    }

    /// Seeds the custom prefix once, follows the stored one while idle (a failed write keeps the
    /// draft), and reseeds the branch types when they changed elsewhere.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.ctx.settings.read(cx);
        let Some(view) = store.view() else {
            return;
        };
        let idle = store.pending() == 0;
        let clean = idle && store.error.is_none();
        let gh = self.gh_prefix(cx);
        let stored = view.git.branch_prefix.clone();
        if !self.seeded {
            self.seeded = true;
            let seed = stored
                .clone()
                .filter(|p| gh.as_deref() != Some(p.as_str()))
                .unwrap_or_else(|| CUSTOM_SEED.into());
            self.custom.update(cx, |f, cx| f.sync(&seed, window, cx));
        } else if idle && mode(&view.git, gh.as_deref()) == Mode::Custom {
            let stored = stored.unwrap_or_default();
            self.custom.update(cx, |f, cx| f.sync(&stored, window, cx));
        }
        let value = view.git.prefixes.clone().unwrap_or_default();
        self.types.update(cx, |t, cx| {
            t.follow(value, clean, !idle, "Built-in types", cx)
        });
    }

    fn save(&self, patch: impl Fn(&mut AppSettings) + 'static, cx: &mut App) {
        self.ctx.settings.update(cx, |s, cx| s.save(patch, cx));
    }

    fn set_prefix(&mut self, prefix: Option<String>, cx: &mut Context<Self>) {
        let current = self
            .ctx
            .settings
            .read(cx)
            .view()
            .map(|a| a.git.branch_prefix);
        if current.is_none() || current == Some(prefix.clone()) {
            return;
        }
        self.save(move |a| a.git.branch_prefix = prefix.clone(), cx);
    }

    fn pick_mode(&mut self, m: Mode, cx: &mut Context<Self>) {
        let prefix = match m {
            Mode::Default => None,
            Mode::Github => match self.gh_prefix(cx) {
                Some(p) => Some(p),
                None => return,
            },
            Mode::Custom => Some(self.custom.read(cx).text(cx)),
        };
        self.set_prefix(prefix, cx);
    }

    fn radio(
        &self,
        m: Mode,
        label: String,
        enabled: bool,
        selected: bool,
        cx: &App,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let id: SharedString = format!("settings:git:prefix:{}", m.id()).into();
        let this = self.this.clone();
        tracked(
            id.clone(),
            div()
                .id(ElementId::Name(id))
                .relative()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .typed(Type::Body)
                .text_color(if enabled { t.ink } else { t.ink_dim })
                .child(
                    div()
                        .size(zpx(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { t.accent } else { t.edge })
                        .when(selected, |el| {
                            el.child(div().size(zpx(8.0)).rounded_full().bg(t.accent))
                        }),
                )
                .child(label)
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(move |_, _, cx| {
                        let _ = this.update(cx, |this, cx| this.pick_mode(m, cx));
                    })
                }),
        )
    }

    fn switch(
        &self,
        id: &str,
        on: bool,
        set: fn(&mut GitSettings, bool),
        cx: &App,
    ) -> gpui::Stateful<Div> {
        let settings = self.ctx.settings.clone();
        ui::switch(
            format!("settings:git:{id}"),
            on,
            false,
            click(move |_, cx| {
                settings.update(cx, |s, cx| s.save(move |a| set(&mut a.git, !on), cx))
            }),
            cx,
        )
    }
}

impl Render for Git {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        let git = &a.git;
        let username = self.username.read(cx);
        let login = username.last().cloned().flatten();
        let gh = login.as_ref().map(|l| format!("{l}/"));
        let current = mode(git, gh.as_deref());
        let gh_label = match &login {
            Some(l) => format!("GitHub username ({l})"),
            None if username.last().is_none() && username.error().is_none() => {
                "GitHub username (detecting…)".into()
            }
            None => "GitHub username (unavailable, run gh auth login)".into(),
        };
        let effective = git
            .branch_prefix
            .clone()
            .unwrap_or_else(|| DEFAULT_BRANCH_PREFIX.into());
        let prefix = div()
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .py(zpx(14.0))
            .child(
                div()
                    .mb(zpx(2.0))
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child("Branch name prefix"),
            )
            .child(self.radio(
                Mode::Default,
                format!("Default ({DEFAULT_BRANCH_PREFIX})"),
                true,
                current == Mode::Default,
                cx,
            ))
            .child(self.radio(
                Mode::Github,
                gh_label,
                gh.is_some(),
                current == Mode::Github,
                cx,
            ))
            .child(self.radio(
                Mode::Custom,
                "Custom".into(),
                true,
                current == Mode::Custom,
                cx,
            ))
            .child(
                div()
                    .pl(zpx(24.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(ui::field("settings:git:prefix-custom", &self.custom, 320.0))
                    .child(
                        div()
                            .flex()
                            .gap(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child("Preview:")
                            .child(
                                div()
                                    .font_family(fonts::mono().family)
                                    .text_color(t.ink)
                                    .child(format!("{effective}{SAMPLE_SLUG}")),
                            ),
                    ),
            );
        div().child(
            ui::card(cx)
                .child(ui::card_title("Git", cx).mb(zpx(12.0)))
                .children(error.map(|e| div().mb(zpx(12.0)).child(ui::note(e, true, cx))))
                .child(
                    ui::rows(
                        [
                            prefix.into_any_element(),
                            div()
                                .py(zpx(14.0))
                                .child(self.types.clone())
                                .into_any_element(),
                            ui::row(
                                "Delete branch on archive",
                                Some("Only branches Hyprlayer created."),
                                self.switch(
                                    "delete-branch-on-archive",
                                    git.delete_branch_on_archive,
                                    |g, v| g.delete_branch_on_archive = v,
                                    cx,
                                ),
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Archive on merge",
                                Some("Triggered by the pull request merging, not a local merge."),
                                self.switch(
                                    "archive-on-merge",
                                    git.archive_on_merge,
                                    |g, v| g.archive_on_merge = v,
                                    cx,
                                ),
                                cx,
                            )
                            .into_any_element(),
                            ui::row(
                                "Automerge",
                                Some("Merges the pull request once required checks pass. The repo must allow auto-merge."),
                                self.switch("automerge", git.automerge, |g, v| g.automerge = v, cx),
                                cx,
                            )
                            .into_any_element(),
                            ui::row_with(
                                "Prune ignored files on archive",
                                Some(kept_files(cx).into_any_element()),
                                self.switch(
                                    "prune-ignored-on-archive",
                                    git.prune_ignored_on_archive,
                                    |g, v| g.prune_ignored_on_archive = v,
                                    cx,
                                ),
                                cx,
                            )
                            .into_any_element(),
                        ],
                        cx,
                    ),
                ),
        )
    }
}

/// The prune row's detail, with its file names in code.
fn kept_files(cx: &App) -> Div {
    let code = |name: &'static str| {
        div()
            .typed(Type::Meta)
            .font_family(fonts::mono().family)
            .child(name)
    };
    div()
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_dim)
        .flex()
        .items_baseline()
        .gap(zpx(4.0))
        .child("Files in")
        .child(code("worktree.copy"))
        .child("(e.g.")
        .child(div().flex().child(code(".env")).child(")"))
        .child("are kept.")
}

impl Tab for Git {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(a) = store.view() else {
            return Value::Null;
        };
        let git = &a.git;
        let username = self.username.read(cx);
        let gh = self.gh_prefix(cx);
        let mut types = self.types.read(cx).dump(cx);
        types["stored"] = json!(git.prefixes.as_ref().map(|p| p
            .iter()
            .map(|b| json!({
                "label": b.label, "prefix": b.prefix, "keywords": b.keywords,
            }))
            .collect::<Vec<_>>()));
        json!({
            "prefix": {
                "mode": mode(git, gh.as_deref()).id(),
                "stored": git.branch_prefix,
                "custom": self.custom.read(cx).dump(cx),
                "preview": format!("{}{SAMPLE_SLUG}", git.branch_prefix.as_deref().unwrap_or(DEFAULT_BRANCH_PREFIX)),
            },
            "github": {
                "username": username.last().cloned().flatten(),
                "loaded": username.last().is_some(),
                "error": username.error().map(|e| &e.message),
            },
            "types": types,
            "deleteBranchOnArchive": git.delete_branch_on_archive,
            "archiveOnMerge": git.archive_on_merge,
            "automerge": git.automerge,
            "pruneIgnoredOnArchive": git.prune_ignored_on_archive,
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
