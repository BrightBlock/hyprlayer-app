//! Harnesses (`settings/harnesses/`): one sub-tab per harness, the one shown kept in
//! `SettingsPage.harness` so `Navigation::open_settings` can land on it. Each sub-tab is built on
//! first show, since their reads spawn the harness CLIs.

mod antigravity;
mod claude;
mod codex;
mod login;
mod models;
mod models_dialog;
mod ollama;
mod opencode;
mod providers_dialog;
mod sign_in;

pub(crate) use login::open_lead_codex as open_lead_codex_login;

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Div, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use hyprlayer_core::settings::ProviderSettings;
use hyprlayer_proto::WireError;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::note::callout;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::binaries::BinaryCard;
use super::reauth;
use super::ui::{self, Click, Pick};
use super::{Ctx, HarnessTab, Section, Tab};
use crate::effects::{self, Effect};
use crate::error::UiError;
use crate::events::Topic;
use crate::query::{Query, fetch};
use crate::settings_store::disconnected;

const TABS: [(HarnessTab, &str, &str); 5] = [
    (HarnessTab::Claude, "claude", "Claude Code"),
    (HarnessTab::Codex, "codex", "Codex"),
    (HarnessTab::Antigravity, "antigravity", "Antigravity"),
    (HarnessTab::Opencode, "opencode", "OpenCode"),
    (HarnessTab::Ollama, "ollama", "Ollama"),
];

pub struct Harnesses {
    ctx: Ctx,
    claude: Option<Entity<claude::ClaudeTab>>,
    codex: Option<Entity<codex::CodexTab>>,
    antigravity: Option<Entity<antigravity::AntigravityTab>>,
    opencode: Option<Entity<opencode::OpenCodeTab>>,
    ollama: Option<Entity<ollama::OllamaTab>>,
}

impl Harnesses {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some(page) = ctx.page.upgrade() {
            cx.observe(&page, |_, _, cx| cx.notify()).detach();
        }
        Self {
            ctx: ctx.clone(),
            claude: None,
            codex: None,
            antigravity: None,
            opencode: None,
            ollama: None,
        }
    }

    fn tab(&self, cx: &App) -> HarnessTab {
        self.ctx
            .page
            .upgrade()
            .map_or_else(HarnessTab::default, |p| p.read(cx).harness)
    }

    /// While a sign-in card sent the reader here.
    fn reauth_callout(&self, cx: &mut Context<Self>) -> Option<Div> {
        let page = self.ctx.page.upgrade()?;
        let harness = page.read(cx).reauth.as_ref()?.harness;
        let label = TABS.iter().find(|(tab, ..)| *tab == harness)?.2;
        let back = ui::click(move |_, cx| page.update(cx, |p, cx| p.return_from_reauth(cx)));
        let body = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(8.0))
            .child(format!(
                "Sign in to {label} and your agent resends its last message."
            ))
            .child(ui::small(ui::button(
                "settings:harness:reauth:back",
                "Back to agent",
                false,
                back,
                cx,
            )));
        Some(callout(Tone::Warn, Key::Warning, body, cx))
    }

    fn body(&mut self, tab: HarnessTab, window: &mut Window, cx: &mut Context<Self>) -> AnyView {
        let ctx = &self.ctx;
        match tab {
            HarnessTab::Claude => self
                .claude
                .get_or_insert_with(|| cx.new(|cx| claude::ClaudeTab::new(ctx, window, cx)))
                .clone()
                .into(),
            HarnessTab::Codex => self
                .codex
                .get_or_insert_with(|| cx.new(|cx| codex::CodexTab::new(ctx, window, cx)))
                .clone()
                .into(),
            HarnessTab::Antigravity => self
                .antigravity
                .get_or_insert_with(|| {
                    cx.new(|cx| antigravity::AntigravityTab::new(ctx, window, cx))
                })
                .clone()
                .into(),
            HarnessTab::Opencode => self
                .opencode
                .get_or_insert_with(|| cx.new(|cx| opencode::OpenCodeTab::new(ctx, window, cx)))
                .clone()
                .into(),
            HarnessTab::Ollama => self
                .ollama
                .get_or_insert_with(|| cx.new(|cx| ollama::OllamaTab::new(ctx, window, cx)))
                .clone()
                .into(),
        }
    }
}

