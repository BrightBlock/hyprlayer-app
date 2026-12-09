//! Tauri's session extras around a chat and its tab strip: the pinned prompts, the sessions
//! popover, the tab badges and a PTY agent's controls. Each view mounts with one line; their
//! state lives in the `Extras` global.

use std::rc::Rc;

use gpui::{App, AppContext as _, Entity, Global, IntoElement, WeakEntity};
use serde_json::{json, Value};

use crate::connection::Connection;
use crate::desktop::Desktop;
use crate::io::Io;
use crate::navigation::Navigation;

pub mod badges;
pub mod prompts;
pub mod pty;
pub mod sessions;
mod widgets;

pub use prompts::chips as above_composer;

struct Extras {
    connection: Entity<Connection>,
    io: Io,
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
    let pty = cx.new(|_| pty::PtyControls::new(nav));
    cx.set_global(Extras {
        connection,
        io,
        sessions,
        pty,
        chips: Vec::new(),
    });
    crate::features::session::cards::register_above_composer(
        Rc::new(|prompts, offered, project, draft, fill, cx| {
            prompts::chips(prompts, offered, project, draft, fill, cx)
                .map(IntoElement::into_any_element)
        }),
        cx,
    );
}

fn extras(cx: &App) -> Option<&Extras> {
    cx.try_global::<Extras>()
}

/// `state.extras`: what the drive bridge and the E2E read back.
pub fn dump(desktop: &Desktop, cx: &App) -> Value {
    let Some(e) = extras(cx) else {
        return Value::Null;
    };
    let nav = desktop.navigation.read(cx);
    json!({
        "chips": e.chips,
        "sessions": sessions::dump(cx),
        "badges": badges::dump(nav, cx),
        "pty": pty::dump(nav, cx),
    })
}
