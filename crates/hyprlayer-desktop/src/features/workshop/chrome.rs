//! Workshop chrome re-exports from `hyprlayer-ui` for workshop submodules.

pub use crate::error::error_note_raw as error_note;
pub use hyprlayer_ui::button::{Btn, Look as Variant, OnClick as Click};
pub use hyprlayer_ui::card::{empty_state, panel as card, with_code};
pub use hyprlayer_ui::field::{text_area, text_input};
pub use hyprlayer_ui::list_frame::{
    bordered_row, detail_width, editor_at_least, frame, list_card_row, list_header, nav_filter_row,
    nav_group_label, strip_tab, ListCard as Card, LIST_WIDTH, NAV_WIDTH,
};
pub use hyprlayer_ui::note::callout;
pub use hyprlayer_ui::popover::{menu, menu_above, menu_item};
pub use hyprlayer_ui::segmented::{pill_row as segmented, Segment};
pub use hyprlayer_ui::switch::{toggle, toggle_row};
