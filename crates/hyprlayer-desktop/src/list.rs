//! Helpers shared by virtualized `gpui::List` views.

use std::ops::Range;

use gpui::{px, ListOffset, ListState};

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

#[cfg(test)]
mod tests {
    use super::changed_span;

    fn apply(old: &[&str], new: &[&str]) -> Vec<&'static str> {
        // Verify that applying the returned splice transforms `old` into `new`.
        let mut out: Vec<&str> = old.to_vec();
        if let Some((range, count)) = changed_span(old, new) {
            let start = range.start;
            let replacement = &new[start..start + count];
            out.splice(range, replacement.iter().copied());
        }
        assert_eq!(out.as_slice(), new);
        Vec::new()
    }

    #[test]
    fn identical_lists_return_none() {
        assert_eq!(changed_span::<&str>(&[], &[]), None);
        assert_eq!(changed_span(&["a", "b", "c"], &["a", "b", "c"]), None);
    }

    #[test]
    fn insert_in_middle() {
        let old = ["a", "b", "d", "e"];
        let new = ["a", "b", "c", "d", "e"];
        assert_eq!(changed_span(&old, &new), Some((2..2, 1)));
        apply(&old, &new);
    }

    #[test]
    fn remove_in_middle() {
        let old = ["a", "b", "c", "d", "e"];
        let new = ["a", "b", "d", "e"];
        assert_eq!(changed_span(&old, &new), Some((2..3, 0)));
        apply(&old, &new);
    }

    #[test]
    fn replace_in_middle() {
        let old = ["a", "b", "c", "d"];
        let new = ["a", "x", "y", "d"];
        assert_eq!(changed_span(&old, &new), Some((1..3, 2)));
        apply(&old, &new);
    }

    #[test]
    fn filter_shrinking_list() {
        let old = ["alpha", "beta", "gamma", "delta", "epsilon"];
        let new = ["alpha", "delta"];
        assert_eq!(changed_span(&old, &new), Some((1..5, 1)));
        apply(&old, &new);

        let empty: [&str; 0] = [];
        assert_eq!(changed_span(&old, &empty), Some((0..5, 0)));
        apply(&old, &empty);
    }

    #[test]
    fn collapse_and_expand_folder_in_middle() {
        let expanded = ["dir:a", "a/1", "a/2", "dir:b", "b/1", "b/2", "dir:c", "c/1"];
        let collapsed = ["dir:a", "a/1", "a/2", "dir:b:closed", "dir:c", "c/1"];
        assert_eq!(changed_span(&expanded, &collapsed), Some((3..6, 1)));
        apply(&expanded, &collapsed);

        assert_eq!(changed_span(&collapsed, &expanded), Some((3..4, 3)));
        apply(&collapsed, &expanded);
    }
}
