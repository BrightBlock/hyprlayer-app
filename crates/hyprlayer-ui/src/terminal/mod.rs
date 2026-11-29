//! The terminal grid: a `ghostty-vt` viewport painted as text runs and quads, and the input
//! encoders a terminal view sends through.

mod boxdraw;
mod grid;
pub mod keys;
pub mod select;
mod snapshot;

pub use grid::{grid, Metrics, PaintLog};
pub use snapshot::{
    line_text, viewport_top, Colors, Cursor, CursorShape, Highlight, Point, Run, Snapshot, Span,
};
