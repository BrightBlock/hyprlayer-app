//! Read-only diffs. They are our own virtual row list, not two editors: gpui-component's editor has
//! range and gutter decorations but no block widgets or filler lines.

mod model;
#[cfg(test)]
mod tests;
mod view;

pub use model::{diff, Diff, Kind, Line, Pair, Row, Side, SplitRow};
pub use view::{prepare, row_json, split_json, DiffView, Mode, OnAdd, PreparedDiff};
