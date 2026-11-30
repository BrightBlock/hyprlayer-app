//! The blank-state art, the Hyprlayer mark, the tour's caret and `icon`'s own glyphs, served
//! beside the bundled icons.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

pub const FIRST_RUN: &str = "art/first-run.svg";
pub const SESSION: &str = "art/session.svg";
pub const LIBRARY: &str = "art/library.svg";
/// Three layers at their own opacity, tinted by the caller's text colour.
pub const MARK: &str = "brand/mark.svg";
pub const CARET_FILL: &str = "tour/caret-fill.svg";
/// The caret's two outer edges, by the side of its anchor the coach mark took.
pub const CARET_TOP: &str = "tour/caret-top.svg";
pub const CARET_BOTTOM: &str = "tour/caret-bottom.svg";
pub const CARET_LEFT: &str = "tour/caret-left.svg";
pub const CARET_RIGHT: &str = "tour/caret-right.svg";

const FILES: &[(&str, &[u8])] = &[
    (
        FIRST_RUN,
        include_bytes!("../../../src/assets/art/first-run.svg"),
    ),
    (
        SESSION,
        include_bytes!("../../../src/assets/art/session.svg"),
    ),
    (
        LIBRARY,
        include_bytes!("../../../src/assets/art/library.svg"),
    ),
    (MARK, include_bytes!("../assets/mark.svg")),
    (CARET_FILL, include_bytes!("../assets/caret-fill.svg")),
    (CARET_TOP, include_bytes!("../assets/caret-top.svg")),
    (CARET_BOTTOM, include_bytes!("../assets/caret-bottom.svg")),
    (CARET_LEFT, include_bytes!("../assets/caret-left.svg")),
    (CARET_RIGHT, include_bytes!("../assets/caret-right.svg")),
];

/// The asset source the app runs with: these files, then the icons.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        match FILES
            .iter()
            .chain(crate::icon::GLYPHS)
            .find(|(p, _)| *p == path)
        {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(bytes))),
            None => crate::icon::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let ours = FILES
            .iter()
            .chain(crate::icon::GLYPHS)
            .filter(|(p, _)| p.starts_with(path))
            .map(|(p, _)| SharedString::from(*p));
        Ok(crate::icon::Assets
            .list(path)?
            .into_iter()
            .chain(ours)
            .collect())
    }
}
