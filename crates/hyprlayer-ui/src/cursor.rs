use gpui::{Bounds, Div, ListOffset, ListState, Pixels, Styled, div, px};

use crate::scale::zpx;
use crate::theme::Tokens;

const JUMP: usize = 4;
const LINE: Pixels = px(32.);

pub fn bar(focused: bool, t: &Tokens) -> Div {
    div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(zpx(3.))
        .bg(match focused {
            true => t.cursor.bar,
            false => t.cursor.rest,
        })
}

pub fn reveal(list: &ListState, ix: usize, margin: usize) {
    let Some(last) = list.item_count().checked_sub(1) else {
        return;
    };
    let top = list.logical_scroll_top();
    let first = ix.saturating_sub(margin);
    let to = |item_ix| {
        list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(0.),
        })
    };
    if first < top.item_ix || (first == top.item_ix && top.offset_in_item > px(0.)) {
        return to(match top.item_ix - first <= margin + 1 {
            true => first,
            false => ix.saturating_sub(JUMP),
        });
    }
    let view = list.viewport_bounds();
    let near = (ix + margin).min(last);
    match list
        .bounds_for_item(near)
        .or_else(|| list.bounds_for_item(ix))
        .zip(list.bounds_for_item(ix))
    {
        Some((near, at)) => {
            let below = near.top() + near.size.height.min(LINE) - view.bottom();
            list.scroll_by(below.min(at.top() - view.top()).max(px(0.)));
        }
        None => to(ix.saturating_sub(JUMP)),
    }
}

pub fn bring_into_view(list: &ListState, item: Bounds<Pixels>) {
    let (view, gap) = (list.viewport_bounds(), px(12.));
    let above = item.top() - view.top() - gap;
    let below = item.bottom() - view.bottom() + gap;
    list.scroll_by(match above < px(0.) {
        true => above,
        false => below.min(above).max(px(0.)),
    });
}

pub fn page(list: &ListState, forward: bool, at: usize) -> usize {
    let Some(last) = list.item_count().checked_sub(1) else {
        return 0;
    };
    let view = list.viewport_bounds();
    let top = list.logical_scroll_top().item_ix;
    if !forward {
        list.scroll_by(-view.size.height * 0.9);
        let to = list.logical_scroll_top();
        return (to.item_ix + usize::from(to.offset_in_item > px(0.)))
            .min(at.saturating_sub(1))
            .min(last);
    }
    let whole = (top..=last)
        .take_while(|ix| {
            list.bounds_for_item(*ix)
                .is_some_and(|b| b.bottom() <= view.bottom())
        })
        .last()
        .filter(|ix| *ix > top);
    match whole {
        Some(ix) if ix == last => last,
        Some(ix) => {
            list.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
            ix
        }
        None => {
            list.scroll_by(view.size.height * 0.9);
            list.logical_scroll_top().item_ix.max(top).min(last)
        }
    }
}
