use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

const COMPOSER: usize = 2;
const MESSAGES: usize = 3;
const ASKS: usize = 2;
const AGENT_MESSAGE: u8 = COMPOSER as u8;
const NO_MORE_SENDS: u8 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Consts {
    composer: u8,
    agent: bool,
    asks: u8,
    max_processes: u8,
    max_unread_stops: usize,
    sends_now: bool,
    claude_may_open_the_first_turn: bool,
    max_context_changes: u8,
    max_timeouts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ToClaude {
    Message(u8),
    Now(u8),
    Answer(u8),
    Interrupt { sent_before: [bool; MESSAGES] },
    ReadContext { request: u8 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum FromClaude {
    #[default]
    Result,
    OwnTurn,
    Started(u8),
    Ask(u8),
    Cancel(u8),
    ToolResult(u8),
    Usage(u8),
    Compacted(u8),
    Context {
        request: u8,
        holds: u8,
    },
    Eof,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Broadcast {
    #[default]
    TurnDone,
    Relaunched,
    Echo(u8),
    Read(u8),
    Declined(u8),
    Ask(u8),
    Resolved(u8),
    ToolResult(u8),
    Usage(u8),
    Compacted(u8),
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Heard {
    Nothing,
    OnlyItsOwnTurn,
    AFrameOfOurs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Chip {
    None,
    Delivered,
    Unechoed,
    Queued,
    Returned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum AtClaude {
    Unasked,
    Open,
    ToolRuns,
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Card {
    Closed,
    Open,
    Answered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Ask {
    at_claude: AtClaude,
    pending: bool,
    stored: bool,
    card: Card,
    resolutions: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Message {
    accepted: bool,
    failed: bool,
    stored: bool,
    delivered: u8,
    sends: u8,
    chip: Chip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Held {
    No,
    Yes,
    Resent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct AgentCopy {
    held: Held,
    has_a_sender: bool,
    shown_unread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Claude {
    alive: bool,
    busy: bool,
    opened_a_turn: bool,
    stdin: Seq<ToClaude, 10>,
    queue: Seq<u8, { 2 * MESSAGES }>,
    stdout: Seq<FromClaude, 16>,
    context: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Driver {
    busy: bool,
    heard: Heard,
    waiting: Seq<u8, MESSAGES>,
    stdin_open: bool,
    bus: Seq<Broadcast, 16>,
    ended: bool,
    now: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Server {
    live: bool,
    processes: u8,
    in_turn: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Desktop {
    live: bool,
    streaming: bool,
    stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Meter {
    asking: u8,
    reply: u8,
    outdated: bool,
    again: bool,
    called: bool,
    held: u8,
    floor: u8,
    last_heard: u8,
    timeouts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionTurns {
    claude: Claude,
    driver: Driver,
    server: Server,
    desktop: Desktop,
    messages: [Message; MESSAGES],
    agent_copy: AgentCopy,
    asks: [Ask; ASKS],
    meter: Meter,
    dropped_stop: bool,
    cut_own_answer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stdin {
    StaysOpen,
    Closes,
}

#[derive(Clone, Copy, Debug)]
pub enum ContextChange {
    Usage,
    Growth,
    Compaction,
}

#[derive(Clone, Copy, Debug)]
pub enum FirstAsk {
    Older,
    Newer,
}

#[derive(Clone, Copy, Debug)]
pub enum Act {
    ClientSend(u8),
    ClientNow(u8),
    DriverNow,
    AgentSend {
        has_a_sender: bool,
    },
    ClientAnswer(u8),
    AgentAnswer(u8),
    Interrupt {
        by_the_composer: bool,
        first: FirstAsk,
    },
    ContextAnswered,
    ContextTimesOut,
    Relay,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Writes(Act, Stdin),
    ClientNowWaiting(u8),
    ClientWithdraw(u8),
    ClaudeRead(FirstAsk),
    ClaudeReadContext,
    ClaudeContext(ContextChange),
    ClaudeAsk(u8),
    ClaudeTakeQueued,
    ClaudeRemoteAnswer { ask: u8, allowed: bool },
    ClaudeToolDone(u8),
    ClaudeFinish,
    ClaudeStartQueued,
    ClaudeOpensOwn,
    ClaudeExit,
    DriverRead,
    DriverReadContext,
    ClientReload,
    ClientRestart,
    ClientResume,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Taken,
    Refused,
    NoDriver,
}

impl Default for ToClaude {
    fn default() -> Self {
        Self::Message(0)
    }
}

impl FirstAsk {
    const EITHER: [Self; 2] = [Self::Older, Self::Newer];

    fn order(self) -> [u8; ASKS] {
        match self {
            Self::Older => [0, 1],
            Self::Newer => [1, 0],
        }
    }
}

impl Ask {
    const UNASKED: Self = Self {
        at_claude: AtClaude::Unasked,
        pending: false,
        stored: false,
        card: Card::Closed,
        resolutions: 0,
    };

    fn opens_on_a_refold(&self) -> bool {
        self.pending && self.stored
    }

    fn refold(&mut self, live: bool) {
        self.card = if live && self.opens_on_a_refold() {
            Card::Open
        } else {
            Card::Closed
        };
    }

    fn is_shown_open(&self) -> bool {
        self.card != Card::Closed
    }

    fn waits_at_claude(&self) -> bool {
        self.at_claude == AtClaude::Open
    }
}

impl Message {
    const UNSENT: Self = Self {
        accepted: false,
        failed: false,
        stored: false,
        delivered: 0,
        sends: 0,
        chip: Chip::None,
    };

    fn hand_back(&mut self, stopped: bool) {
        if matches!(self.chip, Chip::Delivered | Chip::Unechoed) {
            self.chip = if stopped {
                Chip::Returned
            } else {
                Chip::Queued
            };
        }
    }
}

impl AgentCopy {
    const NONE: Self = Self {
        held: Held::No,
        has_a_sender: false,
        shown_unread: false,
    };
}

impl Driver {
    fn idle(&self) -> bool {
        !self.busy && self.waiting.is_empty()
    }

    fn disarm(&mut self, message: u8) {
        self.now = self.now.filter(|now| *now != message);
    }

    fn take(&mut self, message: u8) -> bool {
        self.disarm(message);
        let waited = self.waiting.has(&message);
        self.waiting.retain(|waiting| *waiting != message);
        waited
    }
}

fn composer(consts: &Consts) -> std::ops::Range<u8> {
    0..consts.composer
}

fn agent(consts: &Consts) -> Option<u8> {
    consts.agent.then_some(AGENT_MESSAGE)
}

fn messages(consts: &Consts) -> impl Iterator<Item = u8> {
    composer(consts).chain(agent(consts))
}

impl SessionTurns {
    fn ask(&mut self, ask: u8) -> &mut Ask {
        &mut self.asks[usize::from(ask)]
    }

    fn message(&mut self, message: u8) -> &mut Message {
        &mut self.messages[usize::from(message)]
    }

    fn asks_where(&self, is: impl Fn(&Ask) -> bool) -> impl Iterator<Item = u8> {
        (0..)
            .zip(self.asks)
            .filter(move |(_, ask)| is(ask))
            .map(|(id, _)| id)
    }

    fn shows_an_open_ask(&self) -> bool {
        self.asks.iter().any(Ask::is_shown_open)
    }

    fn may_resume(&self, consts: &Consts) -> bool {
        self.server.processes < consts.max_processes
    }

    fn write(&mut self, line: ToClaude, stdin: Stdin) -> Option<()> {
        match (self.driver.stdin_open, self.claude.alive, stdin) {
            (false, ..) | (true, true, Stdin::Closes) => None,
            (true, true, Stdin::StaysOpen) => {
                self.claude.stdin.push(line);
                Some(())
            }
            (true, false, stdin) => {
                self.driver.stdin_open = stdin == Stdin::StaysOpen;
                Some(())
            }
        }
    }

    fn write_if_it_reaches_claude(&mut self, line: ToClaude) {
        if self.claude.alive {
            self.claude.stdin.push(line);
        }
    }

    fn echo_or_hold(&mut self, message: u8) {
        if self.driver.idle() || self.driver.heard == Heard::OnlyItsOwnTurn {
            self.driver.busy = true;
            self.driver.bus.push(Broadcast::Echo(message));
            self.agent_copy.shown_unread |= message == AGENT_MESSAGE;
        } else {
            self.driver.waiting.push(message);
        }
    }

    fn send(&mut self, message: u8, stdin: Stdin) -> Option<Sent> {
        let unwritten = |sent| (stdin == Stdin::StaysOpen).then_some(sent);
        if !self.server.live || self.driver.ended {
            return unwritten(Sent::NoDriver);
        }
        let boots = !self.driver.idle() && self.driver.heard == Heard::Nothing;
        self.echo_or_hold(message);
        if boots {
            unwritten(Sent::Taken)
        } else if self.driver.stdin_open {
            self.write(ToClaude::Message(message), stdin)?;
            Some(Sent::Taken)
        } else {
            self.driver.take(message);
            self.agent_copy.shown_unread &= message != AGENT_MESSAGE;
            unwritten(Sent::Refused)
        }
    }

    fn broadcast_read(&mut self) {
        if std::mem::take(&mut self.agent_copy.shown_unread) {
            self.driver.bus.push(Broadcast::Read(AGENT_MESSAGE));
        }
    }

    fn client_send(&mut self, message: u8, stdin: Stdin) -> Option<()> {
        let Message { chip, sends, .. } = *self.message(message);
        let first = chip == Chip::None && sends == 0;
        let flushed = chip == Chip::Queued && sends < NO_MORE_SENDS && !self.desktop.streaming;
        if !self.desktop.live || self.shows_an_open_ask() || !(first || flushed) {
            return None;
        }
        let steers = self.desktop.streaming && first;
        let sent = self.send(message, stdin)?;
        self.desktop.streaming |= sent == Sent::Taken;
        self.desktop.stopped = false;
        let taken = if steers {
            Chip::Delivered
        } else {
            Chip::Unechoed
        };
        self.settle_send(message, sent, taken);
        Some(())
    }

    fn settle_send(&mut self, message: u8, sent: Sent, taken: Chip) {
        let message = self.message(message);
        message.sends += 1;
        message.accepted |= sent == Sent::Taken;
        message.failed |= sent == Sent::Refused;
        message.chip = match sent {
            Sent::Taken => taken,
            Sent::NoDriver => Chip::Queued,
            Sent::Refused => Chip::None,
        };
    }

    fn client_now(&mut self, message: u8, stdin: Stdin) -> Option<()> {
        let Message { chip, sends, .. } = *self.message(message);
        let shows_a_turn = self.desktop.streaming || self.shows_an_open_ask();
        if !self.desktop.live || sends > 0 || chip != Chip::None || !shows_a_turn {
            return None;
        }
        let was_idle = self.driver.idle();
        let sent = self.send(message, stdin)?;
        if sent == Sent::Taken && !was_idle {
            self.driver.now = Some(message);
        }
        self.desktop.stopped = false;
        self.settle_send(message, sent, Chip::Delivered);
        Some(())
    }

    fn client_withdraw(&mut self, message: u8) -> Option<()> {
        let unwritten = self.driver.waiting.has(&message)
            && self.driver.heard == Heard::Nothing
            && self.desktop.live
            && self.server.live
            && self.message(message).chip == Chip::Delivered;
        unwritten.then(|| {
            self.driver.take(message);
            self.message(message).chip = Chip::Returned;
        })
    }

    fn driver_now(&mut self, stdin: Stdin) -> Option<()> {
        if !self.server.live || self.driver.heard == Heard::Nothing {
            return None;
        }
        let message = self.driver.now.take()?;
        self.write(ToClaude::Now(message), stdin)
    }

    fn agent_send(&mut self, has_a_sender: bool, stdin: Stdin) -> Option<()> {
        let Message {
            accepted, failed, ..
        } = *self.message(AGENT_MESSAGE);
        if accepted || failed {
            return None;
        }
        match self.send(AGENT_MESSAGE, stdin)? {
            Sent::Taken => {
                self.message(AGENT_MESSAGE).accepted = true;
                self.agent_copy.held = Held::Yes;
                self.agent_copy.has_a_sender = has_a_sender;
            }
            Sent::Refused => self.message(AGENT_MESSAGE).failed = true,
            Sent::NoDriver => return None,
        }
        Some(())
    }

    fn resolve(&mut self, ask: u8) {
        if std::mem::take(&mut self.ask(ask).pending) {
            self.driver.bus.push(Broadcast::Resolved(ask));
        }
    }

    fn answer(&mut self, ask: u8, stdin: Stdin) -> Option<()> {
        if !self.server.live {
            return None;
        }
        self.write(ToClaude::Answer(ask), stdin)?;
        self.resolve(ask);
        Some(())
    }

    fn interrupt(&mut self, by_the_composer: bool, first: FirstAsk, stdin: Stdin) -> Option<()> {
        if !self.server.live {
            return None;
        }
        let sent_before =
            std::array::from_fn(|message| self.claude.stdin.has(&ToClaude::Message(message as u8)));
        self.write(ToClaude::Interrupt { sent_before }, stdin)?;
        self.driver.now = None;
        if self.agent_copy.has_a_sender && self.agent_copy.shown_unread {
            self.broadcast_read();
            self.message(AGENT_MESSAGE).failed = true;
        }
        for ask in first.order() {
            if self.ask(ask).pending {
                self.resolve(ask);
                self.write_if_it_reaches_claude(ToClaude::Answer(ask));
            }
        }
        self.desktop.stopped |= by_the_composer;
        Some(())
    }

    fn claude_starts(&mut self, message: u8) {
        self.message(message).delivered += 1;
        self.claude.stdout.push(FromClaude::Started(message));
    }

    fn open_turn(&mut self) {
        self.claude.busy = true;
        self.claude.opened_a_turn = true;
    }

    fn cut_turn(&mut self, first: FirstAsk) {
        self.claude.busy = false;
        for ask in first.order() {
            if self.ask(ask).waits_at_claude() {
                self.claude
                    .stdout
                    .extend([FromClaude::Cancel(ask), FromClaude::ToolResult(ask)]);
            }
        }
        for ask in first.order() {
            if self.ask(ask).at_claude == AtClaude::ToolRuns {
                self.claude.stdout.push(FromClaude::ToolResult(ask));
            }
        }
        self.settle_asks_at_claude();
        self.claude.stdout.push(FromClaude::Result);
    }

    fn settle_asks_at_claude(&mut self) {
        for ask in &mut self.asks {
            if ask.at_claude != AtClaude::Unasked {
                ask.at_claude = AtClaude::Settled;
            }
        }
    }

    fn settle_ask_at_claude(&mut self, ask: u8) {
        self.ask(ask).at_claude = AtClaude::Settled;
        self.claude.stdout.push(FromClaude::ToolResult(ask));
    }

    fn stops_wait_no_more_for(&mut self, message: u8) {
        for line in self.claude.stdin.as_mut_slice() {
            if let ToClaude::Interrupt { sent_before } = line {
                sent_before[usize::from(message)] = false;
            }
        }
    }

    fn skip_answers_to_settled_asks(&mut self) {
        let asks = self.asks;
        let waits = |ask: &u8| asks[usize::from(*ask)].waits_at_claude();
        self.claude
            .stdin
            .retain(|line| !matches!(line, ToClaude::Answer(ask) if !waits(ask)));
    }

    fn claude_read(&mut self, first: FirstAsk) -> Option<()> {
        match self.claude.stdin.pop()? {
            ToClaude::ReadContext { .. } => return None,
            ToClaude::Message(message) => {
                self.stops_wait_no_more_for(message);
                if self.claude.busy {
                    self.claude.queue.push(message);
                } else {
                    self.open_turn();
                    self.claude_starts(message);
                }
            }
            ToClaude::Interrupt { .. } if self.claude.busy => self.cut_turn(first),
            ToClaude::Interrupt { sent_before } => {
                let overtaken = |line: &ToClaude| matches!(line, ToClaude::Message(message) if sent_before[usize::from(*message)]);
                self.dropped_stop |= self.claude.stdin.iter().any(overtaken);
            }
            ToClaude::Now(message) => {
                if self.claude.busy && self.claude.queue.has(&message) {
                    self.cut_own_answer |= self.message(message).delivered > 0;
                    self.cut_turn(first);
                }
            }
            ToClaude::Answer(ask) => {
                if self.ask(ask).waits_at_claude() {
                    self.settle_ask_at_claude(ask);
                }
            }
        }
        Some(())
    }

    fn claude_read_context(&mut self) -> Option<()> {
        match self.claude.stdin.pop()? {
            ToClaude::ReadContext { request } => {
                self.claude.stdout.push(FromClaude::Context {
                    request,
                    holds: self.claude.context,
                });
                Some(())
            }
            _ => None,
        }
    }

    fn change_context(&mut self, change: ContextChange) {
        let claude = &mut self.claude;
        claude.context += 1;
        match change {
            ContextChange::Usage => claude.stdout.push(FromClaude::Usage(claude.context)),
            ContextChange::Compaction => claude.stdout.push(FromClaude::Compacted(claude.context)),
            ContextChange::Growth => {}
        }
    }

    fn claude_exit(&mut self) {
        self.claude.alive = false;
        self.claude.busy = false;
        self.claude.stdin.clear();
        self.claude.queue.clear();
        self.claude.stdout.push(FromClaude::Eof);
        self.settle_asks_at_claude();
    }

    fn write_what_waited(&mut self) {
        for message in self.driver.waiting.iter() {
            if self.claude.alive {
                self.claude.stdin.push(ToClaude::Message(*message));
            }
        }
    }

    fn guess_reads(&mut self) {
        if self.driver.heard == Heard::OnlyItsOwnTurn {
            self.broadcast_read();
        }
    }

    fn driver_reads_own_turn(&mut self) {
        self.driver.busy = true;
        if self.driver.heard != Heard::Nothing {
            return self.guess_reads();
        }
        self.write_what_waited();
        self.driver.heard = Heard::OnlyItsOwnTurn;
        let waited = std::mem::take(&mut self.driver.waiting);
        self.driver
            .bus
            .extend(waited.iter().copied().map(Broadcast::Echo));
        self.agent_copy.shown_unread |= waited.has(&AGENT_MESSAGE);
    }

    fn driver_reads_started(&mut self, message: u8) {
        self.driver.busy = true;
        if self.driver.take(message) {
            self.driver.bus.push(Broadcast::Echo(message));
            self.agent_copy.shown_unread |= message == AGENT_MESSAGE;
        }
        if message == AGENT_MESSAGE {
            self.broadcast_read();
        }
        if self.driver.heard == Heard::Nothing {
            self.write_what_waited();
        }
        self.driver.heard = Heard::AFrameOfOurs;
    }

    fn driver_reads_eof(&mut self) {
        let waited = std::mem::take(&mut self.driver.waiting);
        self.driver
            .bus
            .extend(waited.iter().copied().map(Broadcast::Declined));
        self.driver.bus.push(Broadcast::Exited);
        self.driver.ended = true;
        self.driver.now = None;
    }

    fn driver_read(&mut self) -> Option<()> {
        match self.claude.stdout.pop()? {
            FromClaude::Context { .. } => return None,
            FromClaude::OwnTurn => self.driver_reads_own_turn(),
            FromClaude::Started(message) => self.driver_reads_started(message),
            FromClaude::Result => {
                self.guess_reads();
                self.driver.busy = false;
                self.driver.bus.push(Broadcast::TurnDone);
                self.driver.now = None;
            }
            FromClaude::Usage(context) => {
                self.guess_reads();
                self.driver.bus.push(Broadcast::Usage(context));
            }
            FromClaude::Compacted(context) => self.driver.bus.push(Broadcast::Compacted(context)),
            FromClaude::Ask(ask) => {
                self.guess_reads();
                self.ask(ask).pending = true;
                self.driver.bus.push(Broadcast::Ask(ask));
            }
            FromClaude::Cancel(ask) => self.resolve(ask),
            FromClaude::ToolResult(ask) => self.driver.bus.push(Broadcast::ToolResult(ask)),
            FromClaude::Eof => self.driver_reads_eof(),
        }
        Some(())
    }

    fn driver_read_context(&mut self) -> Option<()> {
        match self.claude.stdout.pop()? {
            FromClaude::Context { request, holds } => {
                if request == self.meter.asking {
                    self.meter.reply = holds;
                }
                Some(())
            }
            _ => None,
        }
    }

    fn measure(&mut self, stdin: Stdin) -> Option<()> {
        if self.meter.called && self.meter.asking == 0 && self.driver.stdin_open {
            let request = self.meter.timeouts + 1;
            self.meter.asking = request;
            self.meter.again = false;
            return self.write(ToClaude::ReadContext { request }, stdin);
        }
        if self.meter.called {
            if self.meter.asking == 0 {
                self.meter.held = 0;
            } else {
                self.meter.again = true;
            }
        }
        (stdin == Stdin::StaysOpen).then_some(())
    }

    fn settle_context(&mut self, holds: u8, stdin: Stdin) -> Option<()> {
        let owes_another = self.meter.again || self.meter.outdated;
        self.meter.reply = 0;
        self.meter.outdated = false;
        self.meter.asking = 0;
        self.meter.again = false;
        self.meter.held = holds;
        if owes_another {
            self.measure(stdin)
        } else {
            (stdin == Stdin::StaysOpen).then_some(())
        }
    }

    fn context_answered(&mut self, stdin: Stdin) -> Option<()> {
        let holds = match (self.meter.reply, self.meter.outdated) {
            (0, _) => return None,
            (_, true) => 0,
            (reply, false) => reply,
        };
        self.settle_context(holds, stdin)
    }

    fn context_times_out(&mut self, consts: &Consts, stdin: Stdin) -> Option<()> {
        let waits = self.meter.asking != 0 && self.meter.reply == 0;
        if !waits || self.meter.timeouts >= consts.max_timeouts {
            return None;
        }
        self.meter.timeouts += 1;
        self.settle_context(0, stdin)
    }

    fn meter_hears(&mut self, event: Broadcast, stdin: Stdin) -> Option<()> {
        let meter = &mut self.meter;
        match event {
            Broadcast::Usage(context) => {
                meter.called = true;
                meter.last_heard = context;
                return self.measure(stdin);
            }
            Broadcast::TurnDone => return self.measure(stdin),
            Broadcast::Compacted(context) => {
                meter.called = false;
                meter.last_heard = context;
                meter.floor = context;
                meter.outdated = meter.asking != 0;
                meter.held = 0;
            }
            Broadcast::Exited => {
                if meter.asking != 0 {
                    meter.held = 0;
                }
                meter.called = false;
                meter.outdated = false;
                meter.reply = 0;
                meter.asking = 0;
                meter.again = false;
            }
            _ => {}
        }
        (stdin == Stdin::StaysOpen).then_some(())
    }

    fn server_exited(&mut self) {
        self.server.in_turn = false;
        self.server.live = false;
        self.driver.bus.clear();
        if self.agent_copy.held != Held::No && self.agent_copy.has_a_sender {
            self.agent_copy.held = Held::No;
            self.message(AGENT_MESSAGE).failed = true;
        }
    }

    fn desktop_exited(&mut self) {
        self.desktop.streaming = false;
        self.desktop.live = false;
        self.asks.iter_mut().for_each(|ask| ask.card = Card::Closed);
        let stopped = self.desktop.stopped;
        self.messages
            .iter_mut()
            .for_each(|message| message.hand_back(stopped));
    }

    fn relay(&mut self, stdin: Stdin) -> Option<()> {
        let event = self.driver.bus.pop()?;
        match event {
            Broadcast::Echo(message) => {
                self.server.in_turn = true;
                self.desktop.streaming = true;
                let message = self.message(message);
                message.stored = true;
                message.chip = Chip::None;
            }
            Broadcast::Ask(ask) => {
                self.desktop.streaming = true;
                self.ask(ask).stored = true;
                self.ask(ask).card = Card::Open;
            }
            Broadcast::ToolResult(ask) => {
                self.desktop.streaming |= self.ask(ask).is_shown_open();
                self.ask(ask).card = Card::Closed;
            }
            Broadcast::Resolved(ask) => {
                self.ask(ask).resolutions += 1;
                self.ask(ask).card = Card::Closed;
            }
            Broadcast::Read(_) => self.agent_copy.held = Held::No,
            Broadcast::Declined(message) => {
                let stopped = self.desktop.stopped;
                self.message(message).hand_back(stopped);
            }
            Broadcast::TurnDone => {
                self.server.in_turn = false;
                self.desktop.streaming = false;
            }
            Broadcast::Exited => {
                self.server_exited();
                self.desktop_exited();
            }
            Broadcast::Relaunched | Broadcast::Usage(_) | Broadcast::Compacted(_) => {}
        }
        self.meter_hears(event, stdin)
    }

    fn client_reload(&mut self) {
        self.asks.iter_mut().for_each(|ask| ask.refold(true));
        self.desktop.streaming = self.server.in_turn && !self.shows_an_open_ask();
    }

    fn client_restart(&mut self) {
        let live = self.server.live;
        self.desktop.live = live;
        self.desktop.streaming = live && self.server.in_turn;
        self.asks.iter_mut().for_each(|ask| ask.refold(live));
    }

    fn client_resume(&mut self) {
        let resends = self.agent_copy.held == Held::Yes;
        let again = resends.then_some(AGENT_MESSAGE);
        if self.agent_copy.held == Held::Resent && self.agent_copy.has_a_sender {
            self.message(AGENT_MESSAGE).failed = true;
        }
        self.claude.alive = true;
        self.claude.stdin = again.into_iter().map(ToClaude::Message).collect();
        self.driver = Driver {
            busy: resends,
            heard: Heard::Nothing,
            waiting: Seq::default(),
            stdin_open: true,
            bus: std::iter::once(Broadcast::Relaunched)
                .chain(again.map(Broadcast::Echo))
                .collect(),
            ended: false,
            now: None,
        };
        self.asks.iter_mut().for_each(|ask| ask.pending = false);
        self.server.live = true;
        self.server.processes += 1;
        self.agent_copy.shown_unread = resends;
        self.agent_copy.held = if resends { Held::Resent } else { Held::No };
        self.desktop.live = true;
        self.meter = Meter {
            asking: 0,
            reply: 0,
            outdated: false,
            again: false,
            called: false,
            ..self.meter
        };
    }

    fn act(&mut self, consts: &Consts, act: Act, stdin: Stdin) -> Option<()> {
        match act {
            Act::ClientSend(message) => self.client_send(message, stdin),
            Act::ClientNow(message) => self.client_now(message, stdin),
            Act::DriverNow => self.driver_now(stdin),
            Act::AgentSend { has_a_sender } => self.agent_send(has_a_sender, stdin),
            Act::ClientAnswer(ask) => {
                self.ask(ask).card = Card::Answered;
                self.answer(ask, stdin)
            }
            Act::AgentAnswer(ask) => self.answer(ask, stdin),
            Act::Interrupt {
                by_the_composer,
                first,
            } => self.interrupt(by_the_composer, first, stdin),
            Act::ContextAnswered => self.context_answered(stdin),
            Act::ContextTimesOut => self.context_times_out(consts, stdin),
            Act::Relay => self.relay(stdin),
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Writes(act, stdin) => self.act(consts, act, stdin)?,
            Action::ClientNowWaiting(message) => self.driver.now = Some(message),
            Action::ClientWithdraw(message) => self.client_withdraw(message)?,
            Action::ClaudeRead(first) => self.claude_read(first)?,
            Action::ClaudeReadContext => self.claude_read_context()?,
            Action::ClaudeContext(change) => self.change_context(change),
            Action::ClaudeAsk(ask) => {
                self.ask(ask).at_claude = AtClaude::Open;
                self.claude.stdout.push(FromClaude::Ask(ask));
            }
            Action::ClaudeTakeQueued => {
                let message = self.claude.queue.pop()?;
                self.claude_starts(message);
            }
            Action::ClaudeRemoteAnswer { ask, allowed } => {
                self.claude.stdout.push(FromClaude::Cancel(ask));
                if allowed {
                    self.ask(ask).at_claude = AtClaude::ToolRuns;
                } else {
                    self.settle_ask_at_claude(ask);
                }
            }
            Action::ClaudeToolDone(ask) => self.settle_ask_at_claude(ask),
            Action::ClaudeFinish => {
                self.claude.busy = false;
                self.claude.stdout.push(FromClaude::Result);
            }
            Action::ClaudeStartQueued => {
                let message = self.claude.queue.pop()?;
                self.open_turn();
                self.claude_starts(message);
            }
            Action::ClaudeOpensOwn => {
                self.open_turn();
                self.claude.stdout.push(FromClaude::OwnTurn);
            }
            Action::ClaudeExit => self.claude_exit(),
            Action::DriverRead => self.driver_read()?,
            Action::DriverReadContext => self.driver_read_context()?,
            Action::ClientReload => self.client_reload(),
            Action::ClientRestart => self.client_restart(),
            Action::ClientResume => self.client_resume(),
            Action::Done => {}
        }
        Some(())
    }

    fn is_quiet(&self) -> bool {
        self.claude.stdout.is_empty()
            && self.driver.bus.is_empty()
            && !self.claude.busy
            && self.claude.stdin.is_empty()
            && self.claude.queue.is_empty()
    }

    fn on_its_way(&self, message: u8) -> bool {
        self.claude.stdin.has(&ToClaude::Message(message))
            || self.claude.queue.has(&message)
            || self.driver.bus.has(&Broadcast::Echo(message))
    }

    fn is_the_composers(message: u8) -> bool {
        usize::from(message) < COMPOSER
    }

    fn kept_for_good(&self, consts: &Consts, id: u8) -> bool {
        let message = &self.messages[usize::from(id)];
        let shown_is_enough = Self::is_the_composers(id) || consts.claude_may_open_the_first_turn;
        message.delivered > 0 || message.failed || (message.stored && shown_is_enough)
    }

    fn kept(&self, consts: &Consts, id: u8) -> bool {
        let held = id == AGENT_MESSAGE
            && self.agent_copy.held != Held::No
            && !(self.is_quiet() && self.server.live);
        !self.messages[usize::from(id)].accepted
            || self.kept_for_good(consts, id)
            || self.on_its_way(id)
            || self.messages[usize::from(id)].chip != Chip::None
            || held
    }

    fn shown_and_unread(&self, message: u8) -> bool {
        self.claude.stdin.has(&ToClaude::Message(message))
            && (self.messages[usize::from(message)].stored
                || self.driver.bus.has(&Broadcast::Echo(message)))
    }

    fn may_be_taken_in(&self, message: u8) -> bool {
        let may_be_sent = if Self::is_the_composers(message) {
            self.messages[usize::from(message)].sends < NO_MORE_SENDS
        } else {
            self.agent_copy.held != Held::No
        };
        may_be_sent
            || self.claude.stdin.has(&ToClaude::Message(message))
            || self.claude.queue.has(&message)
            || self.driver.waiting.has(&message)
    }

    fn forget_a_kept_message(&mut self, consts: &Consts, id: u8) {
        let kept = self.kept_for_good(consts, id);
        let waits = self.driver.waiting.has(&id);
        let message = self.message(id);
        message.accepted |= kept;
        message.failed |= kept;
        if Self::is_the_composers(id) {
            if message.sends > 0 && matches!(message.chip, Chip::None | Chip::Returned) {
                message.sends = NO_MORE_SENDS;
            }
            let withdrawable = message.chip == Chip::Delivered && waits;
            if message.sends == NO_MORE_SENDS && kept && !withdrawable {
                message.chip = Chip::None;
            }
        }
        let sent_once = self.message(id).delivered <= 1;
        if kept && sent_once && !self.may_be_taken_in(id) {
            self.message(id).delivered = 0;
            self.message(id).stored = false;
        }
    }

    fn forget_the_agents_copy(&mut self, consts: &Consts) {
        if self.agent_copy.held == Held::No {
            self.agent_copy.has_a_sender = false;
        } else if !self.may_resume(consts) {
            self.agent_copy.held = Held::Yes;
        }
    }

    fn forget_a_closed_ask(&mut self, id: u8, may_ask: bool) {
        let may_resolve = self.ask(id).pending
            || self.driver.bus.has(&Broadcast::Resolved(id))
            || self.claude.stdout.has(&FromClaude::Ask(id));
        let live = self.server.live;
        let ask = self.ask(id);
        ask.pending &= live;
        ask.stored &= ask.pending;
        if !may_resolve && ask.resolutions <= 1 {
            ask.resolutions = 0;
        }
        if ask.at_claude == AtClaude::Unasked && !may_ask {
            ask.at_claude = AtClaude::Settled;
        }
    }

    fn forget_an_ended_process(&mut self, consts: &Consts) {
        if self.driver.ended {
            self.driver.busy = false;
            self.driver.heard = Heard::AFrameOfOurs;
            self.agent_copy.shown_unread = false;
        }
        self.driver.stdin_open &= self.server.live;
        self.claude.opened_a_turn |= !consts.claude_may_open_the_first_turn
            || (!self.claude.alive && !self.may_resume(consts));
    }

    fn put_asks_in_order(&mut self) {
        if self.trace_of_ask(0) > self.trace_of_ask(1) {
            self.asks.swap(0, 1);
            let other = |ask: &mut u8| *ask = 1 - *ask;
            for line in self.claude.stdin.as_mut_slice() {
                if let ToClaude::Answer(ask) = line {
                    other(ask);
                }
            }
            for line in self.claude.stdout.as_mut_slice() {
                if let FromClaude::Ask(ask)
                | FromClaude::Cancel(ask)
                | FromClaude::ToolResult(ask) = line
                {
                    other(ask);
                }
            }
            for event in self.driver.bus.as_mut_slice() {
                if let Broadcast::Ask(ask) | Broadcast::Resolved(ask) | Broadcast::ToolResult(ask) =
                    event
                {
                    other(ask);
                }
            }
        }
    }

    fn trace_of_ask(&self, id: u8) -> (Ask, [u32; 3]) {
        let stdin = trace(&self.claude.stdin, |line| {
            u32::from(*line == ToClaude::Answer(id))
        });
        let stdout = trace(&self.claude.stdout, |line| match line {
            FromClaude::Ask(ask) if *ask == id => 1,
            FromClaude::Cancel(ask) if *ask == id => 2,
            FromClaude::ToolResult(ask) if *ask == id => 3,
            _ => 0,
        });
        let bus = trace(&self.driver.bus, |event| match event {
            Broadcast::Ask(ask) if *ask == id => 1,
            Broadcast::Resolved(ask) if *ask == id => 2,
            Broadcast::ToolResult(ask) if *ask == id => 3,
            _ => 0,
        });
        (self.asks[usize::from(id)], [stdin, stdout, bus])
    }

    fn put_composer_messages_in_order(&mut self) {
        if self.trace_of_message(0) > self.trace_of_message(1) {
            self.messages.swap(0, 1);
            let other = |message: &mut u8| {
                if Self::is_the_composers(*message) {
                    *message = 1 - *message;
                }
            };
            for line in self.claude.stdin.as_mut_slice() {
                match line {
                    ToClaude::Message(message) | ToClaude::Now(message) => other(message),
                    ToClaude::Interrupt { sent_before } => sent_before.swap(0, 1),
                    ToClaude::Answer(_) | ToClaude::ReadContext { .. } => {}
                }
            }
            self.claude.queue.as_mut_slice().iter_mut().for_each(other);
            for line in self.claude.stdout.as_mut_slice() {
                if let FromClaude::Started(message) = line {
                    other(message);
                }
            }
            self.driver
                .waiting
                .as_mut_slice()
                .iter_mut()
                .for_each(other);
            self.driver.now.iter_mut().for_each(other);
            for event in self.driver.bus.as_mut_slice() {
                if let Broadcast::Echo(message)
                | Broadcast::Read(message)
                | Broadcast::Declined(message) = event
                {
                    other(message);
                }
            }
        }
    }

    fn trace_of_message(&self, id: u8) -> (Message, [u32; 5], bool) {
        let stdin = trace(&self.claude.stdin, |line| match line {
            ToClaude::Message(message) if *message == id => 1,
            ToClaude::Now(message) if *message == id => 2,
            ToClaude::Interrupt { sent_before } if sent_before[usize::from(id)] => 3,
            _ => 0,
        });
        let queue = trace(&self.claude.queue, |message| u32::from(*message == id));
        let stdout = trace(&self.claude.stdout, |line| {
            u32::from(*line == FromClaude::Started(id))
        });
        let waiting = trace(&self.driver.waiting, |message| u32::from(*message == id));
        let bus = trace(&self.driver.bus, |event| match event {
            Broadcast::Echo(message) if *message == id => 1,
            Broadcast::Declined(message) if *message == id => 2,
            _ => 0,
        });
        (
            self.messages[usize::from(id)],
            [stdin, queue, stdout, waiting, bus],
            self.driver.now == Some(id),
        )
    }

    fn writing_acts(&self, consts: &Consts, out: &mut Vec<Act>) {
        for message in composer(consts) {
            out.push(Act::ClientSend(message));
            if consts.sends_now {
                out.push(Act::ClientNow(message));
            }
        }
        if consts.agent {
            out.extend([true, false].map(|has_a_sender| Act::AgentSend { has_a_sender }));
        }
        out.extend(
            self.asks_where(|ask| ask.card == Card::Open)
                .map(Act::ClientAnswer),
        );
        out.extend(self.asks_where(|ask| ask.pending).map(Act::AgentAnswer));
        let stops = |line: &&ToClaude| matches!(line, ToClaude::Interrupt { .. });
        if self.claude.stdin.iter().filter(stops).count() < consts.max_unread_stops {
            for by_the_composer in [true, false] {
                out.extend(
                    self.either_first(|ask| ask.pending)
                        .map(|first| Act::Interrupt {
                            by_the_composer,
                            first,
                        }),
                );
            }
        }
        if self.driver.now.is_some() {
            out.push(Act::DriverNow);
        }
        out.extend([Act::ContextAnswered, Act::ContextTimesOut, Act::Relay]);
    }

    fn either_first(&self, is: impl Fn(&Ask) -> bool) -> impl Iterator<Item = FirstAsk> {
        let orders = if self.asks.iter().all(is) { 2 } else { 1 };
        FirstAsk::EITHER.into_iter().take(orders)
    }

    fn claude_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let claude = &self.claude;
        if !claude.alive {
            return;
        }
        match claude.stdin.first() {
            None => {}
            Some(ToClaude::ReadContext { .. }) => out.push(Action::ClaudeReadContext),
            Some(ToClaude::Interrupt { .. } | ToClaude::Now(_)) => {
                let cancelled =
                    |ask: &Ask| matches!(ask.at_claude, AtClaude::Open | AtClaude::ToolRuns);
                out.extend(self.either_first(cancelled).map(Action::ClaudeRead));
            }
            Some(_) => out.push(Action::ClaudeRead(FirstAsk::Older)),
        }
        if self.may_resume(consts) {
            out.push(Action::ClaudeExit);
        }
        for ask in self.asks_where(Ask::waits_at_claude) {
            out.extend([true, false].map(|allowed| Action::ClaudeRemoteAnswer { ask, allowed }));
        }
        let runs = |ask: &Ask| ask.at_claude == AtClaude::ToolRuns;
        out.extend(self.asks_where(runs).map(Action::ClaudeToolDone));
        if claude.busy {
            let unasked = self.asks_where(|ask| ask.at_claude == AtClaude::Unasked);
            out.extend(unasked.map(Action::ClaudeAsk));
            if claude.context <= consts.max_context_changes {
                out.extend(
                    [
                        ContextChange::Usage,
                        ContextChange::Growth,
                        ContextChange::Compaction,
                    ]
                    .map(Action::ClaudeContext),
                );
            }
            if !self
                .asks
                .iter()
                .any(|ask| ask.waits_at_claude() || runs(ask))
            {
                out.extend([Action::ClaudeTakeQueued, Action::ClaudeFinish]);
            }
        } else {
            out.push(Action::ClaudeStartQueued);
            if consts.claude_may_open_the_first_turn && !claude.opened_a_turn {
                out.push(Action::ClaudeOpensOwn);
            }
        }
    }

    fn desktop_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let waiting = self.driver.waiting.iter().copied();
        let newest = waiting
            .rev()
            .find(|message| Self::is_the_composers(*message));
        out.extend(composer(consts).map(Action::ClientWithdraw));
        if consts.sends_now && self.desktop.live && self.server.live {
            let unread = |message: &u8| self.claude.stdin.has(&ToClaude::Now(*message));
            out.extend(
                newest
                    .filter(|message| !unread(message))
                    .map(Action::ClientNowWaiting),
            );
        }
        if self.desktop.live && self.server.live {
            out.push(Action::ClientReload);
        }
        out.push(Action::ClientRestart);
        if !self.desktop.live && !self.server.live && self.may_resume(consts) {
            out.push(Action::ClientResume);
        }
    }
}

fn trace<T: Copy + Default + PartialEq, const N: usize>(
    queue: &Seq<T, N>,
    says: impl Fn(&T) -> u32,
) -> u32 {
    queue.iter().fold(1, |trace, item| trace << 2 | says(item))
}

impl Model for SessionTurns {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let mark = s.claude.context;
                s.driver.now.is_none_or(|now| now < c.composer)
                    && s.asks
                        .iter()
                        .all(|ask| !ask.pending || ask.at_claude != AtClaude::Unasked)
                    && (s.agent_copy.held == Held::No || c.agent)
                    && (1..=c.max_context_changes + 1).contains(&mark)
                    && [
                        s.meter.held,
                        s.meter.reply,
                        s.meter.floor,
                        s.meter.last_heard,
                    ]
                    .into_iter()
                    .all(|context| context <= mark)
                    && s.meter.asking <= c.max_timeouts + 1
            },
        },
        Rule {
            name: "NoLostUserMessage",
            means: "A message the composer sent and the server accepted is taken in by claude, on its way, back in the composer, reported failed, or at least in the transcript.",
            holds: |s, c| composer(c).all(|message| s.kept(c, message)),
        },
        Rule {
            name: "NoLostAgentMessage",
            means: "An agent's accepted message is taken in by claude, on its way, reported failed, or held for the next relaunch.",
            holds: |s, c| agent(c).is_none_or(|message| s.kept(c, message)),
        },
        Rule {
            name: "SenderTold",
            means: "Once an exited session is quiet, no message whose sender can be told is still held untold.",
            holds: |s, _| {
                !s.is_quiet()
                    || s.server.live
                    || s.agent_copy.held == Held::No
                    || !s.agent_copy.has_a_sender
            },
        },
        Rule {
            name: "NoDoubleSend",
            means: "Claude never takes the same message in twice.",
            holds: |s, _| s.messages.iter().all(|message| message.delivered <= 1),
        },
        Rule {
            name: "TurnProgress",
            means: "Once nothing is in flight, no turn shows as running, and a live claude's driver is idle with nothing waiting.",
            holds: |s, _| {
                !s.is_quiet()
                    || (!s.server.in_turn
                        && !s.desktop.streaming
                        && (!s.claude.alive || s.driver.idle()))
            },
        },
        Rule {
            name: "AskResolution",
            means: "Once nothing is in flight, every ask the desktop shows open is one claude still waits on.",
            holds: |s, _| {
                !s.is_quiet()
                    || s.asks
                        .iter()
                        .all(|ask| !ask.is_shown_open() || ask.waits_at_claude())
            },
        },
        Rule {
            name: "AskVisible",
            means: "While claude waits on an ask and nothing is in flight, the desktop shows it.",
            holds: |s, _| {
                !(s.claude.stdout.is_empty()
                    && s.driver.bus.is_empty()
                    && s.claude.stdin.is_empty())
                    || s.asks
                        .iter()
                        .all(|ask| !ask.waits_at_claude() || ask.is_shown_open())
            },
        },
        Rule {
            name: "AskClosesOnAnswer",
            means: "Once the driver and the relay have caught up, no ask claude stopped waiting on shows open, even while the tool it allowed still runs.",
            holds: |s, _| {
                !(s.claude.stdout.is_empty() && s.driver.bus.is_empty())
                    || s.asks
                        .iter()
                        .all(|ask| !ask.is_shown_open() || ask.waits_at_claude())
            },
        },
        Rule {
            name: "ResolvedOnce",
            means: "An ask's resolution reaches the log once, whoever answered it.",
            holds: |s, _| s.asks.iter().all(|ask| ask.resolutions <= 1),
        },
        Rule {
            name: "InterruptSafe",
            means: "Whenever a live session settles, after a stop or not, it is idle: no turn, no held echo, and no open ask that would make the composer queue your next message instead of sending it.",
            holds: |s, _| {
                !(s.is_quiet() && s.claude.alive)
                    || (!s.server.in_turn
                        && !s.desktop.streaming
                        && s.driver.idle()
                        && !s.shows_an_open_ask())
            },
        },
        Rule {
            name: "InterruptHonored",
            means: "An interrupt is never handled while idle ahead of a message written before it.",
            holds: |s, _| !s.dropped_stop,
        },
        Rule {
            name: "NowAnswered",
            means: "A send now never cuts the turn already answering its message: claude would not run it again.",
            holds: |s, _| !s.cut_own_answer,
        },
        Rule {
            name: "OneUnread",
            means: "While claude boots, only the message it boots for shows as sent before it is read, so claude dying then can lose no other.",
            holds: |s, c| {
                s.driver.heard != Heard::Nothing
                    || messages(c)
                        .filter(|message| s.shown_and_unread(*message))
                        .count()
                        <= 1
            },
        },
        Rule {
            name: "OneContextRead",
            means: "At most one get_context_usage is on its way, but for one that timed out.",
            holds: |s, _| {
                let asked = |line: &&ToClaude| matches!(line, ToClaude::ReadContext { .. });
                let answered = |line: &&FromClaude| matches!(line, FromClaude::Context { .. });
                s.claude.stdin.iter().filter(asked).count()
                    + s.claude.stdout.iter().filter(answered).count()
                    <= 1 + usize::from(s.meter.timeouts)
            },
        },
        Rule {
            name: "NoStaleContext",
            means: "No answer from before a compaction is held after it.",
            holds: |s, _| s.meter.held == 0 || s.meter.held >= s.meter.floor,
        },
        Rule {
            name: "FailedAskLetsGo",
            means: "An answer older than the last call heard is held only while its replacement is on its way: once that request times out, dies with claude or can't be sent, nothing is.",
            holds: |s, _| {
                s.meter.asking != 0 || s.meter.held == 0 || s.meter.held >= s.meter.last_heard
            },
        },
        Rule {
            name: "ContextFollows",
            means: "Once nothing is in flight, the meter waits on no answer, and a process that has made a call since it came up or compacted shows its context as it now is, however its last turn ended.",
            holds: |s, _| {
                !(s.is_quiet() && s.meter.reply == 0)
                    || (s.meter.asking == 0
                        && (!(s.claude.alive && s.meter.called && s.meter.timeouts == 0)
                            || s.meter.held == s.claude.context))
            },
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        let ask = |at_claude| Ask {
            at_claude,
            ..Ask::UNASKED
        };
        vec![Self {
            claude: Claude {
                alive: true,
                busy: false,
                opened_a_turn: false,
                stdin: Seq::default(),
                queue: Seq::default(),
                stdout: Seq::default(),
                context: 1,
            },
            driver: Driver {
                busy: false,
                heard: Heard::Nothing,
                waiting: Seq::default(),
                stdin_open: true,
                bus: Seq::default(),
                ended: false,
                now: None,
            },
            server: Server {
                live: true,
                processes: 1,
                in_turn: false,
            },
            desktop: Desktop {
                live: true,
                streaming: false,
                stopped: false,
            },
            messages: [Message::UNSENT; MESSAGES],
            agent_copy: AgentCopy::NONE,
            asks: [0, 1].map(|id| {
                ask(if id < consts.asks {
                    AtClaude::Unasked
                } else {
                    AtClaude::Settled
                })
            }),
            meter: Meter {
                asking: 0,
                reply: 0,
                outdated: false,
                again: false,
                called: false,
                held: 0,
                floor: 0,
                last_heard: 0,
                timeouts: 0,
            },
            dropped_stop: false,
            cut_own_answer: false,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let mut acts = Vec::new();
        self.writing_acts(consts, &mut acts);
        for act in acts {
            out.push(Action::Writes(act, Stdin::StaysOpen));
            if !self.claude.alive && self.driver.stdin_open {
                out.push(Action::Writes(act, Stdin::Closes));
            }
        }
        self.claude_actions(consts, out);
        match self.claude.stdout.first() {
            None => {}
            Some(FromClaude::Context { .. }) => out.push(Action::DriverReadContext),
            Some(_) => out.push(Action::DriverRead),
        }
        self.desktop_actions(consts, out);
        if self.is_quiet() {
            out.push(Action::Done);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        next.skip_answers_to_settled_asks();
        let may_change_nothing = matches!(
            action,
            Action::Writes(Act::Interrupt { .. }, _)
                | Action::ClientReload
                | Action::ClientRestart
                | Action::ClientNowWaiting(_)
        );
        let changes_nothing =
            || next.without_dead_values(consts) == self.without_dead_values(consts);
        (!may_change_nothing || !changes_nothing()).then_some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        for message in messages(consts) {
            live.forget_a_kept_message(consts, message);
        }
        let on_show = |message: &Message| matches!(message.chip, Chip::Delivered | Chip::Unechoed);
        live.desktop.stopped &= live.messages.iter().any(on_show);
        live.forget_the_agents_copy(consts);
        let may_ask = self.claude.alive || self.may_resume(consts);
        for ask in [0, 1] {
            live.forget_a_closed_ask(ask, may_ask);
        }
        live.forget_an_ended_process(consts);
        live.put_asks_in_order();
        if consts.composer == 2 {
            live.put_composer_messages_in_order();
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Writes(act, _) => match act {
                Act::ClientSend(_) => "you send a message",
                Act::ClientNow(_) => "you send a message now",
                Act::DriverNow => "the server tells claude to stop for the message sent now",
                Act::AgentSend { .. } => {
                    "an agent sends a message, recorded and handed to the driver"
                }
                Act::ClientAnswer(_) => "you answer the ask",
                Act::AgentAnswer(_) => "the agent that spawned it answers the ask",
                Act::Interrupt { .. } => "someone presses stop",
                Act::ContextAnswered => "the meter takes the answer",
                Act::ContextTimesOut => "the meter gives up on an answer",
                Act::Relay => "the server stores the event",
            },
            Action::ClientNowWaiting(_) => "you ask for a waiting message now",
            Action::ClientWithdraw(_) => "you take a waiting message back",
            Action::ClaudeRead(_) => "claude reads its input",
            Action::ClaudeReadContext => "claude answers what its context holds",
            Action::ClaudeContext(_) => "claude's context changes",
            Action::ClaudeAsk(_) => "claude asks for permission",
            Action::ClaudeTakeQueued => "claude takes in a queued message",
            Action::ClaudeRemoteAnswer { .. } => "the ask is answered on claude.ai or by a hook",
            Action::ClaudeToolDone(_) => "the tool allowed elsewhere finishes",
            Action::ClaudeFinish => "claude finishes the turn",
            Action::ClaudeStartQueued => "claude starts the queued message",
            Action::ClaudeOpensOwn => "claude opens a turn itself",
            Action::ClaudeExit => "claude exits",
            Action::DriverRead => "the server reads claude's output",
            Action::DriverReadContext => "the server reads claude's context answer",
            Action::ClientReload => "the app reloads the transcript",
            Action::ClientRestart => "you reload the app window",
            Action::ClientResume => "you resume the session",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let claude = match (self.claude.alive, self.claude.busy) {
            (false, _) => "claude exited",
            (true, _) if self.asks.iter().any(Ask::waits_at_claude) => "claude asks",
            (true, true) => "claude works",
            (true, false) => "claude idle",
        };
        let app = match (self.desktop.live, self.desktop.streaming) {
            (false, _) => "the app shows it ended",
            (true, _) if self.shows_an_open_ask() => "the app asks you",
            (true, true) => "the app shows working",
            (true, false) => "the app shows idle",
        };
        format!("{claude}, {app}")
    }
}

const TURN_RULES: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "AskClosesOnAnswer",
    "ResolvedOnce",
    "InterruptSafe",
    "InterruptHonored",
    "NowAnswered",
    "OneUnread",
];
const CONTEXT_RULES: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "AskClosesOnAnswer",
    "ResolvedOnce",
    "InterruptSafe",
    "InterruptHonored",
    "OneUnread",
    "OneContextRead",
    "NoStaleContext",
    "FailedAskLetsGo",
    "ContextFollows",
];
const ALL_RULES: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "SenderTold",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "AskClosesOnAnswer",
    "ResolvedOnce",
    "InterruptSafe",
    "InterruptHonored",
    "NowAnswered",
    "OneUnread",
    "OneContextRead",
    "NoStaleContext",
    "FailedAskLetsGo",
    "ContextFollows",
];

pub fn checks() -> Vec<Box<dyn Check>> {
    let turns = Consts {
        composer: 1,
        agent: true,
        asks: 2,
        max_processes: 2,
        max_unread_stops: 1,
        sends_now: false,
        claude_may_open_the_first_turn: false,
        max_context_changes: 0,
        max_timeouts: 0,
    };
    let sends_now = Consts {
        composer: 2,
        agent: false,
        asks: 1,
        sends_now: true,
        claude_may_open_the_first_turn: true,
        ..turns
    };
    [
        (
            "SessionTurns",
            Consts {
                max_unread_stops: 2,
                ..turns
            },
            TURN_RULES,
        ),
        (
            "SessionTurns-thirdlaunch",
            Consts {
                asks: 0,
                max_processes: 3,
                max_unread_stops: 0,
                ..turns
            },
            &[
                "NoLostUserMessage",
                "NoLostAgentMessage",
                "SenderTold",
                "NoDoubleSend",
            ],
        ),
        (
            "SessionTurns-context",
            Consts {
                asks: 1,
                max_processes: 1,
                max_context_changes: 2,
                ..turns
            },
            CONTEXT_RULES,
        ),
        (
            "SessionTurns-contextexit",
            Consts {
                agent: false,
                asks: 1,
                max_context_changes: 3,
                max_timeouts: 1,
                ..turns
            },
            CONTEXT_RULES,
        ),
        ("SessionTurns-now", sends_now, TURN_RULES),
        (
            "SessionTurns-nowagent",
            Consts {
                composer: 1,
                agent: true,
                ..sends_now
            },
            TURN_RULES,
        ),
        (
            "SessionTurns-nowcontext",
            Consts {
                asks: 0,
                max_unread_stops: 0,
                max_context_changes: 2,
                ..sends_now
            },
            ALL_RULES,
        ),
    ]
    .map(|(name, consts, rules)| -> Box<dyn Check> {
        Box::new(Config::<SessionTurns> {
            name,
            consts,
            rules,
        })
    })
    .into()
}
