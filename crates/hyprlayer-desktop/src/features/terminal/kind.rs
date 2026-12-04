//! The `terminal` tab kind, and the terminals' font zoom. `terminal.open` and `scripts.run` are
//! the scripts dock's.

use gpui::{AnyView, App, AppContext as _, Context, Entity, Focusable as _, Global, Window};
use hyprlayer_core::settings::Engine;
use hyprlayer_models::{PtyAgent, ScriptKind};
use serde_json::Value;

use super::view::{close_if_stopped, Kind, TerminalView};
use crate::appearance::TERMINAL_FONT_DEFAULT;
use crate::connection::Connection;
use crate::io::Io;
use crate::navigation::Navigation;
use crate::tabs::kinds::{self, TabKind, TabPlace};
use crate::tabs::tree::TabSpec;

pub const TERMINAL: &str = "terminal";

/// Every terminal's font size: Appearance's `terminal_font_size`, mirrored for the views to read.
struct Font(f32);

impl Global for Font {}

pub fn font_size(cx: &App) -> f32 {
    cx.try_global::<Font>()
        .map_or(f32::from(TERMINAL_FONT_DEFAULT), |f| f.0)
}

pub fn set_font_size(size: u8, cx: &mut App) {
    let size = f32::from(size);
    if font_size(cx) != size {
        cx.set_global(Font(size));
        cx.refresh_windows();
    }
}

/// A tab's `TabSpec::key`: what it runs, then `@` and its PTY's id once started, so a relaunch
/// reattaches rather than starting another.
pub fn key(kind: &Kind, terminal: Option<&str>) -> String {
    let what = match kind {
        Kind::Shell { .. } => "shell".to_string(),
        Kind::Agent { engine, .. } => format!("agent:{engine}"),
        Kind::Script { kind, .. } => format!("script:{}", kind.as_str()),
        Kind::Attach { terminal } => return format!("attach@{terminal}"),
        Kind::Setup(_) => "setup".to_string(),
        Kind::Output { .. } => "output".to_string(),
    };
    match terminal {
        Some(terminal) => format!("{what}@{terminal}"),
        None => what,
    }
}

fn parse(workstream: &str, key: &str) -> Option<(Kind, Option<String>)> {
    let (what, terminal) = match key.split_once('@') {
        Some((what, terminal)) => (what, Some(terminal.to_string())),
        None => (key, None),
    };
    let workstream = workstream.to_string();
    let kind = match what.split_once(':') {
        None if what == "shell" => Kind::Shell { workstream },
        None if what == "attach" => Kind::Attach {
            terminal: terminal.clone()?,
        },
        Some(("agent", engine)) => Kind::Agent {
            workstream,
            engine: engine.to_string(),
        },
        Some(("script", script)) => Kind::Script {
            workstream,
            kind: serde_json::from_value::<ScriptKind>(Value::from(script)).ok()?,
        },
        _ => return None,
    };
    Some((kind, terminal))
}

/// What a tab's key runs, without the PTY id a started one carries.
fn what(spec: &TabSpec) -> Option<&str> {
    let key = spec.key.as_deref()?;
    Some(key.split_once('@').map_or(key, |(what, _)| what))
}

/// The engine an agent tab runs, from its key; a shell, script or attached tab names none.
pub fn tab_engine(spec: &TabSpec) -> Option<&str> {
    what(spec)?.strip_prefix("agent:")
}

/// `isLivePty`: a tab that runs or watches a PTY agent, so it has a dot before one launches.
pub fn is_agent_tab(spec: &TabSpec) -> bool {
    spec.kind == TERMINAL && what(spec).is_some_and(|w| w.starts_with("agent:") || w == "attach")
}

/// The glyph's engine: the tab's own, else the PTY agent it watches. Tauri reads `isTerminalShell`
/// first, so a shell or script tab keeps the terminal icon whatever PTY its key names.
pub fn glyph_engine(spec: &TabSpec, agent: Option<&PtyAgent>) -> Option<String> {
    tab_engine(spec).map(str::to_string).or_else(|| {
        agent
            .filter(|_| is_agent_tab(spec))
            .map(|a| a.engine_id.clone())
    })
}

/// `resolveEngine`: as configured, else its builtin, else generic; an empty field falls back too.
pub fn engine(id: &str, settings: Option<&hyprlayer_core::settings::AppSettings>) -> Engine {
    let configured = (settings
        .map(|s| &s.multiplexer.engines)
        .into_iter()
        .flatten())
    .find(|e| e.id == id)
    .cloned();
    let base = configured
        .or_else(|| Engine::builtins().into_iter().find(|e| e.id == id))
        .unwrap_or_else(|| Engine {
            id: id.to_string(),
            ..Engine::default()
        });
    Engine {
        glyph: filled(base.glyph, "▸"),
        accent_token: filled(base.accent_token, "--color-accent"),
        ..base
    }
}

