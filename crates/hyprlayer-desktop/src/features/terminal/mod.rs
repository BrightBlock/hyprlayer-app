//! Terminal tabs: shells, agent PTYs and script runs on the server's screen frames.

mod action;
mod detect;
mod kind;
mod swap;
mod view;

#[cfg(feature = "test-support")]
pub use view::{HOLD_USER_GESTURE, UPLOAD_DROPS};

#[cfg(any(debug_assertions, feature = "drive-bridge", feature = "test-support"))]
pub use action::FAIL_ACTION_LAUNCHES;
pub use action::{
    action_engine, follow_started, launch_in_cli, launches_pending, runs_in_cli, ActionAgent,
    Launched,
};
pub use detect::AgentState;
pub use kind::{
    active, agent_tab, attached_tab, engine, engine_label, font_size, glyph_engine, is_agent_tab,
    key, register, set_font_size, tab_engine, TERMINAL,
};
pub use swap::{hold_exits, release_exits};
pub use view::{AgentLaunch, Detected, Kind, Lifecycle, RestartAsked, SetupCommand, TerminalView};
