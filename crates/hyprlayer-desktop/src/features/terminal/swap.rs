//! The agent terminals a server swap ends and then restarts: their views say nothing in between.

use std::collections::HashSet;

use gpui::{App, Global};

#[derive(Default)]
pub(super) struct Swap {
    held: HashSet<String>,
    resumed: HashSet<String>,
}

impl Global for Swap {}

impl Swap {
    pub(super) fn holds(terminal: &str, cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|s| s.held.contains(terminal))
    }

    pub(super) fn resumed(terminal: &str, cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|s| s.resumed.contains(terminal))
    }
}

pub fn hold_exits(terminals: impl IntoIterator<Item = String>, cx: &mut App) {
    let swap = cx.default_global::<Swap>();
    swap.held = terminals.into_iter().collect();
    swap.resumed.clear();
}

/// The swap is over: a resumed terminal's view starts over, and any other that ended says so.
pub fn release_exits(resumed: Vec<String>, cx: &mut App) {
    let swap = cx.default_global::<Swap>();
    swap.held.clear();
    swap.resumed = resumed.into_iter().collect();
}
