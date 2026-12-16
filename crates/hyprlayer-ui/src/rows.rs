//! Two row tiers, never three (ADR-0006 "Row tiers"), with the list-row hover.

use crate::scale::zpx;
use gpui::{App, Div, InteractiveElement, Rems, Stateful, Styled, div};

use crate::theme::tokens;

/// A page header row: the projects panel's and every main-area page's, so their bottom
/// dividers run as one line. The height includes the row's own 1px bottom border.
pub const HEADER_H: f32 = 40.0;

pub fn header_height() -> Rems {
    zpx(HEADER_H)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Compact,
    Standard,
}

impl Tier {
    pub fn height(self) -> Rems {
        match self {
            Self::Compact => zpx(28.0),
            Self::Standard => zpx(36.0),
        }
    }

    fn radius(self) -> Rems {
        match self {
            Self::Compact => zpx(6.0),
            Self::Standard => zpx(8.0),
        }
    }
}

/// A positioned list row at `tier`, hovering `edge/50` (`rowClass`'s `ROW_HOVER`).
pub fn row(id: impl Into<gpui::ElementId>, tier: Tier, cx: &App) -> Stateful<Div> {
    let edge = tokens(cx).edge;
    div()
        .id(id)
        .relative()
        .h(tier.height())
        .rounded(tier.radius())
        .flex()
        .flex_row()
        .items_center()
        .px(zpx(10.0))
        .cursor_pointer()
        .hover(move |s| s.bg(edge.opacity(0.5)))
}
