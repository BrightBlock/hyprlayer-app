//! Storage (`StorageSettings.tsx`): where the server keeps worktrees and the projects it clones.
//! Both paths are the server's, so Browse lists its folders, never this machine's.

use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::storage_path::{PathStyle, in_effect, is_full_path, names_root};
use hyprlayer_ui::fonts;
use hyprlayer_ui::input::InputEvent;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::ui::{self, Committed, Field, click};
use super::{Ctx, Tab};
use crate::features::hosts::Hosts;
use crate::query::{Query, fetch};
use crate::seams::{self, FolderPick};

const DEFAULT: &str = "Default";
const ERROR: &str = "settings:storage:error";
const NOT_FULL_PATH: &str = "Use a full path, like /home/you/worktrees or ~/worktrees.";
const NOT_FULL_WINDOWS_PATH: &str =
    r"Use a full path, like C:\worktrees, \\server\share\worktrees or ~\worktrees.";
const RESTART_NOTE: &str = "The server uses the new location once it restarts. Restarting ends \
                            running chats and terminals; idle CLI agents come back.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    Worktree,
    Repos,
}

impl Location {
    const ALL: [Self; 2] = [Self::Worktree, Self::Repos];

    fn index(self) -> usize {
        self as usize
    }

    fn id(self) -> &'static str {
        match self {
            Self::Worktree => "settings:storage:worktree-root",
            Self::Repos => "settings:storage:repos-root",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Worktree => "Worktree location",
            Self::Repos => "Cloned projects location",
        }
    }

    fn detail(self) -> &'static str {
        match self {
            Self::Worktree => "Applies after the server restarts.",
            Self::Repos => "For projects cloned from Add project.",
        }
    }

    fn stored(self, a: &AppSettings) -> Option<String> {
        match self {
            Self::Worktree => a.worktree_root.clone(),
            Self::Repos => a.repos_root.clone(),
        }
    }

    fn store(self, a: &mut AppSettings, value: Option<String>) {
        match self {
            Self::Worktree => a.worktree_root = value,
            Self::Repos => a.repos_root = value,
        }
    }
}

/// The worktree root the running server opened with, read on one connection.
struct Started {
    generation: u64,
    root: String,
    style: Option<PathStyle>,
    /// The setting named that root when it was read; otherwise the root is the server's default.
    from_setting: bool,
}

pub struct Storage {
    ctx: Ctx,
    this: WeakEntity<Self>,
    worktree: Entity<Field>,
    repos: Entity<Field>,
    running: Entity<Query<(), String>>,
    started: Option<Started>,
    /// Each field's placeholder as last set, by `Location::index`.
    placeholders: [String; 2],
    /// The field's last committed text was not a full path, by `Location::index`.
    invalid: [bool; 2],
    _subscriptions: Vec<Subscription>,
}

