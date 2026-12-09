//! `keepUnsent`: each session's queued and unechoed sends, saved whenever they change, so a quit
//! or a closed tab keeps them for the session's next open (`unsentFromLastLoad`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::saved::Saved;
use super::store::Unsent;
use crate::io::Io;

const FILE: &str = "native-unsent.json";

pub struct Kept {
    /// By `drafts::key`.
    unsent: BTreeMap<String, Unsent>,
    file: Saved<BTreeMap<String, Unsent>>,
}

impl Kept {
    pub fn load(config_dir: &Path, io: Io) -> Self {
        let (file, unsent) = Saved::load(config_dir, FILE, Duration::ZERO, io);
        Self { unsent, file }
    }

    pub fn get(&self, key: &str) -> Unsent {
        self.unsent.get(key).cloned().unwrap_or_default()
    }

    /// Both lists empty removes the session's entry.
    pub fn set(&mut self, key: &str, unsent: Unsent) {
        let changed = match unsent.is_empty() {
            true => self.unsent.remove(key).is_some(),
            false => self.unsent.insert(key.into(), unsent.clone()).as_ref() != Some(&unsent),
        };
        if changed {
            self.file.save(self.unsent.clone());
        }
    }

    pub fn flush(&self) {
        self.file.flush();
    }
}
