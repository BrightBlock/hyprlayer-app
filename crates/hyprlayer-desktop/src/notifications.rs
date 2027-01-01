//! `lib/notifications.ts`: a notification posts when the user wants them, and on macOS the app
//! plays its own sound once one posted (`play_sound`); elsewhere the system's carries it.

use gpui::{App, Global, Task};
use hyprlayer_core::settings::AppSettings;

use crate::effects::{self, Effect, Refused};
use crate::notify::{About, Ask, Target};

pub const TEST_TITLE: &str = "Hyprlayer test notification";
pub const TEST_BODY: &str = "If you see this, notifications are wired up correctly.";

/// `playSound`, which only macOS plays.
pub fn sound(cx: &mut App) {
    if cfg!(target_os = "macos") {
        effects::run(Effect::Sound, cx);
    }
}

pub fn dispatch(
    settings: Option<&AppSettings>,
    title: String,
    body: String,
    target: Target,
    cx: &mut App,
) {
    let Some(want) = settings.map(|s| s.notifications.clone()) else {
        return;
    };
    if !want.enabled {
        return;
    }
    let posted = effects::notify(title, body, Some(target), cx);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Question,
    Permission,
    Answer,
}

impl Need {
    fn verb(self) -> &'static str {
        match self {
            Self::Question => "has a question",
            Self::Permission => "needs permission",
            Self::Answer => "needs an answer",
        }
    }

    fn unnamed(self) -> &'static str {
        match self {
            Self::Question => "The question is on its screen.",
            Self::Permission => "The request is on its screen.",
            Self::Answer => "The prompt is on its screen.",
        }
    }
}

const BRIEF: usize = 200;

pub(crate) fn brief(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = line.char_indices().nth(BRIEF).map(|(at, _)| at);
    (!line.is_empty()).then(|| cut.map_or(line.clone(), |at| format!("{}…", &line[..at])))
}

pub enum By<'a> {
    Workstream(&'a str),
    Lead { project: &'a str },
    TitleItself,
}

impl By<'_> {
    fn title(&self, title: &str) -> String {
        match self {
            Self::Workstream(name) => format!("{name}: {title}"),
            Self::Lead { project } if title.starts_with("Lead ") => format!("{project} {title}"),
            Self::Lead { project } => format!("{project} Lead: {title}"),
            Self::TitleItself => title.to_string(),
        }
    }
}

pub struct Source<'a> {
    pub id: &'a str,
    pub by: By<'a>,
    pub about: About,
    pub ask: Option<Ask>,
}

impl Source<'_> {
    fn target(self) -> Target {
        Target {
            workstream_id: self.id.to_string(),
            about: self.about,
            ask: self.ask,
            server_id: None,
            project_path: None,
        }
    }
}

pub fn needs_attention(
    settings: Option<&AppSettings>,
    ws: Source,
    agent: &str,
    need: Need,
    what: &str,
    cx: &mut App,
) {
    let body = brief(what).unwrap_or_else(|| need.unnamed().to_string());
    post(settings, ws, &format!("{agent} {}", need.verb()), body, cx);
}

pub fn post(settings: Option<&AppSettings>, ws: Source, title: &str, body: String, cx: &mut App) {
    dispatch(settings, ws.by.title(title), body, ws.target(), cx);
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
