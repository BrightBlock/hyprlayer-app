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

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::*;

    fn at(top: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(top)), size(px(100.), px(height)))
    }

    #[test]
    fn a_row_running_off_the_top_keeps_its_share_above_the_edge() {
        let view = at(80., 600.);
        let rows = [("a", at(-500., 100.)), ("b", at(30., 200.))];
        let mut place = Place::read(px(600.), view, rows).expect("b is on the edge");
        // b doubles in height and lands far below: a quarter of it still sits above the edge.
        let moved = place.reflow(px(300.), view, [("b", at(900., 400.))]);
        assert_eq!(moved, Some(px(80. - 100. - 900.)));
    }

    #[test]
    fn a_row_starting_in_view_keeps_its_distance_from_the_edge() {
        let view = at(80., 600.);
        let mut place = Place::read(px(600.), view, [("a", at(100., 50.))]).expect("a is in view");
        assert_eq!(
            place.reflow(px(300.), view, [("a", at(400., 90.))]),
            Some(px(-300.))
        );
    }

    #[test]
    fn an_unchanged_width_or_a_gone_row_moves_nothing() {
        let view = at(80., 600.);
        let mut place = Place::read(px(600.), view, [("a", at(100., 50.))]).expect("a is in view");
        assert_eq!(place.reflow(px(600.), view, [("a", at(400., 50.))]), None);
        assert_eq!(place.reflow(px(300.), view, [("b", at(400., 50.))]), None);
    }
}
