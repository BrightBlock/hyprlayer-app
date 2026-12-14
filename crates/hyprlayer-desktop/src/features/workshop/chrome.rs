//! Workshop chrome re-exports from `hyprlayer-ui` for workshop submodules.

pub use crate::error::error_note_raw as error_note;
pub use hyprlayer_ui::button::Btn;
pub use hyprlayer_ui::card::{empty_state, panel as card};
pub use hyprlayer_ui::field::text_input;
pub use hyprlayer_ui::list_frame::{
    ListCard as Card, NAV_WIDTH, bordered_row, detail_width, frame, list_card_row, list_header,
    nav_filter_row, nav_group_label, strip_tab,
};
pub use hyprlayer_ui::note::callout;
pub use hyprlayer_ui::popover::{menu, menu_item};
pub use hyprlayer_ui::segmented::{Segment, pill_row as segmented};
pub use hyprlayer_ui::switch::toggle_row;
