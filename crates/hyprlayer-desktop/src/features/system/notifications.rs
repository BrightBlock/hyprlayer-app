//! `lib/notifications.ts`: a notification posts when the user wants them, and on macOS the app
//! plays its own sound once one posted (`play_sound`); elsewhere the system's carries it.

use gpui::{App, Task};
use hyprlayer_core::settings::AppSettings;

use crate::effects::{self, Effect, Refused};

pub const TEST_TITLE: &str = "Hyprlayer test toast";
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
