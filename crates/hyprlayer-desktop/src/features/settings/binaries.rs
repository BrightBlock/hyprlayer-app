//! Binaries (`BinariesSettings.tsx`, `BinaryCard.tsx`): what the server found for each tool, and
//! a per-tool path override. `BinaryCard` is also each harness's Advanced card.

use std::borrow::Cow;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, PathPromptOptions,
    Render, Styled as _, Window, div,
};
use hyprlayer_client::error::AppError;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::setup::harness_of_binary;
use hyprlayer_core::CoreError;
use hyprlayer_core::Harness;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::ui::{self, click};
use super::{Ctx, Tab, live_features};
use crate::error::UiError;
use crate::settings_store as store;

fn harness_description(kind: BinaryKind) -> Cow<'static, str> {
    let Some(harness) = harness_of_binary(kind) else {
        return Cow::Borrowed(kind.command_name());
    };
    let name = harness.full_name();
    if harness.is_optional_binary() {
        Cow::Owned(format!("Optional: the {name} harness."))
    } else {
        Cow::Owned(format!("The {name} harness."))
    }
}

fn description(kind: BinaryKind) -> Cow<'static, str> {
    match kind {
        BinaryKind::Hyprlayer => Cow::Borrowed("Thoughts, agent skills and project mappings."),
        BinaryKind::Ollama => Cow::Borrowed("Optional: runs local models."),
        BinaryKind::Git => Cow::Borrowed("Worktrees, commits and thoughts sync."),
        BinaryKind::Gh => Cow::Borrowed("Optional: opens and tracks pull requests."),
        BinaryKind::Claude | BinaryKind::Codex | BinaryKind::OpenCode | BinaryKind::Antigravity => {
            harness_description(kind)
        }
    }
}

fn unsupported_note(kind: BinaryKind) -> Option<&'static str> {
    harness_of_binary(kind).and_then(Harness::unsupported_version_note)
}

fn too_old_note(status: &BinaryStatus) -> Option<String> {
    match &status.state {
        BinaryState::TooOld { min } => Some(
            unsupported_note(status.kind)
                .map(str::to_string)
                .unwrap_or_else(|| format!("Minimum supported version: {min}")),
        ),
        _ => None,
    }
}

fn state_label(status: &BinaryStatus) -> &'static str {
    match status.state {
        BinaryState::Ok => "Found",
        BinaryState::Missing => "Missing",
        BinaryState::TooOld { .. } if unsupported_note(status.kind).is_some() => "Unsupported",
        BinaryState::TooOld { .. } => "Too old",
    }
}

fn status_of(ctx: &Ctx, kind: BinaryKind, cx: &App) -> Option<BinaryStatus> {
    let settings = ctx.settings.read(cx);
    let bootstrap = settings.bootstrap.read(cx).last()?;
    bootstrap.binaries.iter().find(|b| b.kind == kind).cloned()
}

pub(super) struct BinaryCard {
    ctx: Ctx,
    kind: BinaryKind,
    /// Held from Locate's click through the picker and the RPC, so a second click sends nothing.
    busy: bool,
    error: Option<UiError>,
}