impl Render for Harnesses {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let antigravity_supported = self.ctx.connection.read(cx).antigravity_supported();
        let active = match self.tab(cx) {
            HarnessTab::Antigravity if !antigravity_supported => HarnessTab::Claude,
            tab => tab,
        };
        let strip = div()
            .flex()
            .items_center()
            .gap(zpx(20.0))
            .border_b_1()
            .border_color(t.edge)
            .children(
                TABS.iter()
                    .filter(|&&(tab, ..)| antigravity_supported || tab != HarnessTab::Antigravity)
                    .map(|&(tab, slug, label)| {
                        let selected = tab == active;
                        let id: SharedString = format!("settings:harness:{slug}").into();
                        let page = self.ctx.page.clone();
                        tracked(
                            id.clone(),
                            div()
                                .id(ElementId::Name(id))
                                .relative()
                                .flex()
                                .items_center()
                                .gap(zpx(6.0))
                                .px(zpx(2.0))
                                .pb(zpx(10.0))
                                .border_b_2()
                                .typed(Type::Body)
                                .cursor_pointer()
                                .map(|el| {
                                    if selected {
                                        el.border_color(t.accent).text_color(t.ink)
                                    } else {
                                        el.border_color(gpui::transparent_black())
                                            .text_color(t.ink_dim)
                                            .hover(move |s| s.text_color(t.ink))
                                    }
                                })
                                .child(label)
                                .when(tab == HarnessTab::Antigravity, |el| {
                                    el.child(
                                        div()
                                            .px(zpx(4.0))
                                            .py(zpx(2.0))
                                            .rounded(zpx(4.0))
                                            .bg(t.accent.opacity(0.15))
                                            .typed(Type::Tag)
                                            .text_color(t.accent)
                                            .child("NEW"),
                                    )
                                })
                                .on_click(move |_, _, cx| {
                                    if let Some(page) = page.upgrade() {
                                        page.update(cx, |p, cx| {
                                            p.show(Section::Harnesses, Some(tab), cx)
                                        });
                                    }
                                }),
                        )
                    }),
            );
        let body = self.body(active, window, cx);
        div()
            .flex()
            .flex_col()
            .gap(zpx(16.0))
            .children(self.reauth_callout(cx))
            .child(strip)
            .child(body)
    }
}

impl Tab for Harnesses {
    fn dump(&self, cx: &App) -> Value {
        json!({
            "tab": self.tab(cx),
            "claude": self.claude.as_ref().map(|e| e.read(cx).dump(cx)),
            "codex": self.codex.as_ref().map(|e| e.read(cx).dump(cx)),
            "antigravity": self.antigravity.as_ref().map(|e| e.read(cx).dump(cx)),
            "opencode": self.opencode.as_ref().map(|e| e.read(cx).dump(cx)),
            "ollama": self.ollama.as_ref().map(|e| e.read(cx).dump(cx)),
        })
    }
}

/// An RPC button's in-flight flag and last failure.
#[derive(Default)]
struct Op {
    busy: bool,
    error: Option<UiError>,
}

impl Op {
    /// False while one is in flight, so a double click sends once.
    fn start(&mut self) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        self.error = None;
        true
    }

    fn land<T>(&mut self, result: Result<T, UiError>) -> Option<T> {
        self.busy = false;
        result.map_err(|e| self.error = Some(e)).ok()
    }

    fn dump(&self) -> Value {
        json!({ "busy": self.busy, "error": self.error.as_ref().map(|e| &e.message) })
    }
}

/// Writes a `providers` patch unless it changes nothing that is shown, queued writes included.
fn patch(ctx: &Ctx, cx: &mut App, f: impl Fn(&mut ProviderSettings) + 'static) {
    if changes(ctx, cx, &f) {
        ctx.settings
            .update(cx, |s, cx| s.save(move |a| f(&mut a.providers), cx));
    }
}

/// A `patch` that signs `harness` in: once stored, the agent that asked retries.
fn patch_sign_in(
    ctx: &Ctx,
    harness: HarnessTab,
    cx: &mut App,
    f: impl Fn(&mut ProviderSettings) + 'static,
) {
    // Written even when a queued write already shows it, or the agent never hears of it.
    let signed = ctx.clone();
    ctx.settings.update(cx, |s, cx| {
        s.save_then(
            move |a| f(&mut a.providers),
            move |cx| reauth::succeeded(&signed, harness, cx),
            cx,
        )
    });
}

fn changes(ctx: &Ctx, cx: &App, f: &impl Fn(&mut ProviderSettings)) -> bool {
    ctx.settings.read(cx).view().is_some_and(|view| {
        let mut next = view.providers.clone();
        f(&mut next);
        serde_json::to_value(&next).ok() != serde_json::to_value(&view.providers).ok()
    })
}

fn providers(ctx: &Ctx, cx: &App) -> ProviderSettings {
    ctx.settings
        .read(cx)
        .view()
        .map(|a| a.providers)
        .unwrap_or_default()
}

