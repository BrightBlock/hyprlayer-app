//! Terminal tabs: shells, agent PTYs and script runs on the server's screen frames.

mod tabs;
mod view;

pub use tabs::Terminals;
pub use view::{Kind, TerminalView};
