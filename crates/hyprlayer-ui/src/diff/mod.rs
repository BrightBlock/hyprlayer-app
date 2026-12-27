//! Read-only diffs. They are our own virtual row list, not two editors: gpui-component's editor has
//! range and gutter decorations but no block widgets or filler lines.

mod model;
mod view;

pub use model::{Diff, Kind, Line, Pair, Row, Side, SplitRow, diff};
pub use view::{DiffView, Mode, OnAdd, OnPick, PreparedDiff, Spot, prepare, row_json, split_json};
