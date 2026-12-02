//! `writtenDocs.ts`: per workstream, the docs the thoughts index saw its sessions write, by file name.

use std::collections::HashMap;

use gpui::{App, Global};

use super::tools::{doc_kind_for_path, WrittenDocs};

/// Observe it to hear of a doc the index credits to a workstream.
#[derive(Default)]
pub struct Written {
    by_workstream: HashMap<String, WrittenDocs>,
    rev: u64,
}

impl Global for Written {}

static EMPTY: WrittenDocs = WrittenDocs::EMPTY;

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
pub fn record(ids: &[String], workstream: &str, cx: &mut App) {
    let docs: Vec<&String> = (ids.iter())
        .filter(|id| doc_kind_for_path(id).is_some())
        .collect();
    if docs.is_empty() {
        return;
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
}

/// `forgetWrittenDocs`: a removed doc leaves every workstream that names it.
pub fn forget(ids: &[String], cx: &mut App) {
    let written = cx.default_global::<Written>();
    let changed = (written.by_workstream.values_mut())
        .map(|slice| ids.iter().fold(false, |hit, id| slice.forget(id) | hit))
        .fold(false, |a, b| a | b);
    written.rev += u64::from(changed);
}
