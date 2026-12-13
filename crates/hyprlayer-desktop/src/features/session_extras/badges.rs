//! `SpawnedByBadge.tsx` and `SessionPresenceBadge.tsx`: beside a pane's split button, the agent
//! that spawned its session, and who else has the session open.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_core::models::ClientRef;
use hyprlayer_models::{Session, SessionOrigin, Stage};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::sessions;
use crate::features::session::tab::SessionTab;
use crate::navigation::Navigation;
use crate::tabs::tree::SESSION;

const MAX_AVATARS: usize = 3;

/// The session a pane's active tab shows, and that tab's id.
fn shown(nav: &Navigation, workstream: &str, pane: u32) -> Option<(String, u32)> {
    let tabs = nav.state.tabs.get(workstream)?;
    let tab = tabs.active_in(pane)?;
    let id = tab.id;
    (tab.spec.kind == SESSION)
        .then(|| tab.spec.key.clone())
        .flatten()
        .map(|key| (key, id))
}

/// The spawner's name: a session in this workstream, the project's Lead, or any listed session
/// in another workstream; "an agent" only when none of them holds it.
fn spawned_by(nav: &Navigation, workstream: &str, session: &str, cx: &App) -> Option<String> {
    let sessions = sessions::listed(workstream, cx)?;
    let me = sessions.iter().find(|s| s.id == session)?;
    (me.origin == SessionOrigin::Agent).then(|| {
        let parent = me.parent_session_id.as_deref();
        let here = || {
            sessions
                .iter()
                .find(|s| Some(s.id.as_str()) == parent)
                .map(name)
        };
        let lead = || {
            (nav.leads.read(cx).last()?.iter())
                .any(|l| l.session_id.as_deref() == parent)
                .then(|| "Lead Engineer".to_string())
        };
        let elsewhere = || {
            (nav.sessions.read(cx).last()?.iter())
                .find(|a| Some(a.session.id.as_str()) == parent)
                .map(|a| name(&a.session))
        };
        parent
            .and_then(|_| here().or_else(lead).or_else(elsewhere))
            .unwrap_or_else(|| "an agent".to_string())
    })
}

fn name(session: &Session) -> String {
    session
        .title
        .clone()
        .or_else(|| session.preview.clone())
        .unwrap_or_else(|| stage(session.stage).into())
}

fn stage(stage: Stage) -> &'static str {
    match stage {
        Stage::Research => "Research",
        Stage::Plan => "Plan",
        Stage::Implement => "Implement",
        Stage::Validate => "Validate",
        Stage::Commit => "Commit",
        Stage::Ship => "Ship",
        Stage::Revise => "Revise",
        Stage::General => "General",
    }
}

/// Only once a second client is viewing it.
fn viewers(nav: &Navigation, workstream: &str, tab: u32, cx: &App) -> Option<Vec<ClientRef>> {
    let view = nav.built_view(workstream, tab)?;
    let model = SessionTab::of(&view)?.read(cx).model()?.clone();
    let viewers = model.read(cx).viewers().to_vec();
    (viewers.len() >= 2).then_some(viewers)
}

/// `initialsOf`, over a device name's dashes as spaces.
fn initials(device: &str) -> String {
    device
        .replace('-', " ")
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

fn spawned_badge(pane: u32, name: String, t: Tokens) -> AnyElement {
    let id = format!("badge-spawned-by:{pane}");
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .tooltip(tip(format!("Spawned by {name}")))
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(icon(Key::Agents, Size::Xs)),
            )
            .child(
                div()
                    .min_w_0()
                    .max_w(zpx(160.))
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(format!("from {name}")),
            ),
    )
    .into_any_element()
}

fn presence_badge(pane: u32, viewers: &[ClientRef], t: Tokens) -> AnyElement {
    // Tauri's `ring-2` is a shadow outside the 20pt circle, so the ring sits behind a full-size fill.
    let avatars = viewers.iter().take(MAX_AVATARS).enumerate().map(|(i, v)| {
        div()
            .relative()
            .size(zpx(20.))
            .flex_none()
            .when(i > 0, |el| el.ml(zpx(-6.)))
            .child(
                div()
                    .absolute()
                    .top(zpx(-2.))
                    .left(zpx(-2.))
                    .size(zpx(24.))
                    .rounded_full()
                    .bg(t.panel),
            )
            .child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(t.panel_2)
                    .typed(Type::Tag)
                    .text_color(t.ink_2)
                    .child(initials(&v.device)),
            )
    });
    let id = format!("badge-presence:{pane}");
    let devices = viewers
        .iter()
        .map(|v| v.device.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    tracked(
        id.clone(),
        div()
            .id(SharedString::from(id))
            .relative()
            .tooltip(tip(devices))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .child(icon(Key::Device, Size::Xs).text_color(t.ink_dim))
            .child(div().flex().items_center().children(avatars))
            .child(
                div()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(format!("{} clients", viewers.len())),
            ),
    )
    .into_any_element()
}

/// The pane's badges, ahead of its split button.
pub fn badges(nav: &Navigation, workstream: &str, pane: u32, cx: &App) -> Vec<AnyElement> {
    let t = tokens(cx);
    let Some((session, tab)) = shown(nav, workstream, pane) else {
        return Vec::new();
    };
    let spawned =
        spawned_by(nav, workstream, &session, cx).map(|name| spawned_badge(pane, name, t));
    let presence = viewers(nav, workstream, tab, cx).map(|v| presence_badge(pane, &v, t));
    spawned.into_iter().chain(presence).collect()
}

/// The focused pane's badges.
pub fn dump(nav: &Navigation, cx: &App) -> Value {
    let Some((workstream, tabs)) = nav.current_tabs() else {
        return Value::Null;
    };
    let pane = tabs.focused;
    let shown = shown(nav, workstream, pane);
    json!({
        "pane": pane,
        "spawnedBy": shown.as_ref().and_then(|(s, _)| spawned_by(nav, workstream, s, cx)),
        "presence": shown.and_then(|(_, tab)| viewers(nav, workstream, tab, cx)).map(|v| v.len()),
    })
}
