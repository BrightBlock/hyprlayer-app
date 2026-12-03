//! `validateStep.ts`: how the validate step after each implement session was settled, and the
//! summaries of the reports it read, per host in this client's own file.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use gpui::Context;
use hyprlayer_core::runtime::providers::ValidationSummary;
use hyprlayer_models::{Session, Stage};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use super::report::FIX_VALIDATION_PROMPT;
use crate::io::Io;
use crate::services::Services;

const FILE: &str = "native-validate-steps.json";

/// `agent` names the validate session; `fixing` sent the findings back to the implement chat.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ValidateStep {
    Skipped,
    Inline {
        #[serde(default)]
        sent_at: Option<f64>,
        #[serde(default)]
        finished: bool,
        #[serde(default)]
        accepted: bool,
    },
    Agent {
        session_id: String,
        #[serde(default)]
        accepted: bool,
    },
    Fixing {
        sent_at: f64,
        #[serde(default)]
        finished: bool,
    },
}

/// A user item of the implement chat, oldest first.
#[derive(Clone, Debug, PartialEq)]
pub struct UserMark {
    pub created_at: Option<f64>,
    pub prompt_name: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HostSteps {
    by_implement: BTreeMap<String, ValidateStep>,
    /// By `<session>/<report item>`: a report never changes, so neither does its summary.
    summaries: BTreeMap<String, ValidationSummary>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    hosts: BTreeMap<String, HostSteps>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawHost {
    by_implement: BTreeMap<String, Value>,
    summaries: BTreeMap<String, Value>,
}

/// Entry by entry, so one another build wrote costs only itself.
fn parse(bytes: &[u8]) -> File {
    fn entries<T: DeserializeOwned>(raw: BTreeMap<String, Value>) -> BTreeMap<String, T> {
        (raw.into_iter())
            .filter_map(|(k, v)| serde_json::from_value(v).ok().map(|t| (k, t)))
            .collect()
    }
    let hosts = serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| v.get("hosts").cloned())
        .and_then(|h| serde_json::from_value::<BTreeMap<String, Value>>(h).ok())
        .unwrap_or_default();
    let hosts = (hosts.into_iter())
        .filter_map(|(name, raw)| {
            let raw = serde_json::from_value::<RawHost>(raw).ok()?;
            let host = HostSteps {
                by_implement: entries(raw.by_implement),
                summaries: entries(raw.summaries),
            };
            Some((name, host))
        })
        .collect();
    File { hosts }
}

pub struct Steps {
    host: String,
    file: File,
    writes: UnboundedSender<String>,
    /// By implement session: one click on any surface can't start two runs.
    starting: HashSet<String>,
    summarizing: HashSet<String>,
    /// Came back empty or failed, so the parse stands for this run.
    unsummarized: HashSet<String>,
}

impl Steps {
    pub fn load(config_dir: &Path, host: &str, io: &Io) -> Self {
        let path = config_dir.join(FILE);
        let file = std::fs::read(&path)
            .map(|bytes| parse(&bytes))
            .unwrap_or_default();
        let (writes, mut rx) = unbounded_channel::<String>();
        io.handle().spawn(async move {
            while let Some(mut raw) = rx.recv().await {
                while let Ok(newer) = rx.try_recv() {
                    raw = newer;
                }
                let path = path.clone();
                let written = tokio::task::spawn_blocking(move || {
                    let tmp = path.with_extension("json.tmp");
                    std::fs::write(&tmp, raw)
                        .and_then(|()| std::fs::rename(&tmp, &path))
                        .map_err(|e| (path, e))
                });
                if let Ok(Err((path, e))) = written.await {
                    log::warn!("could not save {}: {e}", path.display());
                }
            }
        });
        Self {
            host: host.to_string(),
            file,
            writes,
            starting: HashSet::new(),
            summarizing: HashSet::new(),
            unsummarized: HashSet::new(),
        }
    }

    fn host(&self) -> Option<&HostSteps> {
        self.file.hosts.get(&self.host)
    }

    fn host_mut(&mut self) -> &mut HostSteps {
        self.file.hosts.entry(self.host.clone()).or_default()
    }

    fn write(&self) {
        if let Ok(raw) = serde_json::to_string(&self.file) {
            let _ = self.writes.send(raw);
        }
    }