fn filled(field: String, fallback: &str) -> String {
    Some(field)
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// `resolveEngine`'s label: the configured one, else the id.
pub fn engine_label(id: &str, settings: Option<&hyprlayer_core::settings::AppSettings>) -> String {
    Some(engine(id, settings).label)
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| id.to_string())
}

/// An agent tab that runs `engine` in a PTY of its own.
pub fn agent_tab(engine: &str, title: String) -> TabSpec {
    let kind = Kind::Agent {
        workstream: String::new(),
        engine: engine.to_string(),
    };
    TabSpec {
        kind: TERMINAL.into(),
        key: Some(key(&kind, None)),
        title,
        ..Default::default()
    }
}

/// A running PTY agent, attached: closing the tab leaves it running for whoever started it.
pub fn attached_tab(terminal: &str, title: String) -> TabSpec {
    let kind = Kind::Attach {
        terminal: terminal.to_string(),
    };
    TabSpec {
        kind: TERMINAL.into(),
        key: Some(key(&kind, None)),
        title,
        adopted: true,
        ..Default::default()
    }
}

struct TerminalKind {
    connection: Entity<Connection>,
    io: Io,
}

impl TabKind for TerminalKind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let (kind, terminal) = place
            .spec
            .key
            .as_deref()
            .and_then(|key| parse(&place.workstream, key))
            .unwrap_or_else(|| {
                let workstream = place.workstream.clone();
                (Kind::Shell { workstream }, None)
            });
        let (connection, io, at) = (self.connection.clone(), self.io.clone(), place.clone());
        let launch = super::action::take_launch(&place.workstream, place.tab, cx);
        cx.new(|cx| {
            let view = TerminalView::new(kind, terminal, Some(at), connection, io, window, cx);
            match launch {
                Some((launch, launched)) => view.with_launch(launch, launched),
                None => view,
            }
        })
        .into()
    }

    fn focus(&self, view: &AnyView, window: &mut Window, cx: &mut App) -> bool {
        let Ok(view) = view.clone().downcast::<TerminalView>() else {
            return false;
        };
        let focus = view.focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
        true
    }

    fn close(&self, place: &TabPlace, view: Option<&AnyView>, _: bool, cx: &mut App) {
        super::action::forget(&place.workstream, place.tab, cx);
        if let Some(Ok(view)) = view.map(|v| v.clone().downcast::<TerminalView>()) {
            return view.update(cx, |view, cx| view.close(cx));
        }
        // No view means the shell restored it and never showed it.
        let parsed = (place.spec.key.as_deref()).and_then(|key| parse(&place.workstream, key));
        let (Some((kind, terminal)), Some(client)) = (parsed, self.connection.read(cx).client())
        else {
            return;
        };
        let owned = terminal.filter(|_| kind.owns_pty());
        let attached = kind.attached().map(str::to_string);
        self.io.handle().spawn(async move {
            if let Some(terminal) = owned {
                let _ = client.terminal_close(terminal).await;
            }
            if let Some(terminal) = attached {
                close_if_stopped(&client, terminal).await;
            }
        });
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<TerminalView>()
            .map_or(Value::Null, |view| view.read(cx).dump())
    }
}

pub fn register(connection: Entity<Connection>, io: Io, cx: &mut App) {
    kinds::register(TERMINAL, TerminalKind { connection, io }, cx);
}

/// The shown tab's terminal, if it is one.
pub fn active(nav: &Navigation) -> Option<Entity<TerminalView>> {
    nav.active_view()?.downcast::<TerminalView>().ok()
}

impl Navigation {
    /// A new terminal tab on `workstream`'s page; as the shown tab it takes focus.
    pub fn open_terminal(&mut self, workstream: &str, kind: Kind, cx: &mut Context<Self>) -> bool {
        let spec = TabSpec {
            kind: TERMINAL.into(),
            key: Some(key(&kind, None)),
            title: kind.label(),
            ..Default::default()
        };
        self.open_tab(workstream, spec, cx).is_some()
    }

    /// `terminal.zoom*` step Appearance's size, as `terminalFontSize.ts` does; it persists.
    pub fn on_terminal_zoom(&mut self, step: Option<i8>, cx: &mut Context<Self>) {
        self.set_appearance(
            |a| {
                a.terminal_font_size = step.map_or(TERMINAL_FONT_DEFAULT, |step| {
                    a.terminal_font_size.saturating_add_signed(step)
                })
            },
            cx,
        );
    }
}
