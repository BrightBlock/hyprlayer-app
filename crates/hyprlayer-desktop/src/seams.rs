//! Cross-feature registration seams wired at shell startup so features never form import cycles.

use std::rc::Rc;

use gpui::{App, Entity, Global, Window};

use crate::navigation::Navigation;

pub type FolderPick = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type BrowseFolder =
    Rc<dyn Fn(&'static str, Option<String>, Entity<Navigation>, FolderPick, &mut Window, &mut App)>;

#[derive(Default, Clone)]
pub struct Seams {
    pub browse_folder: Option<BrowseFolder>,
}

impl Global for Seams {}

pub fn register_browse_folder(f: BrowseFolder, cx: &mut App) {
    cx.default_global::<Seams>().browse_folder = Some(f);
}

pub fn browse_folder(
    title: &'static str,
    start: Option<String>,
    nav: Entity<Navigation>,
    pick: FolderPick,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(open) = cx
        .try_global::<Seams>()
        .and_then(|s| s.browse_folder.clone())
    {
        open(title, start, nav, pick, window, cx);
    }
}