fn refresh_settings(ctx: &Ctx, cx: &mut App) {
    ctx.settings.update(cx, |s, cx| s.refresh(cx));
}

fn binary(ctx: &Ctx, kind: BinaryKind, cx: &App) -> Option<BinaryStatus> {
    ctx.settings
        .read(cx)
        .bootstrap
        .read(cx)
        .last()
        .and_then(|b| b.binaries.iter().find(|s| s.kind == kind).cloned())
}

fn installed(status: Option<&BinaryStatus>) -> bool {
    status.is_some_and(|s| s.state == BinaryState::Ok)
}

fn query<T, Fut>(
    ctx: &Ctx,
    topics: &'static [Topic],
    call: impl Fn(Arc<RpcClient>) -> Fut + Send + Sync + 'static,
    cx: &mut App,
) -> Entity<Query<(), T>>
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    let (connection, io) = (ctx.connection.clone(), ctx.io.clone());
    cx.new(|cx| Query::new((), topics, fetch(move |c, ()| call(c)), connection, io, cx))
}

/// No value yet and a read under way.
fn loading<T: Send + 'static>(q: &Query<(), T>) -> bool {
    q.last().is_none() && !q.settled()
}

fn query_dump<T: Send + 'static>(q: &Query<(), T>, value: Value) -> Value {
    json!({
        "fetching": !q.settled(),
        "error": q.error().map(|e| &e.message),
        "value": value,
    })
}

/// `services::call_on` for a reply that touches an input or a dialog, which need the window.
fn call_in<E, T, Fut>(
    ctx: &Ctx,
    call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
    done: impl FnOnce(&mut E, Result<T, UiError>, &mut Window, &mut Context<E>) + 'static,
    window: &Window,
    cx: &mut Context<E>,
) where
    E: 'static,
    T: Send + 'static,
    Fut: Future<Output = Result<T, WireError>> + Send + 'static,
{
    let landed = ctx.connection.read(cx).client().map(|c| {
        ctx.io
            .spawn(async move { call(c).await.map_err(UiError::from) })
    });
    cx.spawn_in(window, async move |this, cx| {
        let result = match landed {
            Some(landed) => landed.await.unwrap_or_else(|_| Err(disconnected())),
            None => Err(disconnected()),
        };
        let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
    })
    .detach();
}

fn on<T: 'static>(
    this: &WeakEntity<T>,
    f: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> Click {
    let this = this.clone();
    ui::click(move |window, cx| {
        let _ = this.update(cx, |t, cx| f(t, window, cx));
    })
}

fn on_pick<T: 'static>(
    this: &WeakEntity<T>,
    f: impl Fn(&mut T, &str, &mut Window, &mut Context<T>) + 'static,
) -> Pick {
    let this = this.clone();
    ui::pick(move |v, window, cx| {
        let _ = this.update(cx, |t, cx| f(t, v, window, cx));
    })
}

/// The one accent-filled button: a primary commit.
fn primary(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .h(zpx(32.0))
            .px(zpx(12.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.accent)
            .bg(t.accent)
            .typed(Type::Body)
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(t.accent_ink)
            .child(label.into())
            .map(|el| {
                if disabled {
                    el.opacity(0.5)
                } else {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.accent_hover))
                        .on_click(move |_, window, cx| on(window, cx))
                }
            }),
    )
}

/// A borderless text action (Refresh, Docs, Sign out).
fn link(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    key: Option<Key>,
    disabled: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(zpx(4.0))
            .typed(Type::Ui)
            .text_color(if disabled { t.ink_4 } else { t.ink_dim })
            // An external-link glyph trails its label; every other glyph leads.
            .when_some(key.filter(|k| *k != Key::External), |el, k| {
                el.child(icon(k, Size::Xs))
            })
            .child(label.into())
            .when(key == Some(Key::External), |el| {
                el.child(icon(Key::External, Size::Xs))
            })
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(move |_, window, cx| on(window, cx))
            }),
    )
}

/// An `<a target="_blank">`: the system default browser, not the Browser card's.
fn docs(id: impl Into<SharedString>, url: &'static str, cx: &App) -> Stateful<Div> {
    link(
        id,
        "Docs",
        Some(Key::External),
        false,
        ui::click(move |_, cx| {
            effects::run(
                Effect::OpenUrl {
                    url: url.into(),
                    browser: None,
                },
                cx,
            )
        }),
        cx,
    )
}

fn attempt(effect: Effect, cx: &mut App) -> Option<String> {
    effects::try_run(effect, cx)
        .err()
        .inspect(|e| log::warn!("{e}"))
}

