use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use gpui::{Context, Entity, Subscription, Task};
use serde::{Deserialize, Deserializer, Serialize};

use super::model::Compose;
use crate::connection::{Connection, Notice};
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
    pruned_hosts: HashSet<String>,
    _connection: Option<Subscription>,
    _prune: Option<Task<()>>,
}

impl Drafts {
    pub fn load(config_dir: &Path, host: &str, io: Io) -> Self {
        let (file, by_review) = Saved::load(config_dir, FILE, SAVE_DEBOUNCE, io);
        Self {
            host: host.into(),
            by_review,
            file,
            pruned_hosts: HashSet::new(),
            _connection: None,
            _prune: None,
        }
    }

    pub fn prune_on_connect(
        &mut self,
        connection: Entity<Connection>,
        io: Io,
        cx: &mut Context<Self>,
    ) {
        let sub_io = io.clone();
        self._connection = Some(cx.subscribe(&connection, move |this, conn, notice, cx| {
            if matches!(notice, Notice::Connected) {
                this.maybe_prune(&conn, &sub_io, cx);
            }
        }));
        self.maybe_prune(&connection, &io, cx);
    }

    fn maybe_prune(&mut self, connection: &Entity<Connection>, io: &Io, cx: &mut Context<Self>) {
        let (host, generation, client) = {
            let conn = connection.read(cx);
            let host = conn.target().profile_id();
            let Some(generation) = conn.live_generation() else {
                return;
            };
            let Some(client) = conn.client() else {
                return;
            };
            (host, generation, client)
        };
        if self.pruned_hosts.contains(&host) {
            return;
        }
        let connection = connection.clone();
        let task = io.spawn(async move {
            let first = client.list_all_workstreams().await.ok()?;
            let archived = client.list_archived_workstreams().await.ok()?;
            let second = client.list_all_workstreams().await.ok()?;
            let mut kept = HashSet::new();
            kept.extend(first.into_iter().map(|w| w.item.id));
            kept.extend(archived.into_iter().map(|a| a.item.id));
            kept.extend(second.into_iter().map(|w| w.item.id));
            Some(kept)
        });
        self._prune = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(kept)) = task.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let conn = connection.read(cx);
                if conn.live_generation() != Some(generation) || conn.target().profile_id() != host
                {
                    return;
                }
                this.prune(&host, &kept);
                this.pruned_hosts.insert(host);
            });
        }));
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

    fn prune(&mut self, host: &str, kept: &HashSet<String>) {
        let prefix = format!("{host}/");
        let before = self.by_review.len();
        self.by_review
            .retain(|k, _| k.strip_prefix(&prefix).is_none_or(|ws| kept.contains(ws)));
        if self.by_review.len() != before {
            self.file.save_now(self.by_review.clone());
        }
    }

    pub fn flush(&self) {
        self.file.flush();
    }
}
