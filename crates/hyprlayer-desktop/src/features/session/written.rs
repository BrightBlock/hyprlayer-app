//! `writtenDocs.ts`: per workstream, the docs the thoughts index saw its sessions write, by file name.

use std::collections::HashMap;

use gpui::{App, Global};

use super::tools::{base_name, doc_kind_for_path};

const MAX_ENTRIES: usize = 200;

/// File name to indexed path, oldest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WrittenDocs(Vec<(String, String)>);

static EMPTY: WrittenDocs = WrittenDocs(Vec::new());

impl WrittenDocs {
    pub fn get(&self, name: &str) -> Option<&str> {
        (self.0.iter())
            .find(|(n, _)| n == name)
            .map(|(_, path)| path.as_str())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(n, _)| n.as_str())
    }

    fn record(&mut self, id: &str) {
        let name = base_name(id).to_string();
        self.0.retain(|(n, _)| *n != name);
        self.0.push((name, id.to_string()));
        let over = self.0.len().saturating_sub(MAX_ENTRIES);
        self.0.drain(..over);
    }

    fn forget(&mut self, id: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|(_, path)| path != id);
        self.0.len() != before
    }
}

#[derive(Default)]
struct Written {
    by_workstream: HashMap<String, WrittenDocs>,
    rev: u64,
}

impl Global for Written {}

pub fn of<'a>(workstream: &str, cx: &'a App) -> &'a WrittenDocs {
    (cx.try_global::<Written>())
        .and_then(|w| w.by_workstream.get(workstream))
        .unwrap_or(&EMPTY)
}

/// Bumped on every change, for memos keyed on what the index has seen.
pub fn rev(cx: &App) -> u64 {
    cx.try_global::<Written>().map_or(0, |w| w.rev)
}

/// `recordWrittenDocs` for one active workstream.
pub fn record(ids: &[String], workstream: &str, cx: &mut App) -> bool {
    let docs: Vec<&String> = (ids.iter())
        .filter(|id| doc_kind_for_path(id).is_some())
        .collect();
    if docs.is_empty() {
        return false;
    }
    let written = cx.default_global::<Written>();
    let slice = written
        .by_workstream
        .entry(workstream.to_string())
        .or_default();
    let before = slice.clone();
    docs.into_iter().for_each(|id| slice.record(id));
    let changed = *slice != before;
    written.rev += u64::from(changed);
    changed
}

/// `forgetWrittenDocs`: a removed doc leaves every workstream that names it.
pub fn forget(ids: &[String], cx: &mut App) -> bool {
    let written = cx.default_global::<Written>();
    let changed = (written.by_workstream.values_mut())
        .map(|slice| ids.iter().fold(false, |hit, id| slice.forget(id) | hit))
        .fold(false, |a, b| a | b);
    written.rev += u64::from(changed);
    changed
}