    pub fn step(&self, implement: &str) -> Option<&ValidateStep> {
        self.host()?.by_implement.get(implement)
    }

    pub fn set_step(&mut self, implement: &str, step: ValidateStep, cx: &mut Context<Self>) {
        if self.step(implement) == Some(&step) {
            return;
        }
        self.host_mut()
            .by_implement
            .insert(implement.to_string(), step);
        self.write();
        cx.notify();
    }

    /// `useImplementSessionFor`: this client's own link first, else the validate row's parent.
    pub fn implement_for(&self, validate: &str, sessions: &[Session]) -> Option<String> {
        let local = self.host().and_then(|h| {
            h.by_implement.iter().find_map(|(implement, step)| {
                matches!(step, ValidateStep::Agent { session_id, .. } if session_id == validate)
                    .then(|| implement.clone())
            })
        });
        local.or_else(|| {
            sessions
                .iter()
                .find(|s| s.id == validate && s.stage == Stage::Validate)
                .and_then(|s| s.parent_session_id.clone())
        })
    }

    pub fn summary(&self, item: &str) -> Option<&ValidationSummary> {
        self.host()?.summaries.get(item)
    }

    /// Read, or given up on: only a summary still to come holds the step, and a failed or empty
    /// one falls back to the parse.
    pub fn summary_settled(&self, item: &str) -> bool {
        self.summary(item).is_some() || self.unsummarized.contains(item)
    }

    /// Once per report item, on this entity so a closed surface can't strand the read.
    pub fn summarize(
        &mut self,
        item: &str,
        text: &str,
        services: &Services,
        cx: &mut Context<Self>,
    ) {
        if self.summary(item).is_some()
            || self.unsummarized.contains(item)
            || !self.summarizing.insert(item.to_string())
        {
            return;
        }
        let (item, text) = (item.to_string(), text.to_string());
        services.call(
            move |c| async move { c.summarize_validation_report(text).await },
            move |this: &mut Self, result, cx| {
                this.summarizing.remove(&item);
                match result {
                    Ok(Some(summary)) => {
                        this.host_mut().summaries.insert(item, summary);
                        this.write();
                    }
                    Ok(None) => {
                        this.unsummarized.insert(item);
                    }
                    Err(e) => {
                        log::warn!("summarizing the validation report failed: {}", e.message);
                        this.unsummarized.insert(item);
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub fn starting(&self, implement: &str) -> bool {
        self.starting.contains(implement)
    }

    /// False when a run for `implement` is already starting.
    pub fn start(&mut self, implement: &str) -> bool {
        self.starting.insert(implement.to_string())
    }

    pub fn finish(&mut self, implement: &str) {
        self.starting.remove(implement);
    }
}

/// `linkedValidateStep`: the step another desktop started, read from the validate session's link to
/// `implement`. Only a fix prompt sent after the validation started counts as fixing.
pub fn linked_step(
    sessions: &[Session],
    implement: &str,
    users: Option<&[UserMark]>,
    implement_busy: bool,
) -> Option<ValidateStep> {
    let validate = sessions
        .iter()
        .filter(|s| {
            s.stage == Stage::Validate
                && s.parent_session_id.as_deref() == Some(implement)
                && s.archived_at.is_none()
        })
        .fold(None::<&Session>, |newest, s| match newest {
            Some(n) if n.started_at >= s.started_at => Some(n),
            _ => Some(s),
        })?;
    let agent = ValidateStep::Agent {
        session_id: validate.id.clone(),
        accepted: false,
    };
    let Some(users) = users.filter(|_| !validate.working) else {
        return Some(agent);
    };
    let since = validate.started_at;
    let mut later_turn = false;
    for user in users.iter().rev() {
        // A live echo has no `created_at` until it is patched in; it is newer than any finished validation.
        let Some(at) = user.created_at else {
            later_turn = true;
            continue;
        };
        if at <= since {
            break;
        }
        if user.prompt_name.as_deref() == Some(FIX_VALIDATION_PROMPT) {
            return Some(ValidateStep::Fixing {
                sent_at: at,
                finished: later_turn || !implement_busy,
            });
        }
        later_turn = true;
    }
    Some(agent)
}
