//! Unsent composer text per session, kept in memory and in this client's own state file (the
//! webview keeps its drafts in its own storage). An empty draft is never stored.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use gpui::{Context, Entity, EventEmitter, Global};

use super::saved::Saved;
use crate::io::Io;

const FILE: &str = "native-drafts.json";
/// Typing saves once it pauses.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

pub struct Drafts {
    /// By `key`.
    texts: BTreeMap<String, String>,
    file: Saved<BTreeMap<String, String>>,
}

pub struct SavedDrafts(pub Entity<Drafts>);

impl Global for SavedDrafts {}

pub struct Replaced {
    pub key: String,
    pub text: String,
}

impl EventEmitter<Replaced> for Drafts {}

/// By host as well as session, so two hosts' sessions never share one.
pub fn key(host: &str, session: &str) -> String {
    format!("{host}/{session}")
}

/// `returnQueuedToDraft`: returned messages go ahead of the draft, none of it lost.
pub fn ahead_of<'a>(returned: impl IntoIterator<Item = &'a str>, draft: &'a str) -> String {
    returned
        .into_iter()
        .chain([draft])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn tab(workstream: &str, tab: u32) -> String {
    format!("tab:{workstream}:{tab}")
}

pub fn holds(draft: &str, returned: &str) -> bool {
    format!("\n\n{draft}\n\n").contains(&format!("\n\n{}\n\n", returned.trim()))
}

impl Drafts {
    pub fn load(config_dir: &Path, io: Io) -> Self {
        let (file, texts) = Saved::load(config_dir, FILE, SAVE_DEBOUNCE, io);
        Self { texts, file }
    }

    pub fn get(&self, key: &str) -> &str {
        self.texts.get(key).map_or("", String::as_str)
    }

    pub fn set(&mut self, key: &str, text: &str) {
        let changed = if text.trim().is_empty() {
            self.texts.remove(key).is_some()
        } else {
            self.texts.insert(key.into(), text.into()).as_deref() != Some(text)
        };
        if changed {
            self.file.save(self.texts.clone());
        }
    }

    pub fn replace(&mut self, key: &str, was: &str, text: &str, cx: &mut Context<Self>) {
        let now = self.get(key);
        let text = match now.trim() == was.trim() {
            true => text.to_string(),
            false if text.is_empty() || holds(now, text) => return,
            false => ahead_of([text], now),
        };
        self.set(key, &text);
        let key = key.to_string();
        cx.emit(Replaced { key, text });
    }

    pub fn carry(&mut self, from: &str, to: &str) {
        let Some(text) = self.texts.get(from).filter(|_| from != to).cloned() else {
            return;
        };
        let kept = self.get(to);
        let text = match kept {
            "" => text,
            kept if holds(kept, &text) => kept.to_string(),
            kept => ahead_of([text.as_str()], kept),
        };
        self.set(from, "");
        self.set(to, &text);
    }

    /// Writes a save still waiting out its debounce.
    pub fn flush(&self) -> bool {
        self.file.flush()
    }
}
