use std::collections::HashMap;

use hyprlayer_models::{MergeApproval, MergeBlock, MergeMethod, MergeRefusal, MergeStop};

use super::{
    Ask, Awaits, Check, Entry, Group, Line, Note, Owe, Phase, Shown, Status, Stop, WentOut, refused,
};
use crate::error::{CoreError, Result};
use crate::pr::{
    CheckBucket, ChecksState, MergeCommit, MergeState, PrState, PrStatus, ReviewDecision,
};

const REFUSED_RETRY_MS: f64 = 60.0 * 60.0 * 1000.0;
// WHY: GitHub lists no checks for a new commit until they are created.
const FIRST_CHECK_MS: f64 = 60.0 * 1000.0;
const KEEP_MERGED_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

pub fn red_checks(s: &PrStatus) -> Vec<&str> {
    s.checks
        .list
        .iter()
        .filter(|c| matches!(c.bucket, CheckBucket::Fail | CheckBucket::Cancel))
        .map(|c| c.name.as_str())
        .collect()
}

pub fn status_fingerprint(s: &PrStatus) -> String {
    format!(
        "{:?} {:?} {:?} {} {}",
        s.merge_state, s.review_decision, s.checks.state, s.is_draft, s.base_ref_name
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ready {
    Yes,
    NotYet,
    Blocked(MergeBlock, String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SeenChecks {
    Red,
    Running,
    Missing,
    Ended,
}

impl SeenChecks {
    pub fn of(s: &PrStatus) -> Self {
        match s.checks.state {
            _ if !red_checks(s).is_empty() => SeenChecks::Red,
            ChecksState::Pending => SeenChecks::Running,
            ChecksState::None => SeenChecks::Missing,
            ChecksState::Passing | ChecksState::Failing => SeenChecks::Ended,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub head: String,
    pub state: PrState,
    pub base_ref: String,
    pub url: String,
    pub title: String,
    pub ready: Ready,
    pub checks: SeenChecks,
    pub facts: String,
    pub own: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    pub ask: Ask,
    pub method: MergeMethod,
}

pub enum Landing {
    Merged(Option<MergeCommit>, String),
    Refused {
        why: String,
        facts: String,
        for_good: bool,
    },
    NotAsked,
}

impl Seen {
    fn went_out(&self) -> WentOut {
        WentOut {
            head: self.head.clone(),
            facts: self.facts.clone(),
        }
    }
}

impl Entry {
    fn moved(&self, seen: &Seen) -> bool {
        self.went_out
            .as_ref()
            .is_none_or(|out| out.head != seen.head)
    }

    fn may_return(&self, seen: &Seen, now: f64) -> bool {
        match &self.status {
            Status::Failed { .. } | Status::Conflict { .. } => self.moved(seen),
            Status::Blocked {
                block: MergeBlock::Refused,
                since,
                ..
            } => {
                let wait = REFUSED_RETRY_MS * f64::from(1u32 << self.refusals.min(5));
                self.moved(seen)
                    || self
                        .went_out
                        .as_ref()
                        .is_some_and(|o| o.facts != seen.facts)
                    || now >= since + wait
            }
            Status::Blocked { block, .. } => match &seen.ready {
                Ready::Blocked(MergeBlock::ChecksFailing, _) => *block != MergeBlock::ChecksFailing,
                Ready::Blocked(..) => false,
                Ready::Yes | Ready::NotYet => true,
            },
            Status::Held { .. } | Status::Waiting | Status::Merged { .. } => false,
        }
    }

    fn still_awaits(&self, seen: &Seen, now: f64) -> Awaits {
        let held = seen.checks == SeenChecks::Red
            || self.awaits != Awaits::Nothing
            || matches!(
                self.status,
                Status::Blocked {
                    block: MergeBlock::ChecksFailing,
                    ..
                }
            );
        match (seen.checks, &self.awaits) {
            _ if !held => Awaits::Nothing,
            (SeenChecks::Red | SeenChecks::Running, _) => Awaits::Checks,
            (SeenChecks::Ended, _) => Awaits::Nothing,
            (SeenChecks::Missing, first @ Awaits::FirstCheck { head, since })
                if *head == seen.head =>
            {
                match now >= since + FIRST_CHECK_MS {
                    true => Awaits::Nothing,
                    false => first.clone(),
                }
            }
            (SeenChecks::Missing, _) => Awaits::FirstCheck {
                head: seen.head.clone(),
                since: now,
            },
        }
    }

    fn waits_again(&mut self) {
        self.status = Status::Waiting;
        self.went_out = None;
        self.prior = None;
        self.note.agent_since = None;
        self.note.owed = false;
    }

    fn goes_out(&mut self, status: Status, at: WentOut, tell: bool) {
        self.note = Note {
            owed: tell && self.note.told.as_deref() != Some(&at.head),
            ..std::mem::take(&mut self.note)
        };
        self.status = status;
        self.went_out = Some(at);
        self.prior = None;
    }
}

impl Line {
    pub fn has_work(&self) -> bool {
        !self.entries.is_empty()
            || self.ask.is_some()
            || (self.owe != Owe::Nothing && self.stop.is_none())
            || self
                .out
                .iter()
                .any(|e| !matches!(e.status, Status::Merged { .. }))
    }

    pub fn forget_old(&mut self, now: f64) {
        self.out
            .retain(|e| !matches!(e.status, Status::Merged { at } if at + KEEP_MERGED_MS < now));
    }

    pub fn watched(&self) -> Vec<u32> {
        let mut prs: Vec<u32> = self
            .entries
            .iter()
            .chain(&self.out)
            .filter(|e| !matches!(e.status, Status::Merged { .. }))
            .flat_map(|e| {
                let base = match &e.status {
                    Status::Held { base, .. } => Some(base.pr),
                    _ => None,
                };
                std::iter::once(e.pr).chain(base)
            })
            .collect();
        prs.sort_unstable();
        prs.dedup();
        prs
    }

    pub fn observe(&mut self, seen: &HashMap<u32, Seen>, onto: &str, now: f64) {
        for e in self.entries.iter_mut().chain(&mut self.out) {
            if let Some(s) = seen.get(&e.pr) {
                e.base_ref.clone_from(&s.base_ref);
                e.url.clone_from(&s.url);
                e.title.clone_from(&s.title);
                e.awaits = e.still_awaits(s, now);
                e.checks_pending = s.checks == SeenChecks::Running || e.awaits != Awaits::Nothing;
                if s.own {
                    e.trusted = Some(s.head.clone());
                }
                if let Some(prior) = &e.prior {
                    let stale = match &prior.status {
                        Status::Failed { .. } | Status::Conflict { .. } => prior.at.head != s.head,
                        Status::Blocked {
                            block: MergeBlock::Refused,
                            ..
                        } => prior.at.head != s.head || prior.at.facts != s.facts,
                        Status::Blocked { .. } => {
                            prior.at.head != s.head || !matches!(s.ready, Ready::Blocked(..))
                        }
                        _ => true,
                    };
                    if stale {
                        e.prior = None;
                    }
                }
            }
        }
        let gone: Vec<(String, PrState)> = self
            .entries
            .iter()
            .chain(&self.out)
            .filter(|e| {
                !matches!(e.status, Status::Merged { .. }) && !self.merging(&e.workstream_id)
            })
            .filter_map(|e| Some((e.workstream_id.clone(), seen.get(&e.pr)?.state)))
            .filter(|(_, state)| *state != PrState::Open)
            .collect();
        for (id, state) in gone {
            match state {
                PrState::Merged => self.landed(&id, now),
                _ => self.leave(&id, now),
            }
        }
        self.bring_back(seen, now);
        self.block(seen, now);
        let fresh = self.group.as_ref().is_none_or(|group| {
            group.onto == onto
                && group
                    .steps
                    .iter()
                    .all(|step| seen.get(&step.pr).is_none_or(|s| s.head == step.head))
        });
        if !fresh && self.ask.is_none() {
            self.group = None;
        }
    }

    fn block(&mut self, seen: &HashMap<u32, Seen>, now: f64) {
        let red = |s: &Seen| matches!(s.ready, Ready::Blocked(MergeBlock::ChecksFailing, _));
        let blocked: Vec<(String, MergeBlock, String, WentOut)> = self
            .entries
            .iter()
            .filter(|e| !self.merging(&e.workstream_id))
            .filter_map(|e| {
                let s = seen.get(&e.pr)?;
                if red(s) && matches!(e.status, Status::Conflict { .. }) {
                    return None;
                }
                let off_target = e.base_ref != self.target;
                let (block, detail) = match &s.ready {
                    _ if off_target && e.was_on.is_none() && self.below(e).is_none() => (
                        MergeBlock::WrongBase,
                        format!("It merges into {}.", e.base_ref),
                    ),
                    Ready::Blocked(block, detail) => (*block, detail.clone()),
                    _ => return None,
                };
                Some((e.workstream_id.clone(), block, detail, s.went_out()))
            })
            .collect();
        for (id, block, detail, at) in blocked {
            let keeps_place = block == MergeBlock::ChecksFailing;
            let since = match self.entry(&id).map(|e| &e.status) {
                Some(Status::Blocked { since, .. }) if keeps_place => *since,
                _ => now,
            };
            let status = Status::Blocked {
                block,
                detail,
                since,
            };
            match keeps_place {
                true => self.hold_for_checks(&id, status, at),
                false => self.send_out(&id, status, at, false, now),
            }
        }
    }

    fn bring_back(&mut self, seen: &HashMap<u32, Seen>, now: f64) {
        for e in self.entries.iter_mut() {
            if let Some(s) = seen.get(&e.pr)
                && matches!(e.status, Status::Conflict { .. } | Status::Blocked { .. })
                && e.may_return(s, now)
            {
                let prior = e.prior.take();
                e.waits_again();
                e.prior = prior;
            }
        }
        while let Some(at) = self.out.iter().position(|e| {
            seen.get(&e.pr).is_some_and(|s| {
                let base =
                    self.below(e).is_some() || e.was_on.is_some() || e.base_ref == self.target;
                match &e.status {
                    Status::Held { base: held, .. } => {
                        base || seen
                            .get(&held.pr)
                            .is_some_and(|b| b.state == PrState::Merged)
                    }
                    Status::Blocked {
                        block: MergeBlock::WrongBase,
                        ..
                    } => base,
                    _ => e.may_return(s, now),
                }
            })
        }) {
            let mut e = self.out.remove(at);
            if seen.get(&e.pr).is_some_and(|s| e.moved(s)) {
                e.refusals = 0;
            }
            if let Status::Held { base, .. } = &e.status
                && e.base_ref != self.target
                && self.below(&e).is_none()
            {
                e.was_on = Some(base.clone());
            }
            e.waits_again();
            self.entries.push(e);
        }
    }

    pub fn landed(&mut self, id: &str, now: f64) {
        let Some(e) = self
            .entries
            .iter()
            .chain(&self.out)
            .find(|e| e.workstream_id == id)
        else {
            return;
        };
        let mut merged = e.clone();
        let party = e.party();
        for upper in self.entries.iter_mut().chain(&mut self.out) {
            if merged.head_ref.as_deref() == Some(&upper.base_ref) {
                upper.was_on = Some(party.clone());
            }
        }
        if self.in_group(id) && !self.merging(id) {
            self.group = None;
        }
        merged.status = Status::Merged { at: now };
        merged.note = Note::default();
        merged.prior = None;
        self.entries.retain(|e| e.workstream_id != id);
        self.out.retain(|e| e.workstream_id != id);
        self.out.push(merged);
    }

    pub fn send_out(&mut self, id: &str, status: Status, at: WentOut, tell: bool, now: f64) {
        let Some(party) = self.entry(id).map(Entry::party) else {
            return;
        };
        self.hold_above(id, &party, now);
        self.void_group_of(&[id.to_string()]);
        if let Some(index) = self.entries.iter().position(|e| e.workstream_id == id) {
            let mut e = self.entries.remove(index);
            e.goes_out(status, at, tell);
            self.out.push(e);
        }
    }

    pub fn keep_conflicted(&mut self, id: &str, files: Vec<String>, at: WentOut, now: f64) {
        let Some(with) = self.entry(id).map(|e| e.was_on.clone()) else {
            return;
        };
        let status = Status::Conflict {
            with,
            files,
            since: now,
        };
        self.hold_in_place(id, status, at, true);
    }

    fn hold_for_checks(&mut self, id: &str, status: Status, at: WentOut) {
        let prior = self.entry(id).and_then(|e| e.prior.clone());
        self.hold_in_place(id, status, at, false);
        if let Some(e) = self.entries.iter_mut().find(|e| e.workstream_id == id) {
            e.prior = prior;
        }
    }

    fn hold_in_place(&mut self, id: &str, status: Status, at: WentOut, tell: bool) {
        self.void_group_of(&[id.to_string()]);
        if let Some(e) = self.entries.iter_mut().find(|e| e.workstream_id == id) {
            e.goes_out(status, at, tell);
        }
    }

    pub fn candidates(&self, seen: &HashMap<u32, Seen>, most: usize) -> Vec<Entry> {
        self.entries
            .iter()
            .fold(Vec::<&Entry>::new(), |mut ready, e| {
                let settled = seen.get(&e.pr).is_some_and(|s| s.ready == Ready::Yes);
                let base = match self.below(e) {
                    Some(below) => ready.iter().any(|r| r.workstream_id == below.workstream_id),
                    None => e.base_ref == self.target,
                };
                let free = e.status == Status::Waiting && e.awaits == Awaits::Nothing;
                if free && settled && base {
                    ready.push(e);
                }
                ready
            })
            .into_iter()
            .take(most)
            .cloned()
            .collect()
    }

    pub fn still_picks(
        &self,
        picks: &[(String, u32, MergeMethod)],
        seen: &HashMap<u32, Seen>,
        most: usize,
    ) -> bool {
        let now = self.candidates(seen, most);
        let same = |(e, (id, pr, method)): (&Entry, &(String, u32, MergeMethod))| {
            e.workstream_id == *id && e.pr == *pr && e.method == *method
        };
        picks.last().is_some_and(|(last, ..)| {
            now.len() >= picks.len()
                && now.iter().zip(picks).all(same)
                && self
                    .entries
                    .iter()
                    .take_while(|e| e.workstream_id != *last)
                    .all(|e| seen.contains_key(&e.pr))
        })
    }

    pub fn begin(&mut self, group: Group, seen: &HashMap<u32, Seen>, most: usize) -> bool {
        let picks: Vec<(String, u32, MergeMethod)> = group
            .steps
            .iter()
            .map(|s| (s.workstream_id.clone(), s.pr, s.method))
            .collect();
        let may = self.still_picks(&picks, seen, most)
            && self.group.is_none()
            && self.ask.is_none()
            && self.stop.is_none()
            && !matches!(self.owe, Owe::CheckNow { .. });
        if may {
            for e in &mut self.entries {
                if group
                    .steps
                    .iter()
                    .any(|s| s.workstream_id == e.workstream_id)
                {
                    e.prior = None;
                }
            }
            self.group = Some(group);
        }
        may
    }

    fn group_mut(&mut self, id: &str) -> Option<&mut Group> {
        self.group.as_mut().filter(|group| group.id == id)
    }

    pub fn ran(&mut self, group: &str, steps: usize) {
        if let Some(step) = self
            .group_mut(group)
            .and_then(|g| g.steps.get_mut(steps.wrapping_sub(1)))
        {
            step.ran = true;
        }
    }

    pub fn passed(&mut self, group: &str, now: f64) {
        if let Some(group) = self.group_mut(group) {
            group.phase = Phase::Passed {
                since: now,
                approved: false,
                wants_ok: false,
            };
        }
    }

    pub fn blame(
        &mut self,
        group: &str,
        good: usize,
        check: &str,
        tail: &str,
        at: WentOut,
        now: f64,
    ) {
        let Some(mut kept) = self.group_mut(group).map(|g| g.clone()) else {
            return;
        };
        let Some(id) = kept.steps.get(good).map(|s| s.workstream_id.clone()) else {
            return;
        };
        let status = Status::Failed {
            check: check.to_string(),
            tail: tail.to_string(),
            since: now,
        };
        self.send_out(&id, status, at, true, now);
        kept.steps.truncate(good);
        if !kept.steps.is_empty() {
            let id = kept.id.clone();
            self.group = Some(kept);
            self.passed(&id, now);
        }
    }

    pub fn stop(&mut self, reason: MergeStop, detail: impl Into<String>, now: f64) {
        self.group = None;
        self.stop = Some(Stop {
            reason,
            detail: detail.into(),
            since: now,
            shown: None,
        });
    }

    pub fn approves(&self, approval: Option<&MergeApproval>) -> Result<Option<String>> {
        match self.stop.as_ref().and_then(|stop| stop.shown.as_ref()) {
            Some(shown) if approval == Some(&shown.approval) => Ok(Some(shown.command.clone())),
            Some(_) => Err(refused(
                MergeRefusal::ApprovalOutdated,
                "The check command changed since you read it. Look at it again.",
            )),
            None => Ok(None),
        }
    }

    pub fn lead_resumes(&mut self, check: &Check, now: f64) -> Result<Option<Stop>> {
        self.use_check(check, false, now);
        let reason = self.stop.as_ref().map(|stop| stop.reason);
        let users = match (reason, check.changed.is_some()) {
            (Some(MergeStop::CheckChanged), _) | (_, true) => {
                Some("the check command changed, and only the user approves the new one")
            }
            (Some(MergeStop::TargetChanged), _) => Some(
                "a pull request merged into another branch than this queue's, so the user looks at it first",
            ),
            (Some(MergeStop::GithubQueue), _) => Some(
                "the target merges through GitHub's own merge queue; the queue goes on by itself once that is off",
            ),
            (Some(MergeStop::TargetFails | MergeStop::CheckBroken) | None, _) => None,
        };
        match users {
            Some(why) => Err(CoreError::AgentControlDenied { detail: why.into() }),
            None => Ok(self.stop.take()),
        }
    }

    pub fn use_check(&mut self, check: &Check, work: bool, now: f64) {
        let shown = self.stop.as_ref().and_then(|stop| stop.shown.as_ref());
        match (&check.changed, shown) {
            (None, Some(_)) => self.stop = None,
            (Some(command), Some(shown)) if *command != shown.command => {
                self.show_check(command, now);
            }
            (Some(command), None) if work && self.stop.is_none() => self.show_check(command, now),
            _ => {}
        }
        if self.ask.is_none()
            && self
                .group
                .as_ref()
                .is_some_and(|g| g.check != check.approved)
        {
            self.group = None;
        }
    }

    fn show_check(&mut self, command: &str, now: f64) {
        let detail = match command.is_empty() {
            true => "The check command was removed.",
            false => command,
        };
        self.stop(MergeStop::CheckChanged, detail, now);
        if let Some(stop) = &mut self.stop {
            stop.shown = Some(Shown {
                command: command.to_string(),
                approval: MergeApproval(uuid::Uuid::new_v4().to_string()),
            });
        }
    }

    pub fn needs_check(&self, seen: &HashMap<u32, Seen>) -> bool {
        self.group.is_some()
            || self.owe != Owe::Nothing
            || !self.candidates(seen, 1).is_empty()
            || self
                .entries
                .iter()
                .any(|e| e.was_on.is_some() && e.base_ref != self.target)
    }

    pub fn cut_test_off(&mut self) {
        self.group
            .take_if(|group| matches!(group.phase, Phase::Testing { .. }));
    }

    pub fn approve(&mut self, approval: &MergeApproval) -> Result<()> {
        let group = self.group.as_mut().filter(|g| g.approval() == *approval);
        match group.map(|g| &mut g.phase) {
            Some(Phase::Passed {
                approved, wants_ok, ..
            }) => {
                *approved = true;
                *wants_ok = false;
                self.ok_asked.clear();
                Ok(())
            }
            _ => Err(refused(
                MergeRefusal::ApprovalOutdated,
                "The group changed since you read it. Look at it again.",
            )),
        }
    }

    pub fn may_go(&self, bypass: bool) -> bool {
        self.stop.is_none()
            && self.group.as_ref().is_some_and(|group| {
                let approved = matches!(group.phase, Phase::Passed { approved: true, .. });
                let strange = group.steps.iter().any(|step| step.strange);
                approved || (bypass && !strange && matches!(group.phase, Phase::Passed { .. }))
            })
    }

    pub fn wants_ok(&mut self, wants: bool) {
        if let Some(group) = &mut self.group
            && let Phase::Passed { wants_ok, .. } = &mut group.phase
        {
            *wants_ok = wants;
            if wants {
                self.ok_asked = group.heads();
            }
        }
    }

    pub fn ask(&mut self, group: &str, bypass: bool, now: f64) -> Option<Asked> {
        if self.ask.is_some() || !self.may_go(bypass) {
            return None;
        }
        let group = self.group_mut(group)?;
        let (step, checked) = (group.steps.first()?.clone(), group.check.is_some());
        self.entry(&step.workstream_id)
            .filter(|e| e.base_ref == self.target && self.below(e).is_none())?;
        let method = step.method;
        let ask = Ask {
            workstream_id: step.workstream_id,
            pr: step.pr,
            head: step.head,
            tree: step.tree,
            since: now,
            checked,
            leaves: false,
        };
        self.ask = Some(ask.clone());
        Some(Asked { ask, method })
    }

    pub fn settle(&mut self, landing: Landing, now: f64) {
        let Some(ask) = self.ask.clone() else {
            return;
        };
        match landing {
            Landing::Merged(commit, base) if base == self.target => {
                self.landed(&ask.workstream_id, now);
                self.ask = None;
                let commit = commit.filter(|commit| commit.tree == ask.tree);
                self.after_merge(&ask, commit, now);
            }
            Landing::Merged(_, base) => {
                self.landed(&ask.workstream_id, now);
                self.ask = None;
                self.stop(
                    MergeStop::TargetChanged,
                    format!("#{} was merged into {base} instead.", ask.pr),
                    now,
                );
            }
            Landing::Refused {
                why,
                facts,
                for_good,
            } => {
                self.ask = None;
                let Some(e) = self
                    .entries
                    .iter_mut()
                    .find(|e| e.workstream_id == ask.workstream_id)
                else {
                    return;
                };
                e.refusals = e.refusals.saturating_add(1);
                if for_good {
                    let status = Status::Blocked {
                        block: MergeBlock::Refused,
                        detail: why,
                        since: now,
                    };
                    let at = WentOut {
                        head: ask.head,
                        facts,
                    };
                    self.send_out(&ask.workstream_id, status, at, false, now);
                }
            }
            Landing::NotAsked => self.ask = None,
        }
        if ask.leaves {
            self.leave(&ask.workstream_id, now);
        }
    }

    fn after_merge(&mut self, ask: &Ask, commit: Option<MergeCommit>, now: f64) {
        let first = |group: &Group| group.steps.first().is_some_and(|s| s.pr == ask.pr);
        let ran = self
            .group
            .as_ref()
            .is_some_and(|group| first(group) && group.steps[0].ran);
        self.owe = match &commit {
            _ if !ask.checked => Owe::Nothing,
            None => Owe::CheckNow { since: now },
            Some(_) if ran => Owe::Nothing,
            Some(_) => Owe::CheckIfLeftOver,
        };
        self.group = self
            .group
            .take()
            .zip(commit)
            .filter(|(group, _)| first(group) && group.steps.len() > 1)
            .map(|(mut group, commit)| {
                group.steps.remove(0);
                group.onto = commit.oid;
                group
            });
    }

    pub fn owed_notes(&mut self, now: f64) -> Vec<Entry> {
        self.entries
            .iter_mut()
            .chain(&mut self.out)
            .filter(|e| e.note.owed)
            .map(|e| {
                let owed = e.clone();
                e.note = Note {
                    owed: false,
                    told: e.went_out.as_ref().map(|out| out.head.clone()),
                    agent_since: Some(now),
                };
                owed
            })
            .collect()
    }

    pub fn nobody_told(&mut self, workstream_id: &str) {
        for e in self.entries.iter_mut().chain(&mut self.out) {
            if e.workstream_id == workstream_id {
                e.note.agent_since = None;
            }
        }
    }

    pub fn should_wake_for(&self, workstream_id: &str, pr: &PrStatus) -> bool {
        if let Some(e) = self.entry(workstream_id) {
            return match &e.status {
                Status::Waiting if self.in_group(workstream_id) => {
                    pr.state != PrState::Open
                        || pr.is_draft
                        || !red_checks(pr).is_empty()
                        || pr.base_ref_name != e.base_ref
                        || self.group.as_ref().is_some_and(|g| {
                            g.steps.iter().any(|s| {
                                s.workstream_id == workstream_id && s.head != pr.head_ref_oid
                            })
                        })
                }
                Status::Waiting => {
                    let checks_done = e.checks_pending && pr.checks.state != ChecksState::Pending;
                    let looks_ready = !pr.is_draft
                        && pr.checks.state != ChecksState::Pending
                        && !matches!(
                            pr.review_decision,
                            Some(ReviewDecision::ReviewRequired | ReviewDecision::ChangesRequested)
                        )
                        && !matches!(
                            pr.merge_state,
                            MergeState::Behind | MergeState::Dirty | MergeState::Unknown
                        );
                    pr.state != PrState::Open
                        || pr.is_draft
                        || pr.base_ref_name != e.base_ref
                        || e.trusted.as_deref().is_some_and(|h| h != pr.head_ref_oid)
                        || checks_done
                        || looks_ready
                }
                Status::Conflict { .. } => {
                    pr.state != PrState::Open
                        || e.went_out
                            .as_ref()
                            .is_some_and(|o| o.head != pr.head_ref_oid)
                }
                Status::Blocked { .. } => red_checks(pr).is_empty() || pr.state != PrState::Open,
                _ => false,
            };
        }
        if let Some(e) = self.out.iter().find(|e| e.workstream_id == workstream_id) {
            return match &e.status {
                Status::Merged { .. } => false,
                Status::Failed { .. } | Status::Conflict { .. } => {
                    pr.state != PrState::Open
                        || e.went_out
                            .as_ref()
                            .is_some_and(|o| o.head != pr.head_ref_oid)
                }
                Status::Blocked {
                    block: MergeBlock::Draft,
                    ..
                } => !pr.is_draft || pr.state != PrState::Open,
                Status::Blocked {
                    block: MergeBlock::NeedsReview,
                    ..
                } => {
                    !matches!(
                        pr.review_decision,
                        Some(ReviewDecision::ReviewRequired | ReviewDecision::ChangesRequested)
                    ) || pr.state != PrState::Open
                }
                Status::Blocked {
                    block: MergeBlock::ChecksFailing,
                    ..
                } => red_checks(pr).is_empty() || pr.state != PrState::Open,
                Status::Blocked {
                    block: MergeBlock::Behind,
                    ..
                } => pr.merge_state != MergeState::Behind || pr.state != PrState::Open,
                Status::Blocked {
                    block: MergeBlock::WrongBase,
                    ..
                } => pr.base_ref_name == self.target || pr.state != PrState::Open,
                Status::Blocked {
                    block: MergeBlock::Refused,
                    ..
                } => {
                    pr.state != PrState::Open
                        || e.went_out.as_ref().is_some_and(|o| {
                            o.head != pr.head_ref_oid || o.facts != status_fingerprint(pr)
                        })
                }
                Status::Held { .. } => pr.base_ref_name == self.target || pr.state != PrState::Open,
                Status::Waiting => true,
            };
        }
        self.out.iter().any(|e| {
            matches!(
                &e.status,
                Status::Held { base, .. }
                    if base.workstream_id.as_deref() == Some(workstream_id)
            )
        }) && pr.state != PrState::Open
    }
}
