use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const TURNS: u8 = 3;
const NO_TURN: u8 = 0;
const NO_STAMP: u8 = 0;
const FIRST_TURN: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    MarksCutsByTime,
    WaitCoversAnyTurnEnd,
    HandedTurnsExpire,
    FirstTurnToldBeforeFollowup,
    HarnessTurnsUnseen,
    TurnToldBeforeItsSend,
    SendNowClosesTurn,
}

impl Design {
    fn wait_covers_any_turn_end(self) -> bool {
        matches!(self, Self::MarksCutsByTime | Self::WaitCoversAnyTurnEnd)
    }
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    owes_followup: bool,
    max_halts: u8,
    max_waits: u8,
    max_idle_commits: u8,
    max_lags: u8,
    max_restarts: u8,
    max_harness_turns: u8,
    max_failed_sends: u8,
    max_sends_now: u8,
    max_exits: u8,
    max_revivals: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum EventKind {
    #[default]
    Opened,
    StillWorking,
    Closed,
    Idled,
    Exited,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Event {
    kind: EventKind,
    at: u8,
    turn: u8,
}

impl Event {
    fn closes(self, turn: u8) -> bool {
        self.kind == EventKind::Closed && self.turn == turn
    }

    fn tells_of_its_turn(self) -> bool {
        matches!(self.kind, EventKind::Opened | EventKind::Closed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Process {
    Live,
    Exited,
    StoppedByServer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Halter {
    Spawner,
    Ancestor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HaltKind {
    Interrupt,
    Message,
    Kill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Halting {
    None,
    Stamp,
    Act,
    Settle,
    Send,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Interrupter {
    None,
    Spawner,
    Ancestor,
    SendNow,
}

impl From<Halter> for Interrupter {
    fn from(halter: Halter) -> Self {
        match halter {
            Halter::Spawner => Self::Spawner,
            Halter::Ancestor => Self::Ancestor,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LastSeen {
    Nothing,
    Idle,
    Working,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum FirstClose {
    #[default]
    Unseen,
    Seen,
    Passed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Debt {
    owed: bool,
    sent: bool,
    first_close: FirstClose,
    held: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Followup {
    Wait,
    Send,
    Settle,
    Fail,
    Done,
}

struct Hold {
    tell: bool,
    debt: Debt,
    covered: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChildTurnEnds {
    clock: u8,
    working: bool,
    process: Process,
    turn: u8,
    interrupter: Interrupter,
    events: Seq<Event, 12>,
    halt_marks: Set,
    halt_stamp: u8,
    last_seen: LastSeen,
    halting: Halting,
    halt_kind: HaltKind,
    halter: Halter,
    waiting: bool,
    newest_told: u8,
    exit_read: bool,
    pending: Set,
    heard: [u8; TURNS as usize],
    heard_after_wait: Set,
    ended: Set,
    cut: Set,
    handed: Set,
    excused: Set,
    debt: Debt,
    followup: Followup,
    continued: Set,
    followup_on_its_way: bool,
    early_wait: bool,
    hold_given_up: bool,
    unopened: bool,
    unopened_cut: bool,
    harness_turns: u8,
    cut_short: bool,
    cut_short_cut: bool,
    sends_now: u8,
    joined: Set,
    sending: u8,
    sending_was_handed: bool,
    kept: Set,
    failed_sends: u8,
    halts: u8,
    waits: u8,
    idle_commits: u8,
    lags: u8,
    restarts: u8,
    exits: u8,
    revivals: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    SelfStart,
    SelfOpen,
    SelfEmpty,
    SelfEnd,
    SendNow,
    CutShort,
    GapExpires,
    StartTurn,
    EndTurn,
    IdleCommit,
    HaltBegin { who: Halter, kind: HaltKind },
    HaltStamp,
    HaltAct,
    HaltSettle,
    HaltSend,
    WaitStart,
    WaitReturn,
    GraceEnds,
    Exit,
    Revive,
    WorkerStep,
    OtherEvent,
    Lag { lost: usize },
    Restart,
    FollowupSees { sends: bool },
    FollowupSend { lands: bool },
    FollowupOpen,
    FollowupSettle,
    SendStart,
    SendOk,
    SendFail,
    Relaunch,
    Done,
}

fn insert_turn(set: &mut Set, turn: u8) {
    if turn != NO_TURN {
        set.insert(turn);
    }
}

impl ChildTurnEnds {
    fn is_live(&self) -> bool {
        self.process == Process::Live
    }

    fn is_told(&self, design: Design, turn: u8) -> bool {
        self.waiting
            || (self.newest_told != NO_TURN
                && (design.wait_covers_any_turn_end() || turn <= self.newest_told))
    }

    fn is_between_turns(&self) -> bool {
        !self.working || self.cut_short
    }

    fn first_ended(&self) -> u8 {
        self.ended.min().unwrap_or(NO_TURN)
    }

    fn first_turn_just_ended(&self) -> bool {
        !self.ended.is_empty() && self.turn == self.first_ended()
    }

    fn is_quiet(&self) -> bool {
        !self.unopened
            && self.events.is_empty()
            && self.pending.is_empty()
            && self.sending == NO_TURN
            && self.kept.is_empty()
            && self.halting == Halting::None
            && !self.waiting
            && self.followup == Followup::Done
    }

    fn keeps_room_for_followup(&self) -> bool {
        let followup_comes = self.followup == Followup::Send || self.followup_on_its_way;
        !followup_comes || self.turn + 1 < TURNS
    }

    fn followup_reads_first_end(&self) -> bool {
        self.followup == Followup::Wait && !self.ended.is_empty()
    }

    fn may_open(&self) -> bool {
        self.is_live()
            && self.is_between_turns()
            && !self.unopened
            && self.turn < TURNS
            && !self.followup_reads_first_end()
            && self.keeps_room_for_followup()
    }

    fn may_start_itself(&self, consts: &Consts) -> bool {
        self.harness_turns < consts.max_harness_turns
            && self.is_live()
            && !self.working
            && !self.unopened
            && (1..TURNS).contains(&self.turn)
            && !self.followup_reads_first_end()
            && self.keeps_room_for_followup()
    }

    fn may_open_followup(&self) -> bool {
        self.followup_on_its_way
            && self.is_live()
            && self.is_between_turns()
            && !self.unopened
            && self.turn < TURNS
            && self.halting != Halting::Send
    }

    fn has_open_line(&self) -> bool {
        !self.pending.is_empty() || self.sending != NO_TURN
    }

    fn may_drop_record(&self) -> bool {
        self.exit_read && self.events.is_empty() && !self.has_open_line() && !self.waiting
    }

    fn drop_exited_record(&mut self, design: Design) {
        if self.may_drop_record() {
            self.exit_read = false;
            if design != Design::HandedTurnsExpire {
                self.newest_told = NO_TURN;
            }
        }
    }

    fn may_return_wait(&self, design: Design) -> bool {
        let looks_idle =
            !self.working && (design == Design::FirstTurnToldBeforeFollowup || !self.debt.owed);
        self.waiting && (looks_idle || !self.is_live())
    }

    fn may_revive(&self, consts: &Consts) -> bool {
        match self.process {
            Process::Live => false,
            Process::Exited => self.revivals < consts.max_revivals,
            Process::StoppedByServer => true,
        }
    }

    fn announce(&mut self, kind: EventKind) {
        self.clock += 1;
        self.events.push(Event {
            kind,
            at: self.clock,
            turn: self.turn,
        });
    }

    fn mark_halt(&mut self) {
        self.halt_marks.insert(self.turn);
        self.excused.insert(self.turn);
    }

    fn open_turn(&mut self) {
        self.working = true;
        self.turn += 1;
        self.announce(EventKind::Opened);
    }

    fn open_for_message(&mut self) {
        self.open_turn();
        self.cut_short = false;
        if std::mem::take(&mut self.cut_short_cut) {
            self.mark_halt();
        }
    }

    fn open_unprompted(&mut self) {
        self.unopened = false;
        self.open_turn();
        if std::mem::take(&mut self.unopened_cut) {
            self.mark_halt();
        }
    }

    fn drop_unopened(&mut self) {
        self.unopened = false;
        self.unopened_cut = false;
        self.interrupter = Interrupter::None;
    }

    fn end_unseen_turn(&mut self) {
        self.turn += 1;
        self.ended.insert(self.turn);
        if self.interrupter == Interrupter::Spawner {
            self.cut.insert(self.turn);
            self.excused.insert(self.turn);
        }
        self.drop_unopened();
        self.announce(EventKind::Idled);
    }

    fn close_turn(&mut self, cut_by_spawner: bool) {
        self.working = false;
        self.interrupter = Interrupter::None;
        self.ended.insert(self.turn);
        if cut_by_spawner {
            self.cut.insert(self.turn);
        }
        self.announce(EventKind::Closed);
    }

    fn end_turn(&mut self, design: Design) {
        if design == Design::SendNowClosesTurn && self.interrupter == Interrupter::SendNow {
            self.joined.insert(self.turn);
        }
        self.close_turn(self.interrupter == Interrupter::Spawner);
    }

    fn cut_turn_short(&mut self) {
        self.cut_short = true;
        self.cut_short_cut = false;
        self.interrupter = Interrupter::None;
        self.joined.insert(self.turn);
        self.announce(EventKind::StillWorking);
    }

    fn expire_cut_short(&mut self) {
        self.cut_short = false;
        self.joined.remove(self.turn);
        let was_cut = std::mem::take(&mut self.cut_short_cut);
        if was_cut {
            self.mark_halt();
        }
        self.close_turn(was_cut);
    }

    fn begin_halt(&mut self, design: Design, who: Halter, kind: HaltKind) {
        self.halts += 1;
        self.halt_kind = kind;
        self.halter = who;
        self.halting = if self.working && design == Design::MarksCutsByTime {
            Halting::Stamp
        } else {
            Halting::Act
        };
        if self.working && who == Halter::Spawner {
            self.excused.insert(self.turn);
        }
    }

    fn act_on_halt(&mut self, design: Design) {
        if !self.is_live() {
            self.halting = match self.halt_kind {
                HaltKind::Message => Halting::Send,
                HaltKind::Interrupt | HaltKind::Kill => Halting::None,
            };
            return;
        }
        let by_spawner = self.halter == Halter::Spawner;
        let kills = self.halt_kind == HaltKind::Kill;
        let has_turn_to_mark = self.working && (!self.cut_short || kills);
        if design != Design::MarksCutsByTime && by_spawner && has_turn_to_mark {
            self.mark_halt();
        }
        match self.halt_kind {
            HaltKind::Interrupt => {
                self.cut_short_cut |= self.cut_short && by_spawner;
                self.unopened_cut |= self.unopened && by_spawner;
                if self.working || self.unopened {
                    self.interrupter = self.halter.into();
                }
                self.halting = Halting::None;
            }
            HaltKind::Message => {
                self.cut_short_cut |= self.cut_short && by_spawner;
                self.halting = if self.working {
                    self.interrupter = self.halter.into();
                    Halting::Settle
                } else {
                    Halting::Send
                };
            }
            HaltKind::Kill => {
                self.halting = Halting::None;
                self.die(by_spawner);
            }
        }
    }

    fn die(&mut self, by_spawner: bool) {
        if std::mem::take(&mut self.cut_short) {
            self.joined.remove(self.turn);
        }
        self.cut_short_cut = false;
        self.process = Process::Exited;
        self.drop_unopened();
        if self.working {
            self.close_turn(by_spawner);
        } else {
            self.announce(EventKind::Idled);
        }
        self.announce(EventKind::Exited);
    }

    fn send_halting_message(&mut self) -> Option<()> {
        self.halting = Halting::None;
        if self.is_live() && self.is_between_turns() && self.turn < TURNS {
            self.may_open().then(|| self.open_for_message())
        } else {
            Some(())
        }
    }

    fn return_wait(&mut self, consts: &Consts) {
        self.waiting = false;
        if !self.is_live() {
            self.excused = self.excused.or(self.ended);
            return;
        }
        self.newest_told = self.newest_told.max(self.turn);
        self.handed = self.handed.or(self.ended);
        self.early_wait |= consts.owes_followup && self.turn == self.first_ended();
    }

    fn is_cut(&self, design: Design, event: Event) -> bool {
        match design {
            Design::MarksCutsByTime => self.halt_stamp != NO_STAMP && event.at >= self.halt_stamp,
            _ => event.kind == EventKind::Closed && self.halt_marks.has(event.turn),
        }
    }

    fn spend_marks(&mut self, design: Design, event: Event) {
        if design == Design::MarksCutsByTime {
            if self.is_cut(design, event) {
                self.halt_stamp = NO_STAMP;
            }
        } else if event.kind == EventKind::Closed {
            self.halt_marks = self
                .halt_marks
                .iter()
                .filter(|marked| *marked > event.turn)
                .collect();
        }
    }

    fn hold(&self, design: Design, ends: bool, event: Event) -> Hold {
        let debt = self.debt;
        let as_it_is = Hold {
            tell: ends,
            debt,
            covered: NO_TURN,
        };
        if event.kind != EventKind::Closed
            || design == Design::FirstTurnToldBeforeFollowup
            || !debt.owed
        {
            return as_it_is;
        }
        match (debt.first_close, debt.sent) {
            (FirstClose::Unseen, sent) => Hold {
                tell: false,
                debt: Debt {
                    first_close: FirstClose::Seen,
                    held: if ends && !sent { event.turn } else { NO_TURN },
                    ..debt
                },
                covered: NO_TURN,
            },
            (_, true) => Hold {
                debt: Debt::default(),
                ..as_it_is
            },
            (_, false) => Hold {
                tell: ends,
                debt: Debt {
                    first_close: FirstClose::Passed,
                    held: if ends { NO_TURN } else { debt.held },
                    ..debt
                },
                covered: if ends { debt.held } else { NO_TURN },
            },
        }
    }

    fn read_idle_revision(&mut self, design: Design, event: Event) {
        let closes = design == Design::MarksCutsByTime || event.kind == EventKind::Closed;
        let saw_it_run = self.last_seen == LastSeen::Working;
        let ends = (design != Design::MarksCutsByTime || saw_it_run)
            && closes
            && !self.is_cut(design, event)
            && event.turn != NO_TURN;
        let hold = self.hold(design, ends, event);
        if saw_it_run {
            self.last_seen = LastSeen::Idle;
        }
        self.spend_marks(design, event);
        self.debt = hold.debt;
        insert_turn(&mut self.excused, hold.covered);
        if ends && hold.tell && !self.is_told(design, event.turn) {
            self.pending.insert(event.turn);
        }
    }

    fn worker_step(&mut self, design: Design) -> Option<()> {
        let event = self.events.pop()?;
        match event.kind {
            EventKind::Exited => {
                self.exit_read = true;
                if design == Design::MarksCutsByTime {
                    self.halt_stamp = NO_STAMP;
                }
                self.last_seen = LastSeen::Nothing;
                if self.debt.sent {
                    self.debt = Debt::default();
                }
            }
            EventKind::Opened | EventKind::StillWorking => {
                self.last_seen = LastSeen::Working;
                let followup_opened = self.debt.sent && self.debt.first_close == FirstClose::Seen;
                if design != Design::FirstTurnToldBeforeFollowup && followup_opened {
                    self.debt = Debt::default();
                }
            }
            EventKind::Closed | EventKind::Idled => self.read_idle_revision(design, event),
        }
        self.drop_exited_record(design);
        Some(())
    }

    fn lag(&mut self, design: Design, lost: usize) {
        self.lags += 1;
        for _ in 0..lost {
            let event = self.events.pop().expect("a lag drops queued events");
            let start_matters = design == Design::MarksCutsByTime;
            if event.closes(event.turn) || (start_matters && event.tells_of_its_turn()) {
                self.excused.insert(event.turn);
            }
        }
        if !self.is_live() {
            self.exit_read = true;
            self.last_seen = LastSeen::Nothing;
        }
        if self.debt.owed && self.debt.first_close == FirstClose::Unseen {
            self.debt.first_close = FirstClose::Seen;
            self.hold_given_up = true;
        }
        self.drop_exited_record(design);
    }

    fn tell_held(&mut self, design: Design, held: u8) {
        if held != NO_TURN && !self.is_told(design, held) {
            self.pending.insert(held);
        }
    }

    fn see_first_turn(&mut self, design: Design, sends: bool) -> Option<()> {
        let first_ended = self.first_turn_just_ended();
        if sends {
            return (first_ended && self.is_live() && !self.cut.has(self.turn))
                .then(|| self.followup = Followup::Send);
        }
        if self.is_live() && !first_ended {
            return None;
        }
        self.followup = Followup::Done;
        let held = std::mem::take(&mut self.debt).held;
        self.tell_held(design, held);
        Some(())
    }

    fn send_followup(&mut self, lands: bool) {
        if lands {
            self.followup = Followup::Settle;
            self.followup_on_its_way = true;
            self.continued = Set::of(&[self.first_ended()]);
        } else {
            self.followup = Followup::Fail;
        }
    }

    fn settle_followup(&mut self, design: Design) {
        let sent = self.followup == Followup::Settle;
        self.followup = Followup::Done;
        if !self.debt.owed || self.debt.sent {
            return;
        }
        let held = self.debt.held;
        self.debt = if sent && self.debt.first_close != FirstClose::Passed {
            Debt {
                sent: true,
                held: NO_TURN,
                ..self.debt
            }
        } else {
            Debt::default()
        };
        if !sent {
            self.tell_held(design, held);
            if !self.waiting && (self.is_told(design, held) || self.sending > held) {
                insert_turn(&mut self.excused, held);
            }
        }
    }

    fn start_send(&mut self, design: Design) -> Option<()> {
        let turn = self.pending.min()?;
        self.pending.remove(turn);
        if !self.is_told(design, turn) {
            self.sending = turn;
            self.sending_was_handed = self.handed.has(turn);
            if design == Design::TurnToldBeforeItsSend {
                self.newest_told = self.newest_told.max(turn);
            }
        }
        Some(())
    }

    fn hear(&mut self, turn: u8) {
        self.heard[usize::from(turn) - 1] += 1;
    }

    fn times_heard(&self, turn: u8) -> u8 {
        self.heard[usize::from(turn) - 1]
    }

    fn never_heard(&self, turns: Set) -> bool {
        turns.iter().all(|turn| self.times_heard(turn) == 0)
    }

    fn finish_send(&mut self, design: Design) {
        let turn = std::mem::take(&mut self.sending);
        self.hear(turn);
        if std::mem::take(&mut self.sending_was_handed) {
            self.heard_after_wait.insert(turn);
        }
        if design != Design::HandedTurnsExpire {
            self.newest_told = self.newest_told.max(turn);
        }
    }

    fn fail_send(&mut self, design: Design) {
        self.failed_sends += 1;
        self.sending_was_handed = false;
        let turn = std::mem::take(&mut self.sending);
        if self.is_told(design, turn) {
            return;
        }
        self.kept.insert(turn);
        self.newest_told = self.newest_told.max(turn);
        if self.handed.has(turn) {
            self.heard_after_wait.insert(turn);
        }
    }

    fn turns_lost_to_restart(&self) -> Set {
        let mut lost = self.excused.or(self.pending);
        for event in self.events.iter().filter(|event| event.tells_of_its_turn()) {
            lost.insert(event.turn);
        }
        insert_turn(&mut lost, self.sending);
        insert_turn(&mut lost, self.debt.held);
        if self.working {
            lost.insert(self.turn);
        }
        if self.waiting {
            lost = lost.or(self.ended);
        }
        if self.followup != Followup::Done || self.followup_on_its_way {
            insert_turn(&mut lost, self.first_ended());
        }
        lost
    }

    fn restart(&mut self) {
        self.restarts += 1;
        self.excused = self.turns_lost_to_restart();
        self.process = Process::StoppedByServer;
        if std::mem::take(&mut self.working) {
            self.ended.insert(self.turn);
        }
        self.events.clear();
        self.halt_marks = Set::EMPTY;
        self.halt_stamp = NO_STAMP;
        self.last_seen = LastSeen::Nothing;
        self.halting = Halting::None;
        self.waiting = false;
        self.newest_told = NO_TURN;
        self.exit_read = false;
        self.pending = Set::EMPTY;
        self.sending = NO_TURN;
        self.sending_was_handed = false;
        self.drop_unopened();
        self.cut_short = false;
        self.cut_short_cut = false;
        self.debt = Debt::default();
        self.followup = Followup::Done;
        if std::mem::take(&mut self.followup_on_its_way) {
            self.continued = Set::EMPTY;
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let design = consts.design;
        match action {
            Action::SelfStart => {
                self.unopened = true;
                self.unopened_cut = false;
                self.harness_turns += 1;
            }
            Action::SelfOpen => self.open_unprompted(),
            Action::SelfEmpty => {
                self.drop_unopened();
                self.announce(EventKind::Idled);
            }
            Action::SelfEnd => self.end_unseen_turn(),
            Action::SendNow => {
                self.sends_now += 1;
                self.interrupter = Interrupter::SendNow;
            }
            Action::CutShort => self.cut_turn_short(),
            Action::GapExpires => self.expire_cut_short(),
            Action::StartTurn => self.open_for_message(),
            Action::EndTurn => self.end_turn(design),
            Action::IdleCommit => {
                self.idle_commits += 1;
                self.announce(EventKind::Idled);
            }
            Action::HaltBegin { who, kind } => self.begin_halt(design, who, kind),
            Action::HaltStamp => {
                self.clock += 1;
                self.halt_stamp = self.clock;
                self.halting = Halting::Act;
            }
            Action::HaltAct => self.act_on_halt(design),
            Action::HaltSettle => self.halting = Halting::Send,
            Action::HaltSend => self.send_halting_message()?,
            Action::WaitStart => {
                self.waits += 1;
                self.waiting = true;
            }
            Action::WaitReturn => self.return_wait(consts),
            Action::GraceEnds => self.newest_told = NO_TURN,
            Action::Exit => {
                self.exits += 1;
                self.die(false);
            }
            Action::Revive => {
                self.revivals += u8::from(self.process == Process::Exited);
                self.process = Process::Live;
            }
            Action::WorkerStep => self.worker_step(design)?,
            Action::OtherEvent => self.drop_exited_record(design),
            Action::Lag { lost } => self.lag(design, lost),
            Action::Restart => self.restart(),
            Action::FollowupSees { sends } => self.see_first_turn(design, sends)?,
            Action::FollowupSend { lands } => self.send_followup(lands),
            Action::FollowupOpen => {
                self.open_for_message();
                self.followup_on_its_way = false;
            }
            Action::FollowupSettle => self.settle_followup(design),
            Action::SendStart => self.start_send(design)?,
            Action::SendOk => self.finish_send(design),
            Action::SendFail => self.fail_send(design),
            Action::Relaunch => {
                for turn in std::mem::take(&mut self.kept).iter() {
                    self.hear(turn);
                }
            }
            Action::Done => {}
        }
        Some(())
    }

    fn turn_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let harness_turns_open = consts.design != Design::HarnessTurnsUnseen;
        if self.may_start_itself(consts) {
            out.push(Action::SelfStart);
        }
        if self.unopened {
            out.push(Action::SelfEmpty);
            out.push(if harness_turns_open {
                Action::SelfOpen
            } else {
                Action::SelfEnd
            });
        }
        if self.may_open() && self.halting != Halting::Send {
            out.push(Action::StartTurn);
        }
        if self.may_revive(consts) {
            out.push(Action::Revive);
        }
        if !self.is_live() {
            return;
        }
        if self.exits < consts.max_exits {
            out.push(Action::Exit);
        }
        if self.cut_short {
            out.push(Action::GapExpires);
        } else if self.working {
            out.push(Action::EndTurn);
            if self.sends_now < consts.max_sends_now && self.turn < TURNS {
                out.push(Action::SendNow);
            }
            if self.interrupter == Interrupter::SendNow
                && consts.design != Design::SendNowClosesTurn
            {
                out.push(Action::CutShort);
            }
        } else if self.idle_commits < consts.max_idle_commits {
            out.push(Action::IdleCommit);
        }
    }

    fn halt_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        match self.halting {
            Halting::None if self.is_live() && self.halts < consts.max_halts => {
                for who in [Halter::Spawner, Halter::Ancestor] {
                    out.extend(
                        [HaltKind::Interrupt, HaltKind::Message, HaltKind::Kill]
                            .map(|kind| Action::HaltBegin { who, kind }),
                    );
                }
            }
            Halting::Settle if !self.working => out.push(Action::HaltSettle),
            Halting::None | Halting::Settle => {}
            Halting::Stamp => out.push(Action::HaltStamp),
            Halting::Act => out.push(Action::HaltAct),
            Halting::Send => out.push(Action::HaltSend),
        }
    }

    fn followup_actions(&self, out: &mut Vec<Action>) {
        match self.followup {
            Followup::Wait => {
                out.extend([true, false].map(|sends| Action::FollowupSees { sends }));
            }
            Followup::Send => {
                out.push(Action::FollowupSend { lands: false });
                if self.is_live() {
                    out.push(Action::FollowupSend { lands: true });
                }
            }
            Followup::Settle | Followup::Fail => out.push(Action::FollowupSettle),
            Followup::Done => {}
        }
        if self.may_open_followup() {
            out.push(Action::FollowupOpen);
        }
    }

    fn notice_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if !self.events.is_empty() {
            out.push(Action::WorkerStep);
            if self.lags < consts.max_lags {
                out.extend((1..=self.events.len()).map(|lost| Action::Lag { lost }));
            }
        }
        if self.may_drop_record() {
            out.push(Action::OtherEvent);
        }
        if self.sending != NO_TURN {
            out.push(Action::SendOk);
            if self.failed_sends < consts.max_failed_sends {
                out.push(Action::SendFail);
            }
        } else if !self.pending.is_empty() {
            out.push(Action::SendStart);
        }
        if !self.kept.is_empty() {
            out.push(Action::Relaunch);
        }
    }

    fn wait_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if !self.waiting && self.waits < consts.max_waits {
            out.push(Action::WaitStart);
        }
        if self.may_return_wait(consts.design) {
            out.push(Action::WaitReturn);
        }
        if consts.design == Design::HandedTurnsExpire && self.newest_told != NO_TURN {
            out.push(Action::GraceEnds);
        }
    }

    fn mark_may_match(&self, marked: u8) -> bool {
        let still_open = marked == self.turn && !self.ended.has(marked);
        still_open || self.events.iter().any(|event| event.closes(marked))
    }

    fn may_still_be_told(&self, turn: u8) -> bool {
        self.pending.has(turn)
            || self.kept.has(turn)
            || self.sending == turn
            || self.debt.held == turn
            || self.events.iter().any(|event| event.closes(turn))
    }

    fn followup_may_ask_of(&self, turn: u8) -> bool {
        matches!(self.followup, Followup::Wait | Followup::Send)
            && (self.ended.is_empty() || turn == self.first_ended())
    }

    fn was_told_as_due(&self, turn: u8) -> bool {
        let silent = self.cut.has(turn)
            || self.joined.has(turn)
            || (self.continued.has(turn) && !self.hold_given_up);
        match self.times_heard(turn) {
            0 => !self.ended.has(turn) || self.excuses().has(turn),
            1 => !silent,
            _ => false,
        }
    }

    fn is_over(&self, turn: u8) -> bool {
        (turn < self.turn || self.ended.has(turn))
            && !self.may_still_be_told(turn)
            && !self.followup_may_ask_of(turn)
            && self.was_told_as_due(turn)
    }

    fn excuses(&self) -> Set {
        [self.joined, self.handed, self.continued]
            .into_iter()
            .fold(self.excused, Set::or)
    }

    fn forget_turns_that_are_over(&mut self) {
        let over: Set = (1..=self.turn).filter(|turn| self.is_over(*turn)).collect();
        for turn in over.iter() {
            self.heard[usize::from(turn) - 1] = 0;
        }
        self.excused = self.excused.or(over);
        self.cut = self.cut.minus(over);
        self.joined = self.joined.minus(over);
        self.handed = self.handed.minus(over);
        if self.followup == Followup::Done && self.continued.is_empty() {
            self.early_wait = false;
            self.hold_given_up = false;
            self.ended = self.ended.or(over);
        }
        if (1..=self.newest_told).all(|turn| over.has(turn)) {
            self.newest_told = self.newest_told.min(FIRST_TURN);
        }
    }
}

impl Model for ChildTurnEnds {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let turns = Set::of(&[1, 2, 3]);
                s.turn <= TURNS
                    && s.newest_told <= TURNS
                    && s.sending <= TURNS
                    && s.debt.held <= TURNS
                    && (s.unopened || !s.unopened_cut)
                    && !(s.unopened && s.working)
                    && (s.cut_short || !s.cut_short_cut)
                    && (s.working || !s.cut_short)
                    && s.harness_turns <= c.max_harness_turns
                    && s.sends_now <= c.max_sends_now
                    && s.failed_sends <= c.max_failed_sends
                    && s.cut.within(s.ended)
                    && [s.joined, s.kept, s.pending, s.ended, s.continued]
                        .into_iter()
                        .all(|set| set.within(turns))
            },
        },
        Rule {
            name: "NoticeOnce",
            means: "The spawner reads each turn end of its child at most once.",
            holds: |s, _| s.heard.iter().all(|heard| *heard <= 1),
        },
        Rule {
            name: "NoCutNotice",
            means: "The spawner never reads the end of a turn its own interrupt or kill cut short.",
            holds: |s, _| s.never_heard(s.cut),
        },
        Rule {
            name: "NoStaleHalt",
            means: "Once everything settles, every turn end the spawner did not set out to cut has reached it exactly once, unless a wait returned it, a lag or a restart lost it, or a later turn's end reports it.",
            holds: |s, _| {
                !s.is_quiet()
                    || s.ended
                        .minus(s.excuses())
                        .iter()
                        .all(|turn| s.times_heard(turn) == 1)
            },
        },
        Rule {
            name: "NoWaitedNotice",
            means: "A turn end a wait handed the spawner is never sent or kept for it afterwards, however late its queued notice comes due.",
            holds: |s, _| s.heard_after_wait.is_empty(),
        },
        Rule {
            name: "NoEarlyReport",
            means: "The spawner never reads the end of a first turn the server's follow-up continued, and no wait returns that turn's reply as the child's latest.",
            holds: |s, _| {
                s.continued.is_empty()
                    || s.hold_given_up
                    || (!s.early_wait && s.never_heard(s.continued))
            },
        },
        Rule {
            name: "NoPartialNotice",
            means: "The spawner never reads the end of a turn a send now cut while the next one carries its work on.",
            holds: |s, _| s.never_heard(s.joined),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        vec![Self {
            clock: 0,
            working: false,
            process: Process::Live,
            turn: NO_TURN,
            interrupter: Interrupter::None,
            events: Seq::default(),
            halt_marks: Set::EMPTY,
            halt_stamp: NO_STAMP,
            last_seen: LastSeen::Nothing,
            halting: Halting::None,
            halt_kind: HaltKind::Interrupt,
            halter: Halter::Spawner,
            waiting: false,
            newest_told: NO_TURN,
            exit_read: false,
            pending: Set::EMPTY,
            heard: [0; TURNS as usize],
            heard_after_wait: Set::EMPTY,
            ended: Set::EMPTY,
            cut: Set::EMPTY,
            handed: Set::EMPTY,
            excused: Set::EMPTY,
            debt: Debt {
                owed: consts.owes_followup,
                ..Debt::default()
            },
            followup: if consts.owes_followup {
                Followup::Wait
            } else {
                Followup::Done
            },
            continued: Set::EMPTY,
            followup_on_its_way: false,
            early_wait: false,
            hold_given_up: false,
            unopened: false,
            unopened_cut: false,
            harness_turns: 0,
            cut_short: false,
            cut_short_cut: false,
            sends_now: 0,
            joined: Set::EMPTY,
            sending: NO_TURN,
            sending_was_handed: false,
            kept: Set::EMPTY,
            failed_sends: 0,
            halts: 0,
            waits: 0,
            idle_commits: 0,
            lags: 0,
            restarts: 0,
            exits: 0,
            revivals: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        self.turn_actions(consts, out);
        self.halt_actions(consts, out);
        self.wait_actions(consts, out);
        self.followup_actions(out);
        self.notice_actions(consts, out);
        if self.restarts < consts.max_restarts {
            out.push(Action::Restart);
        }
        if self.is_quiet() {
            out.push(Action::Done);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        if !matches!(live.halting, Halting::Stamp | Halting::Act) {
            live.halt_kind = HaltKind::Interrupt;
            live.halter = Halter::Spawner;
        }
        if live.interrupter == Interrupter::Ancestor {
            live.interrupter = Interrupter::None;
        }
        if consts.design == Design::MarksCutsByTime {
            return live;
        }
        live.last_seen = LastSeen::Nothing;
        live.clock = 0;
        for event in live.events.as_mut_slice() {
            event.at = 0;
            if !event.tells_of_its_turn() {
                event.turn = NO_TURN;
            }
        }
        live.halt_marks = live
            .halt_marks
            .iter()
            .filter(|marked| live.mark_may_match(*marked))
            .collect();
        if consts.design != Design::WaitCoversAnyTurnEnd {
            live.forget_turns_that_are_over();
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::StartTurn => "a message starts a turn",
            Action::SelfStart => "the child's background work lands and starts a turn by itself",
            Action::SelfOpen => "that turn's first row opens it",
            Action::SelfEmpty => "that turn ends with nothing to show",
            Action::SelfEnd => "that turn ends unseen (the old code)",
            Action::EndTurn => "the turn ends",
            Action::SendNow => "the person sends the child a message now",
            Action::CutShort => {
                "the turn stops for that message, and the child still counts as working"
            }
            Action::GapExpires => "the message starts no turn, so the stopped one was the end",
            Action::IdleCommit => "a change is saved while idle",
            Action::HaltBegin { who, kind } => {
                let who = match who {
                    Halter::Spawner => "the spawner",
                    Halter::Ancestor => "the Lead",
                };
                let kind = match kind {
                    HaltKind::Interrupt => "interrupts the child",
                    HaltKind::Message => "interrupts the child with a message",
                    HaltKind::Kill => "kills the child",
                };
                return format!("{who} {kind}");
            }
            Action::HaltStamp => "the halt mark is set",
            Action::HaltAct => "the kill or interrupt reaches the child",
            Action::HaltSettle => "the interrupted turn settles",
            Action::HaltSend => "the interrupting message is sent",
            Action::WaitStart => "the spawner waits on the child",
            Action::WaitReturn => "the wait returns the child idle",
            Action::GraceEnds => "what the wait handed over is forgotten (the old code)",
            Action::Exit => "the child exits by itself",
            Action::Revive => "the child's process is started again",
            Action::WorkerStep => "the notice worker reads an event",
            Action::OtherEvent => {
                "the notice worker, with nothing left to read, drops the exited child's record"
            }
            Action::Lag { .. } => "the notice worker falls behind and resyncs",
            Action::SendStart => {
                "a notice comes due and its send to the spawner begins, unless it was heard already"
            }
            Action::SendOk => "the notice reaches the spawner",
            Action::SendFail => "the send fails, and the notice is kept or dropped",
            Action::Relaunch => "the spawner launches again and reads what was kept for it",
            Action::Restart => "the server restarts",
            Action::FollowupSees { .. } => {
                "the server sees the first turn end and decides on its follow-up"
            }
            Action::FollowupSend { lands: true } => {
                "the server hands the follow-up (ship's /describe_pr) to the harness"
            }
            Action::FollowupSend { lands: false } => "the follow-up cannot be sent",
            Action::FollowupOpen => "the follow-up's turn opens",
            Action::FollowupSettle => "the follow-up's send settles",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        if !self.is_live() {
            return "Child stopped".into();
        }
        let child = if self.working {
            "Child working"
        } else {
            "Child idle"
        };
        let also = [
            (
                !self.halt_marks.is_empty() || self.halt_stamp != NO_STAMP,
                ", halt mark set",
            ),
            (self.halting != Halting::None, ", spawner halting"),
            (self.sending != NO_TURN, ", a notice being sent"),
            (!self.kept.is_empty(), ", a notice kept for the spawner"),
        ];
        also.into_iter()
            .filter_map(|(holds, words)| holds.then_some(words))
            .fold(child.into(), |scene, words| scene + words)
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "NoticeOnce",
    "NoCutNotice",
    "NoStaleHalt",
    "NoWaitedNotice",
    "NoPartialNotice",
];

const FOLLOWUP_RULES: &[&str] = &[
    "TypeOK",
    "NoticeOnce",
    "NoCutNotice",
    "NoStaleHalt",
    "NoWaitedNotice",
    "NoEarlyReport",
    "NoPartialNotice",
];

const CODE: Consts = Consts {
    design: Design::Current,
    owes_followup: false,
    max_halts: 1,
    max_waits: 1,
    max_idle_commits: 1,
    max_lags: 1,
    max_restarts: 1,
    max_harness_turns: 1,
    max_failed_sends: 1,
    max_sends_now: 0,
    max_exits: 0,
    max_revivals: 0,
};

const BEFORE: Consts = Consts {
    max_harness_turns: 0,
    max_failed_sends: 0,
    ..CODE
};

fn config(name: &'static str, consts: Consts) -> Box<dyn Check> {
    let rules = if consts.owes_followup {
        FOLLOWUP_RULES
    } else {
        RULES
    };
    Box::new(Config::<ChildTurnEnds> {
        name,
        consts,
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config(
            "ChildTurnEnds",
            Consts {
                max_waits: 0,
                ..CODE
            },
        ),
        config(
            "ChildTurnEnds-expiry",
            Consts {
                design: Design::HandedTurnsExpire,
                ..BEFORE
            },
        ),
        config(
            "ChildTurnEnds-followup",
            Consts {
                owes_followup: true,
                ..CODE
            },
        ),
        config(
            "ChildTurnEnds-grace",
            Consts {
                design: Design::WaitCoversAnyTurnEnd,
                ..BEFORE
            },
        ),
        config(
            "ChildTurnEnds-now",
            Consts {
                max_sends_now: 1,
                ..CODE
            },
        ),
        config(
            "ChildTurnEnds-nowfollowup",
            Consts {
                owes_followup: true,
                max_lags: 0,
                max_failed_sends: 0,
                max_sends_now: 1,
                ..CODE
            },
        ),
        config(
            "ChildTurnEnds-old",
            Consts {
                design: Design::MarksCutsByTime,
                max_waits: 0,
                ..BEFORE
            },
        ),
        config(
            "ChildTurnEnds-unheld",
            Consts {
                design: Design::FirstTurnToldBeforeFollowup,
                owes_followup: true,
                ..BEFORE
            },
        ),
        config(
            "ChildTurnEnds-unjoined",
            Consts {
                design: Design::SendNowClosesTurn,
                max_waits: 0,
                max_sends_now: 1,
                ..CODE
            },
        ),
        config(
            "ChildTurnEnds-unseen",
            Consts {
                design: Design::HarnessTurnsUnseen,
                max_waits: 0,
                max_harness_turns: 1,
                ..BEFORE
            },
        ),
        config(
            "ChildTurnEnds-unsent",
            Consts {
                design: Design::TurnToldBeforeItsSend,
                max_failed_sends: 1,
                ..BEFORE
            },
        ),
        config("ChildTurnEnds-waits", CODE),
        config(
            "ChildTurnEnds-recut",
            Consts {
                max_halts: 2,
                max_waits: 0,
                ..BEFORE
            },
        ),
        config(
            "ChildTurnEnds-unlagged",
            Consts {
                max_lags: 0,
                max_sends_now: 1,
                ..CODE
            },
        ),
        config(
            "ChildTurnEnds-revived",
            Consts {
                max_exits: 1,
                max_revivals: 1,
                max_lags: 0,
                max_failed_sends: 0,
                ..CODE
            },
        ),
    ]
}