fn reveal_binary<T: 'static>(
    id: impl Into<SharedString>,
    status: Option<&BinaryStatus>,
    this: &WeakEntity<T>,
    failed: fn(&mut T) -> &mut Option<String>,
    cx: &App,
) -> Option<Stateful<Div>> {
    let path = status
        .filter(|s| installed(Some(s)))
        .and_then(|s| s.path.clone())?;
    Some(link(
        id,
        "Open in Finder",
        Some(Key::External),
        false,
        on(this, move |t, _, cx| {
            *failed(t) = attempt(
                Effect::Reveal {
                    path: path.clone().into(),
                },
                cx,
            );
            cx.notify();
        }),
        cx,
    ))
}

/// The "cx"/"oc"/"ol" header card the Codex, OpenCode and Ollama tabs open with.
fn intro(
    mark: &'static str,
    name: &'static str,
    about: &'static str,
    docs_id: impl Into<SharedString>,
    url: &'static str,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    ui::card(cx).child(
        div()
            .flex()
            .items_start()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(12.0))
                    .child(
                        div()
                            .size(zpx(36.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(zpx(6.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel_2)
                            .typed(Type::Body)
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(t.ink)
                            .child(mark),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(ui::card_title(name, cx))
                            .child(ui::card_desc(about, cx)),
                    ),
            )
            .child(docs(docs_id, url, cx).text_color(t.accent)),
    )
}

/// An in-flight read: a spinner glyph and its dim label.
fn spinning(text: &'static str, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .typed(Type::Ui)
        .text_color(tokens(cx).ink_dim)
        .child(icon(Key::Loading, Size::Xs))
        .child(text)
}

fn counted_title(title: &str, count: String, cx: &App) -> Div {
    ui::card_title(title, cx).flex().gap(zpx(8.0)).child(
        div()
            .font_weight(gpui::FontWeight::NORMAL)
            .text_color(tokens(cx).ink_dim)
            .child(count),
    )
}

fn disclosure(
    id: impl Into<SharedString>,
    title: &str,
    open: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .cursor_pointer()
            .child(icon(
                if open {
                    Key::ChevronDown
                } else {
                    Key::ChevronRight
                },
                Size::Sm,
            ))
            .child(ui::card_title(title.to_string(), cx))
            .on_click(move |_, window, cx| on(window, cx)),
    )
}

/// `AuthCard`: one of two pressable sign-in choices.
fn auth_card(
    id: impl Into<SharedString>,
    label: &'static str,
    sublabel: &'static str,
    selected: bool,
    on: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex_1()
            .px(zpx(14.0))
            .py(zpx(12.0))
            .rounded(zpx(5.0))
            .border_1()
            .cursor_pointer()
            .map(|el| {
                if selected {
                    el.border_color(t.accent).bg(t.panel_2)
                } else {
                    el.border_color(t.edge)
                        .hover(move |s| s.bg(t.edge.opacity(0.4)))
                }
            })
            .when(selected, |el| {
                el.child(
                    div()
                        .absolute()
                        .top(zpx(12.0))
                        .right(zpx(12.0))
                        .text_color(t.accent)
                        .child(icon(Key::Check, Size::Sm)),
                )
            })
            .child(
                div()
                    .typed(Type::Body)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(label),
            )
            .child(
                div()
                    .mt(zpx(2.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(sublabel),
            )
            .on_click(move |_, window, cx| on(window, cx)),
    )
}

/// `AuthDetailRows`: key/value rows, a missing value as a dash.
fn detail_rows(rows: &[(&str, Option<String>)], cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .children(rows.iter().enumerate().map(|(i, (k, v))| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(zpx(12.0))
                .py(zpx(8.0))
                .typed(Type::Body)
                .when(i > 0, |el| {
                    el.border_t_1().border_color(t.edge.opacity(0.6))
                })
                .child(div().text_color(t.ink_dim).child(k.to_string()))
                .child(
                    div()
                        .text_color(t.ink)
                        .child(v.clone().unwrap_or_else(|| "—".into())),
                )
        }))
}

fn item_row(
    remove_id: String,
    title: String,
    detail: Option<String>,
    badges: Vec<Div>,
    on_remove: Click,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let id: SharedString = remove_id.into();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(zpx(12.0))
        .px(zpx(12.0))
        .py(zpx(8.0))
        .rounded(zpx(6.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2)
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(title)
                        .children(badges),
                )
                .when_some(detail, |el, d| {
                    el.child(div().typed(Type::Meta).text_color(t.ink_dim).child(d))
                }),
        )
        .child(tracked(
            id.clone(),
            div()
                .id(ElementId::Name(id))
                .relative()
                .flex_none()
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.bad))
                .child(icon(Key::Close, Size::Sm))
                .on_click(move |_, window, cx| on_remove(window, cx)),
        ))
}

