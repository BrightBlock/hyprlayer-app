//! Unsent composer text per session, kept in memory and in this client's own state file (the
//! webview keeps its drafts in its own storage). An empty draft is never stored.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use gpui::{Context, Entity, EventEmitter, Global};
use serde::{Deserialize, Serialize};

use super::saved::Saved;
use crate::io::Io;

const FILE: &str = "native-drafts.json";
const TOKENS_FILE: &str = "native-draft-agents.json";
/// Typing saves once it pauses.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftToken {
    pub key: String,
    pub name: String,
    pub start: usize,
    pub end: usize,
}

impl DraftToken {
    pub fn matches_text(&self, text: &str) -> bool {
        self.start < self.end
            && self.end <= text.len()
            && text.is_char_boundary(self.start)
            && text.is_char_boundary(self.end)
            && &text[self.start..self.end] == self.name
    }

    pub fn shifted(&self, delta: usize) -> Self {
        Self {
            key: self.key.clone(),
            name: self.name.clone(),
            start: self.start.saturating_add(delta),
            end: self.end.saturating_add(delta),
        }
    }
}

pub struct Drafts {
    /// By `key`.
    texts: BTreeMap<String, String>,
    file: Saved<BTreeMap<String, String>>,
    tokens: BTreeMap<String, Vec<DraftToken>>,
    tokens_file: Saved<BTreeMap<String, Vec<DraftToken>>>,
}

pub struct SavedDrafts(pub Entity<Drafts>);

impl Global for SavedDrafts {}

pub struct Replaced {
    pub key: String,
    pub text: String,
    pub tokens: Vec<DraftToken>,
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

pub fn ahead_of_with_tokens<'a>(
    returned: impl IntoIterator<Item = &'a str>,
    draft: &'a str,
    draft_tokens: &[DraftToken],
) -> (String, Vec<DraftToken>) {
    let prefix_parts: Vec<&str> = returned
        .into_iter()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    let trimmed_draft = draft.trim();
    if trimmed_draft.is_empty() {
        return (prefix_parts.join("\n\n"), Vec::new());
    }
    let leading_trim = draft.len() - draft.trim_start().len();
    let (joined, shift_add) = if prefix_parts.is_empty() {
        (trimmed_draft.to_string(), 0)
    } else {
        let prefix = prefix_parts.join("\n\n");
        let add = prefix.len() + 2;
        (format!("{prefix}\n\n{trimmed_draft}"), add)
    };
    let shifted = draft_tokens
        .iter()
        .filter_map(|t| {
            let start = t.start.checked_sub(leading_trim)?.checked_add(shift_add)?;
            let end = t.end.checked_sub(leading_trim)?.checked_add(shift_add)?;
            let next = DraftToken {
                key: t.key.clone(),
                name: t.name.clone(),
                start,
                end,
            };
            next.matches_text(&joined).then_some(next)
        })
        .collect();
    (joined, shifted)
}

pub fn valid_tokens(text: &str, tokens: &[DraftToken]) -> Vec<DraftToken> {
    let mut out: Vec<DraftToken> = tokens
        .iter()
        .filter(|t| t.matches_text(text))
        .cloned()
        .collect();
    out.sort_by_key(|t| t.start);
    let mut non_overlapping: Vec<DraftToken> = Vec::with_capacity(out.len());
    for token in out {
        if non_overlapping
            .last()
            .is_none_or(|prev| prev.end <= token.start)
        {
            non_overlapping.push(token);
        }
    }
    non_overlapping
}

impl Drafts {
    pub fn load(config_dir: &Path, io: Io) -> Self {
        let (file, texts) = Saved::load(config_dir, FILE, SAVE_DEBOUNCE, io.clone());
        let (tokens_file, tokens) = Saved::load(config_dir, TOKENS_FILE, SAVE_DEBOUNCE, io);
        Self {
            texts,
            file,
            tokens,
            tokens_file,
        }
    }

    pub fn get(&self, key: &str) -> &str {
        self.texts.get(key).map_or("", String::as_str)
    }

    pub fn get_tokens(&self, key: &str) -> Vec<DraftToken> {
        let text = self.get(key);
        self.tokens
            .get(key)
            .map(|tokens| valid_tokens(text, tokens))
            .unwrap_or_default()
    }

    pub fn set(&mut self, key: &str, text: &str) {
        let kept = self
            .tokens
            .get(key)
            .map(|tokens| valid_tokens(text, tokens))
            .unwrap_or_default();
        self.set_with_tokens(key, text, kept);
    }

    pub fn set_with_tokens(&mut self, key: &str, text: &str, tokens: Vec<DraftToken>) {
        let tokens = if text.trim().is_empty() {
            Vec::new()
        } else {
            valid_tokens(text, &tokens)
        };
        let text_changed = if text.trim().is_empty() {
            self.texts.remove(key).is_some()
        } else {
            self.texts.insert(key.into(), text.into()).as_deref() != Some(text)
        };
        let tokens_changed = if tokens.is_empty() {
            self.tokens.remove(key).is_some()
        } else {
            self.tokens.insert(key.into(), tokens.clone()).as_ref() != Some(&tokens)
        };
        if text_changed {
            self.file.save(self.texts.clone());
        }
        if tokens_changed {
            self.tokens_file.save(self.tokens.clone());
        }
    }

    pub fn replace(&mut self, key: &str, was: &str, text: &str, cx: &mut Context<Self>) {
        let now = self.get(key).to_string();
        let now_tokens = self.get_tokens(key);
        let (next_text, next_tokens) = match now.trim() == was.trim() {
            true => (text.to_string(), Vec::new()),
            false if text.is_empty() || holds(&now, text) => return,
            false => ahead_of_with_tokens([text], &now, &now_tokens),
        };
        self.set_with_tokens(key, &next_text, next_tokens.clone());
        let key = key.to_string();
        cx.emit(Replaced {
            key,
            text: next_text,
            tokens: next_tokens,
        });
    }

    pub fn carry(&mut self, from: &str, to: &str) {
        let Some(text) = self.texts.get(from).filter(|_| from != to).cloned() else {
            return;
        };
        let from_tokens = self.get_tokens(from);
        let kept = self.get(to).to_string();
        let kept_tokens = self.get_tokens(to);
        let (next_text, next_tokens) = match kept.as_str() {
            "" => (text, from_tokens),
            kept if holds(kept, &text) => (kept.to_string(), kept_tokens),
            kept => {
                let (joined, mut shifted_kept) =
                    ahead_of_with_tokens([text.as_str()], kept, &kept_tokens);
                let leading_trim = text.len() - text.trim_start().len();
                let mut combined: Vec<DraftToken> = from_tokens
                    .into_iter()
                    .filter_map(|t| {
                        let start = t.start.checked_sub(leading_trim)?;
                        let end = t.end.checked_sub(leading_trim)?;
                        let next = DraftToken {
                            key: t.key,
                            name: t.name,
                            start,
                            end,
                        };
                        next.matches_text(&joined).then_some(next)
                    })
                    .collect();
                combined.append(&mut shifted_kept);
                (joined, combined)
            }
        };
        self.set_with_tokens(from, "", Vec::new());
        self.set_with_tokens(to, &next_text, next_tokens);
    }

    /// Writes a save still waiting out its debounce.
    pub fn flush(&self) -> bool {
        let texts_ok = self.file.flush();
        let tokens_ok = self.tokens_file.flush();
        texts_ok && tokens_ok
    }
}
