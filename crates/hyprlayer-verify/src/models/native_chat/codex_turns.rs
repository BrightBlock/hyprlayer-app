use std::fmt;

use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const MESSAGES: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Msg {
    #[default]
    Typed,
    TypedNext,
    FromAgent,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Msgs(u8);

#[derive(Debug)]
pub struct Consts {
    composer: Msgs,
    agent: Msgs,
    commands: Msgs,
    asks: Set,
    max_procs: u8,
    max_exits: u8,
    max_interrupts: u8,
    max_nows: u8,
    max_other_tools: u8,
    max_restarts: u8,
    max_refused_starts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Request {
    Start(Msgs),
    Steer { message: Msg, turn: u8 },
    Interrupt { turn: u8, sent_now: Msgs },
    Answer(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Line {
    #[default]
    Eof,
    StartOk {
        names_turn: Option<u8>,
    },
    StartRefused,
    SteerRefused(Msg),
    TurnStarted(u8),
    UserMessage(Msgs),
    TurnCompleted,
    Ask(u8),
    ToolResult {
        asked: Option<u8>,
    },
    RequestResolved(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    Exited,
    Relaunched,
    Echo(Msg),
    Declined(Msg),
    Ask(u8),
    Resolved(u8),
    ToolResult {
        asked: Option<u8>,
    },
    TurnDone,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Chip {
    #[default]
    None,
    Delivered,
    Unechoed,
    Queued,
    Returned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Codex {
    alive: bool,
    busy: bool,
    turn: u8,
    pipe: Seq<Request, 6>,
    steers: Seq<Msg, MESSAGES>,
    open_asks: Set,
    asked: Set,
    starting: Msgs,
    other_tools: u8,
    refuses_steers: bool,
    refused_starts: u8,
    out: Seq<Line, 14>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Driver {
    active_turn: u8,
    requested_turn: u8,
    steering: Msgs,
    pending_approvals: Set,
    stdin_open: bool,
    bus: Seq<Event, 14>,
    pending_turn_starts: u8,
    unnamed_turn_started: bool,
    deferred_interrupt: bool,
    unsent: Seq<Msg, MESSAGES>,
    restarts: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Desktop {
    live: bool,
    streaming: bool,
    cards: Seq<u8, 3>,
    clicked: Set,
    chips: [Chip; MESSAGES],
    sends: [u8; MESSAGES],
    stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CodexTurns {
    codex: Codex,
    driver: Driver,
    desktop: Desktop,
    live: bool,
    procs: u8,
    exits: u8,
    in_turn: bool,
    stored: Msgs,
    stored_asks: Set,
    held: Msgs,
    resent: Msgs,
    can_be_told: Msgs,
    accepted: Msgs,
    failed: Msgs,
    delivered: [u8; MESSAGES],
    interrupts: u8,
    dropped_stop: bool,
    dropped: Msgs,
    resend_due: Msgs,
    checking: Msgs,
    checked_proc: u8,
    app_restarts: u8,
    nows: u8,
    cut_own: bool,
    wants: Msgs,
    unasked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stdin {
    Holds,
    Closes,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    ClientSend(Msg, Stdin),
    ClientNow(Msg, Stdin),
    ClientNowWaiting(Stdin),
    ClientWithdraw(Msg),
    AgentCheck(Msg),
    AgentHold(Msg, Stdin),
    ClientAnswer(u8, Stdin),
    AgentAnswer(u8, Stdin),
    Interrupt { by_composer: bool, stdin: Stdin },
    DriverRelease(Stdin),
    CodexRead { settled_first: Set },
    CodexRefusesStart,
    CodexBegin,
    CodexAsk(u8),
    CodexOtherTool,
    CodexCommitSteer,
    CodexFinish,
    CodexExit,
    DriverRead(Stdin),
    Relay,
    RelayResend(Msg, Stdin),
    ClientReload,
    ClientRestart,
    ClientResume,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    Taken,
    Refused,
    SessionGone,
}

impl Msg {
    const ALL: [Self; MESSAGES] = [Self::Typed, Self::TypedNext, Self::FromAgent];

    fn at(self) -> usize {
        self as usize
    }
}

impl Msgs {
    const NONE: Self = Self(0);

    const fn only(message: Msg) -> Self {
        Self(1 << message as u8)
    }

    const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    fn minus(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    fn has(self, message: Msg) -> bool {
        !self.and(Self::only(message)).is_empty()
    }

    fn insert(&mut self, message: Msg) {
        *self = self.or(Self::only(message));
    }

    fn remove(&mut self, message: Msg) {
        *self = self.minus(Self::only(message));
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn within(self, other: Self) -> bool {
        self.minus(other).is_empty()
    }

    fn iter(self) -> impl Iterator<Item = Msg> {
        Msg::ALL
            .into_iter()
            .filter(move |message| self.has(*message))
    }
}

impl FromIterator<Msg> for Msgs {
    fn from_iter<I: IntoIterator<Item = Msg>>(messages: I) -> Self {
        messages
            .into_iter()
            .fold(Self::NONE, |all, message| all.or(Self::only(message)))
    }
}

impl fmt::Debug for Msgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Default for Request {
    fn default() -> Self {
        Self::Start(Msgs::NONE)
    }
}

impl Line {
    fn is_notification(self) -> bool {
        matches!(
            self,
            Self::TurnStarted(_)
                | Self::UserMessage(_)
                | Self::TurnCompleted
                | Self::ToolResult { .. }
                | Self::RequestResolved(_)
        )
    }

    fn answers_a_start(self) -> bool {
        matches!(self, Self::StartOk { .. } | Self::StartRefused)
    }
}

impl Codex {
    fn fresh() -> Self {
        Self {
            alive: true,
            busy: false,
            turn: 0,
            pipe: Seq::default(),
            steers: Seq::default(),
            open_asks: Set::EMPTY,
            asked: Set::EMPTY,
            starting: Msgs::NONE,
            other_tools: 0,
            refuses_steers: false,
            refused_starts: 0,
            out: Seq::default(),
        }
    }

    fn owes_turn(&self) -> bool {
        let starts = |request: &Request| matches!(request, Request::Start(_));
        self.alive && (self.busy || !self.starting.is_empty() || self.pipe.iter().any(starts))
    }

    fn cut_by(&self, request: Request) -> bool {
        matches!(request, Request::Interrupt { turn, .. } if self.busy && turn == self.turn)
    }
}

impl Driver {
    fn fresh() -> Self {
        Self {
            active_turn: 0,
            requested_turn: 0,
            steering: Msgs::NONE,
            pending_approvals: Set::EMPTY,
            stdin_open: true,
            bus: Seq::default(),
            pending_turn_starts: 0,
            unnamed_turn_started: false,
            deferred_interrupt: false,
            unsent: Seq::default(),
            restarts: false,
        }
    }

    fn knows_a_turn(&self) -> bool {
        self.active_turn != 0 || self.requested_turn != 0
    }

    fn in_turn(&self) -> bool {
        self.knows_a_turn() || self.pending_turn_starts > 0 || self.unnamed_turn_started
    }

    fn unsent(&self) -> Msgs {
        self.unsent.iter().copied().collect()
    }

    fn hold(&mut self, message: Msg) {
        self.steering.insert(message);
        self.unsent.push(message);
    }

    fn decline_steers(&mut self) {
        self.bus.extend(self.steering.iter().map(Event::Declined));
        self.steering = Msgs::NONE;
    }

    fn settle(&mut self, ask: u8) {
        if self.pending_approvals.has(ask) {
            self.pending_approvals.remove(ask);
            self.bus.push(Event::Resolved(ask));
        }
    }
}

impl CodexTurns {
    fn stdins(&self) -> &'static [Stdin] {
        if self.codex.alive {
            &[Stdin::Holds]
        } else {
            &[Stdin::Holds, Stdin::Closes]
        }
    }

    fn write(&mut self, request: Request, stdin: Stdin) {
        if self.codex.alive {
            self.codex.pipe.push(request);
        } else {
            self.driver.stdin_open = stdin == Stdin::Holds;
        }
    }

    fn send_to_driver(&mut self, consts: &Consts, message: Msg, stdin: Stdin) -> Sent {
        if !self.live {
            return Sent::SessionGone;
        }
        if self.driver.in_turn() {
            if consts.commands.has(message) {
                self.driver.bus.push(Event::Declined(message));
            } else if self.driver.stdin_open {
                self.driver.hold(message);
            } else {
                return Sent::Refused;
            }
            return Sent::Taken;
        }
        self.driver.bus.push(Event::Echo(message));
        self.driver.pending_turn_starts += 1;
        if !self.driver.stdin_open {
            return Sent::Refused;
        }
        self.write(Request::Start(Msgs::only(message)), stdin);
        Sent::Taken
    }

    fn note_outcome(&mut self, message: Msg, sent: Sent, kept: bool) {
        match sent {
            Sent::Taken => self.accepted.insert(message),
            Sent::SessionGone if kept => {}
            Sent::Refused | Sent::SessionGone => self.failed.insert(message),
        }
    }

    fn driver_releases(&mut self, stdin: Stdin) -> Option<()> {
        let turn = self.driver.active_turn;
        if turn == 0 || self.driver.restarts || !self.live || !self.driver.stdin_open {
            return None;
        }
        let message = self.driver.unsent.pop()?;
        self.write(Request::Steer { message, turn }, stdin);
        Some(())
    }

    fn client_sends(&mut self, consts: &Consts, message: Msg, stdin: Stdin) -> Option<()> {
        let at = message.at();
        let (chip, sends) = (self.desktop.chips[at], self.desktop.sends[at]);
        let may_send = match chip {
            Chip::None => sends == 0,
            Chip::Queued => sends < 2 && !self.desktop.streaming,
            _ => false,
        };
        if !self.desktop.live || !self.desktop.cards.is_empty() || !may_send {
            return None;
        }
        let steers = self.desktop.streaming && chip == Chip::None;
        let sent = self.send_to_driver(consts, message, stdin);
        self.desktop.chips[at] = match sent {
            Sent::Taken if steers => Chip::Delivered,
            Sent::Taken => Chip::Unechoed,
            Sent::SessionGone => Chip::Queued,
            Sent::Refused => Chip::None,
        };
        self.note_outcome(message, sent, true);
        self.desktop.streaming |= !steers && sent == Sent::Taken;
        self.desktop.sends[at] += 1;
        self.desktop.stopped = false;
        Some(())
    }

    fn cut_for(&mut self, sent_now: Msgs, stdin: Stdin) {
        match self.driver.active_turn {
            0 => self.driver.deferred_interrupt = true,
            turn => self.write(Request::Interrupt { turn, sent_now }, stdin),
        }
    }

    fn client_sends_now(&mut self, consts: &Consts, message: Msg, stdin: Stdin) -> Option<()> {
        let at = message.at();
        let unsent = self.desktop.sends[at] == 0 && self.desktop.chips[at] == Chip::None;
        let busy = self.desktop.streaming || !self.desktop.cards.is_empty();
        if !self.desktop.live || !unsent || !busy || self.nows >= consts.max_nows {
            return None;
        }
        if self.live && self.driver.in_turn() && self.driver.stdin_open {
            self.cut_for(Msgs::only(message), stdin);
            if consts.commands.has(message) {
                self.wants = self.driver.steering;
                self.driver.bus.push(Event::Declined(message));
            } else {
                self.wants.insert(message);
                self.driver.hold(message);
            }
            self.driver.restarts = !self.wants.is_empty();
            self.accepted.insert(message);
            self.desktop.chips[at] = Chip::Delivered;
        } else {
            let sent = self.send_to_driver(consts, message, stdin);
            self.note_outcome(message, sent, true);
            self.desktop.chips[at] = match sent {
                Sent::Taken => Chip::Delivered,
                Sent::SessionGone => Chip::Queued,
                Sent::Refused => Chip::None,
            };
        }
        self.nows += 1;
        self.desktop.sends[at] += 1;
        self.desktop.stopped = false;
        Some(())
    }

    fn client_asks_for_waiting_now(&mut self, consts: &Consts, stdin: Stdin) -> Option<()> {
        let waiting = self.driver.unsent().and(consts.composer);
        let reachable = self.desktop.live && self.live && self.driver.stdin_open;
        if waiting.is_empty()
            || !reachable
            || !self.driver.in_turn()
            || self.nows >= consts.max_nows
        {
            return None;
        }
        self.nows += 1;
        self.cut_for(waiting, stdin);
        self.driver.restarts = true;
        self.wants = self.driver.steering;
        Some(())
    }

    fn client_withdraws(&mut self, message: Msg) -> Option<()> {
        let chip = self.desktop.chips[message.at()];
        let held = self.driver.unsent.has(&message);
        if !held || !self.desktop.live || !self.live || chip != Chip::Delivered {
            return None;
        }
        self.driver.steering.remove(message);
        self.driver.unsent.retain(|unsent| *unsent != message);
        self.wants.remove(message);
        self.driver.restarts &= !self.wants.is_empty();
        self.desktop.chips[message.at()] = Chip::Returned;
        Some(())
    }

    fn agent_checks(&mut self, message: Msg) -> Option<()> {
        let known = self.accepted.or(self.failed).or(self.checking);
        if known.has(message) {
            return None;
        }
        if self.live {
            self.checking.insert(message);
            self.checked_proc = self.procs;
        } else {
            self.failed.insert(message);
        }
        Some(())
    }

    fn report_or_hold(&mut self, message: Msg) {
        if self.can_be_told.has(message) {
            self.failed.insert(message);
        } else {
            self.held.insert(message);
        }
    }

    fn agent_holds(&mut self, consts: &Consts, message: Msg, stdin: Stdin) -> Option<()> {
        if !self.checking.has(message) {
            return None;
        }
        let same_harness = self.procs == self.checked_proc;
        self.checking.remove(message);
        self.checked_proc = 0;
        if self.live && same_harness {
            let sent = self.send_to_driver(consts, message, stdin);
            self.note_outcome(message, sent, false);
            if sent == Sent::Taken {
                self.held.insert(message);
            }
            return Some(());
        }
        self.accepted.insert(message);
        match self.send_to_driver(consts, message, stdin) {
            Sent::Taken => self.held.insert(message),
            Sent::Refused | Sent::SessionGone => self.report_or_hold(message),
        }
        Some(())
    }

    fn answer(&mut self, ask: u8, stdin: Stdin) {
        if self.driver.pending_approvals.has(ask) {
            self.driver.settle(ask);
            self.write(Request::Answer(ask), stdin);
        }
    }

    fn client_answers(&mut self, ask: u8, stdin: Stdin) -> Option<()> {
        let clickable = self.desktop.cards.has(&ask) && !self.desktop.clicked.has(ask);
        if !clickable || !self.live || !self.driver.stdin_open {
            return None;
        }
        self.desktop.clicked.insert(ask);
        self.answer(ask, stdin);
        Some(())
    }

    fn agent_answers(&mut self, ask: u8, stdin: Stdin) -> Option<()> {
        let pending = self.driver.pending_approvals.has(ask);
        (pending && self.live && self.driver.stdin_open).then(|| self.answer(ask, stdin))
    }

    fn interrupt(&mut self, consts: &Consts, by_composer: bool, stdin: Stdin) -> Option<()> {
        if self.interrupts >= consts.max_interrupts || !self.live || !self.driver.stdin_open {
            return None;
        }
        self.interrupts += 1;
        self.wants = Msgs::NONE;
        self.driver.restarts = false;
        if self.driver.in_turn() {
            self.cut_for(Msgs::NONE, stdin);
        } else {
            self.dropped_stop |= self.codex.owes_turn();
        }
        for ask in self.driver.pending_approvals.iter() {
            self.answer(ask, stdin);
        }
        self.desktop.stopped |= by_composer;
        Some(())
    }

    fn deliver(&mut self, messages: Msgs) {
        for message in messages.iter() {
            self.delivered[message.at()] += 1;
        }
    }

    fn codex_reads(&mut self, consts: &Consts, settled_first: Set) -> Option<()> {
        if !self.codex.alive {
            return None;
        }
        let request = self.codex.pipe.pop()?;
        let cut = self.codex.cut_by(request);
        let codex = &mut self.codex;
        match request {
            Request::Start(messages) if !codex.busy && codex.starting.is_empty() => {
                let is_command = messages.within(consts.commands);
                codex.refuses_steers = is_command;
                codex.turn += 1;
                codex.starting = messages;
                codex.out.push(Line::StartOk {
                    names_turn: (!is_command).then_some(codex.turn),
                });
                self.deliver(messages);
            }
            Request::Start(_) => codex.out.push(Line::StartRefused),
            Request::Steer { message, turn }
                if codex.busy && turn == codex.turn && !codex.refuses_steers =>
            {
                codex.steers.push(message);
            }
            Request::Steer { message, .. } => codex.out.push(Line::SteerRefused(message)),
            Request::Interrupt { sent_now, .. } if cut => {
                codex.busy = false;
                codex.steers.clear();
                codex.out.extend(
                    settled_first
                        .iter()
                        .map(|ask| Line::ToolResult { asked: Some(ask) }),
                );
                codex.out.push(Line::TurnCompleted);
                codex
                    .out
                    .extend(codex.open_asks.iter().map(Line::RequestResolved));
                codex.open_asks = Set::EMPTY;
                self.cut_own |= sent_now
                    .iter()
                    .any(|message| self.delivered[message.at()] > 0);
            }
            Request::Interrupt { turn, .. } => {
                self.dropped_stop |= !codex.starting.is_empty() && turn == codex.turn;
            }
            Request::Answer(ask) if codex.open_asks.has(ask) => {
                codex.open_asks.remove(ask);
                codex.out.push(Line::ToolResult { asked: Some(ask) });
            }
            Request::Answer(_) => {}
        }
        Some(())
    }

    fn codex_refuses_a_start(&mut self, consts: &Consts) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || codex.refused_starts >= consts.max_refused_starts {
            return None;
        }
        match codex.pipe.pop()? {
            Request::Start(_) => codex.out.push(Line::StartRefused),
            _ => return None,
        }
        codex.refused_starts += 1;
        Some(())
    }

    fn codex_begins(&mut self) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || codex.starting.is_empty() {
            return None;
        }
        codex.busy = true;
        codex.out.push(Line::TurnStarted(codex.turn));
        codex.out.push(Line::UserMessage(codex.starting));
        codex.starting = Msgs::NONE;
        Some(())
    }

    fn codex_asks(&mut self, ask: u8) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || !codex.busy || codex.asked.has(ask) {
            return None;
        }
        codex.asked.insert(ask);
        codex.open_asks.insert(ask);
        codex.out.push(Line::Ask(ask));
        Some(())
    }

    fn codex_runs_another_tool(&mut self, consts: &Consts) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || !codex.busy || codex.other_tools >= consts.max_other_tools {
            return None;
        }
        codex.other_tools += 1;
        codex.out.push(Line::ToolResult { asked: None });
        Some(())
    }

    fn codex_commits_a_steer(&mut self) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || !codex.busy || !codex.open_asks.is_empty() {
            return None;
        }
        let message = Msgs::only(codex.steers.pop()?);
        codex.out.push(Line::UserMessage(message));
        self.deliver(message);
        Some(())
    }

    fn codex_finishes(&mut self) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || !codex.busy || !codex.open_asks.is_empty() {
            return None;
        }
        codex.busy = false;
        codex.steers.clear();
        codex.out.push(Line::TurnCompleted);
        Some(())
    }

    fn codex_exits(&mut self, consts: &Consts) -> Option<()> {
        let codex = &mut self.codex;
        if !codex.alive || self.exits >= consts.max_exits {
            return None;
        }
        self.exits += 1;
        codex.alive = false;
        codex.busy = false;
        codex.open_asks = Set::EMPTY;
        codex.pipe.clear();
        codex.steers.clear();
        codex.starting = Msgs::NONE;
        codex.out.push(Line::Eof);
        Some(())
    }

    fn start_refused(&mut self) {
        let driver = &mut self.driver;
        let no_other_is_coming = driver.pending_turn_starts == 1
            && !driver.knows_a_turn()
            && !driver.unnamed_turn_started;
        driver.pending_turn_starts -= 1;
        if no_other_is_coming {
            driver.decline_steers();
        }
        driver.bus.push(Event::TurnDone);
    }

    fn turn_completed(&mut self, stdin: Stdin) {
        let driver = &mut self.driver;
        let uncommitted = driver.steering;
        driver.active_turn = 0;
        driver.requested_turn = 0;
        driver.unnamed_turn_started = false;
        if !driver.restarts || uncommitted.is_empty() || !driver.stdin_open {
            driver.decline_steers();
            driver.bus.push(Event::TurnDone);
            return;
        }
        driver.bus.push(Event::TurnDone);
        driver.bus.extend(uncommitted.iter().map(Event::Echo));
        driver.steering = Msgs::NONE;
        driver.pending_turn_starts += 1;
        driver.deferred_interrupt = false;
        self.unasked |= self.wants.is_empty();
        self.write(Request::Start(uncommitted), stdin);
    }

    fn translate(&mut self, line: Line, stdin: Stdin) {
        let driver = &mut self.driver;
        match line {
            Line::StartOk { names_turn } => {
                driver.pending_turn_starts -= 1;
                match names_turn {
                    Some(turn) => driver.requested_turn = turn,
                    None => driver.unnamed_turn_started = true,
                }
            }
            Line::StartRefused => self.start_refused(),
            Line::SteerRefused(message) => {
                if driver.steering.has(message) {
                    driver.steering.remove(message);
                    driver.bus.push(Event::Declined(message));
                }
            }
            Line::TurnStarted(turn) => {
                driver.active_turn = turn;
                driver.unnamed_turn_started = false;
            }
            Line::UserMessage(messages) => {
                let committed = messages.and(driver.steering);
                driver.bus.extend(committed.iter().map(Event::Echo));
                driver.steering = driver.steering.minus(messages);
            }
            Line::TurnCompleted => self.turn_completed(stdin),
            Line::Ask(ask) => {
                driver.pending_approvals.insert(ask);
                driver.bus.push(Event::Ask(ask));
            }
            Line::RequestResolved(ask) => driver.settle(ask),
            Line::ToolResult { asked } => driver.bus.push(Event::ToolResult { asked }),
            Line::Eof => driver.bus.push(Event::Exited),
        }
    }

    fn driver_reads(&mut self, stdin: Stdin) -> Option<()> {
        let line = self.codex.out.pop()?;
        let before = self.driver;
        let codex_owes_turn = self.codex.owes_turn();
        self.translate(line, stdin);
        let steering = self.driver.steering;
        self.driver.unsent.retain(|message| steering.has(*message));
        self.wants = self.wants.and(steering);
        self.driver.restarts &= !self.wants.is_empty();
        if before.deferred_interrupt && line.is_notification() && self.driver.active_turn != 0 {
            self.driver.deferred_interrupt = false;
            if before.stdin_open {
                let sent_now = if before.restarts {
                    before.unsent()
                } else {
                    Msgs::NONE
                };
                self.cut_for(sent_now, stdin);
            }
        } else if line.answers_a_start() && !self.driver.in_turn() {
            self.driver.deferred_interrupt = false;
        }
        let gave_up_the_stop = before.deferred_interrupt && !self.driver.deferred_interrupt;
        self.dropped_stop |= gave_up_the_stop && self.driver.active_turn == 0 && codex_owes_turn;
        Some(())
    }

    fn hand_back(&mut self, consts: &Consts, messages: Msgs) {
        let back = if self.desktop.stopped {
            Chip::Returned
        } else {
            Chip::Queued
        };
        for message in messages.and(consts.composer).iter() {
            let chip = &mut self.desktop.chips[message.at()];
            if matches!(chip, Chip::Delivered | Chip::Unechoed) {
                *chip = back;
            }
        }
    }

    fn relay(&mut self, consts: &Consts) -> Option<()> {
        if !self.resend_due.is_empty() {
            return None;
        }
        let event = self.driver.bus.pop()?;
        match event {
            Event::Echo(message) => {
                self.in_turn = true;
                self.stored.insert(message);
                self.held.remove(message);
                self.desktop.streaming = true;
                self.desktop.chips[message.at()] = Chip::None;
            }
            Event::Ask(ask) => {
                self.stored_asks.insert(ask);
                self.desktop.streaming = true;
                self.desktop.cards.push(ask);
            }
            Event::Resolved(ask) => self.desktop.cards.retain(|card| *card != ask),
            Event::ToolResult { asked: Some(ask) } => {
                self.desktop.streaming |= self.desktop.cards.has(&ask);
                self.desktop.cards.retain(|card| *card != ask);
            }
            Event::ToolResult { asked: None } | Event::Relaunched => {}
            Event::Declined(message) => {
                self.hand_back(consts, Msgs::only(message));
                self.dropped.insert(message);
            }
            Event::TurnDone => {
                self.in_turn = false;
                self.desktop.streaming = false;
                self.resend_due = self.dropped.and(self.held);
                self.dropped = Msgs::NONE;
            }
            Event::Exited => {
                self.in_turn = false;
                self.live = false;
                self.driver.bus.clear();
                self.desktop.live = false;
                self.desktop.streaming = false;
                self.desktop.cards.clear();
                self.hand_back(consts, consts.composer);
                self.failed = self.failed.or(self.held.and(self.can_be_told));
                self.held = self.held.minus(self.can_be_told);
                self.dropped = Msgs::NONE;
            }
        }
        Some(())
    }

    fn relay_resends(&mut self, consts: &Consts, message: Msg, stdin: Stdin) -> Option<()> {
        if !self.resend_due.has(message) {
            return None;
        }
        self.resend_due.remove(message);
        let sent = self.send_to_driver(consts, message, stdin);
        if sent != Sent::Taken && self.can_be_told.has(message) {
            self.held.remove(message);
            self.failed.insert(message);
        }
        Some(())
    }

    fn unanswered_cards(&self) -> Seq<u8, 3> {
        let stored = self.driver.pending_approvals.and(self.stored_asks);
        stored.iter().collect()
    }

    fn client_reloads(&mut self) -> Option<()> {
        if !self.desktop.live || !self.live {
            return None;
        }
        self.desktop.cards = self.unanswered_cards();
        self.desktop.streaming = self.in_turn && self.desktop.cards.is_empty();
        Some(())
    }

    fn client_restarts(&mut self, consts: &Consts) -> Option<()> {
        if self.app_restarts >= consts.max_restarts {
            return None;
        }
        self.app_restarts += 1;
        self.desktop.live = self.live;
        self.desktop.streaming = self.live && self.in_turn;
        self.desktop.cards = if self.live {
            self.unanswered_cards()
        } else {
            Seq::default()
        };
        Some(())
    }

    fn client_resumes(&mut self, consts: &Consts) -> Option<()> {
        if self.desktop.live || self.live || self.procs >= consts.max_procs {
            return None;
        }
        let again = self.held.minus(self.resent);
        let lost = self.held.and(self.resent);
        self.codex = Codex {
            turn: self.codex.turn,
            asked: self.codex.asked,
            other_tools: self.codex.other_tools,
            refuses_steers: self.codex.refuses_steers,
            refused_starts: self.codex.refused_starts,
            ..Codex::fresh()
        };
        self.driver = Driver::fresh();
        self.driver.bus.push(Event::Relaunched);
        for message in again.iter() {
            self.driver.bus.push(Event::Echo(message));
            self.driver.pending_turn_starts += 1;
            self.codex.pipe.push(Request::Start(Msgs::only(message)));
        }
        self.live = true;
        self.procs += 1;
        self.desktop.live = true;
        self.held = again;
        self.resent = self.resent.or(again);
        self.failed = self.failed.or(lost.and(self.can_be_told));
        Some(())
    }

    fn is_quiet(&self) -> bool {
        let codex = &self.codex;
        let codex_rests = !codex.busy
            && codex.pipe.is_empty()
            && codex.steers.is_empty()
            && codex.starting.is_empty();
        codex.out.is_empty()
            && self.driver.bus.is_empty()
            && self.resend_due.is_empty()
            && self.checking.is_empty()
            && (!codex.alive || codex_rests)
    }

    fn is_on_its_way(&self, message: Msg) -> bool {
        let carries = |request: &Request| match request {
            Request::Start(messages) => messages.has(message),
            Request::Steer { message: steer, .. } => *steer == message,
            Request::Interrupt { .. } | Request::Answer(_) => false,
        };
        let codex = &self.codex;
        (codex.alive && (codex.pipe.iter().any(carries) || codex.steers.has(&message)))
            || self.driver.bus.has(&Event::Echo(message))
    }

    fn is_kept(&self, message: Msg) -> bool {
        !self.accepted.has(message)
            || self.delivered[message.at()] > 0
            || self.is_on_its_way(message)
            || self.desktop.chips[message.at()] != Chip::None
            || self.failed.has(message)
            || self.stored.has(message)
            || (self.held.has(message) && !(self.is_quiet() && self.live))
    }

    fn driver_rests(&self) -> bool {
        !self.driver.knows_a_turn() && self.driver.steering.is_empty()
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::ClientSend(message, stdin) => self.client_sends(consts, message, stdin),
            Action::ClientNow(message, stdin) => self.client_sends_now(consts, message, stdin),
            Action::ClientNowWaiting(stdin) => self.client_asks_for_waiting_now(consts, stdin),
            Action::ClientWithdraw(message) => self.client_withdraws(message),
            Action::AgentCheck(message) => self.agent_checks(message),
            Action::AgentHold(message, stdin) => self.agent_holds(consts, message, stdin),
            Action::ClientAnswer(ask, stdin) => self.client_answers(ask, stdin),
            Action::AgentAnswer(ask, stdin) => self.agent_answers(ask, stdin),
            Action::Interrupt { by_composer, stdin } => self.interrupt(consts, by_composer, stdin),
            Action::DriverRelease(stdin) => self.driver_releases(stdin),
            Action::CodexRead { settled_first } => self.codex_reads(consts, settled_first),
            Action::CodexRefusesStart => self.codex_refuses_a_start(consts),
            Action::CodexBegin => self.codex_begins(),
            Action::CodexAsk(ask) => self.codex_asks(ask),
            Action::CodexOtherTool => self.codex_runs_another_tool(consts),
            Action::CodexCommitSteer => self.codex_commits_a_steer(),
            Action::CodexFinish => self.codex_finishes(),
            Action::CodexExit => self.codex_exits(consts),
            Action::DriverRead(stdin) => self.driver_reads(stdin),
            Action::Relay => self.relay(consts),
            Action::RelayResend(message, stdin) => self.relay_resends(consts, message, stdin),
            Action::ClientReload => self.client_reloads(),
            Action::ClientRestart => self.client_restarts(consts),
            Action::ClientResume => self.client_resumes(consts),
            Action::Done => self.is_quiet().then_some(()),
        }
    }
}

impl Model for CodexTurns {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let all = c.composer.or(c.agent);
                let held = s.held.or(s.resent).or(s.can_be_told).or(s.checking);
                s.driver.unsent().within(s.driver.steering)
                    && s.driver.steering.or(s.codex.starting).within(all)
                    && s.stored.or(s.accepted).or(s.failed).within(all)
                    && held.within(c.agent)
                    && s.codex.open_asks.within(c.asks)
                    && s.driver.pending_approvals.within(c.asks)
            },
        },
        Rule {
            name: "NoLostUserMessage",
            means: "A message you sent is with codex, on its way there, in the log, or shown as unsent.",
            holds: |s, c| c.composer.iter().all(|message| s.is_kept(message)),
        },
        Rule {
            name: "NoLostAgentMessage",
            means: "An agent's message is with codex, on its way there, in the log, held for it, or reported to its sender.",
            holds: |s, c| c.agent.iter().all(|message| s.is_kept(message)),
        },
        Rule {
            name: "SenderTold",
            means: "Once an exited session is quiet, no message whose sender can be told is still held untold.",
            holds: |s, _| !s.is_quiet() || s.live || s.held.and(s.can_be_told).is_empty(),
        },
        Rule {
            name: "NoDoubleSend",
            means: "Codex takes each message in at most once.",
            holds: |s, _| s.delivered.iter().all(|times| *times <= 1),
        },
        Rule {
            name: "TurnProgress",
            means: "Once nothing is in flight, no turn is left open: not in the log, on the desktop, or in the driver.",
            holds: |s, _| {
                !s.is_quiet()
                    || (!s.in_turn && !s.desktop.streaming && (!s.codex.alive || s.driver_rests()))
            },
        },
        Rule {
            name: "AskResolution",
            means: "Once nothing is in flight, the desktop shows only asks codex still waits on.",
            holds: |s, _| {
                let waits = |ask: &u8| s.codex.open_asks.has(*ask);
                !s.is_quiet() || s.desktop.cards.iter().all(waits)
            },
        },
        Rule {
            name: "AskVisible",
            means: "While codex waits on an approval and nothing is in flight, the desktop shows it.",
            holds: |s, _| {
                let in_flight =
                    !s.codex.out.is_empty() || !s.driver.bus.is_empty() || !s.codex.pipe.is_empty();
                in_flight
                    || s.codex
                        .open_asks
                        .iter()
                        .all(|ask| s.desktop.cards.has(&ask))
            },
        },
        Rule {
            name: "InterruptSafe",
            means: "After an interrupt, once nothing is in flight, the session is idle and asks nothing.",
            holds: |s, _| {
                !(s.is_quiet() && s.interrupts > 0 && s.codex.alive)
                    || (!s.in_turn
                        && !s.desktop.streaming
                        && s.driver_rests()
                        && s.desktop.cards.is_empty())
            },
        },
        Rule {
            name: "InterruptHonored",
            means: "An interrupt is never dropped while codex runs, or is about to run, a turn.",
            holds: |s, _| !s.dropped_stop,
        },
        Rule {
            name: "NowAnswered",
            means: "A send now never cuts the turn already answering its message: codex would not run it again.",
            holds: |s, _| !s.cut_own,
        },
        Rule {
            name: "RestartWanted",
            means: "A cut turn is followed by a new one only for a send now nobody took back.",
            holds: |s, _| !s.unasked,
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        let start = |can_be_told: Msgs| Self {
            codex: Codex::fresh(),
            driver: Driver::fresh(),
            desktop: Desktop {
                live: true,
                streaming: false,
                cards: Seq::default(),
                clicked: Set::EMPTY,
                chips: [Chip::None; MESSAGES],
                sends: [0; MESSAGES],
                stopped: false,
            },
            live: true,
            procs: 1,
            exits: 0,
            in_turn: false,
            stored: Msgs::NONE,
            stored_asks: Set::EMPTY,
            held: Msgs::NONE,
            resent: Msgs::NONE,
            can_be_told,
            accepted: Msgs::NONE,
            failed: Msgs::NONE,
            delivered: [0; MESSAGES],
            interrupts: 0,
            dropped_stop: false,
            dropped: Msgs::NONE,
            resend_due: Msgs::NONE,
            checking: Msgs::NONE,
            checked_proc: 0,
            app_restarts: 0,
            nows: 0,
            cut_own: false,
            wants: Msgs::NONE,
            unasked: false,
        };
        (0..=consts.agent.0)
            .map(Msgs)
            .filter(|told| told.within(consts.agent))
            .map(start)
            .collect()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        for &stdin in self.stdins() {
            for message in consts.composer.iter() {
                out.push(Action::ClientSend(message, stdin));
                out.push(Action::ClientNow(message, stdin));
            }
            for message in consts.agent.iter() {
                out.push(Action::AgentHold(message, stdin));
                out.push(Action::RelayResend(message, stdin));
            }
            for ask in consts.asks.iter() {
                out.push(Action::ClientAnswer(ask, stdin));
                out.push(Action::AgentAnswer(ask, stdin));
            }
            out.extend([false, true].map(|by_composer| Action::Interrupt { by_composer, stdin }));
            out.extend([
                Action::ClientNowWaiting(stdin),
                Action::DriverRelease(stdin),
                Action::DriverRead(stdin),
            ]);
        }
        out.extend(consts.composer.iter().map(Action::ClientWithdraw));
        out.extend(consts.agent.iter().map(Action::AgentCheck));
        out.extend(consts.asks.iter().map(Action::CodexAsk));
        if let Some(request) = self.codex.pipe.first() {
            let may_settle_first = if self.codex.cut_by(request) {
                self.codex.open_asks
            } else {
                Set::EMPTY
            };
            out.extend(
                may_settle_first
                    .subsets()
                    .map(|settled_first| Action::CodexRead { settled_first }),
            );
        }
        out.extend([
            Action::CodexRefusesStart,
            Action::CodexBegin,
            Action::CodexOtherTool,
            Action::CodexCommitSteer,
            Action::CodexFinish,
            Action::CodexExit,
            Action::Relay,
            Action::ClientReload,
            Action::ClientRestart,
            Action::ClientResume,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        (next != *self || matches!(action, Action::Done)).then_some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::ClientSend(..) => "you send a message",
            Action::ClientNow(..) => "you send a message now",
            Action::ClientNowWaiting(_) => "you ask for a waiting message now",
            Action::ClientWithdraw(_) => "you take a waiting message back",
            Action::AgentCheck(_) => "an agent's send finds the session live",
            Action::AgentHold(..) => "the send records the message and hands it to the driver",
            Action::ClientAnswer(..) => "you answer the ask",
            Action::AgentAnswer(..) => "the agent that spawned it answers the ask",
            Action::Interrupt {
                by_composer: true, ..
            } => "you press stop",
            Action::Interrupt {
                by_composer: false, ..
            } => "another agent or a goal stops the turn",
            Action::DriverRelease(_) => "the server steers a held message into the turn",
            Action::CodexRead { .. } => "codex reads a request",
            Action::CodexRefusesStart => "codex refuses to start the turn",
            Action::CodexBegin => "codex starts the turn",
            Action::CodexAsk(_) => "codex asks for approval",
            Action::CodexOtherTool => "another command finishes",
            Action::CodexCommitSteer => "codex takes in a steered message",
            Action::CodexFinish => "codex finishes the turn",
            Action::CodexExit => "codex exits",
            Action::DriverRead(_) => "the server reads codex's output",
            Action::Relay => "the server stores the event",
            Action::RelayResend(..) => "the server sends a dropped message again",
            Action::ClientReload => "the app reloads the transcript",
            Action::ClientRestart => "you reload the app window",
            Action::ClientResume => "you resume the session",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let codex = if !self.codex.alive {
            "codex exited"
        } else if !self.codex.open_asks.is_empty() {
            "codex asks"
        } else if self.codex.busy {
            "codex works"
        } else {
            "codex idle"
        };
        let app = if !self.desktop.live {
            "the app shows it ended"
        } else if !self.desktop.cards.is_empty() {
            "the app asks you"
        } else if self.desktop.streaming {
            "the app shows working"
        } else {
            "the app shows idle"
        };
        format!("{codex}, {app}")
    }
}

const TYPED: Msgs = Msgs::only(Msg::Typed);
const FROM_AGENT: Msgs = Msgs::only(Msg::FromAgent);

fn between(composer: Msgs, agent: Msgs, commands: Msgs) -> Consts {
    Consts {
        composer,
        agent,
        commands,
        asks: Set::of(&[1]),
        max_procs: 2,
        max_exits: 1,
        max_interrupts: 1,
        max_nows: 1,
        max_other_tools: 1,
        max_restarts: 1,
        max_refused_starts: 1,
    }
}

const EVERY_RULE: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
    "NowAnswered",
    "RestartWanted",
];

const WITH_NO_AGENT: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
    "NowAnswered",
    "RestartWanted",
];

const WITH_NO_ASK: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "InterruptSafe",
    "InterruptHonored",
    "NowAnswered",
    "RestartWanted",
];

const WITH_NOTHING_TO_SEND_NOW: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
];

pub fn checks() -> Vec<Box<dyn Check>> {
    let typed_next = Msgs::only(Msg::TypedNext);
    let two_typed = TYPED.or(typed_next);
    let none = Msgs::NONE;
    [
        ("CodexTurns", EVERY_RULE, between(TYPED, FROM_AGENT, none)),
        (
            "CodexTurns-compact",
            WITH_NOTHING_TO_SEND_NOW,
            between(TYPED, FROM_AGENT, TYPED),
        ),
        (
            "CodexTurns-agentcompact",
            EVERY_RULE,
            between(TYPED, FROM_AGENT, FROM_AGENT),
        ),
        (
            "CodexTurns-now",
            WITH_NO_AGENT,
            between(two_typed, none, none),
        ),
        (
            "CodexTurns-nowcompact",
            WITH_NO_AGENT,
            between(two_typed, none, typed_next),
        ),
        (
            "CodexTurns-three",
            WITH_NO_ASK,
            Consts {
                asks: Set::EMPTY,
                max_other_tools: 0,
                ..between(two_typed, FROM_AGENT, typed_next)
            },
        ),
    ]
    .map(|(name, rules, consts)| -> Box<dyn Check> {
        Box::new(Config::<CodexTurns> {
            name,
            consts,
            rules,
        })
    })
    .into()
}
