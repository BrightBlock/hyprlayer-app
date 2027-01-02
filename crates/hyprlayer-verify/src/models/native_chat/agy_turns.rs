use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

const MESSAGES: usize = 5;
const PROMPTS: usize = 4;
const LINES: usize = 6;
const EVENTS: usize = 10;
const MAX_ASK_RESENDS: u8 = 2;

type Queue = Seq<Message, PROMPTS>;

#[derive(Debug)]
pub struct Consts {
    typed: &'static [Message],
    from_agents: &'static [Message],
    every_sender_known: bool,
    asks: bool,
    max_procs: u8,
    max_exits: u8,
    max_interrupts: u8,
    max_other_tools: u8,
    max_restarts: u8,
    max_prompt_errors: u8,
    publish_before_relaunch_settles: bool,
    pace_prompts: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Message {
    #[default]
    First,
    Second,
    OwnCommand,
    FromAgent,
    FromOtherAgent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Messages(u8);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Debt {
    #[default]
    None,
    ServerCut,
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Ended {
    #[default]
    Finished,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Exit {
    #[default]
    Crashed,
    EndedByPerson,
    ServerStopped,
    Restarted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Prompt {
    id: u8,
    message: Message,
    echoed: bool,
    resends: u8,
    stopped: bool,
    covered: bool,
    carries: Debt,
    unread: bool,
    acknowledged: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum ToAgy {
    #[default]
    Cancel,
    Prompt {
        id: u8,
        message: Message,
        noted: bool,
    },
    Answer {
        allow: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum FromAgy {
    #[default]
    Asks,
    PromptDone {
        id: u8,
        how: Ended,
    },
    PromptError {
        id: u8,
    },
    RefusedWhileAsking {
        id: u8,
    },
    AskedToolResult,
    OtherToolResult,
    Eof(Exit),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    Relaunched,
    Echo(Message),
    Declined(Message),
    Ask,
    AskResolved,
    AskedToolResult,
    OtherToolResult,
    TurnDone {
        how: Ended,
        still_active: u8,
    },
    Exited(Exit),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum LoggedTurn {
    #[default]
    None,
    OwnCommand,
    Sent,
    Read,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct StopLog {
    owed: Debt,
    turn: LoggedTurn,
    stopped: bool,
    marks: Messages,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendResult {
    Ok,
    Failed,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AgyTurns {
    alive: bool,
    busy: bool,
    current: u8,
    pipe: Seq<ToAgy, LINES>,
    ask_open: bool,
    asked: bool,
    other_tools: u8,
    prompt_errors: u8,
    out: Seq<FromAgy, LINES>,

    next_id: u8,
    active: Seq<Prompt, PROMPTS>,
    held_back: Queue,
    ask_pending: bool,
    driver_ended: bool,
    stdin_open: bool,
    bus: Seq<Event, EVENTS>,
    owed_echoes: Queue,
    debt: Debt,

    live: bool,
    procs: u8,
    exits: u8,
    in_turn: bool,
    stored: Messages,
    ask_stored: bool,
    stop_log: StopLog,
    last_exit: Option<Exit>,
    in_flight: Messages,

    view_live: bool,
    streaming: bool,
    ask_shown: bool,
    ask_clicked: bool,
    chips: [Chip; MESSAGES],
    sends: [u8; MESSAGES],

    held: Messages,
    resent: Messages,
    told_if_lost: Messages,

    accepted: Messages,
    failed: Messages,
    delivered: [u8; MESSAGES],
    interrupts: u8,
    dropped_stop: bool,

    left_open: Debt,
    would_leave_open: bool,
    notes: u8,
    ran_stopped: bool,
    flushed_into_end: bool,
    restart_gave_up: bool,

    dropped: Messages,
    resend_due: Messages,
    stop_pressed: bool,
    checking: Messages,
    checked_procs: [u8; MESSAGES],
    restarts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    Lands,
    BreaksPipe,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    ClientSend(Message, Write),
    ClientQueue(Message),
    ClientFlushMoving(Message),
    Land(Message, Write),
    AgentCheck(Message),
    AgentHold(Message, Write),
    ClientAnswer {
        allow: bool,
        write: Write,
    },
    AgentAnswer {
        allow: bool,
        write: Write,
    },
    Interrupt {
        from_this_desktop: bool,
        write: Write,
    },
    AgyRead {
        fails: bool,
    },
    AgyReadLatePrompt,
    AgyRefuseAfterAnswer,
    AgyRefuseCancelling,
    AgyAsk,
    AgyOtherTool,
    AgyFinish,
    AgyPromptErr,
    AgyExit(Exit),
    DriverRead {
        mid_reply: bool,
        write: Write,
    },
    DriverStepEnds,
    Relay,
    RelayResend(Message, Write),
    ClientReload,
    ClientRestart,
    ClientResume,
    OtherRelaunch,
    ClientAttach,
    Done,
}

type Lines = Seq<ToAgy, LINES>;

impl Message {
    const ALL: [Self; MESSAGES] = [
        Self::First,
        Self::Second,
        Self::OwnCommand,
        Self::FromAgent,
        Self::FromOtherAgent,
    ];

    fn at(self) -> usize {
        self as usize
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }

    fn swapped(self) -> Self {
        match self {
            Self::First => Self::Second,
            Self::Second => Self::First,
            other => other,
        }
    }

    fn is_typed(self) -> bool {
        !matches!(self, Self::FromAgent | Self::FromOtherAgent)
    }

    fn reaches_model(self) -> bool {
        self != Self::OwnCommand
    }
}

impl FromAgy {
    fn answers(self) -> Option<u8> {
        match self {
            Self::PromptDone { id, .. }
            | Self::PromptError { id }
            | Self::RefusedWhileAsking { id } => Some(id),
            Self::Asks | Self::AskedToolResult | Self::OtherToolResult | Self::Eof(_) => None,
        }
    }
}

impl Messages {
    const NONE: Self = Self(0);

    fn has(self, message: Message) -> bool {
        self.0 & message.bit() != 0
    }

    fn insert(&mut self, message: Message) {
        self.0 |= message.bit();
    }

    fn remove(&mut self, message: Message) {
        self.0 &= !message.bit();
    }

    fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    fn minus(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn subsets(self) -> impl Iterator<Item = Self> {
        (0..=self.0)
            .filter(move |bits| bits & !self.0 == 0)
            .map(Self)
    }

    fn iter(self) -> impl Iterator<Item = Message> {
        Message::ALL
            .into_iter()
            .filter(move |message| self.has(*message))
    }
}

impl FromIterator<Message> for Messages {
    fn from_iter<I: IntoIterator<Item = Message>>(items: I) -> Self {
        Self(
            items
                .into_iter()
                .fold(0, |bits, message| bits | message.bit()),
        )
    }
}

impl Debt {
    fn needs_note(self, message: Message) -> bool {
        match self {
            Self::None => false,
            Self::ServerCut => message.is_typed(),
            Self::Stopped => true,
        }
    }
}

impl Exit {
    fn is_logged_as_exit(self) -> bool {
        matches!(self, Self::Crashed | Self::EndedByPerson)
    }
}

impl StopLog {
    fn cut_off(self) -> Self {
        Self {
            owed: if self.stopped || !self.marks.is_empty() {
                Debt::Stopped
            } else {
                match self.turn {
                    LoggedTurn::None => self.owed,
                    LoggedTurn::Read => Debt::ServerCut,
                    LoggedTurn::OwnCommand | LoggedTurn::Sent => self.owed.max(Debt::ServerCut),
                }
            },
            ..Self::default()
        }
    }

    fn after(mut self, event: Event) -> Self {
        match event {
            Event::Echo(message) => {
                self.turn = match self.turn {
                    open @ (LoggedTurn::Sent | LoggedTurn::Read) => open,
                    _ if message.reaches_model() => LoggedTurn::Sent,
                    _ => LoggedTurn::OwnCommand,
                };
                self.stopped = self.marks.has(message);
                self.marks.remove(message);
            }
            Event::Ask | Event::OtherToolResult => {
                if self.turn == LoggedTurn::Sent {
                    self.turn = LoggedTurn::Read;
                }
            }
            Event::Declined(message) => {
                if self.marks.has(message) {
                    self.owed = Debt::Stopped;
                    self.marks.remove(message);
                }
            }
            Event::TurnDone { how, .. } => {
                let model_read = matches!(self.turn, LoggedTurn::Sent | LoggedTurn::Read);
                self.owed = match how {
                    Ended::Cancelled => Debt::Stopped,
                    Ended::Finished if model_read => Debt::None,
                    Ended::Finished | Ended::Failed => self.owed,
                };
                self.turn = LoggedTurn::None;
                self.stopped = false;
            }
            Event::Exited(how) => {
                let in_turn = self.turn != LoggedTurn::None;
                self = self.cut_off();
                if how.is_logged_as_exit() && in_turn {
                    self.owed = Debt::Stopped;
                }
            }
            Event::Relaunched => self = self.cut_off(),
            Event::AskResolved | Event::AskedToolResult => {}
        }
        self
    }
}

impl AgyTurns {
    fn is_moving(&self) -> bool {
        !self.alive && self.last_exit == Some(Exit::Restarted)
    }

    fn is_leaving(&self) -> bool {
        let by_another_client =
            matches!(self.last_exit, Some(Exit::EndedByPerson | Exit::Restarted));
        !self.alive && self.live && by_another_client
    }

    fn is_killed(&self) -> bool {
        !self.alive && !matches!(self.last_exit, None | Some(Exit::Crashed))
    }

    fn is_quiet(&self) -> bool {
        self.out.is_empty()
            && self.bus.is_empty()
            && self.resend_due.is_empty()
            && self.checking.is_empty()
            && self.in_flight.is_empty()
            && !self.is_moving()
            && (!self.alive || (!self.busy && self.pipe.is_empty()))
    }

    fn goes_on(&self, consts: &Consts) -> bool {
        let write = Write::Lands;
        let own = [
            Action::Relay,
            Action::DriverRead {
                mid_reply: false,
                write,
            },
            Action::AgyRead { fails: false },
            Action::AgyFinish,
            Action::AgentAnswer { allow: true, write },
            Action::OtherRelaunch,
        ];
        let messages = Message::ALL.into_iter().flat_map(|message| {
            [
                Action::Land(message, write),
                Action::AgentHold(message, write),
                Action::RelayResend(message, write),
            ]
        });
        own.into_iter()
            .chain(messages)
            .any(|action| self.next(consts, &action).is_some())
    }

    fn has_stopped_prompt(&self) -> bool {
        self.active.iter().any(|prompt| prompt.stopped)
    }

    fn has_unread_note(&self) -> bool {
        self.active.iter().any(|prompt| prompt.unread)
    }

    fn can_send_prompt(&self, consts: &Consts) -> bool {
        !self.ask_pending
            && !self.has_unread_note()
            && (!consts.pace_prompts
                || self.active.is_empty()
                || (self.active.len() == 1
                    && self
                        .active
                        .first()
                        .is_some_and(|head| head.acknowledged || head.stopped)))
    }

    fn takes_nothing_more(&self) -> bool {
        self.driver_ended || (!self.alive && self.last_exit == Some(Exit::ServerStopped))
    }

    fn driver_listens(&self) -> bool {
        self.live && self.stdin_open && !self.takes_nothing_more()
    }

    fn decline_unread(&mut self) {
        let unechoed = self.active.iter().filter(|prompt| !prompt.echoed);
        let unread: Queue = unechoed
            .map(|prompt| prompt.message)
            .chain(self.held_back.iter().copied())
            .collect();
        self.bus.extend(unread.iter().copied().map(Event::Declined));
        self.active = self
            .active
            .iter()
            .copied()
            .filter(|prompt| prompt.echoed)
            .collect();
        self.held_back.clear();
    }

    fn write(&mut self, lines: &Lines, write: Write) -> Option<()> {
        let may_break = !lines.is_empty() && !self.alive && self.stdin_open;
        if self.alive && self.stdin_open {
            self.pipe.extend(lines.iter().copied());
        }
        if may_break {
            self.stdin_open = write == Write::Lands;
        }
        (may_break || write == Write::Lands).then_some(())
    }

    fn send_prompt(&mut self, lines: &mut Lines, message: Message, echoed: bool, resends: u8) {
        let uncovered = self
            .active
            .iter()
            .any(|prompt| prompt.stopped && !prompt.covered);
        let carries = match (message.reaches_model(), uncovered) {
            (false, _) => Debt::None,
            (true, true) => Debt::Stopped,
            (true, false) => self.debt,
        };
        if message.reaches_model() {
            self.debt = Debt::None;
            for prompt in self.active.as_mut_slice() {
                prompt.covered |= prompt.stopped;
            }
        }
        let (id, noted) = (self.next_id, carries.needs_note(message));
        self.active.push(Prompt {
            id,
            message,
            echoed,
            resends,
            stopped: false,
            covered: false,
            carries,
            unread: noted,
            acknowledged: false,
        });
        lines.push(ToAgy::Prompt { id, message, noted });
        self.next_id += 1;
    }

    fn flush(&mut self, consts: &Consts, lines: &mut Lines) {
        if !self.stdin_open {
            if !self.has_unread_note() {
                self.decline_held_back();
            }
            return;
        }
        while self.can_send_prompt(consts)
            && let Some(message) = self.held_back.pop()
        {
            let idle = self.active.is_empty();
            if idle {
                self.bus.push(Event::Echo(message));
            }
            self.send_prompt(lines, message, idle, 0);
        }
    }

    fn flush_when_clear(&mut self, consts: &Consts, lines: &mut Lines) {
        if !self.ask_pending && !self.held_back.is_empty() && !self.has_stopped_prompt() {
            self.flush(consts, lines);
        }
    }

    fn send(&mut self, consts: &Consts, message: Message, write: Write) -> Option<SendResult> {
        let mut lines = Lines::default();
        let holds_back = !self.can_send_prompt(consts) || !self.held_back.is_empty();
        let result = if !self.live || self.takes_nothing_more() {
            SendResult::Gone
        } else if holds_back {
            self.held_back.push(message);
            SendResult::Ok
        } else if self.stdin_open {
            let idle = self.active.is_empty();
            if idle {
                self.bus.push(Event::Echo(message));
            }
            self.send_prompt(&mut lines, message, idle, 0);
            SendResult::Ok
        } else {
            SendResult::Failed
        };
        self.write(&lines, write)?;
        Some(result)
    }

    fn record(&mut self, message: Message, result: SendResult) {
        match result {
            SendResult::Ok => self.accepted.insert(message),
            SendResult::Failed => self.failed.insert(message),
            SendResult::Gone => {}
        }
    }

    fn may_send(&self, message: Message) -> bool {
        let sends = self.sends[message.at()];
        match self.chips[message.at()] {
            Chip::None => sends == 0,
            Chip::Queued => sends < 2 && !self.streaming && !self.ask_shown,
            Chip::Delivered | Chip::Unechoed | Chip::Returned => false,
        }
    }

    fn client_send(&mut self, consts: &Consts, message: Message, write: Write) -> Option<()> {
        let (chip, sends) = (self.chips[message.at()], self.sends[message.at()]);
        if !self.view_live || self.is_moving() || !self.may_send(message) {
            return None;
        }
        let steers = self.streaming && chip == Chip::None;
        let result = self.send(consts, message, write)?;
        self.record(message, result);
        self.chips[message.at()] = match result {
            SendResult::Ok if steers => Chip::Delivered,
            SendResult::Ok => Chip::Unechoed,
            SendResult::Gone => Chip::Queued,
            SendResult::Failed => Chip::None,
        };
        self.streaming |= result == SendResult::Ok;
        self.flushed_into_end |= chip == Chip::Queued
            && sends == 0
            && result == SendResult::Gone
            && self.last_exit == Some(Exit::EndedByPerson);
        self.sends[message.at()] += 1;
        self.stop_pressed = false;
        Some(())
    }

    fn client_queue(&mut self, message: Message) -> Option<()> {
        let unsent = self.chips[message.at()] == Chip::None && self.sends[message.at()] == 0;
        (self.view_live && unsent && self.streaming && self.has_stopped_prompt()).then(|| {
            self.chips[message.at()] = Chip::Queued;
            self.stop_pressed = false;
        })
    }

    fn client_flush_moving(&mut self, message: Message) -> Option<()> {
        let waits = self.chips[message.at()] == Chip::Queued && self.sends[message.at()] < 2;
        let idle = !self.streaming && !self.ask_shown;
        (self.view_live && self.is_moving() && waits && idle).then(|| {
            self.chips[message.at()] = Chip::Unechoed;
            self.streaming = true;
            self.sends[message.at()] += 1;
            self.in_flight.insert(message);
            self.stop_pressed = false;
        })
    }

    fn land(&mut self, consts: &Consts, message: Message, write: Write) -> Option<()> {
        if !self.in_flight.has(message) || self.is_moving() {
            return None;
        }
        self.in_flight.remove(message);
        let result = self.send(consts, message, write)?;
        self.record(message, result);
        let chip = &mut self.chips[message.at()];
        *chip = match (result, *chip) {
            (SendResult::Gone, Chip::Unechoed) => Chip::Queued,
            (SendResult::Failed, Chip::Unechoed) => Chip::None,
            (_, chip) => chip,
        };
        Some(())
    }

    fn agent_check(&mut self, message: Message) -> Option<()> {
        let seen = self.accepted.or(self.failed).or(self.checking).has(message);
        (!self.is_moving() && !seen).then(|| {
            if self.live {
                self.checking.insert(message);
                self.checked_procs[message.at()] = self.procs;
            } else {
                self.failed.insert(message);
            }
        })
    }

    fn agent_hold(&mut self, consts: &Consts, message: Message, write: Write) -> Option<()> {
        if !self.checking.has(message) {
            return None;
        }
        self.checking.remove(message);
        let checked = std::mem::take(&mut self.checked_procs[message.at()]);
        let same_proc = self.live && self.procs == checked;
        let result = self.send(consts, message, write)?;
        match (result, same_proc) {
            (SendResult::Ok, _) => {
                self.accepted.insert(message);
                self.held.insert(message);
            }
            (_, true) => self.failed.insert(message),
            (_, false) => {
                self.accepted.insert(message);
                self.keep_or_tell(message);
            }
        }
        Some(())
    }

    fn give_up(&mut self, messages: Messages) {
        let not_tried_again = messages.and(self.accepted).minus(self.resent);
        self.restart_gave_up |=
            self.last_exit == Some(Exit::Restarted) && !not_tried_again.is_empty();
        self.held = self.held.minus(messages);
        self.failed = self.failed.or(messages);
    }

    fn keep_or_tell(&mut self, message: Message) {
        if self.told_if_lost.has(message) {
            self.give_up([message].into_iter().collect());
        } else {
            self.held.insert(message);
        }
    }

    fn answer(&mut self, consts: &Consts, allow: bool, write: Write) -> Option<()> {
        let mut lines = Lines::default();
        self.ask_pending = false;
        self.bus.push(Event::AskResolved);
        lines.push(ToAgy::Answer { allow });
        self.flush_when_clear(consts, &mut lines);
        self.write(&lines, write)
    }

    fn client_answer(&mut self, consts: &Consts, allow: bool, write: Write) -> Option<()> {
        if !self.ask_shown || self.ask_clicked || !self.driver_listens() {
            return None;
        }
        self.ask_clicked = true;
        if self.ask_pending {
            self.answer(consts, allow, write)
        } else {
            (allow && write == Write::Lands).then_some(())
        }
    }

    fn agy_owes_turn(&self) -> bool {
        let is_prompt = |line: &ToAgy| matches!(line, ToAgy::Prompt { .. });
        self.alive && (self.busy || self.pipe.iter().any(is_prompt))
    }

    fn store_stop(&mut self) {
        let prompts: Messages = self.active.iter().map(|prompt| prompt.message).collect();
        let log = &mut self.stop_log;
        if log.turn == LoggedTurn::None {
            log.marks = log.marks.or(prompts);
        } else {
            log.stopped |= !prompts.and(self.stored).is_empty();
            log.marks = log.marks.or(prompts.minus(self.stored));
        }
    }

    fn interrupt(&mut self, from_this_desktop: bool, write: Write) -> Option<()> {
        self.interrupts += 1;
        self.store_stop();
        self.decline_held_back();
        let mut lines = Lines::default();
        if self.active.is_empty() {
            self.dropped_stop |= self.agy_owes_turn();
        } else {
            lines.push(ToAgy::Cancel);
        }
        for prompt in self.active.as_mut_slice() {
            prompt.stopped = true;
        }
        self.stop_pressed |= from_this_desktop;
        self.write(&lines, write)
    }

    fn decline_held_back(&mut self) {
        self.bus
            .extend(self.held_back.iter().copied().map(Event::Declined));
        self.held_back.clear();
    }

    fn take_in(&mut self, message: Message, noted: bool) {
        self.delivered[message.at()] += 1;
        if message.reaches_model() {
            self.ran_stopped |= !noted && self.left_open.needs_note(message);
            self.left_open = Debt::None;
            self.would_leave_open = true;
            self.notes += u8::from(noted);
        }
    }

    fn end_run(&mut self, leaves: Debt) {
        if self.would_leave_open {
            self.left_open = self.left_open.max(leaves);
        }
        self.would_leave_open = false;
        self.busy = false;
        self.current = 0;
        self.ask_open = false;
    }

    fn finish_run(&mut self, how: Ended, leaves: Debt) {
        self.out.push(FromAgy::PromptDone {
            id: self.current,
            how,
        });
        self.end_run(leaves);
    }

    fn close_ask(&mut self) {
        if self.ask_open {
            self.out.push(FromAgy::AskedToolResult);
        }
        self.ask_open = false;
    }

    fn agy_reads(&mut self, consts: &Consts, fails: bool) -> Option<()> {
        match self.pipe.pop()? {
            ToAgy::Prompt { id, .. } if fails => {
                self.spend_prompt_error(consts)?;
                self.out.push(FromAgy::PromptError { id });
            }
            _ if fails => return None,
            ToAgy::Prompt { id, .. } if self.busy && self.ask_open => {
                self.out.push(FromAgy::RefusedWhileAsking { id });
            }
            ToAgy::Prompt { id, message, noted } => {
                if self.busy {
                    self.out.push(FromAgy::PromptDone {
                        id: self.current,
                        how: Ended::Finished,
                    });
                }
                self.busy = true;
                self.current = id;
                self.take_in(message, noted);
            }
            ToAgy::Cancel if self.busy => {
                self.close_ask();
                self.finish_run(Ended::Cancelled, Debt::Stopped);
            }
            ToAgy::Answer { allow } if self.ask_open => {
                self.close_ask();
                if !allow {
                    self.finish_run(Ended::Finished, Debt::None);
                }
            }
            ToAgy::Cancel | ToAgy::Answer { .. } => {}
        }
        Some(())
    }

    fn spend_prompt_error(&mut self, consts: &Consts) -> Option<()> {
        (self.prompt_errors < consts.max_prompt_errors).then(|| self.prompt_errors += 1)
    }

    fn agy_reads_late_prompt(&mut self) -> Option<()> {
        match *self.pipe.as_slice() {
            [
                ToAgy::Prompt { .. },
                ToAgy::Prompt { id, message, noted },
                ..,
            ] => {
                self.pipe.remove(1);
                if self.busy && self.ask_open {
                    self.out.push(FromAgy::RefusedWhileAsking { id });
                } else {
                    if self.busy {
                        self.out.push(FromAgy::PromptDone {
                            id: self.current,
                            how: Ended::Finished,
                        });
                    }
                    self.busy = true;
                    self.current = id;
                    self.take_in(message, noted);
                }
                Some(())
            }
            _ => None,
        }
    }

    fn agy_refuses_after_answer(&mut self) -> Option<()> {
        match *self.pipe.as_slice() {
            [ToAgy::Answer { .. }, ToAgy::Prompt { id, .. }, ..] if self.busy && self.ask_open => {
                self.out.push(FromAgy::RefusedWhileAsking { id });
                self.pipe.remove(1);
                Some(())
            }
            _ => None,
        }
    }

    fn agy_refuses_cancelling(&mut self) -> Option<()> {
        match *self.pipe.as_slice() {
            [ToAgy::Prompt { id, .. }, ToAgy::Cancel, ..] if self.busy => {
                self.out.push(FromAgy::PromptError { id });
                self.pipe.remove(0);
                Some(())
            }
            _ => None,
        }
    }

    fn is_calm(&self) -> bool {
        let ends_turn = |event: &Event| matches!(event, Event::TurnDone { .. });
        self.resend_due.is_empty()
            && self.checking.is_empty()
            && !self.bus.iter().any(ends_turn)
            && (self.streaming || !self.view_live || !self.chips.contains(&Chip::Queued))
    }

    fn answers_are_read(&self) -> bool {
        let answers = |line: &FromAgy| {
            matches!(
                line,
                FromAgy::PromptDone { .. } | FromAgy::PromptError { .. }
            )
        };
        self.active.len() < 2 || !self.out.iter().any(answers)
    }

    fn agy_exits(&mut self, consts: &Consts, how: Exit) -> Option<()> {
        let may = match how {
            Exit::Crashed => true,
            Exit::ServerStopped => self.answers_are_read(),
            Exit::EndedByPerson | Exit::Restarted => {
                self.live && self.is_calm() && self.answers_are_read()
            }
        };
        if !self.alive || self.exits >= consts.max_exits || !may {
            return None;
        }
        match how {
            Exit::EndedByPerson => self.store_stop(),
            Exit::ServerStopped => self.decline_unread(),
            Exit::Crashed | Exit::Restarted => {}
        }
        let counts_as_stop = how.is_logged_as_exit() || self.pipe.has(&ToAgy::Cancel);
        self.end_run(if counts_as_stop {
            Debt::Stopped
        } else {
            Debt::ServerCut
        });
        self.alive = false;
        self.pipe.clear();
        self.last_exit = Some(how);
        self.out.push(FromAgy::Eof(how));
        self.exits += 1;
        Some(())
    }

    fn promote_head(&mut self) -> Option<Message> {
        let head = self.active.as_mut_slice().first_mut()?;
        (!head.echoed).then(|| {
            head.echoed = true;
            head.message
        })
    }

    fn log_owed_echoes(&mut self) {
        self.bus
            .extend(self.owed_echoes.iter().copied().map(Event::Echo));
        self.owed_echoes.clear();
    }

    fn settle(&mut self, prompt: &Prompt, how: Ended) {
        self.debt = self.debt.max(match how {
            Ended::Finished => Debt::None,
            Ended::Cancelled if prompt.covered => Debt::None,
            Ended::Cancelled => Debt::Stopped,
            Ended::Failed => prompt.carries,
        });
    }

    fn deliver_echo(&mut self, echo: Option<Message>, mid_reply: bool) -> Option<()> {
        match echo {
            Some(message) if mid_reply || !self.owed_echoes.is_empty() => {
                self.owed_echoes.push(message);
            }
            Some(message) => self.bus.push(Event::Echo(message)),
            None if mid_reply => return None,
            None => {}
        }
        Some(())
    }

    fn supersede(
        &mut self,
        consts: &Consts,
        lines: &mut Lines,
        prompt: &Prompt,
        is_front: bool,
        mid_reply: bool,
    ) -> Option<()> {
        self.settle(prompt, Ended::Finished);
        if is_front {
            let echo = self.promote_head();
            self.deliver_echo(echo, mid_reply)?;
        } else {
            let echo = (!prompt.echoed).then_some(prompt.message);
            self.deliver_echo(echo, mid_reply)?;
        }
        self.flush_when_clear(consts, lines);
        Some(())
    }

    fn finish_turn(&mut self, consts: &Consts, lines: &mut Lines, prompt: &Prompt, how: Ended) {
        let last = self.active.is_empty();
        let stopped = prompt.stopped || self.has_stopped_prompt();
        let how = match how {
            Ended::Failed if stopped => Ended::Cancelled,
            _ => how,
        };
        self.settle(prompt, how);
        self.log_owed_echoes();
        if last && self.ask_pending {
            self.ask_pending = false;
            self.bus.push(Event::AskResolved);
            lines.push(ToAgy::Answer { allow: false });
        }
        if last && stopped {
            self.decline_held_back();
        }
        self.bus.push(Event::TurnDone {
            how,
            still_active: self.active.len() as u8,
        });
        if let Some(message) = self.promote_head() {
            self.bus.push(Event::Echo(message));
        }
        if last && !stopped {
            self.flush(consts, lines);
        }
    }

    fn refused(&mut self, consts: &Consts, lines: &mut Lines, prompt: &Prompt, was_asking: bool) {
        self.settle(prompt, Ended::Failed);
        let message = prompt.message;
        if !was_asking || prompt.stopped || self.has_stopped_prompt() {
            self.bus.push(Event::Declined(message));
        } else if self.ask_pending {
            self.held_back.push(message);
        } else if self.stdin_open && prompt.resends < MAX_ASK_RESENDS {
            self.send_prompt(lines, message, false, prompt.resends + 1);
        } else {
            self.bus.push(Event::Declined(message));
        }
        self.flush_when_clear(consts, lines);
    }

    fn mark_head_acknowledged(&mut self, consts: &Consts, lines: &mut Lines) {
        if let Some(head) = self
            .active
            .as_mut_slice()
            .first_mut()
            .filter(|head| !head.acknowledged || head.unread)
        {
            head.acknowledged = true;
            head.unread = false;
            self.flush_when_clear(consts, lines);
        }
    }

    fn on_eof(&mut self, how: Exit) {
        self.log_owed_echoes();
        self.decline_unread();
        self.bus.push(Event::Exited(how));
        self.driver_ended = true;
        self.active.clear();
        self.ask_pending = false;
        self.debt = Debt::None;
    }

    fn take_answered(&mut self, line: FromAgy) -> Option<(Prompt, bool)> {
        let id = line.answers()?;
        let at = self.active.iter().position(|prompt| prompt.id == id)?;
        let prompt = self.active.as_slice()[at];
        self.active.remove(at);
        Some((prompt, at == 0))
    }

    fn driver_reads(&mut self, consts: &Consts, mid_reply: bool, write: Write) -> Option<()> {
        let line = self.out.pop()?;
        let mut lines = Lines::default();
        let answered = self.take_answered(line);
        let goes_on = !self.active.is_empty();
        match (line, answered) {
            (_, Some((prompt, _))) if self.is_killed() => {
                self.log_owed_echoes();
                if !prompt.echoed {
                    self.bus.push(Event::Declined(prompt.message));
                }
            }
            (
                FromAgy::PromptDone {
                    how: Ended::Finished,
                    ..
                },
                Some((prompt, is_front)),
            ) if goes_on && (is_front || consts.pace_prompts) => {
                self.supersede(consts, &mut lines, &prompt, is_front, mid_reply)?;
                return self.write(&lines, write);
            }
            (FromAgy::PromptDone { how, .. }, Some((prompt, _))) => {
                self.finish_turn(consts, &mut lines, &prompt, how);
            }
            (refusal, Some((prompt, _))) if goes_on && !prompt.echoed => {
                let was_asking = matches!(refusal, FromAgy::RefusedWhileAsking { .. });
                self.refused(consts, &mut lines, &prompt, was_asking);
            }
            (_, Some((prompt, _))) => self.finish_turn(consts, &mut lines, &prompt, Ended::Failed),
            (FromAgy::Asks, None) => {
                self.ask_pending = true;
                self.log_owed_echoes();
                self.bus.push(Event::Ask);
                self.mark_head_acknowledged(consts, &mut lines);
            }
            (FromAgy::AskedToolResult, None) => self.bus.push(Event::AskedToolResult),
            (FromAgy::OtherToolResult, None) => {
                self.bus.push(Event::OtherToolResult);
                self.mark_head_acknowledged(consts, &mut lines);
            }
            (FromAgy::Eof(how), None) => self.on_eof(how),
            (
                FromAgy::PromptDone { .. }
                | FromAgy::PromptError { .. }
                | FromAgy::RefusedWhileAsking { .. },
                None,
            ) => {}
        }
        if mid_reply {
            return None;
        }
        self.write(&lines, write)
    }

    fn hand_back(&mut self, message: Message) {
        let waits_for_reply = self.in_flight.has(message);
        let chip = &mut self.chips[message.at()];
        if !waits_for_reply && matches!(chip, Chip::Delivered | Chip::Unechoed) {
            *chip = if self.stop_pressed {
                Chip::Returned
            } else {
                Chip::Queued
            };
        }
    }

    fn show(&mut self, streaming: bool, ask: bool) {
        if self.view_live {
            self.streaming = streaming;
            self.ask_shown = ask;
        }
    }

    fn relay(&mut self) -> Option<()> {
        if !self.resend_due.is_empty() {
            return None;
        }
        let event = self.bus.pop()?;
        self.stop_log = self.stop_log.after(event);
        match event {
            Event::Relaunched | Event::OtherToolResult => {}
            Event::Echo(message) => {
                self.in_turn = true;
                self.stored.insert(message);
                self.held.remove(message);
                self.chips[message.at()] = Chip::None;
                self.show(true, self.ask_shown);
            }
            Event::Declined(message) => {
                self.dropped.insert(message);
                self.hand_back(message);
            }
            Event::Ask => {
                self.ask_stored = true;
                self.show(true, true);
            }
            Event::AskResolved => self.show(self.streaming, false),
            Event::AskedToolResult => self.show(self.streaming || self.ask_shown, false),
            Event::TurnDone { .. } => {
                self.in_turn = false;
                self.resend_due = self.dropped.and(self.held);
                self.dropped = Messages::NONE;
                self.show(false, self.ask_shown);
            }
            Event::Exited(how) => self.on_exit(how),
        }
        Some(())
    }

    fn on_exit(&mut self, how: Exit) {
        self.in_turn = false;
        self.live = false;
        self.bus.clear();
        self.dropped = Messages::NONE;
        self.show(false, false);
        self.view_live = false;
        for message in Message::ALL {
            self.hand_back(message);
        }
        if how.is_logged_as_exit() {
            self.give_up(self.held.and(self.told_if_lost));
        }
    }

    fn relay_resend(&mut self, consts: &Consts, message: Message, write: Write) -> Option<()> {
        if !self.resend_due.has(message) {
            return None;
        }
        self.resend_due.remove(message);
        if self.send(consts, message, write)? != SendResult::Ok && self.told_if_lost.has(message) {
            self.keep_or_tell(message);
        }
        Some(())
    }

    fn attach_view(&mut self) {
        self.view_live = true;
        self.ask_shown = self.ask_pending && self.ask_stored;
        self.streaming = self.in_turn && !self.ask_shown;
    }

    fn restart_view(&mut self) {
        self.view_live = self.live;
        self.streaming = self.live && self.in_turn;
        self.ask_shown = self.live && self.ask_pending && self.ask_stored;
        self.restarts += 1;
    }

    fn relaunch(&mut self, consts: &Consts) -> Option<()> {
        if self.live || self.procs >= consts.max_procs {
            return None;
        }
        let again = self.held.minus(self.resent);
        let lost = self.held.and(self.resent);
        self.give_up(lost.and(self.told_if_lost));
        self.held = again;
        self.resent = self.resent.or(again);

        self.alive = true;
        self.busy = false;
        self.current = 0;
        self.ask_open = false;
        self.pipe.clear();
        self.out.clear();

        self.next_id = 1;
        self.active.clear();
        self.held_back = again.iter().collect();
        self.ask_pending = false;
        self.driver_ended = false;
        self.stdin_open = true;
        self.owed_echoes.clear();
        if consts.publish_before_relaunch_settles {
            self.bus = Seq::of(&[Event::Relaunched]);
            self.debt = self.stop_log.cut_off().owed;
        } else {
            self.bus.clear();
            self.stop_log = self.stop_log.cut_off();
            self.debt = self.stop_log.owed;
        }
        self.live = true;
        self.procs += 1;

        let mut lines = Lines::default();
        self.flush(consts, &mut lines);
        self.write(&lines, Write::Lands)
    }

    fn writes(&self) -> &'static [Write] {
        if !self.alive && self.stdin_open {
            &[Write::Lands, Write::BreaksPipe]
        } else {
            &[Write::Lands]
        }
    }

    fn offer_client_steps(&self, consts: &Consts, out: &mut Vec<Action>) {
        for &message in consts.typed {
            let writes = self.writes().iter();
            if self.in_flight.has(message) {
                out.extend(writes.clone().map(|write| Action::Land(message, *write)));
            }
            if self.view_live && self.may_send(message) {
                out.push(Action::ClientFlushMoving(message));
                out.extend(writes.map(|write| Action::ClientSend(message, *write)));
            }
            if self.view_live && self.streaming {
                out.push(Action::ClientQueue(message));
            }
        }
        for &write in self.writes() {
            for choice in [true, false] {
                if self.ask_shown {
                    out.push(Action::ClientAnswer {
                        allow: choice,
                        write,
                    });
                }
                if self.interrupts < consts.max_interrupts && self.driver_listens() {
                    out.push(Action::Interrupt {
                        from_this_desktop: choice,
                        write,
                    });
                }
            }
        }
        if self.view_live {
            out.push(Action::ClientReload);
        } else {
            out.extend([Action::ClientResume, Action::ClientAttach]);
        }
        if self.restarts < consts.max_restarts {
            out.push(Action::ClientRestart);
        }
    }

    fn offer_agent_steps(&self, consts: &Consts, out: &mut Vec<Action>) {
        for &message in consts.from_agents {
            out.push(Action::AgentCheck(message));
            for &write in self.writes() {
                if self.checking.has(message) {
                    out.push(Action::AgentHold(message, write));
                }
                if self.resend_due.has(message) {
                    out.push(Action::RelayResend(message, write));
                }
            }
        }
        if self.ask_pending {
            for &write in self.writes() {
                out.extend([true, false].map(|allow| Action::AgentAnswer { allow, write }));
            }
        }
    }

    fn offer_agy_steps(&self, consts: &Consts, out: &mut Vec<Action>) {
        if !self.alive {
            return;
        }
        if !self.pipe.is_empty() {
            out.extend([false, true].map(|fails| Action::AgyRead { fails }));
        }
        if matches!(
            *self.pipe.as_slice(),
            [ToAgy::Prompt { .. }, ToAgy::Prompt { .. }, ..]
        ) {
            out.push(Action::AgyReadLatePrompt);
        }
        if self.busy {
            out.extend([
                Action::AgyAsk,
                Action::AgyOtherTool,
                Action::AgyFinish,
                Action::AgyPromptErr,
            ]);
            if self.pipe.len() > 1 {
                out.extend([Action::AgyRefuseAfterAnswer, Action::AgyRefuseCancelling]);
            }
        }
        if self.exits < consts.max_exits {
            out.extend(
                [
                    Exit::Crashed,
                    Exit::EndedByPerson,
                    Exit::ServerStopped,
                    Exit::Restarted,
                ]
                .map(Action::AgyExit),
            );
        }
    }

    fn offer_server_steps(&self, consts: &Consts, out: &mut Vec<Action>) {
        if !self.out.is_empty() {
            for &write in self.writes() {
                out.extend([true, false].map(|mid_reply| Action::DriverRead { mid_reply, write }));
            }
        }
        if !self.owed_echoes.is_empty() {
            out.push(Action::DriverStepEnds);
        }
        if !self.bus.is_empty() {
            out.push(Action::Relay);
        }
        if self.is_moving() && self.procs < consts.max_procs {
            out.push(Action::OtherRelaunch);
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let when = |guard: bool| guard.then_some(());
        match action {
            Action::ClientSend(message, write) => self.client_send(consts, message, write)?,
            Action::ClientQueue(message) => self.client_queue(message)?,
            Action::ClientFlushMoving(message) => self.client_flush_moving(message)?,
            Action::Land(message, write) => self.land(consts, message, write)?,
            Action::AgentCheck(message) => self.agent_check(message)?,
            Action::AgentHold(message, write) => self.agent_hold(consts, message, write)?,
            Action::ClientAnswer { allow, write } => self.client_answer(consts, allow, write)?,
            Action::AgentAnswer { allow, write } => {
                when(self.ask_pending && self.driver_listens())?;
                self.answer(consts, allow, write)?;
            }
            Action::Interrupt {
                from_this_desktop,
                write,
            } => {
                when(self.interrupts < consts.max_interrupts && self.driver_listens())?;
                self.interrupt(from_this_desktop, write)?;
            }
            Action::AgyRead { fails } => {
                when(self.alive)?;
                self.agy_reads(consts, fails)?;
            }
            Action::AgyReadLatePrompt => {
                when(self.alive)?;
                self.agy_reads_late_prompt()?;
            }
            Action::AgyRefuseAfterAnswer => {
                when(self.alive)?;
                self.agy_refuses_after_answer()?;
            }
            Action::AgyRefuseCancelling => {
                when(self.alive)?;
                self.agy_refuses_cancelling()?;
            }
            Action::AgyAsk => {
                when(consts.asks && self.alive && self.busy && !self.asked)?;
                self.asked = true;
                self.ask_open = true;
                self.out.push(FromAgy::Asks);
            }
            Action::AgyOtherTool => {
                when(self.alive && self.busy && self.other_tools < consts.max_other_tools)?;
                self.other_tools += 1;
                self.out.push(FromAgy::OtherToolResult);
            }
            Action::AgyFinish => {
                when(self.alive && self.busy && !self.ask_open)?;
                self.finish_run(Ended::Finished, Debt::None);
            }
            Action::AgyPromptErr => {
                when(self.alive && self.busy)?;
                self.spend_prompt_error(consts)?;
                self.out.push(FromAgy::PromptError { id: self.current });
                self.end_run(Debt::None);
            }
            Action::AgyExit(how) => self.agy_exits(consts, how)?,
            Action::DriverRead { mid_reply, write } => {
                self.driver_reads(consts, mid_reply, write)?
            }
            Action::DriverStepEnds => {
                when(!self.owed_echoes.is_empty())?;
                self.log_owed_echoes();
            }
            Action::Relay => self.relay()?,
            Action::RelayResend(message, write) => self.relay_resend(consts, message, write)?,
            Action::ClientReload => {
                when(self.view_live && self.live && !self.is_leaving())?;
                self.attach_view();
            }
            Action::ClientRestart => {
                when(self.restarts < consts.max_restarts && !self.is_leaving())?;
                self.restart_view();
            }
            Action::ClientResume => {
                when(!self.view_live && !self.is_moving())?;
                self.view_live = true;
                self.relaunch(consts)?;
            }
            Action::OtherRelaunch => {
                when(self.is_moving())?;
                self.relaunch(consts)?;
            }
            Action::ClientAttach => {
                when(!self.view_live && self.live && !self.is_leaving())?;
                self.attach_view();
            }
            Action::Done => when(self.is_quiet())?,
        }
        Some(())
    }

    // WHY: only the log of an earlier launch is read again, so once no launch can follow, storing
    // these changes nothing but the queue; a state without them is the one after they are stored.
    fn skip_idle_news(&mut self, consts: &Consts) {
        let idle = |event: &Event| matches!(event, Event::Relaunched | Event::OtherToolResult);
        if self.procs >= consts.max_procs && self.bus.iter().any(idle) {
            self.bus.retain(|event| !idle(event));
        }
    }

    fn forget_turn_ends(&mut self, consts: &Consts) {
        let log_is_dead = self.procs >= consts.max_procs;
        for event in self.bus.as_mut_slice() {
            if let Event::TurnDone { how, still_active } = event {
                let too_early = *how == Ended::Finished && *still_active > 0;
                *still_active = u8::from(too_early);
                if log_is_dead && !too_early {
                    *how = Ended::Cancelled;
                }
            }
        }
    }

    fn forget_settled_messages(&mut self, consts: &Consts) {
        let from_agents: Messages = consts.from_agents.iter().copied().collect();
        self.dropped = self.dropped.and(from_agents);
        for &message in consts.typed {
            let chip = &mut self.chips[message.at()];
            if *chip == Chip::Delivered && !self.in_flight.has(message) {
                *chip = Chip::Unechoed;
            }
            if *chip == Chip::Returned {
                *chip = Chip::None;
                self.failed.insert(message);
            }
            let read_or_shown = self.delivered[message.at()] > 0 || self.stored.has(message);
            if read_or_shown {
                self.failed.remove(message);
            }
            if read_or_shown || self.failed.has(message) {
                self.accepted.remove(message);
            }
            if self.chips[message.at()] == Chip::None {
                let sends = &mut self.sends[message.at()];
                *sends = 1.min(*sends);
            }
        }
        let settled = self.accepted.or(self.failed);
        let unsettled = self.checking.or(self.held);
        self.told_if_lost = self.told_if_lost.minus(settled.minus(unsettled));
        let in_doubt = |chip: &Chip| matches!(chip, Chip::Delivered | Chip::Unechoed);
        self.stop_pressed &= self.chips.iter().any(in_doubt);
        for prompt in self.active.as_mut_slice() {
            if prompt.echoed {
                prompt.resends = 0;
            }
        }
    }

    fn forget_settled_ask(&mut self) {
        let ask_is_over = self.asked && !self.ask_pending && !self.out.has(&FromAgy::Asks);
        if ask_is_over {
            self.ask_stored = false;
            self.ask_clicked &= self.ask_shown || self.bus.has(&Event::Ask);
        }
    }

    fn forget_ended_driver(&mut self) {
        if self.driver_ended {
            self.next_id = 1;
            self.stdin_open = true;
        }
    }

    fn forget_last_launch(&mut self, consts: &Consts) {
        let restart_matters =
            self.last_exit == Some(Exit::Restarted) && !consts.from_agents.is_empty();
        if self.alive && !restart_matters {
            self.last_exit = None;
        }
        if self.procs < consts.max_procs {
            return;
        }
        self.resent = Messages::NONE;
        self.stop_log = StopLog::default();
        for message in Message::ALL {
            if self.delivered[message.at()] > 0 {
                self.stored.remove(message);
            }
        }
        if !self.alive {
            self.asked = false;
            self.other_tools = 0;
            self.left_open = Debt::None;
        }
    }

    fn renumber_prompts(&mut self) {
        let in_pipe = self.pipe.iter().map(|line| match line {
            ToAgy::Prompt { id, .. } => *id,
            ToAgy::Cancel | ToAgy::Answer { .. } => 0,
        });
        let answered = self.out.iter().filter_map(|line| line.answers());
        let waiting = self.active.iter().map(|prompt| prompt.id);
        let used = in_pipe
            .chain(answered)
            .chain(waiting)
            .chain([self.current])
            .fold(0_u32, |used, id| used | 1 << id)
            & !1;
        let rank = |id: u8| (used & ((2 << id) - 1)).count_ones() as u8;
        for line in self.pipe.as_mut_slice() {
            if let ToAgy::Prompt { id, .. } = line {
                *id = rank(*id);
            }
        }
        for line in self.out.as_mut_slice() {
            if let FromAgy::PromptDone { id, .. }
            | FromAgy::PromptError { id }
            | FromAgy::RefusedWhileAsking { id } = line
            {
                *id = rank(*id);
            }
        }
        for prompt in self.active.as_mut_slice() {
            prompt.id = rank(prompt.id);
        }
        self.current = rank(self.current);
        self.next_id = 1 + used.count_ones() as u8;
    }

    fn second_goes_first(&self) -> bool {
        let marks = |message: Message| {
            let sets = [
                self.stored,
                self.in_flight,
                self.accepted,
                self.failed,
                self.dropped,
                self.stop_log.marks,
            ];
            let bits = sets.map(|set| set.has(message));
            let at = message.at();
            (
                self.chips[at] as u8,
                self.sends[at],
                self.delivered[at],
                bits,
            )
        };
        let (first, second) = (marks(Message::First), marks(Message::Second));
        second < first || (second == first && self.met_first() == Some(Message::Second))
    }

    fn met_first(&self) -> Option<Message> {
        let in_pipe = self.pipe.iter().filter_map(|line| match line {
            ToAgy::Prompt { message, .. } => Some(*message),
            ToAgy::Cancel | ToAgy::Answer { .. } => None,
        });
        let on_bus = self.bus.iter().filter_map(|event| match event {
            Event::Echo(message) | Event::Declined(message) => Some(*message),
            _ => None,
        });
        in_pipe
            .chain(on_bus)
            .chain(self.active.iter().map(|prompt| prompt.message))
            .chain(self.held_back.iter().copied())
            .chain(self.owed_echoes.iter().copied())
            .find(|message| matches!(message, Message::First | Message::Second))
    }

    fn swap_first_and_second(&mut self) {
        let (first, second) = (Message::First.at(), Message::Second.at());
        self.chips.swap(first, second);
        self.sends.swap(first, second);
        self.delivered.swap(first, second);
        for set in [
            &mut self.stored,
            &mut self.in_flight,
            &mut self.accepted,
            &mut self.failed,
            &mut self.dropped,
            &mut self.stop_log.marks,
        ] {
            *set = set.iter().map(Message::swapped).collect();
        }
        for line in self.pipe.as_mut_slice() {
            if let ToAgy::Prompt { message, .. } = line {
                *message = message.swapped();
            }
        }
        for event in self.bus.as_mut_slice() {
            if let Event::Echo(message) | Event::Declined(message) = event {
                *message = message.swapped();
            }
        }
        for prompt in self.active.as_mut_slice() {
            prompt.message = prompt.message.swapped();
        }
        for queue in [&mut self.held_back, &mut self.owed_echoes] {
            for message in queue.as_mut_slice() {
                *message = message.swapped();
            }
        }
    }

    fn is_on_its_way(&self, message: Message) -> bool {
        let prompts =
            |line: &ToAgy| matches!(line, ToAgy::Prompt { message: sent, .. } if *sent == message);
        (self.alive && (self.pipe.iter().any(prompts) || self.held_back.has(&message)))
            || self.bus.has(&Event::Echo(message))
            || self.owed_echoes.has(&message)
            || self.in_flight.has(message)
    }

    fn is_kept(&self, message: Message) -> bool {
        !self.accepted.has(message)
            || self.delivered[message.at()] > 0
            || self.is_on_its_way(message)
            || self.chips[message.at()] != Chip::None
            || self.failed.has(message)
            || self.stored.has(message)
            || (self.held.has(message) && !(self.is_quiet() && self.live))
    }

    fn shows_idle(&self) -> bool {
        !self.in_turn && !self.streaming
    }

    fn driver_is_idle(&self) -> bool {
        self.active.is_empty() && self.held_back.is_empty()
    }
}

impl Model for AgyTurns {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let typed: Messages = c.typed.iter().copied().collect();
                let from_agents: Messages = c.from_agents.iter().copied().collect();
                let agents_only = [s.held, s.resent, s.told_if_lost, s.checking];
                s.prompt_errors <= c.max_prompt_errors
                    && s.in_flight.minus(typed).is_empty()
                    && agents_only
                        .into_iter()
                        .all(|set| set.minus(from_agents).is_empty())
                    && (s.stop_log.turn != LoggedTurn::None || !s.stop_log.stopped)
            },
        },
        Rule {
            name: "NoLostUserMessage",
            means: "Every message a person typed is read, on its way, still with the desktop, or known to have failed.",
            holds: |s, c| c.typed.iter().all(|message| s.is_kept(*message)),
        },
        Rule {
            name: "NoLostAgentMessage",
            means: "Every message an agent sent is read, on its way, held for the next launch, or known to have failed.",
            holds: |s, c| c.from_agents.iter().all(|message| s.is_kept(*message)),
        },
        Rule {
            name: "RestartKeeps",
            means: "A restart gives an accepted message to the new agy at least once more: telling its sender it was lost is no excuse.",
            holds: |s, _| !s.restart_gave_up,
        },
        Rule {
            name: "EndedStaysEnded",
            means: "The queue waits when another client ends the chat: the desktop's own send would start agy again.",
            holds: |s, _| !s.flushed_into_end,
        },
        Rule {
            name: "SenderTold",
            means: "Once an exited session is quiet, no agent message whose sender can be told is still held untold.",
            holds: |s, _| {
                let ended = s.last_exit.is_some_and(Exit::is_logged_as_exit);
                !(s.is_quiet() && !s.live && ended) || s.held.and(s.told_if_lost).is_empty()
            },
        },
        Rule {
            name: "NoDoubleSend",
            means: "agy takes no message in twice.",
            holds: |s, _| s.delivered.iter().all(|times| *times <= 1),
        },
        Rule {
            name: "TurnProgress",
            means: "Once all is quiet, no turn shows as running and no prompt waits in the driver.",
            holds: |s, _| !s.is_quiet() || (s.shows_idle() && (!s.alive || s.driver_is_idle())),
        },
        Rule {
            name: "AskResolution",
            means: "Once all is quiet, the desktop shows no ask that agy no longer has open.",
            holds: |s, _| !(s.is_quiet() && s.ask_shown) || s.ask_open,
        },
        Rule {
            name: "AskVisible",
            means: "Once every line has landed, an attached desktop shows each ask agy has open.",
            holds: |s, _| {
                let landed = s.out.is_empty() && s.bus.is_empty() && s.pipe.is_empty();
                !(s.view_live && landed && s.ask_open) || s.ask_shown
            },
        },
        Rule {
            name: "InterruptSafe",
            means: "Once all is quiet after a Stop, the turn is over everywhere and no ask is left on show.",
            holds: |s, _| {
                !(s.is_quiet() && s.interrupts > 0 && s.alive)
                    || (s.shows_idle() && s.driver_is_idle() && !s.ask_shown)
            },
        },
        Rule {
            name: "InterruptHonored",
            means: "A Stop reaches agy whenever agy runs a turn or is about to.",
            holds: |s, _| !s.dropped_stop,
        },
        Rule {
            name: "NoEarlyTurnEnd",
            means: "An end_turn never ends the turn while another prompt is active: agy goes on under that one.",
            holds: |s, _| {
                !s.bus.iter().any(|event| {
                    matches!(event, Event::TurnDone { how: Ended::Finished, still_active } if *still_active > 0)
                })
            },
        },
        Rule {
            name: "OwedSettles",
            means: "An owed echo is logged before the turn's end or the exit, so nothing sends its message again.",
            holds: |s, _| !(s.active.is_empty() || s.driver_ended) || s.owed_echoes.is_empty(),
        },
        Rule {
            name: "StoppedStaysStopped",
            means: "A request cut before it finished is never carried out by a prompt that does not say it was stopped.",
            holds: |s, _| !s.ran_stopped,
        },
        Rule {
            name: "NoteOncePerCut",
            means: "agy reads one note per cut; a prompt it fails after reading takes the note along when sent again.",
            holds: |s, _| s.notes <= s.interrupts + s.exits + s.prompt_errors,
        },
        Rule {
            name: "GoesOn",
            means: "Until all is quiet, something can happen that is neither a fault nor a person's doing, save answering an ask that is still open.",
            holds: |s, c| s.is_quiet() || s.goes_on(c),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        let from_agents: Messages = consts.from_agents.iter().copied().collect();
        from_agents
            .subsets()
            .filter(|told| !consts.every_sender_known || *told == from_agents)
            .map(|told_if_lost| Self {
                alive: true,
                busy: false,
                current: 0,
                pipe: Seq::default(),
                ask_open: false,
                asked: false,
                other_tools: 0,
                prompt_errors: 0,
                out: Seq::default(),
                next_id: 1,
                active: Seq::default(),
                held_back: Seq::default(),
                ask_pending: false,
                driver_ended: false,
                stdin_open: true,
                bus: Seq::default(),
                owed_echoes: Seq::default(),
                debt: Debt::None,
                live: true,
                procs: 1,
                exits: 0,
                in_turn: false,
                stored: Messages::NONE,
                ask_stored: false,
                stop_log: StopLog::default(),
                last_exit: None,
                in_flight: Messages::NONE,
                view_live: true,
                streaming: false,
                ask_shown: false,
                ask_clicked: false,
                chips: Default::default(),
                sends: Default::default(),
                held: Messages::NONE,
                resent: Messages::NONE,
                told_if_lost,
                accepted: Messages::NONE,
                failed: Messages::NONE,
                delivered: Default::default(),
                interrupts: 0,
                dropped_stop: false,
                left_open: Debt::None,
                would_leave_open: false,
                notes: 0,
                ran_stopped: false,
                flushed_into_end: false,
                restart_gave_up: false,
                dropped: Messages::NONE,
                resend_due: Messages::NONE,
                stop_pressed: false,
                checking: Messages::NONE,
                checked_procs: Default::default(),
                restarts: 0,
            })
            .collect()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        self.offer_client_steps(consts, out);
        self.offer_agent_steps(consts, out);
        self.offer_agy_steps(consts, out);
        self.offer_server_steps(consts, out);
        if self.is_quiet() {
            out.push(Action::Done);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        next.skip_idle_news(consts);
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        live.forget_settled_messages(consts);
        live.forget_settled_ask();
        live.forget_ended_driver();
        live.forget_last_launch(consts);
        live.forget_turn_ends(consts);
        live.renumber_prompts();
        if consts.typed.contains(&Message::Second) && live.second_goes_first() {
            live.swap_first_and_second();
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::ClientSend(..) => "you send a message",
            Action::ClientQueue(_) => "your message waits for agy to answer the stop",
            Action::ClientFlushMoving(_) => "the app sends what waited, while the session restarts",
            Action::Land(..) => "the send that waited out the restart reaches the server",
            Action::AgentCheck(_) => "an agent's send finds the session live",
            Action::AgentHold(..) => "the send records the message and hands it to the driver",
            Action::ClientAnswer { .. } => "you answer the ask",
            Action::AgentAnswer { .. } => "the agent that spawned it answers the ask",
            Action::Interrupt {
                from_this_desktop: true,
                ..
            } => "you press stop",
            Action::Interrupt { .. } => "someone else presses stop",
            Action::AgyRead { .. } => "agy reads a JSON-RPC request",
            Action::AgyReadLatePrompt => "agy runs a later prompt ahead of an earlier one",
            Action::AgyRefuseAfterAnswer => {
                "agy refuses a prompt written right after an ask answer as ask-open"
            }
            Action::AgyRefuseCancelling => {
                "agy refuses a prompt ahead of session/cancel as cancelling"
            }
            Action::AgyAsk => "agy asks for approval",
            Action::AgyOtherTool => "another tool call finishes",
            Action::AgyFinish => "agy finishes the turn",
            Action::AgyPromptErr => "agy fails the running prompt with an internal error",
            Action::AgyExit(Exit::Crashed) => "agy exits",
            Action::AgyExit(Exit::EndedByPerson) => "another client ends the session",
            Action::AgyExit(Exit::ServerStopped) => "the server stops agy",
            Action::AgyExit(Exit::Restarted) => "another client restarts the session",
            Action::DriverRead { .. } => "the server reads agy's output",
            Action::DriverStepEnds => "agy ends the reply it was writing",
            Action::Relay => "the server stores the event",
            Action::RelayResend(..) => "the server sends a dropped message again",
            Action::ClientReload => "the app reloads the transcript",
            Action::ClientRestart => "you reload the app window",
            Action::ClientResume => "you resume the session",
            Action::OtherRelaunch => "the other client's restart launches agy again",
            Action::ClientAttach => "the app attaches to the session again",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let agy = match (self.alive, self.ask_open, self.busy) {
            (false, ..) => "agy exited",
            (true, true, _) => "agy asks",
            (true, false, true) => "agy works",
            (true, false, false) => "agy idle",
        };
        let app = match (self.view_live, self.ask_shown, self.streaming) {
            (false, ..) => "the app shows it ended",
            (true, true, _) => "the app asks you",
            (true, false, true) => "the app shows working",
            (true, false, false) => "the app shows idle",
        };
        format!("{agy}, {app}")
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "RestartKeeps",
    "EndedStaysEnded",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
    "NoEarlyTurnEnd",
    "OwedSettles",
    "StoppedStaysStopped",
    "NoteOncePerCut",
    "GoesOn",
];

fn config(name: &'static str, consts: Consts) -> Box<dyn Check> {
    Box::new(Config::<AgyTurns> {
        name,
        consts,
        rules: RULES,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config(
            "AgyTurns",
            Consts {
                typed: &[Message::First],
                from_agents: &[Message::FromAgent],
                every_sender_known: false,
                asks: true,
                max_procs: 2,
                max_exits: 1,
                max_interrupts: 1,
                max_other_tools: 1,
                max_restarts: 1,
                max_prompt_errors: 1,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-stops",
            Consts {
                typed: &[Message::First, Message::Second, Message::OwnCommand],
                from_agents: &[],
                every_sender_known: false,
                asks: false,
                max_procs: 2,
                max_exits: 1,
                max_interrupts: 2,
                max_other_tools: 1,
                max_restarts: 0,
                max_prompt_errors: 1,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-steered",
            Consts {
                typed: &[Message::First, Message::Second],
                from_agents: &[Message::FromAgent],
                every_sender_known: false,
                asks: false,
                max_procs: 2,
                max_exits: 1,
                max_interrupts: 1,
                max_other_tools: 1,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-twice",
            Consts {
                typed: &[Message::First],
                from_agents: &[Message::FromAgent],
                every_sender_known: false,
                asks: true,
                max_procs: 3,
                max_exits: 2,
                max_interrupts: 0,
                max_other_tools: 0,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-agents",
            Consts {
                typed: &[Message::First],
                from_agents: &[Message::FromAgent, Message::FromOtherAgent],
                every_sender_known: true,
                asks: false,
                max_procs: 3,
                max_exits: 2,
                max_interrupts: 0,
                max_other_tools: 0,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-nosender",
            Consts {
                typed: &[],
                from_agents: &[Message::FromAgent, Message::FromOtherAgent],
                every_sender_known: false,
                asks: false,
                max_procs: 3,
                max_exits: 2,
                max_interrupts: 0,
                max_other_tools: 0,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-late",
            Consts {
                typed: &[Message::First],
                from_agents: &[Message::FromAgent],
                every_sender_known: false,
                asks: false,
                max_procs: 3,
                max_exits: 2,
                max_interrupts: 1,
                max_other_tools: 1,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: false,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-earlypublish",
            Consts {
                typed: &[Message::First],
                from_agents: &[Message::FromAgent],
                every_sender_known: false,
                asks: false,
                max_procs: 3,
                max_exits: 2,
                max_interrupts: 1,
                max_other_tools: 1,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: true,
                pace_prompts: true,
            },
        ),
        config(
            "AgyTurns-unpaced",
            Consts {
                typed: &[Message::First, Message::Second],
                from_agents: &[],
                every_sender_known: false,
                asks: false,
                max_procs: 2,
                max_exits: 1,
                max_interrupts: 0,
                max_other_tools: 0,
                max_restarts: 0,
                max_prompt_errors: 0,
                publish_before_relaunch_settles: false,
                pace_prompts: false,
            },
        ),
    ]
}
