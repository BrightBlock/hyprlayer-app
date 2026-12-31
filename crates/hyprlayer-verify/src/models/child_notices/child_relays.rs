use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const ASKS: u8 = 2;
const ALL_ASKS: std::ops::RangeInclusive<u8> = 1..=ASKS;
const NO_ASK: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    AnyHaltForgetsAndLateRelaysGoUnchecked,
    SettleMarkedOnlyByItsNotice,
    TurnEndToldBesideSettle,
    WithdrawalReadsAsAnswer,
    RefusedAnswerLeavesEndUnmarked,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    max_asks: u8,
    max_halts: u8,
    max_tab_closes: u8,
    max_lags: u8,
    max_restarts: u8,
    max_revivals: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    Asked,
    Moved,
    TurnClosed,
    Exited,
    ExitedAsking,
    CutAsking,
    Finished,
    ExitedFinished,
}

impl Event {
    fn leaves_ask_open(self) -> bool {
        matches!(self, Self::ExitedAsking | Self::CutAsking)
    }

    fn closes_ask(self) -> bool {
        self.leaves_ask_open() || matches!(self, Self::Finished | Self::ExitedFinished)
    }

    fn closes_turn(self) -> bool {
        self.closes_ask() || matches!(self, Self::TurnClosed | Self::Exited)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halter {
    Spawner,
    Ancestor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halting {
    Kill,
    Interrupt,
    InterruptReadAsAnswer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Process {
    Live,
    Exited,
    StoppedByServer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Answering {
    Nothing,
    Sent { took_relay: bool },
    RelayBack,
    Refused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Notices {
    asked: Set,
    settled: Set,
    turn_end: Set,
    reply: Set,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChildRelays {
    process: Process,
    ask: u8,
    raised: u8,
    events: Seq<Event, 12>,
    closing: Seq<u8, 4>,
    ends: Set,
    heard_end: [u8; ASKS as usize],
    noticed: Set,
    pending: Notices,
    sent: Set,
    claims: Set,
    relayed: Set,
    settled: Set,
    question: u8,
    question_unread: bool,
    watched: bool,
    answered: u8,
    answering: Answering,
    knows: Set,
    ended: Set,
    heard_ask: [u8; ASKS as usize],
    told: [u8; ASKS as usize],
    withdrawn_early: Set,
    not_to_relay: Set,
    withdrawing: u8,
    reads_as_answer: bool,
    halts: u8,
    tab_closes: u8,
    lags: u8,
    restarts: u8,
    revivals: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Raise,
    OwnTab,
    ExitChild,
    Revive,
    Halt { who: Halter, how: Halting },
    CloseCut,
    WorkerStep,
    Lag { lost: usize },
    DeliverAsk(u8),
    PostSend(u8),
    Tell(u8),
    DeliverSettled(u8),
    DeliverEnd(u8),
    DeliverReply(u8),
    RelayToUser(u8),
    CheckRelayQuestion,
    UserAnswers,
    SpawnerAnswers(u8),
    AnswerLands,
    AnswerSettles,
    AnswerFails,
    TabClose,
    Restart,
    Done,
}

fn count(tally: &mut [u8; ASKS as usize], ask: u8) {
    tally[usize::from(ask) - 1] += 1;
}

fn times(tally: &[u8; ASKS as usize], ask: u8) -> u8 {
    tally[usize::from(ask) - 1]
}

fn take_from(set: &mut Set, ask: u8) -> Option<()> {
    set.has(ask).then(|| set.remove(ask))
}

impl ChildRelays {
    fn is_live(&self) -> bool {
        self.process == Process::Live
    }

    fn may_revive(&self, consts: &Consts) -> bool {
        match self.process {
            Process::Live => false,
            Process::Exited => self.revivals < consts.max_revivals,
            Process::StoppedByServer => true,
        }
    }

    fn spawner_is_idle(&self) -> bool {
        self.question == NO_ASK && self.answering == Answering::Nothing
    }

    fn is_asking(&self) -> bool {
        self.is_live() && self.ask != NO_ASK
    }

    fn is_quiet(&self) -> bool {
        self.events.is_empty()
            && self.sent.is_empty()
            && self.claims.is_empty()
            && self.answering == Answering::Nothing
            && !self.question_unread
            && self.withdrawing == NO_ASK
    }

    fn is_settled(&self, ask: u8) -> bool {
        !self.is_live() || (self.ask != ask && (ask != self.withdrawing || self.reads_as_answer))
    }

    fn settled_relays(&self) -> Set {
        self.relayed
            .iter()
            .filter(|ask| self.is_settled(*ask))
            .collect()
    }

    fn end_ask(&mut self) {
        if self.ask != NO_ASK {
            self.ended.insert(self.ask);
            self.ask = NO_ASK;
        }
    }

    fn forget_relays(&mut self) {
        self.relayed = Set::EMPTY;
        self.settled = Set::EMPTY;
    }

    fn withdraw_question(&mut self) {
        if self.is_live() && self.question == self.ask {
            self.withdrawn_early.insert(self.question);
        }
        self.question = NO_ASK;
    }

    fn take_settled_relays(&mut self, design: Design) -> Set {
        let done = self.settled_relays();
        let taken = match design {
            Design::TurnEndToldBesideSettle => done,
            _ => done.minus(self.ends),
        };
        self.relayed = self.relayed.minus(done);
        self.ends = self.ends.or(done);
        if design != Design::SettleMarkedOnlyByItsNotice {
            self.settled = self.settled.or(taken);
        }
        taken
    }

    fn settle_relays(&mut self, design: Design) {
        for ask in self.take_settled_relays(design).iter() {
            self.tell(design, ask);
        }
    }

    fn withdraw_dead_relays(&mut self) {
        if self.question == NO_ASK || !self.relayed.is_empty() {
            return;
        }
        if self.is_asking() {
            self.watched = true;
            return;
        }
        if self.ended.has(self.question) {
            count(&mut self.told, self.question);
        }
        self.withdraw_question();
        self.settled = Set::EMPTY;
    }

    fn notice_ask(&mut self) {
        if self.is_asking() && !self.noticed.has(self.ask) {
            self.noticed.insert(self.ask);
            self.pending.asked.insert(self.ask);
        }
    }

    fn forget_closed_asks(&mut self) {
        let still_noticed = self.is_asking() && self.noticed.has(self.ask);
        self.noticed = if still_noticed {
            Set::of(&[self.ask])
        } else {
            Set::EMPTY
        };
    }

    fn exit(&mut self) {
        let event = match (self.ask, self.withdrawing) {
            (NO_ASK, NO_ASK) => Event::Exited,
            (NO_ASK, withdrawn) => {
                self.closing.push(withdrawn);
                if self.reads_as_answer {
                    Event::ExitedFinished
                } else {
                    Event::ExitedAsking
                }
            }
            (ask, _) => {
                self.closing.push(ask);
                Event::ExitedAsking
            }
        };
        self.events.push(event);
        self.process = Process::Exited;
        self.withdrawing = NO_ASK;
        self.reads_as_answer = false;
        self.end_ask();
    }

    fn halt(&mut self, design: Design, who: Halter, how: Halting) -> Option<()> {
        let by_spawner = who == Halter::Spawner;
        if self.withdrawing != NO_ASK || (by_spawner && !self.spawner_is_idle()) {
            return None;
        }
        let leaves_ask_open = self.ask != NO_ASK && !by_spawner;
        match how {
            Halting::Kill => {
                self.process = Process::Exited;
                if leaves_ask_open {
                    self.events.push(Event::ExitedAsking);
                    self.closing.push(self.ask);
                } else {
                    self.events.push(Event::Exited);
                }
            }
            Halting::Interrupt if leaves_ask_open => {
                self.events.push(Event::Moved);
                self.withdrawing = self.ask;
            }
            Halting::Interrupt => self.events.push(Event::TurnClosed),
            Halting::InterruptReadAsAnswer
                if leaves_ask_open && design == Design::WithdrawalReadsAsAnswer =>
            {
                self.events.push(Event::Moved);
                self.withdrawing = self.ask;
                self.reads_as_answer = true;
            }
            Halting::InterruptReadAsAnswer => return None,
        }
        self.halts += 1;
        if by_spawner {
            self.not_to_relay = self.not_to_relay.or(self.knows);
            if self.ask != NO_ASK {
                self.not_to_relay.insert(self.ask);
            }
        }
        if by_spawner || design == Design::AnyHaltForgetsAndLateRelaysGoUnchecked {
            self.forget_relays();
        }
        self.end_ask();
        Some(())
    }

    fn close_cut(&mut self) {
        self.events.push(if self.reads_as_answer {
            Event::Finished
        } else {
            Event::CutAsking
        });
        self.closing.push(self.withdrawing);
        self.withdrawing = NO_ASK;
        self.reads_as_answer = false;
    }

    fn notice_close(&mut self, design: Design, event: Event) {
        let ask = self.closing.pop().expect("a close names the ask it closed");
        if !event.leaves_ask_open() {
            self.pending.reply.insert(ask);
        } else if design == Design::TurnEndToldBesideSettle {
            self.ends.insert(ask);
            self.pending.turn_end.insert(ask);
        } else if !self.ends.has(ask) {
            self.ends.insert(ask);
            self.settled.insert(ask);
            self.pending.turn_end.insert(ask);
        }
    }

    fn worker_step(&mut self, design: Design) -> Option<()> {
        let event = self.events.pop()?;
        self.settle_relays(design);
        if std::mem::take(&mut self.watched) {
            self.withdraw_dead_relays();
        }
        if event.closes_turn() {
            self.forget_closed_asks();
        }
        if event == Event::Asked {
            self.notice_ask();
        }
        if event.closes_ask() {
            self.notice_close(design, event);
        }
        Some(())
    }

    fn lag(&mut self, design: Design, lost: usize) {
        self.lags += 1;
        for _ in 0..lost {
            if self.events.pop().is_some_and(Event::closes_ask) {
                self.closing.pop();
            }
        }
        self.settle_relays(design);
        if design != Design::AnyHaltForgetsAndLateRelaysGoUnchecked {
            self.withdraw_dead_relays();
        }
        self.notice_ask();
        if !self.is_live() {
            self.noticed = Set::EMPTY;
        }
    }

    fn deliver_ask(&mut self, ask: u8) {
        if self.is_live() && self.ask == ask {
            self.relayed.insert(ask);
            self.knows.insert(ask);
            self.sent.insert(ask);
            count(&mut self.heard_ask, ask);
        }
    }

    fn tell(&mut self, design: Design, ask: u8) {
        let unchecked = design == Design::SettleMarkedOnlyByItsNotice;
        if !unchecked && !self.settled.has(ask) {
            return;
        }
        if self.question != NO_ASK && (unchecked || !self.is_asking()) {
            self.withdraw_question();
            count(&mut self.told, ask);
            self.settled.remove(ask);
        } else {
            self.settled.insert(ask);
            self.pending.settled.insert(ask);
            self.watched |= self.question != NO_ASK;
        }
    }

    fn may_relay(&self, ask: u8) -> bool {
        self.spawner_is_idle()
            && self.knows.has(ask)
            && times(&self.told, ask) == 0
            && times(&self.heard_end, ask) == 0
            && !self.not_to_relay.has(ask)
    }

    fn answer(&mut self, ask: u8) {
        self.answered = ask;
        self.answering = Answering::Sent {
            took_relay: take_from(&mut self.relayed, ask).is_some(),
        };
    }

    fn answer_lands(&mut self, took_relay: bool) {
        if self.is_live() && self.ask == self.answered {
            self.end_ask();
            self.events.push(Event::Moved);
            self.stop_answering();
        } else if took_relay {
            self.relayed.insert(self.answered);
            self.answering = Answering::RelayBack;
        } else {
            self.answering = Answering::Refused;
        }
    }

    fn answer_fails(&mut self, design: Design) {
        if design != Design::RefusedAnswerLeavesEndUnmarked {
            self.relayed.remove(self.answered);
            self.ends.insert(self.answered);
        }
        self.settled = Set::EMPTY;
        count(&mut self.told, self.answered);
        self.stop_answering();
    }

    fn stop_answering(&mut self) {
        self.answered = NO_ASK;
        self.answering = Answering::Nothing;
    }

    fn close_tab(&mut self) {
        self.tab_closes += 1;
        if self.question == NO_ASK {
            return;
        }
        self.question = NO_ASK;
        self.forget_relays();
        self.not_to_relay = self.not_to_relay.or(self.knows);
        if self.ask != NO_ASK {
            self.not_to_relay.insert(self.ask);
        }
    }

    fn restart(&mut self) {
        self.restarts += 1;
        self.process = Process::StoppedByServer;
        self.end_ask();
        self.events.clear();
        self.closing.clear();
        self.ends = Set::EMPTY;
        self.noticed = Set::EMPTY;
        self.pending = Notices::default();
        self.sent = Set::EMPTY;
        self.claims = Set::EMPTY;
        self.forget_relays();
        self.question = NO_ASK;
        self.question_unread = false;
        self.watched = false;
        self.stop_answering();
        self.withdrawing = NO_ASK;
        self.reads_as_answer = false;
    }

    fn take(&mut self, design: Design, action: Action) -> Option<()> {
        match action {
            Action::Raise => {
                self.raised += 1;
                self.ask = self.raised;
                self.events.push(Event::Asked);
            }
            Action::OwnTab => {
                self.end_ask();
                self.events.push(Event::Moved);
            }
            Action::ExitChild => self.exit(),
            Action::Revive => {
                self.revivals += u8::from(self.process == Process::Exited);
                self.process = Process::Live;
                self.events.push(Event::Moved);
            }
            Action::Halt { who, how } => self.halt(design, who, how)?,
            Action::CloseCut => self.close_cut(),
            Action::WorkerStep => self.worker_step(design)?,
            Action::Lag { lost } => self.lag(design, lost),
            Action::DeliverAsk(ask) => {
                take_from(&mut self.pending.asked, ask)?;
                self.deliver_ask(ask);
            }
            Action::PostSend(ask) => {
                take_from(&mut self.sent, ask)?;
                let taken = self.take_settled_relays(design);
                self.claims = self.claims.or(taken);
            }
            Action::Tell(ask) => {
                take_from(&mut self.claims, ask)?;
                self.tell(design, ask);
            }
            Action::DeliverSettled(ask) => {
                take_from(&mut self.pending.settled, ask)?;
                if take_from(&mut self.settled, ask).is_some() {
                    count(&mut self.told, ask);
                }
            }
            Action::DeliverEnd(ask) => {
                take_from(&mut self.pending.turn_end, ask)?;
                let unread = take_from(&mut self.settled, ask).is_some();
                if unread || design == Design::TurnEndToldBesideSettle {
                    count(&mut self.heard_end, ask);
                }
            }
            Action::DeliverReply(ask) => {
                take_from(&mut self.pending.reply, ask)?;
                count(&mut self.heard_end, ask);
            }
            Action::RelayToUser(ask) => {
                self.question = ask;
                self.question_unread = design != Design::AnyHaltForgetsAndLateRelaysGoUnchecked;
                self.not_to_relay.insert(ask);
            }
            Action::CheckRelayQuestion => {
                self.question_unread = false;
                self.withdraw_dead_relays();
            }
            Action::UserAnswers => {
                let ask = std::mem::take(&mut self.question);
                self.answer(ask);
            }
            Action::SpawnerAnswers(ask) => self.answer(ask),
            Action::AnswerLands => match self.answering {
                Answering::Sent { took_relay } => self.answer_lands(took_relay),
                _ => return None,
            },
            Action::AnswerSettles => {
                let taken = self.take_settled_relays(design);
                self.claims = self.claims.or(taken);
                self.answering = Answering::Refused;
            }
            Action::AnswerFails => self.answer_fails(design),
            Action::TabClose => self.close_tab(),
            Action::Restart => self.restart(),
            Action::Done => {}
        }
        Some(())
    }

    fn is_in_play(&self, ask: u8) -> bool {
        let Notices {
            asked,
            settled,
            turn_end,
            reply,
        } = self.pending;
        [self.ask, self.withdrawing, self.question, self.answered].contains(&ask)
            || self.closing.iter().any(|closing| *closing == ask)
            || [
                asked,
                settled,
                turn_end,
                reply,
                self.sent,
                self.claims,
                self.relayed,
            ]
            .into_iter()
            .any(|asks| asks.has(ask))
    }

    fn was_told_as_due(&self, ask: u8) -> bool {
        times(&self.heard_ask, ask) <= 1
            && times(&self.told, ask) + times(&self.heard_end, ask) <= 1
    }

    fn may_come_up_again(&self, ask: u8) -> bool {
        self.knows.has(ask)
            && !self.not_to_relay.has(ask)
            && times(&self.told, ask) == 0
            && times(&self.heard_end, ask) == 0
    }

    fn is_over(&self, ask: u8) -> bool {
        !self.is_in_play(ask) && !self.may_come_up_again(ask) && self.was_told_as_due(ask)
    }

    fn forget_asks_that_are_over(&mut self) {
        let over: Set = (1..=self.raised).filter(|ask| self.is_over(*ask)).collect();
        for ask in over.iter() {
            let at = usize::from(ask) - 1;
            (self.heard_ask[at], self.heard_end[at], self.told[at]) = (0, 0, 0);
        }
        self.not_to_relay = self.not_to_relay.or(over);
        for forgotten in [
            &mut self.ends,
            &mut self.noticed,
            &mut self.settled,
            &mut self.knows,
            &mut self.ended,
        ] {
            *forgotten = forgotten.minus(over);
        }
    }

    fn child_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if self.may_revive(consts) {
            out.push(Action::Revive);
        }
        if !self.is_live() {
            return;
        }
        out.push(Action::ExitChild);
        if self.ask != NO_ASK {
            out.push(Action::OwnTab);
        } else if self.withdrawing == NO_ASK && self.raised < consts.max_asks {
            out.push(Action::Raise);
        }
        if self.withdrawing != NO_ASK {
            out.push(Action::CloseCut);
        } else if self.halts < consts.max_halts {
            for who in [Halter::Spawner, Halter::Ancestor] {
                out.extend(
                    [
                        Halting::Kill,
                        Halting::Interrupt,
                        Halting::InterruptReadAsAnswer,
                    ]
                    .map(|how| Action::Halt { who, how }),
                );
            }
        }
    }

    fn spawner_actions(&self, out: &mut Vec<Action>) {
        if self.question != NO_ASK {
            out.push(Action::UserAnswers);
        }
        match self.answering {
            Answering::Nothing => {}
            Answering::Sent { .. } => out.push(Action::AnswerLands),
            Answering::RelayBack => out.push(Action::AnswerSettles),
            Answering::Refused if self.claims.has(self.answered) => {}
            Answering::Refused => out.push(Action::AnswerFails),
        }
        if self.spawner_is_idle() {
            out.extend(self.pending.asked.iter().map(Action::DeliverAsk));
            out.extend(self.pending.settled.iter().map(Action::DeliverSettled));
            out.extend(self.pending.turn_end.iter().map(Action::DeliverEnd));
            out.extend(self.pending.reply.iter().map(Action::DeliverReply));
            for ask in ALL_ASKS.filter(|ask| self.may_relay(*ask)) {
                out.extend([Action::RelayToUser(ask), Action::SpawnerAnswers(ask)]);
            }
        }
    }
}

impl Model for ChildRelays {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, _| {
                let asks = Set::of(&[1, 2]);
                s.ask <= ASKS
                    && s.raised <= ASKS
                    && s.question <= ASKS
                    && s.withdrawing <= ASKS
                    && [s.relayed, s.settled, s.ends]
                        .into_iter()
                        .all(|set| set.within(asks))
                    && s.relayed.len() <= 1
                    && s.closing.iter().all(|ask| asks.has(*ask))
            },
        },
        Rule {
            name: "RelayClosesWithAsk",
            means: "Once everything settles, a question the spawner relayed to the user is open only while the child still asks.",
            holds: |s, _| !s.is_quiet() || s.question == NO_ASK || s.is_asking(),
        },
        Rule {
            name: "NoEarlyWithdraw",
            means: "A relay question is never withdrawn as answered or gone while its ask is still open.",
            holds: |s, _| s.withdrawn_early.is_empty(),
        },
        Rule {
            name: "AskNoticeOnce",
            means: "The spawner reads each ask's notice at most once.",
            holds: |s, _| s.heard_ask.iter().all(|heard| *heard <= 1),
        },
        Rule {
            name: "NoticeOnce",
            means: "The spawner learns at most once that a relayed ask ended without its answer.",
            holds: |s, _| s.told.iter().all(|told| *told <= 1),
        },
        Rule {
            name: "EndNoticeOnce",
            means: "An ask that a close left open costs the spawner one notice: the turn end and the settle never both tell it.",
            holds: |s, _| {
                s.told
                    .iter()
                    .zip(&s.heard_end)
                    .all(|(told, heard)| told + heard <= 1)
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            process: Process::Live,
            ask: NO_ASK,
            raised: 0,
            events: Seq::default(),
            closing: Seq::default(),
            ends: Set::EMPTY,
            heard_end: [0; ASKS as usize],
            noticed: Set::EMPTY,
            pending: Notices::default(),
            sent: Set::EMPTY,
            claims: Set::EMPTY,
            relayed: Set::EMPTY,
            settled: Set::EMPTY,
            question: NO_ASK,
            question_unread: false,
            watched: false,
            answered: NO_ASK,
            answering: Answering::Nothing,
            knows: Set::EMPTY,
            ended: Set::EMPTY,
            heard_ask: [0; ASKS as usize],
            told: [0; ASKS as usize],
            withdrawn_early: Set::EMPTY,
            not_to_relay: Set::EMPTY,
            withdrawing: NO_ASK,
            reads_as_answer: false,
            halts: 0,
            tab_closes: 0,
            lags: 0,
            restarts: 0,
            revivals: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        self.child_actions(consts, out);
        self.spawner_actions(out);
        if !self.events.is_empty() {
            out.push(Action::WorkerStep);
            if self.lags < consts.max_lags {
                out.extend((1..=self.events.len()).map(|lost| Action::Lag { lost }));
            }
        }
        out.extend(self.sent.iter().map(Action::PostSend));
        out.extend(self.claims.iter().map(Action::Tell));
        if self.question_unread {
            out.push(Action::CheckRelayQuestion);
        }
        if self.tab_closes < consts.max_tab_closes {
            out.push(Action::TabClose);
        }
        if self.restarts < consts.max_restarts {
            out.push(Action::Restart);
        }
        if self.is_quiet() {
            out.push(Action::Done);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts.design, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, _: &Consts) -> Self {
        let mut live = *self;
        live.forget_asks_that_are_over();
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Raise => "the child asks",
            Action::OwnTab => "the person answers in the child's tab",
            Action::ExitChild => "the child exits",
            Action::Revive => "the child's process is started again",
            Action::Halt { who, how } => {
                let who = match who {
                    Halter::Spawner => "the spawner",
                    Halter::Ancestor => "the Lead",
                };
                let how = match how {
                    Halting::Kill => "kills the child",
                    Halting::Interrupt => "interrupts the child",
                    Halting::InterruptReadAsAnswer => {
                        "interrupts the child, and the log reads its withdrawn ask as answered"
                    }
                };
                return format!("{who} {how}");
            }
            Action::CloseCut => "the interrupted turn closes",
            Action::WorkerStep => "the notice worker reads an event",
            Action::Lag { .. } => "the notice worker falls behind and resyncs",
            Action::DeliverAsk(_) => "the ask's notice reaches the spawner",
            Action::PostSend(_) => "the delivery re-checks the ask and takes its ended relay",
            Action::Tell(_) => "the delivery tells the spawner the relayed ask ended",
            Action::DeliverSettled(_) => "an 'it was answered' notice reaches the spawner",
            Action::DeliverEnd(_) => {
                "the turn end of the close that left the ask open reaches the spawner"
            }
            Action::DeliverReply(_) => "a plain 'finished its turn' notice reaches the spawner",
            Action::RelayToUser(_) => "the spawner asks the user for the child",
            Action::CheckRelayQuestion => "the worker checks the spawner's new question",
            Action::UserAnswers => "the user answers the spawner",
            Action::SpawnerAnswers(_) => "the spawner answers the ask itself",
            Action::AnswerLands => "the spawner's answer reaches the child, or comes back refused",
            Action::AnswerSettles => {
                "the refused answer re-checks the ask and takes its ended relay"
            }
            Action::AnswerFails => "the spawner reads that the ask was already over",
            Action::TabClose => "the person closes the child's tab",
            Action::Restart => "the server restarts",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let child = match (self.is_live(), self.ask) {
            (false, _) => "child gone".into(),
            (true, NO_ASK) => "child not asking".into(),
            (true, ask) => format!("child asking (#{ask})"),
        };
        let question = match self.question {
            NO_ASK => "",
            asked if self.is_live() && asked == self.ask => ", user asked",
            _ => ", user asked about an ended ask",
        };
        format!("{child}{question}")
    }
}

const CODE: Consts = Consts {
    design: Design::Current,
    max_asks: ASKS,
    max_halts: 1,
    max_tab_closes: 1,
    max_lags: 1,
    max_restarts: 1,
    max_revivals: 0,
};

fn config(name: &'static str, consts: Consts) -> Box<dyn Check> {
    Box::new(Config::<ChildRelays> {
        name,
        consts,
        rules: &[
            "TypeOK",
            "RelayClosesWithAsk",
            "NoEarlyWithdraw",
            "AskNoticeOnce",
            "NoticeOnce",
            "EndNoticeOnce",
        ],
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let broken = |name, design| config(name, Consts { design, ..CODE });
    vec![
        config("ChildRelays", CODE),
        config(
            "ChildRelays-one-ask",
            Consts {
                max_asks: 1,
                max_halts: 0,
                ..CODE
            },
        ),
        config(
            "ChildRelays-revived",
            Consts {
                max_lags: 0,
                max_revivals: 1,
                ..CODE
            },
        ),
        broken("ChildRelays-end", Design::TurnEndToldBesideSettle),
        broken(
            "ChildRelays-old",
            Design::AnyHaltForgetsAndLateRelaysGoUnchecked,
        ),
        broken(
            "ChildRelays-refused",
            Design::RefusedAnswerLeavesEndUnmarked,
        ),
        broken("ChildRelays-settle", Design::SettleMarkedOnlyByItsNotice),
        broken("ChildRelays-withdrawn", Design::WithdrawalReadsAsAnswer),
    ]
}
