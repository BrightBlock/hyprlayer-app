//! Notifications (`NotificationsSettings.tsx`): whether an agent that needs you raises a toast, and
//! whether it plays a sound.

use gpui::{div, App, Context, IntoElement, ParentElement as _, Render, Styled as _, Window};
use hyprlayer_ui::scale::zpx;
use serde_json::{json, Value};

use super::ui::{self, click};
use super::{Ctx, Tab};

pub struct Notifications {
    ctx: Ctx,
}

impl Notifications {
    pub fn new(ctx: &Ctx, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&ctx.settings, |_, _, cx| cx.notify()).detach();
        Self { ctx: ctx.clone() }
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
        let store = self.ctx.settings.read(cx);
        let Some(s) = store.view() else {
            return div();
        };
        let error = store.error.as_ref().map(|e| e.message.clone());
        div().child(
            ui::card(cx)
                .gap(zpx(0.0))
                .child(ui::card_title("Notifications", cx))
                .child(ui::copy("Native OS toasts.", cx))
                .children(error.map(|e| div().pt(zpx(8.0)).child(ui::note(e, true, cx))))
                .child(ui::row(
                    "Notify when an agent needs you",
                    Some("Show a toast when a session pauses for permission or a question."),
                    self.toggle("enabled", s.notifications.enabled, cx),
                    cx,
                ))
                .child(ui::row(
                    "Play sound",
                    None,
                    self.toggle("sound", s.notifications.sound, cx),
                    cx,
                )),
            // G11h: "Send test" needs the profile identifier `notify::send` takes, which Ctx lacks.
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
            "saving": store.pending() > 0,
            "error": store.error.as_ref().map(|e| &e.message),
        })
    }
}
