//! A scrolled-up reader's place, kept by row: a scroll offset in pixels points elsewhere once a
//! new width reflows the rows above it.

use gpui::{px, Bounds, Pixels};

/// The row on the view's top edge, as last painted at `width`.
pub struct Place {
    row: String,
    width: Pixels,
    /// The row's top less the view's: negative while the row runs off the top.
    lead: Pixels,
    height: Pixels,
}

impl Place {
    pub fn read<'a>(
        width: Pixels,
        view: Bounds<Pixels>,
        rows: impl IntoIterator<Item = (&'a str, Bounds<Pixels>)>,
    ) -> Option<Self> {
        rows.into_iter()
            .find(|(_, row)| row.bottom() > view.top())
            .map(|(id, row)| Self {
                row: id.to_string(),
                width,
                lead: row.top() - view.top(),
                height: row.size.height,
            })
    }

    /// Once the rows are `width` wide instead, how far to move the scroll offset to put the row
    /// back; a row running off the top keeps the same share of itself above the edge. The place
    /// then holds for `width`, so a further reflow before the next read starts from the same row.
    pub fn reflow<'a>(
        &mut self,
        width: Pixels,
        view: Bounds<Pixels>,
        rows: impl IntoIterator<Item = (&'a str, Bounds<Pixels>)>,
    ) -> Option<Pixels> {
        if width == self.width {
            return None;
        }
        let (_, row) = rows.into_iter().find(|(id, _)| *id == self.row)?;
        self.width = width;
        let lead = if self.lead < px(0.) {
            self.lead * (row.size.height / self.height)
        } else {
            self.lead
        };
        Some(view.top() + lead - row.top())
    }
}
