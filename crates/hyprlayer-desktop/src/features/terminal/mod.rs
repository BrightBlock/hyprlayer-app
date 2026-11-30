//! Terminal tabs: shells, agent PTYs and script runs on the server's screen frames.

mod kind;
mod view;

pub use kind::{active, font_size, key, register, TERMINAL};
pub use view::{Kind, SetupCommand, TerminalView};
