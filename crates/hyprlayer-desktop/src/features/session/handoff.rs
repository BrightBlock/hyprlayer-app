//! `HandoffBanner`: past 60% of its context a started session offers a handoff doc.

use gpui::prelude::FluentBuilder as _;
use gpui::{div, App, ClickEvent, InteractiveElement as _, IntoElement, ParentElement as _};
use gpui::{StatefulInteractiveElement as _, Styled as _, Window};
use hyprlayer_client::session::transcript::{is_terminal, ItemKind};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::Tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::store::{self, SessionEntry};

pub const COMMAND: &str = "/create_handoff";
const THRESHOLD: f64 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Banner {
    /// `contextPct`: only the harness's own report.
    pub used: f64,
    /// `/create_handoff` is queued or already sent.
    pub requested: bool,
}

impl Banner {
    fn percent(&self) -> u32 {
        (self.used * 100.).round() as u32
    }

    pub fn dump(&self) -> Value {
        json!({ "mode": "suggest", "percent": self.percent(), "requested": self.requested })
    }
}

fn is_command(text: &str) -> bool {
    text.trim() == COMMAND
}

/// `showHandoffSuggest`, for a started session's entry.
pub fn suggest(entry: &SessionEntry, dismissed: bool) -> Option<Banner> {
    let view = &entry.view;
    let window = view.context_window.filter(|w| *w > 0)?;
    let used = f64::from(view.context_tokens?) / f64::from(window);
    if dismissed || is_terminal(view.state) || used < THRESHOLD {
        return None;
    }
    let unsent = store::unsent(entry);
    let requested = (unsent.queued.iter().chain(&unsent.unechoed)).any(|m| is_command(&m.text))
        || view
            .items
            .iter()
            .any(|it| matches!(&it.kind, ItemKind::User { text, .. } if is_command(text)));
    Some(Banner { used, requested })
}

type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub fn view(banner: Banner, act: Handler, dismiss: Handler, t: Tokens) -> impl IntoElement {
    let (label, body) = match banner.requested {
        true => (
            "Creating…",
            "Handoff queued. The agent writes it on the next turn.".to_string(),
        ),
        false => (
            "Create handoff",
            format!(
                "Context is filling up ({}%). Create a handoff doc and continue in a fresh session?",
                banner.percent()
            ),
        ),
    };
    let warn = t.warn;
    tracked(
        "handoff:banner",
        div()
            .mb(zpx(8.))
            .flex()
            .items_center()
            .gap(zpx(8.))
            .rounded(zpx(6.))
            .border_1()
            .border_color(warn.opacity(0.4))
            .bg(warn.opacity(0.05))
            .px(zpx(12.))
            .py(zpx(8.))
            .child(
                div()
                    .flex_none()
                    .text_color(t.warn_ink)
                    .child(icon(Key::Handoff, Size::Sm)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(body),
            )
            .child(tracked(
                "handoff:action",
                div()
                    .id("handoff:action")
                    .flex_none()
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(warn.opacity(0.4))
                    .bg(warn.opacity(0.1))
                    .px(zpx(8.))
                    .py(zpx(4.))
                    .typed(Type::Ui)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(t.warn_ink)
                    .map(|el| match banner.requested {
                        true => el.opacity(0.5).cursor_not_allowed(),
                        false => el
                            .cursor_pointer()
                            .hover(move |s| s.bg(warn.opacity(0.2)))
                            .on_click(act),
                    })
                    .child(label),
            ))
            .child(tracked(
                "handoff:dismiss",
                div()
                    .id("handoff:dismiss")
                    .flex_none()
                    .size(zpx(20.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.))
                    .cursor_pointer()
                    .text_color(t.ink_dim)
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(dismiss)
                    .child(icon(Key::Close, Size::Xs)),
            )),
    )
}
