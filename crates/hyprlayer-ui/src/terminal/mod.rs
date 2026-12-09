//! The terminal grid: a `ghostty-vt` viewport painted as text runs and quads, and the input
//! encoders a terminal view sends through.

mod boxdraw;
mod grid;
pub mod keys;
pub mod links;
pub mod select;
mod snapshot;

pub use grid::{grid, Metrics, PaintLog, ShapeCache};
pub use snapshot::{viewport_top, Colors, Highlight, Point, Row, Snapshot, SnapshotCache, Span};
