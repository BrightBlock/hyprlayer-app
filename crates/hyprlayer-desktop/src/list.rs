//! Helpers shared by virtualized `gpui::List` views.

use std::ops::Range;

use gpui::{ListOffset, ListState, px};

/// The minimal `(old_range, replacement_count)` to pass to `ListState::splice`, or `None` when
/// `old` and `new` are identical.
pub fn changed_span<T: PartialEq>(old: &[T], new: &[T]) -> Option<(Range<usize>, usize)> {
    if old == new {
        return None;
    }
    let lead = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[lead..]
        .iter()
        .rev()
        .zip(new[lead..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    Some((lead..old.len() - tail, new.len() - lead - tail))
}

/// Reveals `ix` even when intermediate items are still unmeasured (where `scroll_to_reveal_item`
/// sums unmeasured heights as zero).
pub fn reveal(state: &ListState, ix: usize) {
    if state.bounds_for_item(ix).is_some() {
        state.scroll_to_reveal_item(ix);
    } else {
        state.scroll_to(ListOffset {
            item_ix: ix,
            offset_in_item: px(0.0),
        });
    }
}
