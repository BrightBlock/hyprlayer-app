//! The desktop's terminal model.

pub mod drop;
mod frame_screen;

pub use frame_screen::{FrameScreen, ScreenCell, SCROLLBACK_LINES};