fn error_note(error: Option<&UiError>, cx: &App) -> Option<Div> {
    error.map(|e| ui::note(e.message.clone(), true, cx))
}

/// OpenCode's free models need no key (`isFreeOpencodeModel`).
fn is_free_model(id: &str) -> bool {
    id.to_lowercase().ends_with("-free")
}

/// `Button`'s "Run claude login", under the sign-in status.
fn login_button(id: &'static str, label: &'static str, open: Click, cx: &App) -> Div {
    div().flex().child(ui::icon_label_button(
        id,
        Some(Key::Run),
        label,
        false,
        open,
        cx,
    ))
}

/// The binary's override card, or a note when the server reports no such binary.
fn binary_card(
    card: &Entity<BinaryCard>,
    ctx: &Ctx,
    kind: BinaryKind,
    missing: &'static str,
    cx: &App,
) -> AnyElement {
    if binary(ctx, kind, cx).is_some() {
        card.clone().into_any_element()
    } else {
        ui::copy(missing, cx).into_any_element()
    }
}

fn install_badge(status: Option<&BinaryStatus>, cx: &App) -> Div {
    if installed(status) {
        let version = status
            .and_then(|s| s.version.as_deref())
            .map(|v| format!(" v{v}"))
            .unwrap_or_default();
        badge(format!("Installed{version}"), Tone::Ok, cx)
    } else {
        badge("Not installed", Tone::Warn, cx)
    }
}

/// The "Authentication" card: the two sign-in choices over the chosen one's panel.
fn auth_section(choices: [Stateful<Div>; 2], panel: Div, cx: &App) -> Div {
    ui::card(cx)
        .gap(zpx(12.0))
        .child(ui::card_title("Authentication", cx))
        .child(div().flex().gap(zpx(10.0)).children(choices))
        .child(panel)
}

/// `providers.default_harness` as `changes::commit::launch_opts` reads it: unset or unknown is
/// Claude.
fn default_harness(ctx: &Ctx, cx: &App) -> HarnessTab {
    let antigravity_supported = ctx.connection.read(cx).antigravity_supported();
    match providers(ctx, cx).default_harness.as_deref() {
        Some("codex") => HarnessTab::Codex,
        Some("antigravity") if antigravity_supported => HarnessTab::Antigravity,
        Some("opencode") => HarnessTab::Opencode,
        Some("ollama") => HarnessTab::Ollama,
        _ => HarnessTab::Claude,
    }
}

fn slug(harness: HarnessTab) -> &'static str {
    TABS.iter()
        .find(|(tab, ..)| *tab == harness)
        .map_or("claude", |(_, slug, _)| slug)
}

/// Commit & Ship runs only on the default harness, so only its tab edits the row; the others
/// point back to General, where the default harness is chosen.
fn commit_ship(
    ctx: &Ctx,
    harness: HarnessTab,
    label: &'static str,
    control: impl FnOnce() -> AnyElement,
    cx: &App,
) -> Div {
    let card = ui::card(cx);
    if default_harness(ctx, cx) == harness {
        return card
            .child(ui::card_head("Commit & Ship", None, cx))
            .child(ui::row(
                label,
                Some("For Commit, Ship and review fixes."),
                control(),
                cx,
            ));
    }
    let page = ctx.page.clone();
    let general = ui::click(move |_, cx| {
        if let Some(page) = page.upgrade() {
            page.update(cx, |p, cx| p.show(Section::General, None, cx));
        }
    });
    card.gap(zpx(4.0))
        .child(ui::card_title("Commit & Ship", cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(zpx(4.0))
                .child(ui::card_desc("Runs on your default harness.", cx))
                .child(change_in_general(harness, general, cx)),
        )
}

fn change_in_general(harness: HarnessTab, on: Click, cx: &App) -> Stateful<Div> {
    let t = tokens(cx);
    let id: SharedString = format!("settings:harness:{}:commit-ship:general", slug(harness)).into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .typed(Type::Ui)
            .text_color(t.accent)
            .cursor_pointer()
            .hover(|s| s.underline())
            .child("Change in General")
            .on_click(move |_, window, cx| on(window, cx)),
    )
}

fn commit_ship_dump(ctx: &Ctx, harness: HarnessTab, cx: &App) -> Value {
    json!(if default_harness(ctx, cx) == harness {
        "row"
    } else {
        "pointer"
    })
}
