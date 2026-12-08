//! Notifications (`NotificationsSettings.tsx`): whether an agent that needs you raises a toast,
//! whether it plays a sound, whether a blocked CLI agent notifies, and a test post that says how
//! it went.

use gpui::{div, App, Context, IntoElement, ParentElement as _, Render, Styled as _, Window};
use hyprlayer_core::settings::MultiplexerSettings;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::cli_agents::resolved;
use super::ui::{self, click};
use super::{Ctx, Tab};
use crate::effects::Refused;
use crate::features::system::notifications;

/// `testStatus`: the last Send test's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Test {
    Sent,
    Denied,
    Failed,
}

impl Test {
    fn id(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Denied => "denied",
            Self::Failed => "failed",
        }
    }
}

pub struct Notifications {
    ctx: Ctx,
    test: Option<Test>,
}

impl Notifications {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self {
            ctx: ctx.clone(),
            test: None,
        }
    }

    fn send_test(&mut self, cx: &mut Context<Self>) {
        self.test = None;
        cx.notify();
        let posted = notifications::send_test(cx);
        cx.spawn(async move |this, cx| {
            let test = match posted.await {
                Ok(()) => Test::Sent,
                Err(Refused::Denied) => Test::Denied,
                Err(Refused::Failed(e)) => {
                    log::warn!("test notification failed: {e}");
                    Test::Failed
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.test = Some(test);
                cx.notify();
            });
        })
        .detach();
    }

    fn test_status(&self, cx: &App) -> Option<gpui::AnyElement> {
        let t = tokens(cx);
        let (color, text) = match self.test? {
            Test::Sent => (t.ok, "Sent. Check the top-right."),
            Test::Denied => (
                t.warn_ink,
                "macOS denied permission. Enable it in System Settings → Notifications.",
            ),
            Test::Failed => (t.bad, "Dispatch failed. See the console."),
        };
        Some(
            tracked(
                "settings:notifications:test-status",
                div()
                    .relative()
                    .typed(Type::Ui)
                    .text_color(color)
                    .child(text),
            )
            .into_any_element(),
        )
    }

    fn toggle(&self, id: &'static str, on: bool, cx: &App) -> gpui::Stateful<gpui::Div> {
        let settings = self.ctx.settings.clone();
        ui::switch(
            format!("settings:notifications:{id}"),
            on,
            false,
            click(move |_, cx| {
                settings.update(cx, |s, cx| {
                    s.save(
                        move |a| match id {
                            "enabled" => a.notifications.enabled = !on,
                            // The whole resolved multiplexer object, as `patchMux` sends it.
                            "notify-on-blocked" => {
                                a.multiplexer = MultiplexerSettings {
                                    notify_on_blocked: !on,
                                    ..resolved(&a.multiplexer)
                                }
                            }
                            _ => a.notifications.sound = !on,
                        },
                        cx,
                    )
                })
            }),
            cx,
        )
    }
}

impl Render for Notifications {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let store = self.ctx.settings.read(cx);
        let Some(s) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        let blocked = resolved(&s.multiplexer).notify_on_blocked;
        div().child(
            ui::card(cx)
                .children(error.map(|e| div().mb(zpx(12.0)).child(ui::note(e, true, cx))))
                .child(ui::rows(
                    [
                        ui::row(
                            "Notify when an agent needs you",
                            Some(
                                "Show a toast when a session pauses for permission or a question.",
                            ),
                            self.toggle("enabled", s.notifications.enabled, cx),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Play sound",
                            None,
                            self.toggle("sound", s.notifications.sound, cx),
                            cx,
                        )
                        .into_any_element(),
                        ui::row(
                            "Notify when an agent is blocked",
                            Some("When a CLI agent needs your input."),
                            self.toggle("notify-on-blocked", blocked, cx),
                            cx,
                        )
                        .into_any_element(),
                        ui::row_with(
                            "Test notification",
                            self.test_status(cx),
                            ui::button(
                                "settings:notifications:test",
                                "Send test",
                                false,
                                click(move |_, cx| this.update(cx, |n, cx| n.send_test(cx))),
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                    ],
                    cx,
                )),
        )
    }
}

impl Tab for Notifications {
    fn dump(&self, cx: &App) -> Value {
        let store = self.ctx.settings.read(cx);
        let Some(s) = store.view() else {
            return Value::Null;
        };
        json!({
            "enabled": s.notifications.enabled,
            "sound": s.notifications.sound,
            "notifyOnBlocked": resolved(&s.multiplexer).notify_on_blocked,
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
            "test": self.test.map(Test::id),
        })
    }
}
