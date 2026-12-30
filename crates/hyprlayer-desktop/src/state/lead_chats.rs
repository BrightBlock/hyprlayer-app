use std::collections::BTreeMap;

use crate::tabs::tree::{LEAD_CHAT, Layout, Tab, TabSpec, WsTabs};

// WHY: an older build drops a field it doesn't know, but keeps the tabs of a workstream it never shows.
const PREFIX: &str = "lead:";

pub fn take(tabs: &mut BTreeMap<String, WsTabs>) -> BTreeMap<String, TabSpec> {
    let (chats, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(tabs)
        .into_iter()
        .partition(|(ws, _)| ws.starts_with(PREFIX));
    *tabs = kept;
    (chats.into_iter())
        .filter_map(|(ws, chat)| {
            let spec = chat.tabs.into_iter().next()?.spec;
            Some((ws.strip_prefix(PREFIX)?.to_string(), spec))
        })
        .collect()
}

pub fn put(tabs: &mut BTreeMap<String, WsTabs>, chats: BTreeMap<String, TabSpec>) {
    tabs.extend(chats.into_iter().map(|(ws, spec)| {
        let chat = WsTabs {
            tabs: vec![Tab {
                id: LEAD_CHAT,
                pane: 1,
                spec,
            }],
            layout: Layout::Leaf(1),
            active: BTreeMap::from([(1, LEAD_CHAT)]),
            ..WsTabs::default()
        };
        (format!("{PREFIX}{ws}"), chat)
    }));
}
