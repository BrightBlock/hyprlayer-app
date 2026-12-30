mod run;

use hyprlayer_models::{
    MergeApproval, MergeBlock, MergeHold, MergeMethod, MergePlace, MergePlaces, MergeRefusal,
    MergeStop,
};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::pr::Repository;

pub use run::{Asked, Landing, Ready, Seen, SeenChecks, red_checks, status_fingerprint};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub project_path: String,
    pub repo: Repository,
    pub target: String,
    pub entries: Vec<Entry>,
    pub out: Vec<Entry>,
    pub group: Option<Group>,
    pub ask: Option<Ask>,
    pub stop: Option<Stop>,
    #[serde(default)]
    pub hold: Option<Hold>,
    #[serde(default)]
    pub owe: Owe,
    #[serde(default)]
    pub ok_asked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    pub hold: MergeHold,
    pub detail: String,
    pub retry_at: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Owe {
    #[default]
    Nothing,
    CheckIfLeftOver,
    CheckNow {
        since: f64,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Awaits {
    #[default]
    Nothing,
    Checks,
    FirstCheck {
        #[serde(default)]
        head: String,
        since: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub workstream_id: String,
    pub pr: u32,
    pub url: String,
    pub title: String,
    pub head_ref: Option<String>,
    pub base_ref: String,
    pub method: MergeMethod,
    pub status: Status,
    pub trusted: Option<String>,
    #[serde(default)]
    pub was_on: Option<Party>,
    #[serde(default)]
    pub went_out: Option<WentOut>,
    #[serde(default)]
    pub note: Note,
    #[serde(default)]
    pub refusals: u8,
    #[serde(default)]
    pub checks_pending: bool,
    #[serde(default)]
    pub awaits: Awaits,
    #[serde(default)]
    pub prior: Option<PriorFailure>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriorFailure {
    pub status: Status,
    pub at: WentOut,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WentOut {
    pub head: String,
    pub facts: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub owed: bool,
    pub told: Option<String>,
    pub agent_since: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Party {
    pub pr: u32,
    pub workstream_id: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Status {
    Waiting,
    Held {
        base: Party,
        since: f64,
    },
    Failed {
        check: String,
        tail: String,
        since: f64,
    },
    Conflict {
        with: Option<Party>,
        files: Vec<String>,
        since: f64,
    },
    Blocked {
        block: MergeBlock,
        detail: String,
        since: f64,
    },
    Merged {
        at: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub onto: String,
    pub check: Option<String>,
    pub steps: Vec<Step>,
    pub phase: Phase,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub workstream_id: String,
    pub pr: u32,
    pub head: String,
    pub method: MergeMethod,
    pub tree: String,
    pub ran: bool,
    pub strange: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Phase {
    Testing {
        since: f64,
    },
    Passed {
        since: f64,
        approved: bool,
        wants_ok: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ask {
    pub workstream_id: String,
    pub pr: u32,
    pub head: String,
    pub tree: String,
    pub since: f64,
    pub checked: bool,
    #[serde(default)]
    pub leaves: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub reason: MergeStop,
    pub detail: String,
    pub since: f64,
    pub shown: Option<Shown>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub command: String,
    pub approval: MergeApproval,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NeedsUser {
    pub workstream_id: String,
    pub title: &'static str,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub approved: Option<String>,
    pub changed: Option<String>,
}

impl Check {
    pub fn new(approved: Option<String>, file: Option<String>) -> Self {
        let command = |c: Option<String>| c.filter(|c| !c.trim().is_empty());
        let (approved, file) = (command(approved), command(file));
        Check {
            changed: (approved != file).then(|| file.unwrap_or_default()),
            approved,
        }
    }
}

pub fn refused(refusal: MergeRefusal, detail: impl Into<String>) -> CoreError {
    CoreError::MergeRefused {
        refusal,
        detail: detail.into(),
    }
}

impl Entry {
    pub fn party(&self) -> Party {
        Party {
            pr: self.pr,
            workstream_id: Some(self.workstream_id.clone()),
            title: self.title.clone(),
        }
    }

    fn sits_on(&self, below: &Entry) -> bool {
        below.head_ref.as_deref() == Some(&self.base_ref)
    }
}

impl Group {
    pub fn heads(&self) -> Vec<String> {
        (self.steps.iter())
            .map(|s| format!("{}@{}", s.pr, s.head))
            .collect()
    }

    pub fn approval(&self) -> MergeApproval {
        MergeApproval(format!(
            "{}:{}:{}",
            self.id,
            self.steps.last().map_or("", |s| &s.tree),
            self.heads().join(",")
        ))
    }
}

struct Room {
    rest: Vec<String>,
    floor: usize,
    first: usize,
    last: usize,
}

impl Room {
    fn index(&self, place: &MergePlace) -> Result<usize> {
        let index = match place {
            MergePlace::Back => self.rest.len(),
            MergePlace::Next => self.floor,
            MergePlace::After { workstream_id } => {
                let at = self
                    .rest
                    .iter()
                    .position(|id| id == workstream_id)
                    .ok_or_else(|| {
                        refused(
                            MergeRefusal::NotInLine,
                            "That workstream isn't in the queue.",
                        )
                    })?;
                at + 1
            }
        };
        if index < self.floor {
            return Err(refused(
                MergeRefusal::UnderTest,
                "That place is inside the group being checked.",
            ));
        }
        if index < self.first || index > self.last {
            return Err(refused(
                MergeRefusal::AboveBase,
                "A pull request can't merge before the one it sits on.",
            ));
        }
        Ok(index)
    }
}

impl Line {
    pub fn new(project_path: &str, repo: Repository, target: &str) -> Self {
        Line {
            project_path: project_path.to_string(),
            repo,
            target: target.to_string(),
            entries: Vec::new(),
            out: Vec::new(),
            group: None,
            ask: None,
            stop: None,
            hold: None,
            owe: Owe::Nothing,
            ok_asked: Vec::new(),
        }
    }

    pub fn takes(&self, repo: &Repository) -> bool {
        self.repo == *repo || (self.watched().is_empty() && self.ask.is_none())
    }

    pub fn newly_needs_user(&self, before: Option<&Line>) -> Option<NeedsUser> {
        if let Some(stop) = &self.stop {
            let known = (before.and_then(|line| line.stop.as_ref()))
                .is_some_and(|was| was.reason == stop.reason && was.shown == stop.shown);
            let item = self.entries.first().or(self.out.first())?;
            return (!known).then(|| NeedsUser {
                workstream_id: item.workstream_id.clone(),
                title: "Merge queue stopped",
                body: format!("{}: {}", item.title, stop.reason.label(&self.target)),
            });
        }
        let group = (self.group.as_ref())
            .filter(|group| matches!(group.phase, Phase::Passed { wants_ok: true, .. }))
            .filter(|_| before.is_none_or(|line| line.ok_asked != self.ok_asked))?;
        let item = self.entry(&group.steps.first()?.workstream_id)?;
        Some(NeedsUser {
            workstream_id: item.workstream_id.clone(),
            title: "Merge queue needs your OK",
            body: match group.steps.len() {
                1 => format!("{} is ready to merge.", item.title),
                n => format!("{} and {} more are ready to merge.", item.title, n - 1),
            },
        })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
            && self.out.is_empty()
            && self.ask.is_none()
            && self.stop.is_none()
            && self.owe == Owe::Nothing
    }

    pub fn entry(&self, workstream_id: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.workstream_id == workstream_id)
    }

    pub fn pr_of(&self, workstream_id: &str) -> Option<u32> {
        self.entries
            .iter()
            .chain(&self.out)
            .find(|e| e.workstream_id == workstream_id)
            .map(|e| e.pr)
    }

    pub fn holds(&self, workstream_id: &str) -> bool {
        self.entries
            .iter()
            .chain(&self.out)
            .any(|e| e.workstream_id == workstream_id)
    }

    pub fn below(&self, entry: &Entry) -> Option<&Entry> {
        self.entries.iter().find(|e| entry.sits_on(e))
    }

    pub fn stack_below(&self, entry: &Entry) -> Vec<&Entry> {
        std::iter::successors(self.below(entry), |e| self.below(e))
            .take(self.entries.len())
            .collect()
    }

    pub fn merging(&self, workstream_id: &str) -> bool {
        self.ask
            .as_ref()
            .is_some_and(|ask| ask.workstream_id == workstream_id)
    }

    pub fn in_group(&self, workstream_id: &str) -> bool {
        self.group.as_ref().is_some_and(|group| {
            group
                .steps
                .iter()
                .any(|step| step.workstream_id == workstream_id)
        })
    }

    fn fixed(&self) -> usize {
        self.entries
            .iter()
            .rposition(|e| self.in_group(&e.workstream_id) || self.merging(&e.workstream_id))
            .map_or(0, |last| last + 1)
    }

    fn room(&self, entry: &Entry) -> Room {
        let rest: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| e.workstream_id != entry.workstream_id)
            .collect();
        let floor = self.fixed();
        Room {
            floor,
            first: rest
                .iter()
                .position(|e| entry.sits_on(e))
                .map_or(floor, |base| floor.max(base + 1)),
            last: rest
                .iter()
                .position(|e| e.sits_on(entry))
                .unwrap_or(rest.len()),
            rest: rest.iter().map(|e| e.workstream_id.clone()).collect(),
        }
    }

    pub fn places(&self, entry: &Entry) -> MergePlaces {
        if self.in_group(&entry.workstream_id) || self.merging(&entry.workstream_id) {
            return MergePlaces::default();
        }
        let room = self.room(entry);
        let open = |place: MergePlace| room.index(&place).is_ok();
        MergePlaces {
            next: open(MergePlace::Next),
            after: room.rest[room.floor.min(room.rest.len())..]
                .iter()
                .filter(|id| {
                    open(MergePlace::After {
                        workstream_id: id.to_string(),
                    })
                })
                .cloned()
                .collect(),
        }
    }

    pub fn put(&mut self, mut entry: Entry, place: &MergePlace) -> Result<()> {
        if self.merging(&entry.workstream_id) {
            return Err(refused(MergeRefusal::Merging, "It is merging now."));
        }
        if self
            .entry(&entry.workstream_id)
            .is_some_and(|known| known.method != entry.method)
        {
            self.void_group_of(std::slice::from_ref(&entry.workstream_id));
        }
        if self.in_group(&entry.workstream_id) {
            return Err(refused(
                MergeRefusal::UnderTest,
                "It is being checked, so it keeps its place.",
            ));
        }
        let index = self.room(&entry).index(place)?;
        let known = self
            .entries
            .iter()
            .chain(&self.out)
            .find(|e| e.workstream_id == entry.workstream_id && e.pr == entry.pr);
        if let Some(known) = known {
            entry.note.told.clone_from(&known.note.told);
            entry.was_on.clone_from(&known.was_on);
            entry.awaits.clone_from(&known.awaits);
            if entry.prior.is_none() && entry.status == Status::Waiting {
                let carried = match &known.status {
                    Status::Failed { .. } | Status::Conflict { .. } | Status::Blocked { .. } => {
                        known.went_out.clone().map(|at| PriorFailure {
                            status: known.status.clone(),
                            at,
                        })
                    }
                    _ => known.prior.clone(),
                };
                entry.prior =
                    carried.filter(|p| entry.trusted.as_deref() == Some(p.at.head.as_str()));
            }
        }
        self.out.retain(|e| e.workstream_id != entry.workstream_id);
        self.entries
            .retain(|e| e.workstream_id != entry.workstream_id);
        self.entries.insert(index, entry);
        Ok(())
    }

    pub fn clear_stale_prior(&mut self, workstream_id: &str, head: &str, facts: &str) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.workstream_id == workstream_id)
            && let Some(prior) = &entry.prior
        {
            let stale = match &prior.status {
                Status::Failed { .. } | Status::Conflict { .. } => prior.at.head != head,
                Status::Blocked { .. } => prior.at.head != head || prior.at.facts != facts,
                _ => true,
            };
            if stale {
                entry.prior = None;
            }
        }
    }

    fn above(&self, workstream_id: &str) -> Vec<String> {
        let Some(base) = self
            .entries
            .iter()
            .chain(&self.out)
            .find(|e| e.workstream_id == workstream_id)
        else {
            return Vec::new();
        };
        self.entries
            .iter()
            .fold(vec![base], |mut stack, e| {
                if stack.iter().any(|below| e.sits_on(below)) {
                    stack.push(e);
                }
                stack
            })
            .into_iter()
            .skip(1)
            .filter(|e| !self.merging(&e.workstream_id))
            .map(|e| e.workstream_id.clone())
            .collect()
    }

    fn void_group_of(&mut self, gone: &[String]) {
        if gone.iter().any(|id| self.in_group(id)) {
            self.group = None;
        }
    }

    pub fn take_out(&mut self, workstream_id: &str) -> Result<()> {
        if !self.holds(workstream_id) {
            return Err(refused(MergeRefusal::NotInLine, "It isn't in the queue."));
        }
        if self.merging(workstream_id) {
            return Err(refused(
                MergeRefusal::Merging,
                "GitHub was already asked to merge it.",
            ));
        }
        let mut gone = self.above(workstream_id);
        gone.push(workstream_id.to_string());
        self.void_group_of(&gone);
        self.entries.retain(|e| !gone.contains(&e.workstream_id));
        self.out.retain(|e| e.workstream_id != workstream_id);
        Ok(())
    }

    pub fn leave(&mut self, workstream_id: &str, now: f64) {
        if let Some(ask) = self
            .ask
            .as_mut()
            .filter(|ask| ask.workstream_id == workstream_id)
        {
            ask.leaves = true;
            return;
        }
        let Some(party) = self.entry(workstream_id).map(Entry::party) else {
            self.out.retain(|e| e.workstream_id != workstream_id);
            return;
        };
        self.hold_above(workstream_id, &party, now);
        self.void_group_of(&[workstream_id.to_string()]);
        self.entries.retain(|e| e.workstream_id != workstream_id);
    }

    fn hold_above(&mut self, workstream_id: &str, party: &Party, now: f64) {
        let above = self.above(workstream_id);
        self.void_group_of(&above);
        let (held, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|e| above.contains(&e.workstream_id));
        self.entries = kept;
        self.out.extend(held.into_iter().map(|e| Entry {
            status: Status::Held {
                base: party.clone(),
                since: now,
            },
            ..e
        }));
    }
}
