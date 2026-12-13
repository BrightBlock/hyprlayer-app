//! `lib/notifications.ts`: a notification posts when the user wants them, and on macOS the app
//! plays its own sound once one posted (`play_sound`); elsewhere the system's carries it.

use gpui::{App, Global, Task};
use hyprlayer_core::settings::AppSettings;

use crate::effects::{self, Effect, Refused};

pub const TEST_TITLE: &str = "Hyprlayer test notification";
pub const TEST_BODY: &str = "If you see this, notifications are wired up correctly.";

/// `playSound`, which only macOS plays.
pub fn sound(cx: &mut App) {
    if cfg!(target_os = "macos") {
        effects::run(Effect::Sound, cx);
    }
}

/// `dispatch`: nothing before settings load, as Tauri's failed settings read sends nothing.
pub fn dispatch(
    settings: Option<&AppSettings>,
    title: String,
    body: String,
    workstream_id: Option<String>,
    cx: &mut App,
) {
    let Some(want) = settings.map(|s| s.notifications.clone()) else {
        return;
    };
    if !want.enabled {
        return;
    }
    let posted = effects::notify(title, body, workstream_id, cx);
    cx.spawn(async move |cx| {
        if posted.await.is_ok() && want.sound {
            cx.update(sound);
        }
    })
    .detach();
}

/// `document.hasFocus()`: whether the app's window is the user's.
struct Focus(bool);

impl Global for Focus {}

pub fn set_window_active(active: bool, cx: &mut App) {
    cx.set_global(Focus(active));
}

pub fn window_active(cx: &App) -> bool {
    cx.try_global::<Focus>().is_none_or(|f| f.0)
}

/// A workstream's id and title, which name where a notification came from.
pub struct Source<'a> {
    pub id: &'a str,
    pub title: &'a str,
}

/// `notifyNeedsAttention`, naming the agent that waits.
pub fn needs_attention(settings: Option<&AppSettings>, ws: Source, agent: &str, cx: &mut App) {
    let title = format!("{} needs you", ws.title);
    let body = format!("{agent} is waiting for your input.");
    dispatch(settings, title, body, Some(ws.id.to_string()), cx);
}

/// `notifyGoal` and `notifyFromAgent`.
pub fn from_workstream(
    settings: Option<&AppSettings>,
    ws: Source,
    title: &str,
    body: String,
    cx: &mut App,
) {
    let title = format!("{}: {title}", ws.title);
    dispatch(settings, title, body, Some(ws.id.to_string()), cx);
}

/// `sendTestNotification`: the sound plays whatever the setting says.
pub fn send_test(cx: &mut App) -> Task<Result<(), Refused>> {
    let posted = effects::notify(TEST_TITLE.into(), TEST_BODY.into(), None, cx);
    cx.spawn(async move |cx| {
        let result = posted.await;
        if result.is_ok() {
            cx.update(sound);
        }
        result
    })
}
