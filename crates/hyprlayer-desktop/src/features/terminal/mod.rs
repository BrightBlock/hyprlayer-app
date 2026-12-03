//! Terminal tabs: shells, agent PTYs and script runs on the server's screen frames.

mod action;
mod detect;
mod kind;
mod view;

#[cfg(feature = "test-support")]
pub use view::{HOLD_USER_GESTURE, UPLOAD_DROPS};

pub use action::{action_engine, follow_started};
pub use detect::AgentState;
pub use kind::{
    active, agent_tab, attached_tab, engine, font_size, glyph_engine, is_agent_tab, key, register,
    set_font_size, tab_engine, TERMINAL,
};
pub use view::{AgentLaunch, Detected, Kind, Lifecycle, SetupCommand, TerminalView};