/// A blank path is the default, stored as `None`.
fn chosen(text: &str) -> Option<String> {
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

impl Storage {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = ctx.settings.read(cx).view();
        let saved = |l: Location| view.as_ref().and_then(|a| l.stored(a)).unwrap_or_default();
        let (wt, rp) = (saved(Location::Worktree), saved(Location::Repos));
        let worktree = cx.new(|cx| Field::new(&wt, DEFAULT, false, window, cx));
        let repos = cx.new(|cx| Field::new(&rp, DEFAULT, false, window, cx));
        let running = cx.new(|cx| {
            Query::new(
                (),
                &[],
                fetch(|c: Arc<RpcClient>, ()| async move { c.worktree_root().await }),
                ctx.connection.clone(),
                ctx.io.clone(),
                cx,
            )
        });
        let commit = |location: Location| {
            move |this: &mut Self,
                  _: &Entity<Field>,
                  Committed(text): &Committed,
                  window: &mut Window,
                  cx: &mut Context<Self>| { this.commit(location, text, window, cx) }
        };
        let follow = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.follow(window, cx);
            cx.notify();
        };
        let mut subscriptions = vec![
            cx.subscribe_in(&worktree, window, commit(Location::Worktree)),
            cx.subscribe_in(&repos, window, commit(Location::Repos)),
            cx.observe_in(&ctx.settings, window, move |this, _, window, cx| {
                follow(this, window, cx)
            }),
            cx.observe_in(&running, window, move |this, _, window, cx| {
                follow(this, window, cx)
            }),
        ];
        // An edit clears the error; the next commit checks the path again.
        for (location, field) in [(Location::Worktree, &worktree), (Location::Repos, &repos)] {
            let input = field.read(cx).input.clone();
            subscriptions.push(cx.subscribe(&input, move |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.set_invalid(location, false, cx);
                }
            }));
        }
        if let Some(hosts) = ctx.nav.upgrade().map(|nav| nav.read(cx).hosts.clone()) {
            subscriptions.push(cx.observe(&hosts, |_, _, cx| cx.notify()));
        }
        let mut this = Self {
            ctx: ctx.clone(),
            this: cx.weak_entity(),
            worktree,
            repos,
            running,
            started: None,
            placeholders: [DEFAULT.into(), DEFAULT.into()],
            invalid: [false; 2],
            _subscriptions: subscriptions,
        };
        this.follow(window, cx);
        this
    }

    fn field(&self, location: Location) -> &Entity<Field> {
        match location {
            Location::Worktree => &self.worktree,
            Location::Repos => &self.repos,
        }
    }

    fn hosts(&self, cx: &App) -> Option<Entity<Hosts>> {
        Some(self.ctx.nav.upgrade()?.read(cx).hosts.clone())
    }

    /// The fields follow the stored paths; the running root is matched to the setting once per
    /// connection, since a restart is a reconnect.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.ctx.settings.read(cx).view() else {
            return;
        };
        for location in Location::ALL {
            let stored = location.stored(&view).unwrap_or_default();
            self.field(location)
                .update(cx, |f, cx| f.sync(&stored, window, cx));
        }
        let generation = self.ctx.connection.read(cx).live_generation();
        let root = self.running.read(cx).current(cx).cloned();
        if let Some((generation, root)) = generation.zip(root)
            && self
                .started
                .as_ref()
                .is_none_or(|s| s.generation != generation)
        {
            let style = self.reported_style(cx).or_else(|| PathStyle::of(&root));
            let from_setting = in_effect(view.worktree_root.as_deref(), style)
                .is_some_and(|saved| names_root(saved, &root, style));
            self.started = Some(Started {
                generation,
                root,
                style,
                from_setting,
            });
        }
        let style = self.server_style(cx);
        for location in Location::ALL {
            if location
                .stored(&view)
                .is_some_and(|saved| !is_full_path(&saved, style))
            {
                self.set_invalid(location, true, cx);
            }
        }
        for location in Location::ALL {
            let wanted = self
                .default_root(location, cx)
                .unwrap_or_else(|| DEFAULT.into());
            if self.placeholders[location.index()] != wanted {
                let input = self.field(location).read(cx).input.clone();
                input.update(cx, |i, cx| i.set_placeholder(wanted.clone(), window, cx));
                self.placeholders[location.index()] = wanted;
            }
        }
    }

    fn default_root(&self, location: Location, cx: &App) -> Option<String> {
        match location {
            Location::Worktree => self.default_worktree_root(),
            Location::Repos => self.default_repos_root(cx),
        }
    }

    /// Known only when the running server opened on its default.
    fn default_worktree_root(&self) -> Option<String> {
        self.started
            .as_ref()
            .filter(|s| !s.from_setting)
            .map(|s| s.root.clone())
    }

    /// The bootstrap's clone destination, which is the default while the setting is blank.
    fn default_repos_root(&self, cx: &App) -> Option<String> {
        let settings = self.ctx.settings.read(cx);
        let blank = settings.view()?.repos_root.is_none();
        settings
            .last(cx)
            .map(|b| b.default_repos_root)
            .filter(|root| blank && !root.is_empty())
    }

    fn reported_style(&self, cx: &App) -> Option<PathStyle> {
        self.ctx
            .connection
            .read(cx)
            .client()
            .and_then(|c| c.server_os().and_then(PathStyle::for_os))
    }

    fn server_style(&self, cx: &App) -> Option<PathStyle> {
        self.reported_style(cx)
            .or_else(|| self.started.as_ref().and_then(|s| s.style))
    }

    fn not_full_path(&self, cx: &App) -> &'static str {
        match self.server_style(cx) {
            Some(PathStyle::Windows) => NOT_FULL_WINDOWS_PATH,
            Some(PathStyle::Unix) | None => NOT_FULL_PATH,
        }
    }

    /// The stored worktree location differs from the one the running server opened with.
    fn restart_needed(&self, cx: &App) -> bool {
        let stored = self.ctx.settings.read(cx).view().map(|a| a.worktree_root);
        match (&self.started, stored) {
            (Some(started), Some(saved)) => match in_effect(saved.as_deref(), started.style) {
                Some(root) => !names_root(root, &started.root, started.style),
                None => started.from_setting,
            },
            _ => false,
        }
    }

    fn commit(
        &mut self,
        location: Location,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let invalid = !is_full_path(text, self.server_style(cx));
        self.set_invalid(location, invalid, cx);
        if invalid {
            return;
        }
        let value = chosen(text);
        let current = self
            .ctx
            .settings
            .read(cx)
            .view()
            .map(|a| location.stored(&a));
        let Some(current) = current else {
            return self
                .field(location)
                .update(cx, |f, cx| f.revert(window, cx));
        };
        if value != current {
            let next = value.clone();
            self.ctx.settings.update(cx, |s, cx| {
                s.save(move |a| location.store(a, next.clone()), cx)
            });
        }
        // The field's saved value becomes the new path, so a failed write reverts it.
        let shown = value.unwrap_or_default();
        self.field(location)
            .update(cx, |f, cx| f.sync(&shown, window, cx));
    }

    fn set_invalid(&mut self, location: Location, invalid: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.invalid[location.index()], invalid) != invalid {
            cx.notify();
        }
    }

    fn browse(&self, location: Location, window: &mut Window, cx: &mut Context<Self>) {
        let Some(nav) = self.ctx.nav.upgrade() else {
            return;
        };
        let start = chosen(&self.field(location).read(cx).text(cx))
            .or_else(|| self.default_root(location, cx));
        let this = self.this.clone();
        let picked: FolderPick = Rc::new(move |path, window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.field(location).update(cx, |f, cx| {
                    f.input
                        .update(cx, |i, cx| i.set_value(path.clone(), window, cx))
                });
                this.commit(location, &path, window, cx);
            });
        });
        seams::browse_folder(location.title(), start, nav, picked, window, cx);
    }

    fn location_row(&self, location: Location, cx: &App) -> impl IntoElement {
        let this = self.this.clone();
        let browse = click(move |window, cx| {
            let _ = this.update(cx, |s, cx| s.browse(location, window, cx));
        });
        let t = tokens(cx);
        let invalid = self.invalid[location.index()];
        div()
            .flex()
            .flex_col()
            .gap(zpx(2.0))
            .py(zpx(14.0))
            .child(
                div()
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child(location.title()),
            )
            .child(ui::copy(location.detail(), cx))
            .child(
                div()
                    .mt(zpx(10.0))
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(tracked(
                        location.id(),
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .font_family(fonts::mono().family)
                            .child(self.field(location).clone()),
                    ))
                    .child(ui::button(
                        format!("{}:browse", location.id()),
                        "Browse…",
                        false,
                        browse,
                        cx,
                    )),
            )
            .when(invalid, |el| {
                el.child(
                    div()
                        .mt(zpx(6.0))
                        .child(ui::note(self.not_full_path(cx), true, cx).max_w(zpx(330.0))),
                )
            })
    }

    fn restart_banner(&self, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        let hosts = self.hosts(cx);
        let busy = hosts.as_ref().is_some_and(|h| h.read(cx).updating);
        let restart = click(move |_, cx| {
            if let Some(hosts) = &hosts {
                hosts.update(cx, |h, cx| h.restart_server(cx));
            }
        });
        div()
            .flex()
            .items_center()
            .gap(zpx(12.0))
            .px(zpx(16.0))
            .py(zpx(12.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.warn.opacity(0.4))
            .bg(t.warn.opacity(0.12))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .typed(Type::Ui)
                    .text_color(t.warn_ink)
                    .child(RESTART_NOTE),
            )
            .child(hyprlayer_ui::button::square_primary_button(
                "settings:storage:restart",
                "Restart server",
                false,
                busy,
                restart,
                cx,
            ))
    }
}

