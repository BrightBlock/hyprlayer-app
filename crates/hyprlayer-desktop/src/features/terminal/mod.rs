//! Terminal tabs: shells, agent PTYs and script runs on the server's screen frames.

mod kind;
mod view;

pub use kind::{
    active, agent_tab, attached_tab, font_size, key, register, set_font_size, TERMINAL,
};
pub use view::{Kind, SetupCommand, TerminalView};
