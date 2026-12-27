use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::model::Compose;
use crate::features::session::drafts::key;
use crate::features::session::saved::Saved;
use crate::io::Io;

const FILE: &str = "native-review-drafts.json";
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub compose: Compose,
    pub text: String,
    pub anchor: String,
    pub initial: String,
    pub sent_as: Option<Compose>,
}

pub struct Drafts {
    host: String,
    by_review: BTreeMap<String, Vec<Draft>>,
    file: Saved<BTreeMap<String, Vec<Draft>>>,
}

impl Drafts {
    pub fn load(config_dir: &Path, host: &str, io: Io) -> Self {
        let (file, by_review) = Saved::load(config_dir, FILE, SAVE_DEBOUNCE, io);
        Self {
            host: host.into(),
            by_review,
            file,
        }
    }

    pub fn get(&self, workstream: &str) -> Vec<Draft> {
        self.by_review
            .get(&key(&self.host, workstream))
            .cloned()
            .unwrap_or_default()
    }

    pub fn set(&mut self, workstream: &str, drafts: Vec<Draft>) {
        let key = key(&self.host, workstream);
        let changed = match drafts.is_empty() {
            true => self.by_review.remove(&key).is_some(),
            false => self.by_review.insert(key, drafts.clone()).as_ref() != Some(&drafts),
        };
        if changed {
            self.file.save(self.by_review.clone());
        }
    }

    pub fn flush(&self) {
        self.file.flush();
    }
}