impl BinaryCard {
    pub(super) fn new(
        ctx: &Ctx,
        kind: BinaryKind,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            kind,
            busy: false,
            error: None,
        }
    }

    fn id(&self, what: &str) -> String {
        format!("settings:binaries:{}:{what}", self.kind.command_name())
    }

    fn locate(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        // The path names a binary the server runs, and the picker browses this machine.
        if let Target::Remote(host) = self.ctx.connection.read(cx).target() {
            self.error = Some(UiError::from(AppError::from(
                CoreError::RemoteUnsupported {
                    action: "Choosing a binary on this machine".into(),
                    host: host.label.clone(),
                },
            )));
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let path = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let _ = this.update(cx, |this, cx| match path {
                Some(path) => this.set_override(Some(path.display().to_string()), cx),
                None => {
                    this.busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            self.busy = true;
            self.set_override(None, cx);
        }
    }

    /// Sends the override; the caller holds `busy`.
    fn set_override(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.error = None;
        let kind = self.kind;
        store::write(
            &self.ctx.settings,
            move |c| async move { c.set_binary_override(kind, path).await },
            |this: &mut Self, result, cx| {
                this.busy = false;
                if let Err(error) = result {
                    this.error = Some(error);
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn dump(&self, cx: &App) -> Value {
        let status = status_of(&self.ctx, self.kind, cx);
        json!({
            "kind": self.kind,
            "label": status.as_ref().map(state_label),
            "status": status,
            "busy": self.busy,
            "error": self.error.as_ref().map(|e| &e.message),
        })
    }
}

impl Render for BinaryCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(status) = status_of(&self.ctx, self.kind, cx) else {
            return div();
        };
        let t = tokens(cx);
        let tone = match status.state {
            BinaryState::Ok => Tone::Ok,
            _ if status.optional => Tone::Warn,
            _ => Tone::Bad,
        };
        let too_old = too_old_note(&status);
        let this = cx.weak_entity();
        let locate = click(move |_, cx| {
            let _ = this.update(cx, |this, cx| this.locate(cx));
        });
        let this = cx.weak_entity();
        let reset = click(move |_, cx| {
            let _ = this.update(cx, |this, cx| this.reset(cx));
        });
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(16.0))
            .p(zpx(12.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(zpx(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .typed(Type::Meta)
                                    .text_color(t.ink)
                                    .child(status.name.clone()),
                            )
                            .child(badge(state_label(&status), tone, cx))
                            .when_some(status.version.clone(), |el, v| {
                                el.child(
                                    div()
                                        .typed(Type::Ui)
                                        .text_color(t.ink_dim)
                                        .child(format!("v{v}")),
                                )
                            })
                            .when(status.overridden, |el| {
                                el.child(badge("manual path", Tone::Accent, cx))
                            }),
                    )
                    .child(ui::copy(description(status.kind), cx))
                    .when_some(status.path.clone(), |el, path| {
                        el.child(
                            div()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .truncate()
                                .child(path),
                        )
                    })
                    .when_some(too_old, |el, text| {
                        el.child(div().typed(Type::Ui).text_color(t.warn_ink).child(text))
                    })
                    .when_some(self.error.as_ref(), |el, e| {
                        el.child(ui::note(
                            format!("Couldn't save the override: {}", e.message),
                            true,
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(zpx(8.0))
                    .child(ui::button(
                        self.id("locate"),
                        "Locate…",
                        self.busy,
                        locate,
                        cx,
                    ))
                    .when(status.overridden, |el| {
                        el.child(ui::button(self.id("reset"), "Reset", self.busy, reset, cx))
                    }),
            )
    }
}

pub struct Binaries {
    ctx: Ctx,
    cards: Vec<(BinaryKind, Entity<BinaryCard>)>,
    redetecting: bool,
    error: Option<UiError>,
}

impl Binaries {
    pub fn new(ctx: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        let cards = BinaryKind::ALL
            .into_iter()
            .map(|kind| (kind, cx.new(|cx| BinaryCard::new(ctx, kind, window, cx))))
            .collect();
        Self {
            ctx: ctx.clone(),
            cards,
            redetecting: false,
            error: None,
        }
    }

    /// The server's order, as React lists `bootstrap.binaries`.
    fn shown(&self, cx: &App) -> Vec<Entity<BinaryCard>> {
        let settings = self.ctx.settings.read(cx);
        let Some(bootstrap) = settings.bootstrap.read(cx).last() else {
            return Vec::new();
        };
        let features = live_features(&self.ctx.connection, cx);
        bootstrap
            .binaries
            .iter()
            .filter(|b| {
                harness_of_binary(b.kind).is_none_or(|h| features.supports_harness(h.as_str()))
            })
            .filter_map(|b| {
                self.cards
                    .iter()
                    .find(|(kind, _)| *kind == b.kind)
                    .map(|(_, card)| card.clone())
            })
            .collect()
    }

    fn redetect(&mut self, cx: &mut Context<Self>) {
        if self.redetecting {
            return;
        }
        self.redetecting = true;
        self.error = None;
        crate::services::call_on(
            &self.ctx.connection,
            &self.ctx.io,
            |c| async move { c.redetect_binaries().await },
            |this: &mut Self, result, cx| {
                this.redetecting = false;
                if let Err(error) = result {
                    this.error = Some(error);
                }
                this.ctx.settings.update(cx, |s, cx| s.refresh(cx));
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }
}

impl Render for Binaries {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let redetect = click(move |_, cx| {
            let _ = this.update(cx, |this, cx| this.redetect(cx));
        });
        ui::card(cx)
            .child(div().flex().items_center().justify_end().child(ui::button(
                "settings:binaries:redetect",
                if self.redetecting {
                    "Re-detecting…"
                } else {
                    "Re-detect"
                },
                self.redetecting,
                redetect,
                cx,
            )))
            .child(
                ui::card_desc(
                    "Hyprlayer finds these on your PATH. Locate one to override it.",
                    cx,
                )
                .mt(zpx(4.0)),
            )
            .when_some(self.error.as_ref(), |el, e| {
                el.child(
                    div()
                        .mt(zpx(12.0))
                        .child(ui::note(e.message.clone(), true, cx)),
                )
            })
            .child(
                div()
                    .mt(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(8.0))
                    .children(self.shown(cx)),
            )
    }
}

impl Tab for Binaries {
    fn dump(&self, cx: &App) -> Value {
        json!({
            "redetecting": self.redetecting,
            "error": self.error.as_ref().map(|e| &e.message),
            "binaries": self.shown(cx).iter().map(|c| c.read(cx).dump(cx)).collect::<Vec<_>>(),
        })
    }
}
