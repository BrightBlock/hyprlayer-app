use std::iter::successors;

use crate::check::{Check, Config, Model, Rule};
use crate::kit::Set;

const ROWS: usize = 4;
const KIDS: usize = 1;
const MAX_CHANGES: u8 = 2;
const MAX_CRASHES: u8 = 1;

type Row = u8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    SeatsReplacedRows,
    ArchivesRunningLeads,
    AdoptsFromNobody,
    LeavesReplacedRowRunning,
    KeepsPreviousRunning,
    MovesNoHoldings,
    WritesHandoffAfterRow,
    HandsOverFromUnlaunched,
    DropsReportsToStoppedLeads,
    SeatsOnRelaunch,
    SeatsBeforeAccepting,
    SeatsOnRestore,
    ClearOnlyStops,
    ReseatsClearedOnFailure,
    ClearsBeforeExit,
    ResumesStoppingLead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Actor {
    Archives,
    Crashes,
    LaunchFails,
    Resumes,
    Restores,
    Clears,
    Stopping,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    actors: &'static [Actor],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Engine {
    #[default]
    Claude,
    Codex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Idle,
    Prepared,
    Stopped,
    Launching,
    Failed,
    PersonSend,
    Redirect,
    Retired,
    Clearing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Lead {
    engine: Engine,
    archived: bool,
    person_stopped: bool,
    waits: bool,
    has_no_turn: bool,
    live: bool,
    stopping: bool,
    has_run: bool,
    handed_to: Set,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeadHandoff {
    rows: u8,
    leads: [Lead; ROWS],
    holders: [Option<Row>; KIDS],
    setting: Engine,
    changes: u8,
    crashes: u8,
    wakes: Set,
    phase: Phase,
    previous: Option<Row>,
    new: Option<Row>,
    sent_into: Option<Row>,
    reports_held: Set,
    last_engine: Option<Engine>,
    unasked: bool,
    lost: bool,
    moved_early: bool,
    cleared: Set,
    kept_chat: bool,
    attached_to_stopping: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relaunch {
    Works,
    Fails,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    MessageLead(Relaunch),
    Redeliver(Relaunch),
    PersonResumes(Row),
    RestartLead,
    PersonSends,
    SendTurnedDown,
    Redirect(Relaunch),
    MarkPrevStopped,
    MoveHoldings,
    Launched,
    LaunchFailed,
    TakeBack,
    Crash,
    RestartWake(Row),
    ChangeSetting(Engine),
    LeadExits(Row),
    PersonStops(Row),
    StoppingExits(Row),
    Archive(Row),
    Restore(Row),
    Clear(Row),
    ClearedExits,
    SendsToCleared(Row),
    LeadSpawns { lead: Row, kid: usize },
    ChildReports(usize),
}

impl Design {
    fn predates_take_seat(self) -> bool {
        matches!(
            self,
            Self::SeatsOnRelaunch
                | Self::SeatsReplacedRows
                | Self::ArchivesRunningLeads
                | Self::LeavesReplacedRowRunning
                | Self::WritesHandoffAfterRow
        )
    }
}

impl Consts {
    fn has(&self, actor: Actor) -> bool {
        self.actors.contains(&actor)
    }
}

impl Engine {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

impl Lead {
    fn never_ran(&self) -> bool {
        !self.has_run && !self.live
    }

    fn can_be_revived(&self) -> bool {
        !self.archived && self.has_run && !self.person_stopped
    }
}

impl LeadHandoff {
    fn lead(&self, row: Row) -> &Lead {
        &self.leads[usize::from(row) - 1]
    }

    fn lead_mut(&mut self, row: Row) -> &mut Lead {
        &mut self.leads[usize::from(row) - 1]
    }

    fn existing(&self) -> impl DoubleEndedIterator<Item = Row> + use<> {
        1..=self.rows
    }

    fn latest_handoff(&self, row: Row) -> Option<Row> {
        self.lead(row).handed_to.max()
    }

    fn successor(&self, row: Row) -> Option<Row> {
        successors(self.latest_handoff(row), |at| self.latest_handoff(*at)).last()
    }

    fn replacement(&self, row: Row) -> Option<Row> {
        self.lead(row)
            .person_stopped
            .then(|| self.successor(row))
            .flatten()
    }

    fn newest_lead(&self, design: Design) -> Option<Row> {
        self.existing().rev().find(|row| {
            !self.lead(*row).archived
                && !self.lead(*row).waits
                && (design == Design::SeatsReplacedRows || self.replacement(*row).is_none())
        })
    }

    fn adoptee(&self, design: Design) -> Option<Row> {
        let left_something = |row: &Row| {
            (self.lead(*row).archived || self.lead(*row).waits)
                && self.replacement(*row).is_none()
                && self.holders.contains(&Some(*row))
        };
        match design {
            Design::AdoptsFromNobody => None,
            _ => self.existing().rev().find(left_something),
        }
    }

    fn launch(&mut self, design: Design, row: Row) {
        let was_stopping = self.lead(row).stopping;
        if was_stopping && design == Design::ResumesStoppingLead {
            self.attached_to_stopping = true;
            return;
        }
        let keeps_mark = self.lead(row).live
            || (!design.predates_take_seat() && self.replacement(row).is_some());
        let lead = self.lead_mut(row);
        lead.person_stopped &= keeps_mark;
        lead.live = true;
        lead.stopping = false;
        lead.has_run = true;
        lead.has_no_turn = false;
    }

    fn take_seat(&mut self, design: Design, row: Row) {
        if design.predates_take_seat() {
            return;
        }
        let lead = self.lead_mut(row);
        lead.person_stopped &= lead.handed_to.is_empty() && !lead.waits;
        lead.waits = false;
        lead.handed_to = Set::EMPTY;
        lead.archived = false;
        for other in self.existing().filter(|other| *other != row) {
            if self.lead(other).archived && design == Design::AdoptsFromNobody {
                continue;
            }
            let Lead {
                archived, waits, ..
            } = *self.lead(other);
            if archived || waits || self.replacement(other).is_some() {
                self.move_holdings(design, other, row);
            } else {
                self.lead_mut(other).person_stopped = true;
                self.hand_over(design, other, row);
            }
        }
    }

    fn stop_others(&mut self, design: Design, row: Row) {
        let spared = match design {
            Design::KeepsPreviousRunning => self.previous,
            _ => None,
        };
        for other in self.existing() {
            let is_told = [self.previous, self.sent_into].contains(&Some(other));
            let stops = is_told || !design.predates_take_seat();
            if other != row && spared != Some(other) && stops {
                self.stop(Some(other));
            }
        }
    }

    fn stop(&mut self, row: Option<Row>) {
        if let Some(row) = row {
            self.lead_mut(row).live = false;
        }
    }

    fn stop_after_failure(&mut self, design: Design, row: Option<Row>) {
        if design != Design::LeavesReplacedRowRunning {
            self.stop(row);
        }
    }

    fn move_holdings(&mut self, design: Design, from: Row, to: Row) {
        if design != Design::MovesNoHoldings {
            for holder in &mut self.holders {
                if *holder == Some(from) {
                    *holder = Some(to);
                }
            }
        }
        if self.reports_held.has(from) {
            self.reports_held = self.reports_held.without(from).with(to);
        }
    }

    fn tell_if_running(&mut self, row: Row) {
        if self.lead(row).live {
            self.reports_held.remove(row);
        }
    }

    fn settle(&mut self) {
        self.phase = Phase::Idle;
        self.previous = None;
        self.new = None;
        self.sent_into = None;
    }

    fn deliver(
        &mut self,
        consts: &Consts,
        previous: Option<Row>,
        sent_into: Option<Row>,
        relaunch: Relaunch,
    ) -> Option<()> {
        match (previous, relaunch) {
            (Some(row), _) if self.lead(row).engine == self.setting => {
                if consts.design == Design::SeatsBeforeAccepting {
                    self.take_seat(consts.design, row);
                }
                self.relaunch(consts, row, sent_into, relaunch)
            }
            (_, Relaunch::Fails) => None,
            (Some(row), Relaunch::Works)
                if self.lead(row).never_ran()
                    && consts.design != Design::HandsOverFromUnlaunched =>
            {
                self.retire_unlaunched(consts.design, row);
                self.sent_into = sent_into;
                Some(())
            }
            (_, Relaunch::Works) => {
                if let Some(row) = previous
                    && consts.design == Design::SeatsBeforeAccepting
                {
                    self.take_seat(consts.design, row);
                }
                let from = previous.or_else(|| self.adoptee(consts.design));
                self.unasked |= previous.is_some() && self.last_engine == Some(self.setting);
                self.start_new_lead(consts.design, from, sent_into)
            }
        }
    }

    fn relaunch(
        &mut self,
        consts: &Consts,
        row: Row,
        sent_into: Option<Row>,
        relaunch: Relaunch,
    ) -> Option<()> {
        let replaced = sent_into.filter(|into| *into != row);
        match relaunch {
            Relaunch::Works => {
                self.revives(row);
                self.launch(consts.design, row);
                self.lead_mut(row).archived = false;
                self.wakes.remove(row);
                self.sent_into = sent_into;
                self.take_seat(consts.design, row);
                self.stop_others(consts.design, row);
                self.reports_held.remove(row);
                self.last_engine = Some(self.lead(row).engine);
            }
            Relaunch::Fails => {
                if !consts.has(Actor::LaunchFails) || self.lead(row).live {
                    return None;
                }
                self.stop_after_failure(consts.design, replaced);
            }
        }
        self.settle();
        Some(())
    }

    fn retire_unlaunched(&mut self, design: Design, row: Row) {
        let source = self
            .existing()
            .find(|from| self.lead(*from).handed_to.has(row));
        self.lead_mut(row).archived = true;
        if let Some(source) = source {
            self.reseat(design, source, row);
            self.move_holdings(design, row, source);
            self.tell_if_running(source);
        }
        self.phase = Phase::Retired;
    }

    fn start_new_lead(
        &mut self,
        design: Design,
        from: Option<Row>,
        sent_into: Option<Row>,
    ) -> Option<()> {
        if usize::from(self.rows) >= ROWS {
            return None;
        }
        self.rows += 1;
        let new = self.rows;
        self.lead_mut(new).engine = self.setting;
        self.new = Some(new);
        self.previous = from;
        self.sent_into = sent_into;
        self.phase = match from {
            Some(_) if design == Design::WritesHandoffAfterRow => Phase::Prepared,
            Some(from) => {
                self.lead_mut(from).person_stopped = true;
                self.hand_over(design, from, new);
                Phase::Launching
            }
            None => Phase::Launching,
        };
        Some(())
    }

    fn hand_over(&mut self, design: Design, from: Row, to: Row) {
        self.move_holdings(design, from, to);
        self.lead_mut(from).handed_to.insert(to);
    }

    fn take_back(&mut self, design: Design, previous: Row, new: Row) {
        self.move_holdings(design, new, previous);
        self.reseat(design, previous, new);
        self.tell_if_running(previous);
        let seat = self.newest_lead(design);
        self.stop_after_failure(design, self.sent_into.filter(|into| Some(*into) != seat));
        self.settle();
    }

    fn reseat(&mut self, design: Design, source: Row, new: Row) {
        let lead = self.lead_mut(source);
        lead.handed_to.remove(new);
        if !lead.waits || design == Design::ReseatsClearedOnFailure {
            lead.person_stopped = false;
            lead.waits = false;
        }
    }

    fn revives(&mut self, row: Row) {
        self.kept_chat |= self.cleared.has(row);
    }

    fn takes_over(&self, into: Row, sitting: Option<Row>) -> bool {
        let Lead { live, archived, .. } = *self.lead(into);
        live && sitting.is_none_or(|lead| !archived && lead < into)
    }

    fn seat_early(&mut self, design: Design, into: Row) {
        if design == Design::SeatsBeforeAccepting {
            self.take_seat(design, into);
            self.stop_others(design, into);
        }
    }

    fn person_sends(&mut self, consts: &Consts) -> Option<()> {
        let into = self.sent_into?;
        let design = consts.design;
        let sitting = self.newest_lead(design);
        let Lead { live, archived, .. } = *self.lead(into);
        let sits = sitting == Some(into);
        let leading = sits || self.takes_over(into, sitting);
        let runs = sitting.filter(|lead| *lead != into && self.lead(*lead).live);
        if leading {
            self.seat_early(design, into);
        }
        match sitting {
            Some(sitting) if !leading => {
                if design != Design::LeavesReplacedRowRunning {
                    self.lead_mut(into).person_stopped = true;
                }
                self.phase = Phase::Redirect;
                self.previous = Some(sitting);
            }
            _ if leading && !archived && self.lead(into).engine != self.setting => {
                self.last_engine = Some(self.lead(into).engine);
                if sits || design == Design::SeatsBeforeAccepting {
                    self.sent_into = None;
                    self.deliver(consts, Some(into), None, Relaunch::Works)?;
                } else {
                    let from = sitting.or_else(|| self.adoptee(design));
                    self.start_new_lead(design, from, Some(into))?;
                }
                self.moved_early |= runs.is_some_and(|lead| !self.lead(lead).live);
            }
            _ => {
                self.last_engine = Some(self.lead(into).engine);
                if live {
                    self.revives(into);
                    self.take_seat(design, into);
                    self.stop_others(design, into);
                    self.tell_if_running(into);
                    let lead = self.lead_mut(into);
                    lead.archived = false;
                    lead.has_no_turn = false;
                }
                self.settle();
            }
        }
        Some(())
    }

    fn restore(&mut self, design: Design, row: Row) {
        let sitting = self.newest_lead(design);
        if design == Design::SeatsOnRestore {
            self.lead_mut(row).archived = false;
        } else if sitting.is_some() || self.replacement(row).is_some() {
            let lead = self.lead_mut(row);
            lead.archived = false;
            lead.waits = sitting.is_some();
            lead.person_stopped = true;
        } else {
            self.take_seat(design, row);
            self.tell_if_running(row);
            self.last_engine = Some(self.lead(row).engine);
        }
        self.moved_early |= sitting.is_some() && self.newest_lead(design) != sitting;
    }

    fn send_turned_down(&mut self, design: Design) -> Option<()> {
        let into = self.sent_into.filter(|into| self.lead(*into).live)?;
        let sitting = self.newest_lead(design);
        if sitting != Some(into) && !self.takes_over(into, sitting) {
            return None;
        }
        let before = *self;
        self.seat_early(design, into);
        let still_runs = |lead| self.lead(lead).live == before.lead(lead).live;
        self.moved_early |= self.newest_lead(design) != sitting
            || self.holders != before.holders
            || !sitting.is_none_or(still_runs);
        Some(())
    }

    fn launch_fails(&mut self, design: Design) -> Option<()> {
        let new = self.new?;
        match self.previous {
            None => {
                self.stop_after_failure(design, self.sent_into);
                self.settle();
            }
            Some(previous) => {
                self.lead_mut(new).archived = true;
                if design == Design::WritesHandoffAfterRow {
                    self.phase = Phase::Failed;
                } else {
                    self.take_back(design, previous, new);
                }
            }
        }
        Some(())
    }

    fn crash(&mut self) {
        self.crashes += 1;
        let cut_off: Set = self
            .existing()
            .filter(|row| self.lead(*row).live && !self.lead(*row).has_no_turn)
            .collect();
        self.wakes = self.wakes.or(cut_off).or(self.reports_held);
        for lead in &mut self.leads {
            lead.live = false;
            lead.stopping = false;
            lead.has_no_turn = false;
        }
        self.settle();
    }

    fn is_starting(&self, row: Row) -> bool {
        self.new == Some(row)
            && matches!(
                self.phase,
                Phase::Prepared | Phase::Stopped | Phase::Launching
            )
    }

    fn heir(&self, design: Design, row: Row) -> Option<Row> {
        self.replacement(row).or_else(|| {
            let sitting = self.newest_lead(design);
            sitting.filter(|_| sitting != Some(row) && !self.lead(row).live)
        })
    }

    fn hearer(&self, design: Design, row: Row) -> Row {
        let heir = |row| self.heir(design, row);
        heir(row).map_or(row, |first| heir(first).unwrap_or(first))
    }

    fn child_reports(&mut self, design: Design, kid: usize) -> Option<()> {
        let hearer = self.hearer(design, self.holders[kid]?);
        let lead = *self.lead(hearer);
        if lead.live {
            return None;
        }
        if lead.can_be_revived() {
            self.revives(hearer);
            self.lead_mut(hearer).live = true;
            self.reports_held.remove(hearer);
        } else if design == Design::DropsReportsToStoppedLeads && lead.person_stopped {
            self.lost = true;
        } else if self.reports_held.has(hearer) {
            return None;
        } else {
            self.reports_held.insert(hearer);
        }
        Some(())
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let design = consts.design;
        match action {
            Action::MessageLead(relaunch) => {
                self.deliver(consts, self.newest_lead(design), None, relaunch)?;
            }
            Action::Redeliver(relaunch) => {
                self.deliver(consts, self.newest_lead(design), self.sent_into, relaunch)?;
            }
            Action::Redirect(relaunch) => {
                self.deliver(consts, self.previous, self.sent_into, relaunch)?;
            }
            Action::PersonResumes(row) => {
                let was_running = self.lead(row).live;
                let may_crash = consts.has(Actor::Crashes) && self.crashes < MAX_CRASHES;
                self.cleared.remove(row);
                self.launch(design, row);
                self.lead_mut(row).has_no_turn = !was_running && may_crash;
                self.reports_held.remove(row);
                self.wakes.remove(row);
                self.phase = Phase::PersonSend;
                self.sent_into = Some(row);
            }
            Action::RestartLead => {
                let row = self
                    .newest_lead(design)
                    .filter(|row| !self.lead(*row).live)?;
                if !self.lead(row).has_run {
                    self.last_engine = Some(self.lead(row).engine);
                }
                self.revives(row);
                self.launch(design, row);
                self.reports_held.remove(row);
                self.wakes.remove(row);
            }
            Action::PersonSends => self.person_sends(consts)?,
            Action::SendTurnedDown => self.send_turned_down(design)?,
            Action::MarkPrevStopped => {
                self.lead_mut(self.previous?).person_stopped = true;
                self.phase = Phase::Stopped;
            }
            Action::MoveHoldings => {
                self.hand_over(design, self.previous?, self.new?);
                self.phase = Phase::Launching;
            }
            Action::Launched => {
                let new = self.new?;
                let lead = self.lead_mut(new);
                lead.live = true;
                lead.has_run = true;
                self.last_engine = Some(lead.engine);
                self.take_seat(design, new);
                self.stop_others(design, new);
                self.reports_held.remove(new);
                self.settle();
            }
            Action::LaunchFailed => self.launch_fails(design)?,
            Action::TakeBack => self.take_back(design, self.previous?, self.new?),
            Action::Crash => self.crash(),
            Action::RestartWake(row) => {
                self.wakes.remove(row);
                if self.lead(row).can_be_revived() {
                    self.revives(row);
                    self.lead_mut(row).live = true;
                    self.reports_held.remove(row);
                }
            }
            Action::ChangeSetting(engine) => {
                self.setting = engine;
                self.changes += 1;
            }
            Action::LeadExits(row) => self.lead_mut(row).live = false,
            Action::PersonStops(row) => {
                let stopping = consts.has(Actor::Stopping);
                let lead = self.lead_mut(row);
                lead.live = false;
                lead.stopping = stopping;
                lead.person_stopped = true;
            }
            Action::StoppingExits(row) => {
                self.lead_mut(row).stopping = false;
            }
            Action::Archive(row) => {
                let runs = (self.lead(row).live || self.lead(row).stopping)
                    && design != Design::ArchivesRunningLeads;
                if runs || self.is_starting(row) {
                    return None;
                }
                let lead = self.lead_mut(row);
                lead.archived = true;
                lead.waits = false;
            }
            Action::Restore(row) => {
                self.cleared.remove(row);
                self.restore(design, row);
            }
            Action::Clear(row) => {
                let lead = self.lead_mut(row);
                lead.person_stopped = true;
                lead.waits = design != Design::ClearOnlyStops;
                self.cleared.insert(row);
                if design != Design::ClearsBeforeExit {
                    self.phase = Phase::Clearing;
                    self.previous = Some(row);
                }
            }
            Action::ClearedExits => {
                self.stop(self.previous);
                self.settle();
            }
            Action::SendsToCleared(row) => {
                self.phase = Phase::PersonSend;
                self.sent_into = Some(row);
            }
            Action::LeadSpawns { lead, kid } => {
                let refused = match design.predates_take_seat() {
                    true => self.replacement(lead).is_some(),
                    false => self.newest_lead(design) != Some(lead),
                };
                if refused {
                    return None;
                }
                self.holders[kid] = Some(lead);
            }
            Action::ChildReports(kid) => self.child_reports(design, kid)?,
        }
        Some(())
    }

    fn spawns(&self, out: &mut Vec<Action>) {
        for kid in (0..KIDS).filter(|kid| self.holders[*kid].is_none()) {
            let live = self.existing().filter(|row| self.lead(*row).live);
            out.extend(live.map(|lead| Action::LeadSpawns { lead, kid }));
        }
    }

    fn phase_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        const RELAUNCHES: [Relaunch; 2] = [Relaunch::Works, Relaunch::Fails];
        match self.phase {
            Phase::Idle => {
                out.extend(RELAUNCHES.map(Action::MessageLead));
                if consts.has(Actor::Resumes) {
                    out.extend(self.existing().map(Action::PersonResumes));
                    out.push(Action::RestartLead);
                }
                let started = (0..KIDS).filter(|kid| self.holders[*kid].is_some());
                out.extend(started.map(Action::ChildReports));
                self.spawns(out);
                if consts.has(Actor::Clears) {
                    let listed = |row: &Row| !self.lead(*row).archived && !self.cleared.has(*row);
                    out.extend(self.existing().filter(listed).map(Action::Clear));
                    let exiting = |row: &Row| self.cleared.has(*row) && self.lead(*row).live;
                    out.extend(self.existing().filter(exiting).map(Action::SendsToCleared));
                }
            }
            Phase::Prepared => out.push(Action::MarkPrevStopped),
            Phase::Stopped => out.push(Action::MoveHoldings),
            Phase::Launching => {
                out.push(Action::Launched);
                if consts.has(Actor::LaunchFails) {
                    out.push(Action::LaunchFailed);
                }
            }
            Phase::Failed => out.push(Action::TakeBack),
            Phase::PersonSend => {
                out.extend([Action::PersonSends, Action::SendTurnedDown]);
                self.spawns(out);
            }
            Phase::Redirect => out.extend(RELAUNCHES.map(Action::Redirect)),
            Phase::Retired => out.extend(RELAUNCHES.map(Action::Redeliver)),
            Phase::Clearing => out.push(Action::ClearedExits),
        }
    }

    fn holdings_follow(&self, seat: Option<Row>) -> bool {
        self.holders
            .iter()
            .all(|holder| holder.is_none() || *holder == seat)
    }

    fn title(&self, row: Row) -> String {
        let engine = self.lead(row).engine.name();
        if self.rows > 1 {
            format!("the {engine} Lead #{row}")
        } else {
            format!("the {engine} Lead")
        }
    }
}

impl Model for LeadHandoff {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "What the server keeps agrees: only existing rows are named, a Lead is taken over by a later one, and with nothing in flight no switch or send is left open.",
            holds: |s, _| {
                let is_a_row = |row: Option<Row>| row.is_none_or(|row| (1..=s.rows).contains(&row));
                let in_flight = [s.previous, s.new, s.sent_into];
                usize::from(s.rows) <= ROWS
                    && in_flight.into_iter().chain(s.holders).all(is_a_row)
                    && s.existing().all(|row| {
                        let mut heirs = s.lead(row).handed_to.iter();
                        heirs.all(|heir| heir > row && heir <= s.rows)
                    })
                    && (s.phase != Phase::Idle || in_flight == [None; 3])
            },
        },
        Rule {
            name: "NoUnaskedHandoff",
            means: "A Lead changes engine only when the Lead engine setting has changed since the Lead you last talked to.",
            holds: |s, _| !s.unasked,
        },
        Rule {
            name: "OneLiveLead",
            means: "Once no handoff or send is in flight, at most one Lead runs per project.",
            holds: |s, _| {
                s.phase != Phase::Idle || s.leads.iter().filter(|lead| lead.live).count() <= 1
            },
        },
        Rule {
            name: "HoldingsFollowSeat",
            means: "Once no handoff or send is in flight, every agent and worktree a Lead started belongs to the Lead that sits.",
            holds: |s, c| s.phase != Phase::Idle || s.holdings_follow(s.newest_lead(c.design)),
        },
        Rule {
            name: "SeatedLeadHolds",
            means: "Whenever a Lead sits and nothing is in flight, everything a Lead started belongs to it, also what an archived one left.",
            holds: |s, c| {
                let seat = s.newest_lead(c.design);
                s.phase != Phase::Idle || seat.is_none() || s.holdings_follow(seat)
            },
        },
        Rule {
            name: "ReportsKept",
            means: "No child's report to a Lead is thrown away: it waits on a row nobody has taken over from, and not on a running one once nothing is in flight.",
            holds: |s, _| {
                let waits_well = |row| s.replacement(row).is_none() && !s.lead(row).live;
                !s.lost && (s.phase != Phase::Idle || s.reports_held.iter().all(waits_well))
            },
        },
        Rule {
            name: "NothingMovesEarly",
            means: "Nothing moves for a send that is turned down, the Lead that sits runs on until the new one has started, and restoring an archived chat never unseats it.",
            holds: |s, _| !s.moved_early,
        },
        Rule {
            name: "ClearedStaysCleared",
            means: "A Lead whose chat you cleared takes no message, wake or restart until you reopen that chat.",
            holds: |s, _| !s.kept_chat,
        },
        Rule {
            name: "NoResumeWhileStopping",
            means: "Resuming or messaging a Lead whose old process is still stopping waits for exit and starts a fresh run rather than attaching to the dying one.",
            holds: |s, _| !s.attached_to_stopping,
        },
        Rule {
            name: "IncidentUnreachable",
            means: "No handoff begins from a stale codex Lead while the setting and the Lead last talked to are both claude and the newer claude Lead is stopped and archived.",
            holds: |s, _| {
                let begins = matches!(s.phase, Phase::Prepared | Phase::Launching);
                let newer_was_archived = |previous: Row| {
                    (previous + 1..=s.rows)
                        .map(|row| s.lead(row))
                        .any(|lead| lead.engine == Engine::Claude && lead.archived && !lead.live)
                };
                !(begins
                    && s.setting == Engine::Claude
                    && s.last_engine == Some(Engine::Claude)
                    && s.previous.is_some_and(|previous| {
                        s.lead(previous).engine == Engine::Codex && newer_was_archived(previous)
                    }))
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let start = |setting| Self {
            rows: 0,
            leads: [Lead::default(); ROWS],
            holders: [None; KIDS],
            setting,
            changes: 0,
            crashes: 0,
            wakes: Set::EMPTY,
            phase: Phase::Idle,
            previous: None,
            new: None,
            sent_into: None,
            reports_held: Set::EMPTY,
            last_engine: None,
            unasked: false,
            lost: false,
            moved_early: false,
            cleared: Set::EMPTY,
            kept_chat: false,
            attached_to_stopping: false,
        };
        [Engine::Claude, Engine::Codex].map(start).to_vec()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        self.phase_actions(consts, out);
        if consts.has(Actor::Crashes) && self.crashes < MAX_CRASHES {
            out.push(Action::Crash);
        }
        let wakeable = |row: &Row| !self.lead(*row).archived;
        out.extend(self.wakes.iter().filter(wakeable).map(Action::RestartWake));
        if self.changes < MAX_CHANGES {
            out.push(Action::ChangeSetting(match self.setting {
                Engine::Claude => Engine::Codex,
                Engine::Codex => Engine::Claude,
            }));
        }
        for row in self.existing() {
            let lead = self.lead(row);
            if lead.live {
                out.extend([Action::LeadExits(row), Action::PersonStops(row)]);
            }
            if lead.stopping {
                out.push(Action::StoppingExits(row));
            }
            if consts.has(Actor::Archives) && !lead.archived {
                out.push(Action::Archive(row));
            }
            let unlocked = matches!(self.phase, Phase::Idle | Phase::PersonSend);
            if consts.has(Actor::Restores) && lead.archived && unlocked {
                out.push(Action::Restore(row));
            }
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        for row in self.existing() {
            let old = self.lead(row);
            let lead = live.lead_mut(row);
            let ran = old.handed_to.iter().filter(|to| self.lead(*to).has_run);
            if let Some(last_run) = ran.max() {
                lead.handed_to = old.handed_to.iter().filter(|to| *to >= last_run).collect();
            }
            let redirected_to = self.previous.filter(|_| self.phase == Phase::Redirect);
            let in_flight = [redirected_to, self.new, self.sent_into].contains(&Some(row));
            if old.archived && !old.live && !in_flight && !consts.has(Actor::Restores) {
                lead.has_run = false;
                lead.person_stopped &= !old.handed_to.is_empty()
                    || consts.design == Design::DropsReportsToStoppedLeads;
                live.wakes.remove(row);
                live.cleared.remove(row);
            }
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::MessageLead(Relaunch::Works) => "you message the project's Lead",
            Action::MessageLead(Relaunch::Fails) => {
                "you message the project's Lead, and it fails to start"
            }
            Action::Redeliver(Relaunch::Works) => "your message goes to the Lead that sits now",
            Action::Redeliver(Relaunch::Fails) => {
                "your message goes to the Lead that sits now, and it fails to start"
            }
            Action::PersonResumes(_) => "you reopen a Lead's chat to send to it",
            Action::RestartLead => "you restart the Lead that sits",
            Action::PersonSends => "the server takes your send",
            Action::SendTurnedDown => "the server turns your send down",
            Action::Redirect(Relaunch::Works) => "your message goes to the Lead that sits",
            Action::Redirect(Relaunch::Fails) => {
                "your message goes to the Lead that sits, and it fails to start"
            }
            Action::MarkPrevStopped => "the old Lead is marked stopped",
            Action::MoveHoldings => "its agents and worktrees move to the new Lead",
            Action::Launched => "the new Lead starts and the old one is stopped",
            Action::LaunchFailed => "the new Lead fails to start",
            Action::TakeBack => "the old Lead takes its agents back",
            Action::Crash => "the server stops",
            Action::RestartWake(_) => "a restart wake resumes a Lead",
            Action::ChangeSetting(_) => "you change the Lead engine",
            Action::LeadExits(_) => "a Lead exits",
            Action::PersonStops(_) => "you stop a Lead",
            Action::StoppingExits(_) => "a stopped Lead's process finishes exiting",
            Action::Archive(_) => "you archive a Lead",
            Action::Restore(_) => "you restore an archived Lead's chat",
            Action::Clear(_) => "you clear a Lead's chat",
            Action::ClearedExits => "the cleared Lead's process ends",
            Action::SendsToCleared(_) => "you send from a tab that still shows the cleared chat",
            Action::LeadSpawns { .. } => "a Lead starts an agent",
            Action::ChildReports(_) => "an agent reports and revives its Lead",
        }
        .into()
    }

    fn scene(&self) -> String {
        let seat = self.newest_lead(Design::Current);
        let seated = seat.map_or("No Lead sits".into(), |row| {
            format!("{} sits", self.title(row))
        });
        let running: Vec<_> = self
            .existing()
            .filter(|row| self.lead(*row).live)
            .map(|row| self.title(row))
            .collect();
        let runs = if running.is_empty() {
            String::new()
        } else {
            format!(", {} running", running.join(" and "))
        };
        let held = if self.holdings_follow(seat) {
            ""
        } else {
            ", its agents held by another row"
        };
        let phase = match self.phase {
            Phase::Idle => "",
            Phase::Prepared => ", a new Lead row is in",
            Phase::Stopped => ", the old Lead is marked stopped",
            Phase::Launching => ", the new Lead is starting",
            Phase::Failed => ", the new Lead failed and is archived",
            Phase::PersonSend => ", a person resumed a Lead to send to it",
            Phase::Redirect => {
                ", the resumed Lead is marked stopped and the message goes to the one that sits"
            }
            Phase::Retired => ", a Lead that never ran is archived and the seat is read again",
            Phase::Clearing => ", the cleared Lead is still exiting",
        };
        format!(
            "{seated} (setting {}){runs}{held}{phase}",
            self.setting.name()
        )
    }
}

const SEAT_RULES: &[&str] = &[
    "TypeOK",
    "NoUnaskedHandoff",
    "OneLiveLead",
    "HoldingsFollowSeat",
    "SeatedLeadHolds",
    "ReportsKept",
    "NothingMovesEarly",
];

const SEAT_RULES_AND_CLEARS: &[&str] = &[
    "TypeOK",
    "NoUnaskedHandoff",
    "OneLiveLead",
    "HoldingsFollowSeat",
    "SeatedLeadHolds",
    "ReportsKept",
    "NothingMovesEarly",
    "ClearedStaysCleared",
];

const SEAT_RULES_AND_THE_INCIDENT: &[&str] = &[
    "TypeOK",
    "NoUnaskedHandoff",
    "OneLiveLead",
    "HoldingsFollowSeat",
    "SeatedLeadHolds",
    "ReportsKept",
    "NothingMovesEarly",
    "IncidentUnreachable",
];

const SEAT_RULES_AND_STOPPING: &[&str] = &[
    "TypeOK",
    "NoUnaskedHandoff",
    "OneLiveLead",
    "HoldingsFollowSeat",
    "SeatedLeadHolds",
    "ReportsKept",
    "NothingMovesEarly",
    "NoResumeWhileStopping",
];

fn config(name: &'static str, design: Design, actors: &'static [Actor]) -> Box<dyn Check> {
    Box::new(Config::<LeadHandoff> {
        name,
        consts: Consts { design, actors },
        rules: match actors {
            [Actor::Archives] => SEAT_RULES_AND_THE_INCIDENT,
            _ if actors.contains(&Actor::Stopping) => SEAT_RULES_AND_STOPPING,
            _ if actors.contains(&Actor::Clears) => SEAT_RULES_AND_CLEARS,
            _ => SEAT_RULES,
        },
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    use Actor::{Archives, Clears, Crashes, LaunchFails, Restores, Resumes};
    use Design::Current;
    vec![
        config("current-calm", Current, &[]),
        config("current-launchfail", Current, &[LaunchFails]),
        config("current-resume", Current, &[Resumes]),
        config(
            "current-resume_launchfail",
            Current,
            &[LaunchFails, Resumes],
        ),
        config("current-archive", Current, &[Archives]),
        config(
            "current-archive_launchfail",
            Current,
            &[Archives, LaunchFails],
        ),
        config("current-crash", Current, &[Crashes]),
        config(
            "current-crash_launchfail_resume",
            Current,
            &[Crashes, LaunchFails, Resumes],
        ),
        config(
            "current-archive_crash_launchfail",
            Current,
            &[Archives, Crashes, LaunchFails],
        ),
        config(
            "current-archive_launchfail_resume",
            Current,
            &[Archives, LaunchFails, Resumes],
        ),
        config(
            "current-archive_restore_resume",
            Current,
            &[Archives, Restores, Resumes],
        ),
        config(
            "current-archive_crash_launchfail_restore",
            Current,
            &[Archives, Crashes, LaunchFails, Restores],
        ),
        config("current-clear", Current, &[Clears]),
        config(
            "current-clear_launchfail_resume",
            Current,
            &[Clears, LaunchFails, Resumes],
        ),
        config(
            "current-clear_crash_launchfail",
            Current,
            &[Clears, Crashes, LaunchFails],
        ),
        config(
            "current-archive_clear_launchfail_restore",
            Current,
            &[Archives, Clears, LaunchFails, Restores],
        ),
        config("clear_stops-clear", Design::ClearOnlyStops, &[Clears]),
        config(
            "clear_reseats-clear_launchfail",
            Design::ReseatsClearedOnFailure,
            &[Clears, LaunchFails],
        ),
        config("clear_early-clear", Design::ClearsBeforeExit, &[Clears]),
        config("seat_any-archive", Design::SeatsReplacedRows, &[Archives]),
        config(
            "archive_live-archive",
            Design::ArchivesRunningLeads,
            &[Archives],
        ),
        config("no_adopt-archive", Design::AdoptsFromNobody, &[Archives]),
        config(
            "no_retire-resume_launchfail",
            Design::LeavesReplacedRowRunning,
            &[LaunchFails, Resumes],
        ),
        config("keep_from-calm", Design::KeepsPreviousRunning, &[]),
        config(
            "relaunch_seats-archive_launchfail_resume",
            Design::SeatsOnRelaunch,
            &[Archives, LaunchFails, Resumes],
        ),
        config(
            "early_seat-archive_launchfail_resume",
            Design::SeatsBeforeAccepting,
            &[Archives, LaunchFails, Resumes],
        ),
        config(
            "restore_seats-archive_restore_resume",
            Design::SeatsOnRestore,
            &[Archives, Restores, Resumes],
        ),
        config("no_move-calm", Design::MovesNoHoldings, &[]),
        config(
            "split_start-crash",
            Design::WritesHandoffAfterRow,
            &[Crashes],
        ),
        config(
            "from_unlaunched-archive_launchfail",
            Design::HandsOverFromUnlaunched,
            &[Archives, LaunchFails],
        ),
        config(
            "drop_stopped-archive",
            Design::DropsReportsToStoppedLeads,
            &[Archives],
        ),
        config(
            "current-stopping",
            Current,
            &[Actor::Stopping, Resumes, Archives],
        ),
        config(
            "resume_stopping-stopping",
            Design::ResumesStoppingLead,
            &[Actor::Stopping, Resumes],
        ),
    ]
}
