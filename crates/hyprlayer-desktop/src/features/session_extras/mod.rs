//! Tauri's session extras around a chat and its tab strip: the activity bar and background tasks,
//! pinned prompts, the skill chip, the sessions popover, the tab badges and a PTY agent's controls.
//! Each view mounts with one line; their state lives in the `Extras` global, keyed by session.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{App, AppContext as _, Context, Entity, EntityId, Global, WeakEntity};
use serde_json::{json, Value};

use crate::connection::Connection;
use crate::desktop::Desktop;
use crate::features::session::model::SessionModel;
use crate::io::Io;
use crate::navigation::Navigation;

pub mod activity;
pub mod background;
pub mod badges;
pub mod prompts;
pub mod pty;
pub mod sessions;
pub mod skill;
mod widgets;

pub use activity::above_composer;
pub use background::indicator as background_tasks;

struct Extras {
    connection: Entity<Connection>,
    io: Io,
    nav: WeakEntity<Navigation>,
    bars: HashMap<EntityId, Entity<activity::ActivityBar>>,
    sessions: Entity<sessions::AgentSessions>,
    pty: Entity<pty::PtyControls>,
    /// The pinned prompts the composer last drew.
    chips: Vec<String>,
}

impl Global for Extras {}

pub fn register(connection: Entity<Connection>, io: Io, nav: WeakEntity<Navigation>, cx: &mut App) {
    let sessions = {
        let (connection, io, nav) = (connection.clone(), io.clone(), nav.clone());
        cx.new(|cx| sessions::AgentSessions::new(connection, io, nav, cx))
    };
    let pty = cx.new(|_| pty::PtyControls::new(nav.clone()));
    cx.set_global(Extras {
        connection,
        io,
        nav,
        bars: HashMap::new(),
        sessions,
        pty,
        chips: Vec::new(),
    });
    // A bar per open session from its first change, shown or not, as the webview's store entry.
    cx.observe_new(|_: &mut SessionModel, _, cx: &mut Context<SessionModel>| {
        let model = cx.entity();
        cx.spawn(async move |_, cx| cx.update(|cx| activity::bar(&model, cx)))
            .detach();
    })
    .detach();
}

fn extras(cx: &App) -> Option<&Extras> {
    cx.try_global::<Extras>()
}

pub(crate) fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// `state.extras`: what the drive bridge and the E2E read back.
pub fn dump(desktop: &Desktop, cx: &App) -> Value {
    if extras(cx).is_none() {
        return Value::Null;
    }
    let model = desktop
        .session_tab(cx)
        .and_then(|tab| tab.read(cx).model().cloned());
    let nav = desktop.navigation.read(cx);
    json!({
        "activity": model.as_ref().and_then(|m| activity::dump(m, cx)),
        "tasks": model.as_ref().map_or(json!([]), |m| background::dump(m, cx)),
        "chips": extras(cx).map(|e| e.chips.clone()),
        "sessions": sessions::dump(cx),
        "badges": badges::dump(nav, cx),
        "pty": pty::dump(nav, cx),
    })
}
