use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use gpui::{Context, Entity, Subscription};
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use serde::{Deserialize, Deserializer, Serialize};

use super::model::Compose;
use crate::connection::Connection;
use crate::features::session::drafts::key;
use crate::features::session::saved::Saved;
use crate::io::Io;
use crate::query::Query;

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

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SavedReview {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composers: Vec<Draft>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

impl SavedReview {
    pub fn is_empty(&self) -> bool {
        self.composers.is_empty() && self.summary.trim().is_empty()
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredReview {
    Full {
        #[serde(default)]
        composers: Vec<Draft>,
        #[serde(default)]
        summary: String,
    },
    Legacy(Vec<Draft>),
}

impl<'de> Deserialize<'de> for SavedReview {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match StoredReview::deserialize(deserializer)? {
            StoredReview::Full { composers, summary } => Ok(Self { composers, summary }),
            StoredReview::Legacy(composers) => Ok(Self {
                composers,
                summary: String::new(),
            }),
        }
    }
}

pub struct Drafts {
    host: String,
    by_review: BTreeMap<String, SavedReview>,
    file: Saved<BTreeMap<String, SavedReview>>,
    _watches: Vec<Subscription>,
}

impl Drafts {
    pub fn load(config_dir: &Path, host: &str, io: Io) -> Self {
        let (file, by_review) = Saved::load(config_dir, FILE, SAVE_DEBOUNCE, io);
        Self {
            host: host.into(),
            by_review,
            file,
            _watches: Vec::new(),
        }
    }

    pub fn watch(
        &mut self,
        workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
        archived: Entity<Query<(), Vec<ArchivedWorkstreamView>>>,
        connection: Entity<Connection>,
        cx: &mut Context<Self>,
    ) {
        let try_prune = {
            let workstreams = workstreams.clone();
            let archived = archived.clone();
            let connection = connection.clone();
            move |this: &mut Self, cx: &mut Context<Self>| {
                let (ws, arch) = (workstreams.read(cx), archived.read(cx));
                if !ws.settled()
                    || !arch.settled()
                    || ws.error().is_some()
                    || arch.error().is_some()
                {
                    return;
                }
                let (Some(active), Some(archived)) = (ws.current(cx), arch.current(cx)) else {
                    return;
                };
                let kept: HashSet<&str> = active
                    .iter()
                    .map(|w| w.item.id.as_str())
                    .chain(archived.iter().map(|a| a.item.id.as_str()))
                    .collect();
                let host = connection.read(cx).target().profile_id();
                this.prune(&host, &kept);
            }
        };
        let on_active = try_prune.clone();
        self._watches = vec![
            cx.observe(&workstreams, move |this, _, cx| on_active(this, cx)),
            cx.observe(&archived, move |this, _, cx| try_prune(this, cx)),
        ];
    }

    pub fn get(&self, workstream: &str) -> SavedReview {
        self.by_review
            .get(&key(&self.host, workstream))
            .cloned()
            .unwrap_or_default()
    }

    pub fn set(&mut self, workstream: &str, saved: SavedReview) {
        if self.apply(workstream, saved) {
            self.file.save(self.by_review.clone());
        }
    }

    pub fn set_now(&mut self, workstream: &str, saved: SavedReview) {
        if self.apply(workstream, saved) {
            self.file.save_now(self.by_review.clone());
        } else {
            self.file.flush();
        }
    }

    fn apply(&mut self, workstream: &str, saved: SavedReview) -> bool {
        let key = key(&self.host, workstream);
        match saved.is_empty() {
            true => self.by_review.remove(&key).is_some(),
            false => self.by_review.insert(key, saved.clone()).as_ref() != Some(&saved),
        }
    }

    fn prune(&mut self, host: &str, active: &HashSet<&str>) {
        let prefix = format!("{host}/");
        let before = self.by_review.len();
        self.by_review
            .retain(|k, _| k.strip_prefix(&prefix).is_none_or(|ws| active.contains(ws)));
        if self.by_review.len() != before {
            self.file.save_now(self.by_review.clone());
        }
    }

    pub fn flush(&self) {
        self.file.flush();
    }
}