impl Render for Storage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let restart = self.restart_needed(cx);
        let error = self.ctx.settings.read(cx).error.clone();
        div()
            .flex()
            .flex_col()
            .gap(zpx(14.0))
            .child(ui::card(cx).child(ui::rows(
                Location::ALL.map(|l| self.location_row(l, cx).into_any_element()),
                cx,
            )))
            .children(error.map(|e| ui::error_note(ERROR, &e, None, cx)))
            .when(restart, |el| el.child(self.restart_banner(cx)))
    }
}

impl Tab for Storage {
    fn dump(&self, cx: &App) -> Value {
        let view = self.ctx.settings.read(cx).view();
        json!({
            "worktreeRoot": view.as_ref().and_then(|a| a.worktree_root.clone()),
            "reposRoot": view.as_ref().and_then(|a| a.repos_root.clone()),
            "runningRoot": self.started.as_ref().map(|s| &s.root),
            "restartNeeded": self.restart_needed(cx),
            "invalid": {
                "worktreeRoot": self.invalid[Location::Worktree.index()],
                "reposRoot": self.invalid[Location::Repos.index()],
            },
            "fields": {
                "worktreeRoot": self.worktree.read(cx).dump(cx),
                "reposRoot": self.repos.read(cx).dump(cx),
            },
        })
    }
}
