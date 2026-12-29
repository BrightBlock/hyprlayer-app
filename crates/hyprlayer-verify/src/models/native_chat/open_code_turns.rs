use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const FIRST: u8 = 0;
const SECOND: u8 = 1;
const FROM_AGENT: u8 = 2;
const COMPOSER: usize = 2;
const MESSAGES: usize = 3;
const ASK: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reads {
    AtOneMoment,
    WhileOpenCodeMoves,
}

#[derive(Debug)]
pub struct Consts {
    composer: Set,
    agent: Set,
    asks: Set,
    commands: Set,
    max_interrupts: u8,
    max_nows: u8,
    max_takes: u8,
    max_drops: u8,
    max_downs: u8,
    max_wakes: u8,
    max_fails: u8,
    max_lost: u8,
    refusals_end_the_run: bool,
    slow_answers: bool,
    reads: Reads,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Outcome {
    #[default]
    Succeeded,
    Failed,
    Interrupted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    Connected,
    OfAnOldId,
    Enqueued(u8),
    Started,
    Delivered(u8),
    Step,
    Text(u8),
    Cancelled(u8),
    Ended(Outcome),
    Ask(u8),
    Replied(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Entry {
    #[default]
    Step,
    User(u8),
    Text(u8),
    End(Outcome),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Told {
    #[default]
    TurnDone,
    Echo(u8),
    Reply(u8),
    Error,
    Ask(u8),
    Resolved(u8),
    Declined(u8),
    Exited,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Post {
    #[default]
    Wake,
    Interrupt,
    Prompt(u8),
    Cancel(u8),
    Cut(Set),
    Reply(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Prompt {
    Of(u8),
    OfAnOldId,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Chip {
    #[default]
    None,
    Unechoed,
    Queued,
    Returned,
    Taken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Unread {
    InboxThenMessages,
    Messages,
    Nothing,
}

type Inbox = Seq<u8, 3>;
type Log = Seq<Entry, 12>;
type Events = Seq<Event, 16>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct OpenCode {
    alive: bool,
    inbox: Inbox,
    running: bool,
    parked: bool,
    run_messages: Set,
    open_asks: Set,
    asked: Set,
    events: Events,
    drops: u8,
    downs: u8,
    wakes: u8,
    fails: u8,
    lost_answers: u8,
    delivered: [u8; MESSAGES],
    answering: Option<u8>,
    log: Log,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Driver {
    open: bool,
    turn_messages: Set,
    executing: bool,
    stopping: bool,
    unended: bool,
    undelivered: Set,
    held_echo: Set,
    pending: Set,
    listed: Set,
    shown: Set,
    bus: Seq<Told, 20>,
    posts: Seq<Post, 12>,
    done_owed: bool,
    stop_cancels: Set,
    woken: Set,
    unanswered: Option<Prompt>,
    named: Set,
    asked_for_now: Set,
    brought_back_for_now: Set,
    taking: Set,
    got_back: Set,
    wake_held: bool,
    ran_a_taken_one: bool,
    ended_early: bool,
    misreported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ReadBack {
    for_a_stop: bool,
    unread: Unread,
    left: Set,
    waits: Set,
    log: Log,
    ends: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Service {
    unclosed: bool,
    live: bool,
    in_turn: bool,
    stored: Set,
    stored_asks: Set,
    accepted: Set,
    failed: Set,
    held: Set,
    dropped: Set,
    resend_due: Set,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Desktop {
    live: bool,
    streaming: bool,
    open_asks: Set,
    clicked: Set,
    sends: [u8; COMPOSER],
    chips: [Chip; COMPOSER],
    stopped: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Books {
    interrupts: u8,
    dropped_stop: bool,
    stop_is_for: Set,
    before_the_stop: Set,
    replied: Set,
    fates: [Option<Outcome>; MESSAGES],
    unheard: Set,
    nows: u8,
    cut_its_own_run: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct OpenCodeTurns {
    open_code: OpenCode,
    driver: Driver,
    posted: Set,
    stop_targets: Set,
    covered_events: u8,
    folded_ends: u8,
    stop_missed: bool,
    read_back: Option<ReadBack>,
    service: Service,
    desktop: Desktop,
    books: Books,
    calls: Set,
    deletes: Set,
    takes: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Answer {
    Taken,
    RefusedAndTheRunEnds,
    RefusedAndAnotherRunStarts,
    Lost,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    ClientSend(u8),
    ClientNow(u8),
    ClientNowWaiting,
    AgentSend(u8),
    ClientTakeBack(u8),
    OcTake { message: u8, withdraws: bool },
    TakeEnds(u8),
    ClientAnswer(u8),
    AgentAnswer(u8),
    Interrupt { returns_messages: bool },
    OcPost,
    OcPostReply(Answer),
    Answered,
    OcWake,
    OcDeliver,
    OcReply,
    OcAsk(u8),
    OcElsewhereReply(u8),
    OcFinish { fails: bool },
    OcDown,
    ServerExited,
    SseDrop { loses_an_event: bool },
    DriverRead,
    RbStart { for_a_stop: bool },
    RbRead,
    Resync { for_a_stop: bool },
    Relay,
    RelayExited,
    RelayResend(u8),
    ClientReload,
    Done,
}

const ONE_WAY: [Action; 28] = [
    Action::ClientNowWaiting,
    Action::Interrupt {
        returns_messages: false,
    },
    Action::Interrupt {
        returns_messages: true,
    },
    Action::OcPost,
    Action::OcPostReply(Answer::Taken),
    Action::OcPostReply(Answer::RefusedAndTheRunEnds),
    Action::OcPostReply(Answer::RefusedAndAnotherRunStarts),
    Action::OcPostReply(Answer::Lost),
    Action::Answered,
    Action::OcWake,
    Action::OcDeliver,
    Action::OcReply,
    Action::OcFinish { fails: false },
    Action::OcFinish { fails: true },
    Action::OcDown,
    Action::ServerExited,
    Action::SseDrop {
        loses_an_event: true,
    },
    Action::SseDrop {
        loses_an_event: false,
    },
    Action::DriverRead,
    Action::RbStart { for_a_stop: false },
    Action::RbStart { for_a_stop: true },
    Action::RbRead,
    Action::Resync { for_a_stop: false },
    Action::Resync { for_a_stop: true },
    Action::Relay,
    Action::RelayExited,
    Action::ClientReload,
    Action::Done,
];

fn when(guard: bool) -> Option<()> {
    guard.then_some(())
}

fn set_of(messages: impl IntoIterator<Item = u8>) -> Set {
    messages.into_iter().collect()
}

impl Log {
    fn without_first(self, told: impl Fn(&Entry) -> bool) -> Self {
        let mut left = self;
        if let Some(at) = self.iter().position(told) {
            left.remove(at);
        }
        left
    }
}

impl OpenCode {
    fn users_in(log: &Log) -> Set {
        set_of(log.iter().filter_map(|entry| match entry {
            Entry::User(message) => Some(*message),
            _ => None,
        }))
    }

    fn waiting(&self) -> Set {
        set_of(self.inbox.iter().copied())
    }

    fn starts_a_run(&mut self) {
        self.parked = false;
        if !self.running {
            self.running = true;
            self.run_messages = Set::EMPTY;
            self.events.push(Event::Started);
        }
    }
}

impl Driver {
    fn tell(&mut self, told: Told) {
        self.bus.push(told);
    }

    fn show(&mut self, told: Told) {
        self.unended = true;
        self.tell(told);
    }

    fn post(&mut self, post: Post) {
        self.posts.push(post);
    }

    fn cancel_posts(&mut self, messages: Set) {
        self.posts.extend(messages.iter().map(Post::Cancel));
    }

    fn prompts(&self) -> Set {
        set_of(self.posts.iter().filter_map(|post| match post {
            Post::Prompt(message) => Some(*message),
            _ => None,
        }))
    }

    fn waits_for_withdrawals(&self) -> bool {
        !self.stop_cancels.and(self.undelivered).is_empty()
    }

    fn end_turn(&mut self) {
        self.tell(Told::TurnDone);
        self.unended = false;
    }

    fn emit_owed(&mut self) {
        if std::mem::take(&mut self.done_owed) && self.unended {
            self.end_turn();
        }
    }

    fn settle_owed(&mut self) {
        if !self.waits_for_withdrawals() {
            self.emit_owed();
        }
    }

    fn finish(&mut self) {
        if self.waits_for_withdrawals() {
            self.done_owed = true;
            self.unended = true;
        } else {
            self.end_turn();
        }
        self.open = false;
        self.turn_messages = Set::EMPTY;
        self.stopping = false;
    }

    fn owes_a_lone_end(&self) -> bool {
        !self.open && self.unended && !self.done_owed
    }

    fn reply_shown(&mut self, message: u8) {
        if !self.shown.has(message) {
            self.shown.insert(message);
            self.show(Told::Reply(message));
        }
    }

    fn withdraw_asks(&mut self, asks: Set) {
        let closed = self.pending.and(asks);
        self.bus.extend(closed.iter().map(Told::Resolved));
        self.pending = self.pending.minus(asks);
    }

    fn take_ask(&mut self, ask: u8) {
        if self.pending.has(ask) {
            self.pending.remove(ask);
            self.tell(Told::Resolved(ask));
        }
    }

    fn holds_wakes(&self) -> bool {
        !self.taking.is_empty() || self.wake_held
    }

    fn no_longer_waits(&mut self, message: u8) {
        self.undelivered.remove(message);
        self.held_echo.remove(message);
    }

    fn end_folded(&mut self, asks: Set) {
        self.executing = false;
        self.stopping &= self.open;
        self.withdraw_asks(asks.minus(self.listed));
        if self.owes_a_lone_end() {
            self.finish();
        }
    }

    fn cut_for(&mut self, asks: Set, messages: Set) {
        self.withdraw_asks(asks);
        self.post(Post::Cut(messages));
    }

    fn resend_now(&mut self, asks: Set) {
        let messages = self.brought_back_for_now;
        if self.asked_for_now.is_empty() && !messages.is_empty() {
            self.cut_for(asks, messages);
            self.posts.extend(messages.iter().map(Post::Prompt));
            self.brought_back_for_now = Set::EMPTY;
        }
    }

    fn stop_found_no_run(&mut self) {
        if self.stopping && !self.executing {
            if self.open || self.owes_a_lone_end() || self.waits_for_withdrawals() {
                self.finish();
            }
            self.stopping = false;
        }
    }

    fn send(&mut self, message: u8) {
        if self.open {
            self.held_echo.insert(message);
        } else {
            self.emit_owed();
            self.tell(Told::Echo(message));
            self.open = true;
            self.turn_messages = Set::EMPTY;
            self.stopping = false;
        }
        self.undelivered.insert(message);
        self.woken.remove(message);
        self.named.remove(message);
        self.post(Post::Prompt(message));
    }

    fn prompt_failed(&mut self, message: u8) {
        let was_held = self.held_echo.has(message);
        let last = self.open
            && self.turn_messages.is_empty()
            && self.undelivered.minus(self.held_echo) == Set::of(&[message]);
        self.no_longer_waits(message);
        if was_held {
            self.show(Told::Declined(message));
        } else {
            self.tell(Told::Error);
            if last {
                self.finish();
            }
        }
    }

    fn normalized(self) -> Self {
        Self {
            listed: self.listed.and(self.pending),
            named: self.named.and(self.undelivered),
            ..self
        }
    }
}

struct Core<'a> {
    was: &'a OpenCodeTurns,
    consts: &'a Consts,
    driver: Driver,
}

struct Found {
    for_a_stop: bool,
    left: Set,
    waits: Set,
    log: Log,
    no_run_goes: bool,
}

impl Core<'_> {
    fn knows(&self, message: u8) -> bool {
        !self.consts.commands.has(message) || self.driver.named.has(message)
    }

    fn left_to_run(&self) -> Set {
        let driver = &self.driver;
        driver
            .undelivered
            .minus(self.was.stop_targets)
            .minus(driver.asked_for_now)
            .minus(driver.brought_back_for_now)
            .minus(driver.taking)
    }

    fn wake_parked(&mut self) {
        let left = self.left_to_run();
        let driver = &mut self.driver;
        let told = left.and(self.was.posted).minus(driver.prompts());
        let give_up = told.and(driver.woken);
        driver.cancel_posts(give_up);
        if !left.minus(give_up).or(driver.taking).is_empty() {
            driver.post(Post::Wake);
        }
        driver.woken = driver.woken.or(told);
        driver.stop_cancels = driver.stop_cancels.or(give_up.and(driver.held_echo));
        driver.done_owed |= !driver.open && driver.waits_for_withdrawals();
    }

    fn adopt_or_withdraw(&mut self, message: u8) {
        let unnamed = self.consts.commands.and(self.driver.undelivered);
        if !unnamed.has(message) || self.driver.named.has(message) {
            return;
        }
        self.driver.named.insert(message);
        let withdrawing = self
            .was
            .stop_targets
            .or(self.driver.asked_for_now)
            .or(self.driver.taking);
        if withdrawing.has(message) {
            self.driver.post(Post::Cancel(message));
        }
    }

    fn name_commands(&mut self, seen: Set) {
        for message in self.consts.commands.and(seen).iter() {
            self.adopt_or_withdraw(message);
        }
    }

    fn look_up_commands(&mut self) {
        let open_code = &self.was.open_code;
        self.name_commands(OpenCode::users_in(&open_code.log).or(open_code.waiting()));
    }

    fn execution_end(&mut self, outcome: Outcome) {
        let books = &self.was.books;
        let driver = &mut self.driver;
        driver.executing = false;
        driver.withdraw_asks(self.consts.asks);
        let failed = outcome == Outcome::Failed;
        let ours = (driver.open && !driver.turn_messages.is_empty()) || driver.stopping;
        let lone = driver.owes_a_lone_end() || (!driver.open && failed);
        if !driver.stopping {
            let replies = books.replied.or(set_of(self.was.open_code.answering));
            let unshown = driver.turn_messages.and(replies).minus(driver.shown);
            driver.ended_early |= !unshown.is_empty();
            driver.misreported |= driver
                .turn_messages
                .iter()
                .any(|message| books.fates[usize::from(message)] != Some(outcome));
        }
        if ours || lone {
            if failed && !driver.stopping {
                driver.tell(Told::Error);
            }
            driver.finish();
        }
    }

    fn delivered(&mut self, message: u8) {
        if !self.driver.undelivered.has(message) || !self.knows(message) {
            return;
        }
        let driver = &mut self.driver;
        let was_held = driver.held_echo.has(message);
        driver.no_longer_waits(message);
        driver.stop_cancels.remove(message);
        driver.asked_for_now.remove(message);
        driver.taking.remove(message);
        driver.emit_owed();
        if was_held {
            driver.tell(Told::Echo(message));
        }
        driver.open = true;
        driver.turn_messages.insert(message);
        driver.resend_now(self.consts.asks);
    }

    fn cancelled(&mut self, message: u8) {
        if !self.driver.undelivered.has(message) || !self.knows(message) {
            return;
        }
        let driver = &mut self.driver;
        if driver.taking.has(message) {
            driver.taking.remove(message);
            driver.got_back.insert(message);
            driver.asked_for_now.remove(message);
            driver.no_longer_waits(message);
            driver.resend_now(self.consts.asks);
        } else if driver.asked_for_now.has(message) {
            driver.asked_for_now.remove(message);
            driver.brought_back_for_now.insert(message);
            driver.resend_now(self.consts.asks);
        } else {
            let was_held = driver.held_echo.has(message);
            driver.no_longer_waits(message);
            driver.stop_cancels.remove(message);
            let last = driver.open
                && driver.turn_messages.is_empty()
                && driver.undelivered.minus(driver.held_echo).is_empty();
            if was_held {
                driver.show(Told::Declined(message));
            } else if last {
                driver.finish();
            }
            driver.settle_owed();
        }
    }

    fn fold(&mut self, log: &Log) {
        for entry in log.iter() {
            match *entry {
                Entry::User(message) => {
                    self.delivered(message);
                    self.driver.executing = true;
                }
                Entry::Step => self.driver.executing = true,
                Entry::Text(message) => {
                    self.driver.executing = true;
                    self.driver.reply_shown(message);
                }
                Entry::End(outcome) => self.execution_end(outcome),
            }
        }
    }

    fn resync(&mut self, found: &Found) {
        let stored = OpenCode::users_in(&found.log);
        self.name_commands(stored.or(found.waits));
        for message in self
            .was
            .driver
            .undelivered
            .and(found.left)
            .minus(stored)
            .iter()
        {
            self.cancelled(message);
        }
        self.fold(&found.log);
        let ended = found.log.iter().any(|entry| matches!(entry, Entry::End(_)));
        let driver = &self.driver;
        let unstored = found.no_run_goes
            && (driver.executing || (driver.open && !driver.turn_messages.is_empty()));
        if ended || unstored {
            self.wake_parked();
        }
        if unstored {
            self.execution_end(Outcome::Interrupted);
        }
        let open_asks = self.was.open_code.open_asks;
        let driver = &mut self.driver;
        let fresh = open_asks.minus(driver.pending);
        driver.withdraw_asks(driver.pending.minus(open_asks));
        for ask in fresh.iter() {
            driver.show(Told::Ask(ask));
        }
        driver.pending = driver.pending.or(fresh);
        driver.listed = driver.pending;
        if found.for_a_stop {
            driver.stop_found_no_run();
        }
    }

    fn take(&mut self, event: Event, covered: bool, known: bool) {
        let asks = self.consts.asks;
        match event {
            Event::Enqueued(message) if !covered => self.adopt_or_withdraw(message),
            Event::Started | Event::Step if !covered => self.driver.executing = true,
            Event::Delivered(message) => self.delivered(message),
            Event::Text(message) => {
                self.driver.executing |= !covered;
                self.driver.reply_shown(message);
            }
            Event::Cancelled(message) => self.cancelled(message),
            Event::Ended(_) if covered => {
                let unlisted = asks.minus(self.driver.listed);
                self.driver.withdraw_asks(unlisted);
            }
            Event::Ended(_) if known => self.driver.end_folded(asks),
            Event::Ended(outcome) => {
                self.wake_parked();
                self.execution_end(outcome);
            }
            Event::Ask(ask) => {
                let stale = !self.driver.executing && !self.driver.open;
                if !stale && !self.driver.pending.has(ask) {
                    self.driver.pending.insert(ask);
                    self.driver.show(Told::Ask(ask));
                }
            }
            Event::Replied(ask) => self.driver.take_ask(ask),
            Event::Connected
            | Event::OfAnOldId
            | Event::Enqueued(_)
            | Event::Started
            | Event::Step => {}
        }
    }
}

impl OpenCodeTurns {
    fn core<'a>(&'a self, consts: &'a Consts) -> Core<'a> {
        Core {
            was: self,
            consts,
            driver: self.driver,
        }
    }

    fn with(&self, driver: Driver) -> Self {
        Self {
            driver: driver.normalized(),
            ..*self
        }
    }

    fn a_read_back_can_come(&self, consts: &Consts) -> bool {
        self.open_code.drops < consts.max_drops
            || self.open_code.events.has(&Event::Connected)
            || self.read_back.is_some()
            || self.stop_missed
            || self.books.interrupts < consts.max_interrupts
            || self.driver.posts.has(&Post::Interrupt)
    }

    fn store(&mut self, readable: bool, entry: Entry) {
        if readable {
            self.open_code.log.push(entry);
        } else {
            self.open_code.log.clear();
        }
    }

    fn end_run(&mut self, readable: bool, outcome: Outcome) {
        for message in self.open_code.run_messages.iter() {
            self.books.fates[usize::from(message)] = Some(outcome);
        }
        self.open_code.running = false;
        self.open_code.run_messages = Set::EMPTY;
        self.open_code.open_asks = Set::EMPTY;
        self.open_code.answering = None;
        self.open_code.parked = !self.open_code.inbox.is_empty();
        self.books.unheard = Set::EMPTY;
        self.store(readable, Entry::End(outcome));
        self.open_code.events.push(Event::Ended(outcome));
    }

    fn hides(&mut self, resent: Set) {
        if let Some(Prompt::Of(message)) = self.driver.unanswered
            && resent.has(message)
        {
            self.driver.unanswered = Some(Prompt::OfAnOldId);
        }
        for event in self.open_code.events.as_mut_slice() {
            if let Event::Enqueued(message) | Event::Cancelled(message) | Event::Delivered(message) =
                *event
                && resent.has(message)
            {
                *event = Event::OfAnOldId;
            }
        }
    }

    fn renew_ids(&mut self, was: &Self) {
        let resent = self.driver.prompts().minus(was.driver.prompts());
        let newly_named = self.driver.named.minus(was.driver.named);
        self.posted = self.posted.or(newly_named).minus(resent);
        self.hides(resent);
    }

    fn send_from(&self, driver: Driver, message: u8) -> Option<Self> {
        when(self.service.live)?;
        let mut driver = driver;
        driver.send(message);
        let mut next = self.with(driver);
        next.service.accepted.insert(message);
        next.hides(Set::of(&[message]));
        if let Some(read_back) = &mut next.read_back {
            read_back.left.remove(message);
        }
        next.posted.remove(message);
        next.stop_targets.remove(message);
        Some(next)
    }

    fn shows_as_sent(&mut self, message: u8) {
        self.desktop.sends[usize::from(message)] += 1;
        self.desktop.chips[usize::from(message)] = Chip::Unechoed;
        self.desktop.streaming = true;
        self.desktop.stopped = false;
    }

    fn client_send(&self, message: u8) -> Option<Self> {
        let sends = self.desktop.sends[usize::from(message)];
        when(self.desktop.live && sends < 2 && self.desktop.open_asks.is_empty())?;
        when(match self.desktop.chips[usize::from(message)] {
            Chip::None => sends == 0,
            Chip::Queued => !self.desktop.streaming,
            Chip::Unechoed | Chip::Returned | Chip::Taken => false,
        })?;
        let mut next = self.send_from(self.driver, message)?;
        next.shows_as_sent(message);
        Some(next)
    }

    fn client_now(&self, consts: &Consts, message: u8) -> Option<Self> {
        let unsent = self.desktop.sends[usize::from(message)] == 0
            && self.desktop.chips[usize::from(message)] == Chip::None;
        when(self.desktop.live && unsent && self.books.nows < consts.max_nows)?;
        when(self.desktop.streaming || !self.desktop.open_asks.is_empty())?;
        let mut driver = self.driver;
        if driver.open || driver.executing {
            driver.cut_for(consts.asks, Set::of(&[message]));
        }
        let mut next = self.send_from(driver, message)?;
        next.books.nows += 1;
        next.shows_as_sent(message);
        Some(next)
    }

    fn client_now_waiting(&self, consts: &Consts) -> Option<Self> {
        let mut driver = self.driver;
        when(self.desktop.live && self.service.live && self.books.nows < consts.max_nows)?;
        when(driver.asked_for_now.is_empty() && driver.brought_back_for_now.is_empty())?;
        let waiting = set_of(
            driver
                .held_echo
                .minus(driver.stop_cancels)
                .and(consts.composer)
                .iter()
                .filter(|message| self.desktop.chips[usize::from(*message)] == Chip::Unechoed),
        );
        when(!waiting.is_empty())?;
        driver.asked_for_now = waiting;
        driver.cancel_posts(waiting);
        let mut next = self.with(driver);
        next.books.nows += 1;
        Some(next)
    }

    fn agent_send(&self, message: u8) -> Option<Self> {
        when(!self.service.accepted.has(message))?;
        let mut next = self.send_from(self.driver, message)?;
        next.service.held.insert(message);
        Some(next)
    }

    fn client_take_back(&self, consts: &Consts, message: u8) -> Option<Self> {
        let mut driver = self.driver;
        let spoken_for = self
            .calls
            .or(driver.asked_for_now)
            .or(driver.brought_back_for_now);
        when(self.desktop.live && self.service.live && self.takes < consts.max_takes)?;
        when(driver.held_echo.has(message) && !spoken_for.has(message))?;
        when(self.desktop.chips[usize::from(message)] == Chip::Unechoed)?;
        driver.taking.insert(message);
        let mut next = self.with(driver);
        next.takes += 1;
        next.calls.insert(message);
        if self.core(consts).knows(message) {
            next.deletes.insert(message);
        }
        Some(next)
    }

    fn oc_take(&self, message: u8, withdraws: bool) -> Option<Self> {
        when(self.deletes.has(message))?;
        let mut next = *self;
        next.deletes.remove(message);
        if withdraws {
            when(self.open_code.alive && self.open_code.inbox.has(&message))?;
            next.withdraw(message);
        }
        Some(next)
    }

    fn withdraw(&mut self, message: u8) {
        self.open_code.inbox.retain(|waiting| *waiting != message);
        self.open_code.events.push(Event::Cancelled(message));
        self.books.stop_is_for.remove(message);
    }

    fn take_ends(&self, message: u8) -> Option<Self> {
        when(self.calls.minus(self.deletes).has(message))?;
        let mut driver = self.driver;
        driver.taking.remove(message);
        driver.got_back.remove(message);
        if driver.taking.is_empty() && driver.wake_held {
            driver.wake_held = false;
            driver.post(Post::Wake);
        }
        let mut next = self.with(driver);
        next.calls.remove(message);
        if self.driver.got_back.has(message) {
            next.desktop.chips[usize::from(message)] = Chip::Taken;
        }
        Some(next)
    }

    fn answer(&self, ask: u8) -> Option<Self> {
        when(self.service.live)?;
        let mut driver = self.driver;
        driver.take_ask(ask);
        driver.post(Post::Reply(ask));
        Some(self.with(driver))
    }

    fn client_answer(&self, ask: u8) -> Option<Self> {
        when(self.desktop.open_asks.minus(self.desktop.clicked).has(ask))?;
        let mut next = self.answer(ask)?;
        next.desktop.clicked.insert(ask);
        Some(next)
    }

    fn agent_answer(&self, ask: u8) -> Option<Self> {
        when(self.driver.pending.has(ask))?;
        self.answer(ask)
    }

    fn interrupt(&self, consts: &Consts, returns_messages: bool) -> Option<Self> {
        when(self.books.interrupts < consts.max_interrupts && self.service.live)?;
        let was = &self.driver;
        let mut driver = *was;
        let brought_back = was.brought_back_for_now;
        driver.undelivered = was.undelivered.minus(brought_back);
        driver.held_echo = was.held_echo.minus(brought_back);
        driver.asked_for_now = Set::EMPTY;
        driver.brought_back_for_now = Set::EMPTY;
        for message in brought_back.iter() {
            driver.show(Told::Declined(message));
        }
        driver.withdraw_asks(consts.asks);
        driver.stopping |= was.open || was.executing || !was.undelivered.is_empty();
        driver.cancel_posts(driver.undelivered);
        driver.post(Post::Interrupt);
        driver.stop_cancels = driver.stop_cancels.or(driver.held_echo);
        let mut next = self.with(driver);
        next.books.interrupts += 1;
        next.books.before_the_stop = self.service.accepted;
        next.stop_targets = self.stop_targets.or(was.undelivered);
        next.desktop.stopped |= returns_messages;
        Some(next)
    }

    fn post_to_the_dead(&self) -> Option<Self> {
        let mut driver = self.driver;
        match driver.posts.pop()? {
            Post::Prompt(message) if self.service.live => {
                driver.prompt_failed(message);
                let mut next = self.with(driver);
                next.service.failed.insert(message);
                Some(next)
            }
            _ => Some(self.with(driver)),
        }
    }

    fn wake_finds_messages(&self, consts: &Consts) -> bool {
        let to_run = self
            .open_code
            .waiting()
            .and(self.core(consts).left_to_run());
        !self.driver.holds_wakes() && !to_run.is_empty()
    }

    fn driver_after_post(&self, consts: &Consts, post: Post) -> Driver {
        let mut core = self.core(consts);
        core.driver.posts.pop();
        match post {
            Post::Prompt(message) if consts.slow_answers => {
                core.driver.unanswered = Some(Prompt::Of(message));
            }
            Post::Cancel(message) if !core.knows(message) => core.look_up_commands(),
            Post::Wake => {
                let taken = self.driver.taking.and(self.open_code.waiting());
                core.look_up_commands();
                core.driver.wake_held |= self.driver.holds_wakes();
                core.driver.ran_a_taken_one |=
                    self.wake_finds_messages(consts) && !taken.is_empty();
            }
            _ => {}
        }
        core.driver
    }

    fn oc_post(&self, consts: &Consts) -> Option<Self> {
        when(self.driver.unanswered.is_none())?;
        let post = self.driver.posts.first()?;
        if !self.open_code.alive {
            return self.post_to_the_dead();
        }
        let readable = self.a_read_back_can_come(consts);
        let mut next = self.with(self.driver_after_post(consts, post));
        match post {
            Post::Prompt(message) => {
                next.open_code.inbox.push(message);
                next.open_code.events.push(Event::Enqueued(message));
                next.open_code.starts_a_run();
                if !consts.slow_answers {
                    next.posted.insert(message);
                }
            }
            Post::Interrupt => {
                next.books.stop_is_for = self.open_code.waiting().and(self.books.before_the_stop);
                if self.open_code.running {
                    next.end_run(readable, Outcome::Interrupted);
                } else {
                    next.stop_missed = true;
                    next.open_code.parked |= !self.open_code.inbox.is_empty();
                }
            }
            Post::Cut(messages) if self.open_code.running => {
                let read = self.open_code.run_messages;
                next.books.cut_its_own_run |= !messages.and(read).is_empty();
                next.books.stop_is_for = self.books.stop_is_for.minus(read);
                next.end_run(readable, Outcome::Interrupted);
            }
            Post::Cancel(message) if self.open_code.inbox.has(&message) => next.withdraw(message),
            Post::Wake if self.wake_finds_messages(consts) => next.open_code.starts_a_run(),
            Post::Reply(ask) => when(!self.open_code.open_asks.has(ask))?,
            Post::Cut(_) | Post::Cancel(_) | Post::Wake => {}
        }
        Some(next)
    }

    fn oc_post_reply(&self, consts: &Consts, answer: Answer) -> Option<Self> {
        when(self.open_code.alive && self.driver.unanswered.is_none())?;
        let mut driver = self.driver;
        let Post::Reply(ask) = driver.posts.pop()? else {
            return None;
        };
        when(self.open_code.open_asks.has(ask))?;
        let refused = consts.refusals_end_the_run && self.open_code.running;
        let readable = self.a_read_back_can_come(consts);
        let mut next = self.with(driver);
        match answer {
            Answer::Taken => {
                next.open_code.open_asks.remove(ask);
                next.open_code.events.push(Event::Replied(ask));
            }
            Answer::RefusedAndTheRunEnds | Answer::RefusedAndAnotherRunStarts => {
                when(refused)?;
                next.open_code.events.push(Event::Replied(ask));
                next.books.stop_is_for = self.books.stop_is_for.minus(self.open_code.run_messages);
                next.end_run(readable, Outcome::Interrupted);
                if matches!(answer, Answer::RefusedAndAnotherRunStarts) {
                    when(!self.open_code.inbox.is_empty())?;
                    next.open_code.starts_a_run();
                }
            }
            Answer::Lost => {
                when(self.open_code.lost_answers < consts.max_lost)?;
                next.open_code.lost_answers += 1;
                next.books.unheard.insert(ask);
            }
        }
        Some(next)
    }

    fn answered(&self) -> Option<Self> {
        let prompt = self.driver.unanswered?;
        let mut next = *self;
        next.driver.unanswered = None;
        match prompt {
            Prompt::Of(message) if self.driver.undelivered.has(message) => {
                next.posted.insert(message);
            }
            Prompt::Of(_) | Prompt::OfAnOldId => {}
        }
        Some(next)
    }

    fn oc_wake(&self, consts: &Consts) -> Option<Self> {
        when(self.open_code.alive && !self.open_code.running)?;
        when(self.open_code.wakes < consts.max_wakes)?;
        let mut next = *self;
        next.open_code.running = true;
        next.open_code.run_messages = Set::EMPTY;
        next.open_code.wakes += 1;
        next.open_code.events.push(Event::Started);
        Some(next)
    }

    fn oc_deliver(&self, consts: &Consts) -> Option<Self> {
        let open_code = &self.open_code;
        when(open_code.alive && open_code.running && open_code.open_asks.is_empty())?;
        when(open_code.answering.is_none())?;
        let readable = self.a_read_back_can_come(consts);
        let mut next = *self;
        let message = next.open_code.inbox.pop()?;
        next.open_code.delivered[usize::from(message)] += 1;
        next.open_code.run_messages.insert(message);
        next.open_code.events.push(Event::Delivered(message));
        next.store(readable, Entry::User(message));
        match consts.reads {
            Reads::AtOneMoment => next.replies(readable, message),
            Reads::WhileOpenCodeMoves => next.open_code.answering = Some(message),
        }
        Some(next)
    }

    fn replies(&mut self, readable: bool, message: u8) {
        self.open_code.answering = None;
        self.open_code.events.push(Event::Text(message));
        self.books.replied.insert(message);
        self.store(readable, Entry::Text(message));
    }

    fn oc_reply(&self, consts: &Consts) -> Option<Self> {
        let message = self.open_code.answering?;
        when(self.open_code.alive && self.open_code.running)?;
        when(self.open_code.open_asks.is_empty())?;
        let mut next = *self;
        next.replies(self.a_read_back_can_come(consts), message);
        Some(next)
    }

    fn oc_ask(&self, consts: &Consts, ask: u8) -> Option<Self> {
        when(self.open_code.alive && self.open_code.running && !self.open_code.asked.has(ask))?;
        let mut next = *self;
        next.open_code.asked.insert(ask);
        next.open_code.open_asks.insert(ask);
        next.open_code.events.extend([Event::Step, Event::Ask(ask)]);
        next.store(self.a_read_back_can_come(consts), Entry::Step);
        Some(next)
    }

    fn oc_elsewhere_reply(&self, ask: u8) -> Option<Self> {
        when(self.open_code.alive && self.open_code.open_asks.has(ask))?;
        let mut next = *self;
        next.open_code.open_asks.remove(ask);
        next.books.unheard.remove(ask);
        next.open_code.events.push(Event::Replied(ask));
        Some(next)
    }

    fn oc_finish(&self, consts: &Consts, fails: bool) -> Option<Self> {
        let open_code = &self.open_code;
        when(open_code.alive && open_code.running)?;
        let mut next = *self;
        let read = open_code.run_messages;
        if fails {
            when(open_code.fails < consts.max_fails)?;
            next.open_code.fails += 1;
        } else {
            when(open_code.inbox.is_empty() && open_code.open_asks.is_empty())?;
            when(open_code.answering.is_none())?;
            next.books.dropped_stop |= !read.and(self.books.stop_is_for).is_empty();
        }
        next.books.stop_is_for = self.books.stop_is_for.minus(read);
        next.end_run(
            self.a_read_back_can_come(consts),
            if fails {
                Outcome::Failed
            } else {
                Outcome::Succeeded
            },
        );
        Some(next)
    }

    fn oc_down(&self, consts: &Consts) -> Option<Self> {
        when(self.open_code.alive && self.open_code.downs < consts.max_downs)?;
        let mut next = *self;
        next.open_code = OpenCode {
            alive: false,
            downs: self.open_code.downs + 1,
            running: false,
            run_messages: Set::EMPTY,
            open_asks: Set::EMPTY,
            events: Events::default(),
            answering: None,
            log: Log::default(),
            ..self.open_code
        };
        next.books.unheard = Set::EMPTY;
        Some(next)
    }

    fn server_exited(&self) -> Option<Self> {
        when(!self.open_code.alive && self.service.live)?;
        when(!self.driver.bus.has(&Told::Exited))?;
        let mut next = *self;
        next.driver.tell(Told::Exited);
        Some(next)
    }

    fn sse_drop(&self, consts: &Consts, loses_an_event: bool) -> Option<Self> {
        when(self.open_code.alive && self.open_code.drops < consts.max_drops)?;
        when(!self.has_a_gap())?;
        let mut next = *self;
        next.open_code.drops += 1;
        if loses_an_event {
            *next.open_code.events.as_mut_slice().first_mut()? = Event::Connected;
        } else {
            let queued = self.open_code.events.iter().copied();
            next.open_code.events = std::iter::once(Event::Connected).chain(queued).collect();
            next.covered_events += u8::from(self.covered_events > 0);
        }
        Some(next)
    }

    fn driver_read(&self, consts: &Consts) -> Option<Self> {
        let event = self.open_code.events.first()?;
        when(event != Event::Connected && self.read_back.is_none())?;
        let covered = self.covered_events > 0;
        let known = !covered && self.folded_ends > 0 && matches!(event, Event::Ended(_));
        let mut core = self.core(consts);
        core.take(event, covered, known);
        let mut next = self.with(core.driver);
        next.covered_events = self.covered_events.saturating_sub(1);
        next.folded_ends -= u8::from(known);
        if !covered && !known {
            next.open_code.log = self.open_code.log.without_first(|entry| match event {
                Event::Delivered(message) => *entry == Entry::User(message),
                Event::Step => *entry == Entry::Step,
                Event::Text(message) => *entry == Entry::Text(message),
                Event::Ended(_) => matches!(entry, Entry::End(_)),
                _ => false,
            });
        }
        next.open_code.events.pop();
        next.renew_ids(self);
        Some(next)
    }

    fn has_a_gap(&self) -> bool {
        self.open_code.events.first() == Some(Event::Connected)
    }

    fn begin_read_back(&self, for_a_stop: bool) -> Option<Self> {
        let mut next = *self;
        if for_a_stop {
            when(self.stop_missed)?;
            next.stop_missed = false;
        } else {
            when(self.has_a_gap())?;
            next.open_code.events.pop();
        }
        next.covered_events = next.open_code.events.iter().map(|_| 1).sum();
        Some(next)
    }

    fn rb_start(&self, consts: &Consts, for_a_stop: bool) -> Option<Self> {
        when(consts.reads == Reads::WhileOpenCodeMoves)?;
        when(self.read_back.is_none() && self.open_code.alive)?;
        let mut next = self.begin_read_back(for_a_stop)?;
        next.read_back = Some(ReadBack {
            for_a_stop,
            unread: Unread::InboxThenMessages,
            left: self.driver.undelivered.and(self.posted),
            waits: Set::EMPTY,
            log: Log::default(),
            ends: 0,
        });
        Some(next)
    }

    fn rb_read(&self, consts: &Consts) -> Option<Self> {
        when(self.open_code.alive)?;
        let mut next = *self;
        let read_back = next.read_back.as_mut()?;
        match read_back.unread {
            Unread::InboxThenMessages => {
                let waiting = self.open_code.waiting();
                read_back.unread = Unread::Messages;
                read_back.left = read_back.left.minus(waiting);
                read_back.waits = waiting.and(consts.commands);
            }
            Unread::Messages => {
                let since = usize::from(self.covered_events);
                read_back.unread = Unread::Nothing;
                read_back.log = self.open_code.log;
                read_back.ends = self
                    .open_code
                    .events
                    .iter()
                    .skip(since)
                    .map(|event| u8::from(matches!(event, Event::Ended(_))))
                    .sum();
            }
            Unread::Nothing => return None,
        }
        Some(next)
    }

    fn resync(&self, consts: &Consts, for_a_stop: bool) -> Option<Self> {
        match (self.open_code.alive, self.read_back) {
            (false, _) => self.resync_with_the_dead(for_a_stop),
            (true, Some(read_back)) => self.resync_split(consts, for_a_stop, &read_back),
            (true, None) => self.resync_at_once(consts, for_a_stop),
        }
    }

    fn resync_split(&self, consts: &Consts, for_a_stop: bool, read: &ReadBack) -> Option<Self> {
        when(read.unread == Unread::Nothing && read.for_a_stop == for_a_stop)?;
        let mut core = self.core(consts);
        core.resync(&Found {
            for_a_stop,
            left: read.left,
            waits: read.waits,
            log: read.log,
            no_run_goes: false,
        });
        let mut next = self.with(core.driver);
        next.read_back = None;
        next.folded_ends = read.ends;
        next.books.unheard = Set::EMPTY;
        next.open_code.log = self
            .open_code
            .log
            .iter()
            .copied()
            .skip(read.log.len())
            .collect();
        next.renew_ids(self);
        Some(next)
    }

    fn resync_at_once(&self, consts: &Consts, for_a_stop: bool) -> Option<Self> {
        when(consts.reads == Reads::AtOneMoment)?;
        let begun = self.begin_read_back(for_a_stop)?;
        let waiting = self.open_code.waiting();
        let mut core = self.core(consts);
        core.resync(&Found {
            for_a_stop,
            left: self.driver.undelivered.and(self.posted).minus(waiting),
            waits: waiting,
            log: self.open_code.log,
            no_run_goes: !self.open_code.running,
        });
        let mut next = begun.with(core.driver);
        next.folded_ends = 0;
        next.books.unheard = Set::EMPTY;
        next.open_code.log.clear();
        next.renew_ids(self);
        Some(next)
    }

    fn resync_with_the_dead(&self, for_a_stop: bool) -> Option<Self> {
        when(match self.read_back {
            Some(read_back) => read_back.for_a_stop == for_a_stop,
            None => for_a_stop && self.stop_missed,
        })?;
        let mut driver = self.driver;
        if for_a_stop {
            driver.executing = false;
            driver.stop_found_no_run();
        }
        let mut next = self.with(driver);
        next.read_back = None;
        next.stop_missed &= self.read_back.is_some() || !for_a_stop;
        Some(next)
    }

    fn hand_back(&self) -> Chip {
        if self.desktop.stopped {
            Chip::Returned
        } else {
            Chip::Queued
        }
    }

    fn relay_exited(&self) -> Option<Self> {
        when(self.driver.bus.first()? == Told::Exited && self.service.resend_due.is_empty())?;
        let mut next = *self;
        next.driver.bus.clear();
        next.service = Service {
            live: false,
            unclosed: false,
            in_turn: false,
            failed: self.service.failed.or(self.service.held),
            held: Set::EMPTY,
            dropped: Set::EMPTY,
            ..self.service
        };
        next.desktop.live = false;
        next.desktop.streaming = false;
        next.desktop.open_asks = Set::EMPTY;
        next.desktop.chips = self.desktop.chips.map(|chip| match chip {
            Chip::Unechoed => self.hand_back(),
            settled => settled,
        });
        Some(next)
    }

    fn relay(&self, consts: &Consts) -> Option<Self> {
        when(self.service.resend_due.is_empty())?;
        let mut next = *self;
        let told = next.driver.bus.pop()?;
        let service = &mut next.service;
        let desktop = &mut next.desktop;
        match told {
            Told::Exited => return None,
            Told::Echo(message) => {
                service.unclosed = true;
                service.in_turn = true;
                service.stored.insert(message);
                service.held.remove(message);
                desktop.streaming = true;
                if consts.composer.has(message) {
                    desktop.chips[usize::from(message)] = Chip::None;
                }
            }
            Told::Reply(_) | Told::Error => {
                service.unclosed = true;
                service.in_turn = true;
                desktop.streaming = true;
            }
            Told::Ask(ask) => {
                service.unclosed = true;
                service.stored_asks.insert(ask);
                desktop.streaming = true;
                desktop.open_asks.insert(ask);
                desktop.clicked.remove(ask);
            }
            Told::Resolved(ask) => desktop.open_asks.remove(ask),
            Told::Declined(message) => {
                service.unclosed = true;
                service.dropped.insert(message);
                if consts.composer.has(message)
                    && desktop.chips[usize::from(message)] == Chip::Unechoed
                {
                    desktop.chips[usize::from(message)] = self.hand_back();
                }
            }
            Told::TurnDone => {
                service.unclosed = false;
                service.in_turn = false;
                service.resend_due = service.dropped.and(service.held);
                service.dropped = Set::EMPTY;
                desktop.streaming = false;
            }
        }
        Some(next)
    }

    fn relay_resend(&self, message: u8) -> Option<Self> {
        when(self.service.resend_due.has(message))?;
        let mut next = self.send_from(self.driver, message)?;
        next.service.resend_due.remove(message);
        Some(next)
    }

    fn client_reload(&self) -> Option<Self> {
        when(self.desktop.live && self.service.live)?;
        let open_asks = self.driver.pending.and(self.service.stored_asks);
        let mut next = *self;
        next.desktop.open_asks = open_asks;
        next.desktop.streaming = self.service.in_turn && open_asks.is_empty();
        Some(next)
    }

    fn wires_empty(&self) -> bool {
        self.open_code.events.is_empty()
            && self.read_back.is_none()
            && !self.stop_missed
            && self.driver.bus.is_empty()
            && self.driver.posts.is_empty()
    }

    fn is_quiet(&self) -> bool {
        let inbox_waits = self.open_code.inbox.is_empty() || self.open_code.parked;
        self.calls.is_empty()
            && self.driver.unanswered.is_none()
            && self.wires_empty()
            && self.service.resend_due.is_empty()
            && !(self.service.live && self.driver.done_owed)
            && if self.open_code.alive {
                !self.open_code.running && inbox_waits
            } else {
                !self.service.live
            }
    }

    fn unparks(&self) -> bool {
        self.driver.wake_held
            || !self.open_code.events.is_empty()
            || self.read_back.is_some()
            || self.stop_missed
            || self
                .driver
                .posts
                .iter()
                .any(|post| matches!(post, Post::Prompt(_) | Post::Wake))
    }

    fn is_on_its_way(&self, message: u8) -> bool {
        let will_run = self.open_code.running || !self.open_code.parked || self.unparks();
        self.driver.posts.has(&Post::Prompt(message))
            || self.driver.posts.has(&Post::Cancel(message))
            || (self.open_code.alive && self.open_code.inbox.has(&message) && will_run)
            || self.driver.bus.has(&Told::Echo(message))
            || self.driver.bus.has(&Told::Declined(message))
            || self.service.resend_due.has(message)
    }

    fn is_kept(&self, consts: &Consts, message: u8) -> bool {
        let in_the_inbox = self.open_code.inbox.has(&message);
        let parked_unread = self.open_code.alive
            && in_the_inbox
            && self.open_code.parked
            && !self.open_code.running
            && !self.unparks();
        !self.service.accepted.has(message)
            || self.open_code.delivered[usize::from(message)] > 0
            || self.is_on_its_way(message)
            || self.service.failed.has(message)
            || (self.service.stored.has(message) && !parked_unread)
            || (consts.composer.has(message)
                && self.desktop.chips[usize::from(message)] != Chip::None)
            || (self.service.held.has(message) && !self.is_quiet())
            || (!self.open_code.alive && in_the_inbox)
    }

    fn ask_is_over(&self, ask: u8) -> bool {
        self.open_code.asked.has(ask)
            && !self.open_code.open_asks.has(ask)
            && !self.open_code.events.has(&Event::Ask(ask))
            && !self.driver.pending.has(ask)
            && !self.driver.bus.has(&Told::Ask(ask))
            && !self.desktop.open_asks.has(ask)
    }

    fn forget_asks_that_are_over(&mut self, consts: &Consts) {
        let over = set_of(consts.asks.iter().filter(|ask| self.ask_is_over(*ask)));
        self.service.stored_asks = self.service.stored_asks.minus(over);
        self.desktop.clicked = self.desktop.clicked.minus(over);
        self.books.unheard = self.books.unheard.and(self.open_code.open_asks);
    }

    fn may_be_read_again(&self, message: u8) -> bool {
        self.open_code.inbox.has(&message)
            || self.open_code.answering == Some(message)
            || self.driver.undelivered.has(message)
            || self.driver.prompts().has(message)
            || self.service.held.has(message)
            || matches!(
                self.desktop.chips.get(usize::from(message)),
                Some(Chip::Unechoed | Chip::Queued)
            )
    }

    fn may_read_its_fate(&self, message: u8) -> bool {
        let entry = Entry::User(message);
        let ends_as_it_did = !(self.driver.open && self.driver.stopping);
        (self.driver.turn_messages.has(message) && ends_as_it_did)
            || self.may_be_read_again(message)
            || self.open_code.events.has(&Event::Delivered(message))
            || self.open_code.log.has(&entry)
            || self.read_back.is_some_and(|read| read.log.has(&entry))
    }

    fn forget_messages_that_are_done(&mut self) {
        for (message, at) in (0..).zip(0..MESSAGES) {
            if !self.may_read_its_fate(message) {
                self.books.fates[at] = None;
            }
            if self.open_code.delivered[at] > 0 {
                self.service.stored.remove(message);
                self.service.failed.remove(message);
            }
        }
        for (sends, chip) in self.desktop.sends.iter_mut().zip(self.desktop.chips) {
            if !matches!(chip, Chip::Unechoed | Chip::Queued) {
                *sends = (*sends).min(1);
            }
        }
        let undelivered = self.driver.undelivered;
        self.driver.woken = self.driver.woken.and(undelivered);
        self.posted = self.posted.and(undelivered);
        self.stop_targets = self.stop_targets.and(undelivered);
        self.service.dropped = self.service.dropped.and(self.service.held);
    }

    fn a_read_back_will_tell(&self, entry: Entry) -> bool {
        self.open_code.log.has(&entry) || self.read_back.is_some_and(|read| read.log.has(&entry))
    }

    fn is_covered(&self, at: usize) -> bool {
        self.has_a_gap() || at < usize::from(self.covered_events)
    }

    fn may_still_drop_an_entry(&self, consts: &Consts, event: Event, covered: bool) -> bool {
        let entry = match event {
            Event::Delivered(message) => Entry::User(message),
            Event::Text(message) => Entry::Text(message),
            Event::Step => Entry::Step,
            _ => return false,
        };
        let comes_again = match event {
            Event::Delivered(message) | Event::Text(message) => self.may_be_read_again(message),
            _ => !consts.asks.within(self.open_code.asked),
        };
        !covered && (self.open_code.log.has(&entry) || comes_again)
    }

    fn event_changes_nothing(&self, consts: &Consts, at: usize) -> bool {
        let events = self.open_code.events.as_slice();
        let (event, ahead) = (events[at], &events[..at]);
        let gap = self.has_a_gap();
        let covered = self.is_covered(at);
        let retold = covered && (gap || self.read_back.is_some());
        let tells_again = |entry| retold && self.a_read_back_will_tell(entry);
        let undelivered = self.driver.undelivered;
        match event {
            Event::Connected => false,
            Event::OfAnOldId => true,
            Event::Enqueued(message) => covered || !consts.commands.has(message),
            Event::Started | Event::Step => covered,
            Event::Delivered(message) => {
                (!undelivered.has(message) || tells_again(Entry::User(message)))
                    && !self.may_still_drop_an_entry(consts, event, covered)
            }
            Event::Text(message) => {
                covered && (self.driver.shown.has(message) || tells_again(Entry::Text(message)))
            }
            Event::Cancelled(message) => {
                let read_back_withdraws_it = gap
                    && consts.reads == Reads::AtOneMoment
                    && consts.max_nows == 0
                    && consts.max_takes == 0
                    && self.posted.has(message)
                    && !self.open_code.inbox.has(&message);
                !undelivered.has(message) || read_back_withdraws_it
            }
            Event::Ended(_) => {
                let asks_ahead = ahead.iter().any(|event| matches!(event, Event::Ask(_)));
                covered && !asks_ahead && (retold || self.driver.pending.within(self.driver.listed))
            }
            Event::Ask(_) => false,
            Event::Replied(ask) => {
                !self.open_code.open_asks.has(ask)
                    && !ahead.contains(&Event::Ask(ask))
                    && (retold || !self.driver.pending.has(ask))
            }
        }
    }

    fn only_shows_a_run_goes(&self, consts: &Consts, at: usize) -> bool {
        let event = self.open_code.events.as_slice()[at];
        match event {
            Event::Started => true,
            Event::Step => !self.may_still_drop_an_entry(consts, event, false),
            Event::Text(message) => {
                self.driver.shown.has(message)
                    && !self.may_still_drop_an_entry(consts, event, false)
            }
            _ => false,
        }
    }

    fn skip_events_that_change_nothing(&mut self, consts: &Consts) {
        let was = *self;
        let mut a_run_is_known = was.driver.executing && was.read_back.is_none();
        self.open_code.events.clear();
        for (at, event) in was.open_code.events.iter().copied().enumerate() {
            let covered = was.is_covered(at);
            let known = !covered && a_run_is_known && was.only_shows_a_run_goes(consts, at);
            if known || was.event_changes_nothing(consts, at) {
                self.covered_events -= u8::from(at < usize::from(was.covered_events));
                continue;
            }
            a_run_is_known = match event {
                Event::Started | Event::Step | Event::Text(_) if !covered => {
                    was.read_back.is_none()
                }
                Event::Connected | Event::Ended(_) => false,
                _ => a_run_is_known,
            };
            self.open_code.events.push(event);
        }
    }

    fn post_changes_nothing(&self, consts: &Consts, at: usize) -> bool {
        let posts = self.driver.posts.as_slice();
        let (post, ahead) = (posts[at], &posts[..at]);
        let prompts_ahead = |message: Option<u8>| {
            ahead.iter().any(|post| match post {
                Post::Prompt(of) => message.is_none_or(|message| message == *of),
                _ => false,
            })
        };
        if !self.open_code.alive {
            return !(self.service.live && matches!(post, Post::Prompt(_)));
        }
        match post {
            Post::Reply(ask) => !self.open_code.open_asks.has(ask),
            Post::Cancel(message) => {
                !consts.commands.has(message)
                    && !self.open_code.inbox.has(&message)
                    && !prompts_ahead(Some(message))
            }
            Post::Wake => {
                consts.commands.is_empty()
                    && self.takes == consts.max_takes
                    && !self.driver.holds_wakes()
                    && self.open_code.inbox.is_empty()
                    && !prompts_ahead(None)
            }
            Post::Prompt(_) | Post::Interrupt | Post::Cut(_) => false,
        }
    }

    fn skip_posts_that_change_nothing(&mut self, consts: &Consts) {
        let was = *self;
        self.driver.posts = (was.driver.posts.iter().copied().enumerate())
            .filter(|(at, _)| !was.post_changes_nothing(consts, *at))
            .map(|(_, post)| post)
            .collect();
    }

    fn ask_cannot_open_again(&self, ask: u8) -> bool {
        self.open_code.asked.has(ask)
            && !self.open_code.open_asks.has(ask)
            && !self.open_code.events.has(&Event::Ask(ask))
            && !self.driver.pending.has(ask)
    }

    fn skip_told_that_changes_nothing(&mut self, consts: &Consts) {
        let was = *self;
        let mut shown = was.desktop.open_asks;
        let mut may_park = consts.asks.iter().any(|ask| {
            was.service.stored_asks.has(ask) && !(was.ask_cannot_open_again(ask) && !shown.has(ask))
        });
        let mut shows_working = was.service.in_turn
            && was.desktop.streaming
            && (was.service.unclosed || was.books.interrupts > 0);
        self.driver.bus.clear();
        for told in was.driver.bus.iter().copied() {
            let changes_nothing = match told {
                Told::Resolved(ask) => was.ask_cannot_open_again(ask) && !shown.has(ask),
                Told::Error | Told::Reply(_) => shows_working && !may_park,
                _ => false,
            };
            if changes_nothing {
                continue;
            }
            match told {
                Told::Ask(ask) => {
                    shown.insert(ask);
                    may_park = true;
                }
                Told::Resolved(ask) => shown.remove(ask),
                Told::Echo(_) | Told::Error | Told::Reply(_) => shows_working = true,
                Told::TurnDone | Told::Exited => shows_working = false,
                Told::Declined(_) => {}
            }
            self.driver.bus.push(told);
        }
    }

    fn skip_what_changes_nothing(mut self, consts: &Consts) -> Self {
        self.skip_events_that_change_nothing(consts);
        self.skip_posts_that_change_nothing(consts);
        self.skip_told_that_changes_nothing(consts);
        self
    }

    fn event_as_it_will_be_read(&self, consts: &Consts, at: usize) -> Event {
        match self.open_code.events.as_slice()[at] {
            Event::Ended(_) if self.is_covered(at) => Event::Ended(Outcome::default()),
            Event::Step | Event::Text(_)
                if !self.is_covered(at) && self.only_shows_a_run_goes(consts, at) =>
            {
                Event::Started
            }
            event => event,
        }
    }

    fn forget_what_no_one_reads_in_events(&mut self, consts: &Consts) {
        self.open_code.events = (0..self.open_code.events.len())
            .map(|at| self.event_as_it_will_be_read(consts, at))
            .collect();
        for told in self.driver.bus.as_mut_slice() {
            if matches!(told, Told::Reply(_)) {
                *told = Told::Error;
            }
        }
    }

    fn forget_the_last_read_back(&mut self) {
        if self.has_a_gap() || !self.open_code.alive {
            self.covered_events = 0;
            self.folded_ends = 0;
        } else if self.read_back.is_none() {
            let tells_when_covered = |event: &Event| {
                matches!(
                    event,
                    Event::Ended(_) | Event::Text(_) | Event::Delivered(_)
                )
            };
            self.covered_events = (1..=self.covered_events)
                .zip(self.open_code.events.iter())
                .filter(|(_, event)| tells_when_covered(event))
                .map(|(count, _)| count)
                .next_back()
                .unwrap_or(0);
        }
        if self.covered_events == 0 && self.folded_ends == 0 {
            self.driver.listed = Set::EMPTY;
        }
    }

    fn forget_the_last_stop(&mut self) {
        let before_it = self
            .driver
            .prompts()
            .or(self.open_code.waiting())
            .and(self.books.before_the_stop);
        self.books.before_the_stop = if self.driver.posts.has(&Post::Interrupt) {
            before_it
        } else {
            Set::EMPTY
        };
        let hands_back = |(message, chip): (u8, &Chip)| {
            let next = self.driver.bus.iter().find_map(|told| match told {
                Told::Echo(of) if *of == message => Some(false),
                Told::Declined(of) if *of == message => Some(true),
                Told::Exited => Some(true),
                _ => None,
            });
            *chip == Chip::Unechoed && next != Some(false)
        };
        self.desktop.stopped &= (0..).zip(&self.desktop.chips).any(hands_back);
    }

    fn step(&self, consts: &Consts, action: Action) -> Option<Self> {
        match action {
            Action::ClientSend(message) => self.client_send(message),
            Action::ClientNow(message) => self.client_now(consts, message),
            Action::ClientNowWaiting => self.client_now_waiting(consts),
            Action::AgentSend(message) => self.agent_send(message),
            Action::ClientTakeBack(message) => self.client_take_back(consts, message),
            Action::OcTake { message, withdraws } => self.oc_take(message, withdraws),
            Action::TakeEnds(message) => self.take_ends(message),
            Action::ClientAnswer(ask) => self.client_answer(ask),
            Action::AgentAnswer(ask) => self.agent_answer(ask),
            Action::Interrupt { returns_messages } => self.interrupt(consts, returns_messages),
            Action::OcPost => self.oc_post(consts),
            Action::OcPostReply(answer) => self.oc_post_reply(consts, answer),
            Action::Answered => self.answered(),
            Action::OcWake => self.oc_wake(consts),
            Action::OcDeliver => self.oc_deliver(consts),
            Action::OcReply => self.oc_reply(consts),
            Action::OcAsk(ask) => self.oc_ask(consts, ask),
            Action::OcElsewhereReply(ask) => self.oc_elsewhere_reply(ask),
            Action::OcFinish { fails } => self.oc_finish(consts, fails),
            Action::OcDown => self.oc_down(consts),
            Action::ServerExited => self.server_exited(),
            Action::SseDrop { loses_an_event } => self.sse_drop(consts, loses_an_event),
            Action::DriverRead => self.driver_read(consts),
            Action::RbStart { for_a_stop } => self.rb_start(consts, for_a_stop),
            Action::RbRead => self.rb_read(consts),
            Action::Resync { for_a_stop } => self.resync(consts, for_a_stop),
            Action::Relay => self.relay(consts),
            Action::RelayExited => self.relay_exited(),
            Action::RelayResend(message) => self.relay_resend(message),
            Action::ClientReload => self.client_reload(),
            Action::Done => self.is_quiet().then_some(*self),
        }
    }
}

impl Model for OpenCodeTurns {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let driver = &s.driver;
                let undelivered = driver.undelivered;
                driver.asked_for_now.within(undelivered)
                    && driver.brought_back_for_now.within(undelivered)
                    && driver.held_echo.within(undelivered)
                    && driver.taking.within(undelivered)
                    && driver.named.within(undelivered.and(c.commands))
                    && driver.listed.within(driver.pending)
                    && s.service.held.within(c.agent)
                    && s.deletes.within(s.calls)
                    && s.calls.within(c.composer)
                    && (!s.open_code.alive
                        || usize::from(s.covered_events) <= s.open_code.events.len())
            },
        },
        Rule {
            name: "NoLostUserMessage",
            means: "A message you sent is read, on its way, reported failed or still shown as yours to send.",
            holds: |s, c| c.composer.iter().all(|message| s.is_kept(c, message)),
        },
        Rule {
            name: "NoLostAgentMessage",
            means: "A message an agent sent is read, on its way, held to be sent again or reported failed.",
            holds: |s, c| c.agent.iter().all(|message| s.is_kept(c, message)),
        },
        Rule {
            name: "NothingParked",
            means: "Once nothing is in flight, OpenCode holds no message unread, whatever the desktop still shows of it.",
            holds: |s, _| {
                !(s.is_quiet() && s.service.live && s.open_code.alive)
                    || s.open_code.inbox.is_empty()
            },
        },
        Rule {
            name: "TakenOrRead",
            means: "A message you took back is never read.",
            holds: |s, _| {
                (s.desktop.chips.iter().zip(s.open_code.delivered))
                    .all(|(chip, delivered)| *chip != Chip::Taken || delivered == 0)
            },
        },
        Rule {
            name: "WakeLeavesTaken",
            means: "No wake starts a run while a message that run would read is being taken back.",
            holds: |s, _| !s.driver.ran_a_taken_one,
        },
        Rule {
            name: "NoDoubleSend",
            means: "OpenCode reads each message at most once.",
            holds: |s, _| s.open_code.delivered.iter().all(|times| *times <= 1),
        },
        Rule {
            name: "TurnProgress",
            means: "Once nothing is in flight, no turn is open and the app does not show the session working.",
            holds: |s, _| !s.is_quiet() || (!s.service.in_turn && !s.desktop.streaming),
        },
        Rule {
            name: "AskResolution",
            means: "Once nothing is in flight, the app shows no ask that OpenCode no longer has open.",
            holds: |s, _| !s.is_quiet() || s.desktop.open_asks.within(s.open_code.open_asks),
        },
        Rule {
            name: "AskVisible",
            means: "Once the app has caught up, it shows every open ask; one whose answer was lost shows again with the next read-back.",
            holds: |s, _| {
                let unheard = s.books.unheard;
                !s.wires_empty()
                    || (s.open_code.open_asks.minus(unheard)).within(s.desktop.open_asks)
            },
        },
        Rule {
            name: "InterruptSafe",
            means: "After an interrupt, a live session settles idle: no open turn and no open ask.",
            holds: |s, _| {
                !(s.is_quiet() && s.books.interrupts > 0 && s.open_code.alive)
                    || (!s.service.in_turn
                        && !s.desktop.streaming
                        && s.desktop.open_asks.is_empty())
            },
        },
        Rule {
            name: "InterruptHonored",
            means: "A stop OpenCode takes while a message sent before it waits to run keeps that message's run from finishing.",
            holds: |s, _| !s.books.dropped_stop,
        },
        Rule {
            name: "StopSettles",
            means: "Once nothing is in flight, no stop still waits for a later run.",
            holds: |s, _| !(s.is_quiet() && s.service.live) || !s.driver.stopping,
        },
        Rule {
            name: "ReplyBeforeEnd",
            means: "A turn no stop asked to end ends after the reply to each message its run read, and every reply shows in the end.",
            holds: |s, _| {
                !s.driver.ended_early
                    && (!(s.is_quiet() && s.service.live) || s.books.replied.within(s.driver.shown))
            },
        },
        Rule {
            name: "EndIsItsRuns",
            means: "A turn no stop asked to end ends as the run that read its messages did.",
            holds: |s, _| !s.driver.misreported,
        },
        Rule {
            name: "EndClosesSomething",
            means: "With no stop pressed, an end closes something: a turn, an ask shown outside one, or a hand-back.",
            holds: |s, _| {
                s.books.interrupts > 0
                    || s.driver.bus.first() != Some(Told::TurnDone)
                    || s.service.unclosed
            },
        },
        Rule {
            name: "NowAnswered",
            means: "A send now never cuts the run already answering its message: OpenCode would not run it again.",
            holds: |s, _| !s.books.cut_its_own_run,
        },
        Rule {
            name: "NowSettles",
            means: "Once nothing is in flight, no waiting message asked for now still waits on its withdrawal.",
            holds: |s, _| {
                !(s.is_quiet() && s.service.live)
                    || (s.driver.asked_for_now.is_empty()
                        && s.driver.brought_back_for_now.is_empty())
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let mut start = Self::default();
        start.open_code.alive = true;
        start.service.live = true;
        start.desktop.live = true;
        vec![start]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        out.extend(ONE_WAY);
        for message in consts.composer.iter() {
            out.extend([
                Action::ClientSend(message),
                Action::ClientNow(message),
                Action::ClientTakeBack(message),
                Action::OcTake {
                    message,
                    withdraws: true,
                },
                Action::OcTake {
                    message,
                    withdraws: false,
                },
                Action::TakeEnds(message),
            ]);
        }
        for message in consts.agent.iter() {
            out.extend([Action::AgentSend(message), Action::RelayResend(message)]);
        }
        for ask in consts.asks.iter() {
            out.extend([
                Action::ClientAnswer(ask),
                Action::AgentAnswer(ask),
                Action::OcAsk(ask),
                Action::OcElsewhereReply(ask),
            ]);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        self.step(consts, *action)
            .map(|next| next.skip_what_changes_nothing(consts))
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        if consts.commands.is_empty() && !self.a_read_back_can_come(consts) {
            live.open_code.log.clear();
        }
        live.forget_what_no_one_reads_in_events(consts);
        live.forget_asks_that_are_over(consts);
        live.forget_messages_that_are_done();
        live.forget_the_last_read_back();
        live.forget_the_last_stop();
        live.service.unclosed &= self.books.interrupts == 0;
        live.open_code.parked &= !self.open_code.running && !self.open_code.inbox.is_empty();
        if self.driver.open && !self.driver.done_owed {
            live.driver.unended = false;
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::ClientSend(_) => "you send a message, or steer one into the running turn",
            Action::ClientNow(_) => "you send a message now, cutting the running turn",
            Action::ClientNowWaiting => "you ask for the waiting messages now",
            Action::AgentSend(_) => "an agent sends a message",
            Action::ClientTakeBack(_) => "you take back a waiting message",
            Action::OcTake {
                withdraws: true, ..
            } => "OpenCode withdraws it",
            Action::OcTake {
                withdraws: false, ..
            } => "the request to withdraw it fails",
            Action::TakeEnds(_) => "the server answers whether it was taken back",
            Action::ClientAnswer(_) => "you answer the ask",
            Action::AgentAnswer(_) => "the agent that spawned it answers the ask",
            Action::Interrupt {
                returns_messages: false,
            } => "someone else presses stop",
            Action::Interrupt {
                returns_messages: true,
            } => "you press stop",
            Action::OcPost => "OpenCode handles the server's next request",
            Action::OcPostReply(Answer::Taken) => "OpenCode takes the answer to its ask",
            Action::OcPostReply(Answer::RefusedAndTheRunEnds) => {
                "OpenCode takes the refusal of its ask, and its run ends"
            }
            Action::OcPostReply(Answer::RefusedAndAnotherRunStarts) => {
                "OpenCode takes the refusal of its ask, and runs what waits"
            }
            Action::OcPostReply(Answer::Lost) => "the answer to the ask never reaches OpenCode",
            Action::Answered => "the server reads OpenCode's answer to a prompt",
            Action::OcWake => "a subagent's result wakes the OpenCode session",
            Action::OcDeliver => "OpenCode's run reads the next inbox message",
            Action::OcReply => "OpenCode answers it",
            Action::OcAsk(_) => "OpenCode asks for permission",
            Action::OcElsewhereReply(_) => "the ask is answered in another OpenCode client",
            Action::OcFinish { fails: false } => "OpenCode's run ends",
            Action::OcFinish { fails: true } => "OpenCode's run fails",
            Action::OcDown => "the OpenCode server dies",
            Action::ServerExited => "the server reports the OpenCode server's death",
            Action::SseDrop {
                loses_an_event: true,
            } => "an event never reaches the server",
            Action::SseDrop {
                loses_an_event: false,
            } => "the event stream reconnects, having lost nothing",
            Action::DriverRead => "the server reads OpenCode's event",
            Action::RbStart { .. } => "the server starts to read back what OpenCode holds",
            Action::RbRead => "OpenCode answers one of the read-back's requests",
            Action::Resync { for_a_stop: false } => {
                "the server takes in what OpenCode holds, after a gap"
            }
            Action::Resync { for_a_stop: true } => {
                "the server takes in what OpenCode holds, after a stop that found no run"
            }
            Action::Relay => "the server stores the event",
            Action::RelayExited => "the server drops the session's driver",
            Action::RelayResend(_) => "the server sends a handed-back message again",
            Action::ClientReload => "the app reloads the transcript",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let open_code = &self.open_code;
        let server = match (open_code.alive, open_code.running) {
            (false, _) => "OpenCode is down",
            (true, _) if !open_code.open_asks.is_empty() => "OpenCode asks",
            (true, true) => "OpenCode runs",
            (true, false) => "OpenCode idle",
        };
        let app = if !self.desktop.open_asks.is_empty() {
            "the app asks you"
        } else if self.desktop.streaming {
            "the app shows working"
        } else {
            "the app shows idle"
        };
        format!("{server}, {app}")
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
    "StopSettles",
    "ReplyBeforeEnd",
    "EndIsItsRuns",
    "EndClosesSomething",
    "NowAnswered",
    "NowSettles",
];
const RULES_WITH_NOTHING_PARKED: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "NothingParked",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
    "StopSettles",
    "ReplyBeforeEnd",
    "EndIsItsRuns",
    "EndClosesSomething",
    "NowAnswered",
    "NowSettles",
];
const RULES_WITH_TAKE_BACKS: &[&str] = &[
    "TypeOK",
    "NoLostUserMessage",
    "NoLostAgentMessage",
    "NothingParked",
    "TakenOrRead",
    "WakeLeavesTaken",
    "NoDoubleSend",
    "TurnProgress",
    "AskResolution",
    "AskVisible",
    "InterruptSafe",
    "InterruptHonored",
    "StopSettles",
    "ReplyBeforeEnd",
    "EndIsItsRuns",
    "EndClosesSomething",
    "NowAnswered",
    "NowSettles",
];

fn one_message_each() -> Consts {
    Consts {
        composer: Set::of(&[FIRST]),
        agent: Set::of(&[FROM_AGENT]),
        asks: Set::of(&[ASK]),
        commands: Set::EMPTY,
        max_interrupts: 0,
        max_nows: 0,
        max_takes: 0,
        max_drops: 0,
        max_downs: 0,
        max_wakes: 0,
        max_fails: 0,
        max_lost: 0,
        refusals_end_the_run: false,
        slow_answers: false,
        reads: Reads::AtOneMoment,
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let config = |name, rules, consts| -> Box<dyn Check> {
        Box::new(Config::<OpenCodeTurns> {
            name,
            consts,
            rules,
        })
    };
    vec![
        config(
            "OpenCodeTurns",
            RULES,
            Consts {
                max_interrupts: 1,
                max_drops: 1,
                max_wakes: 1,
                max_fails: 1,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-command",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                asks: Set::EMPTY,
                commands: Set::of(&[FIRST]),
                max_interrupts: 1,
                max_drops: 1,
                max_wakes: 1,
                max_fails: 1,
                slow_answers: true,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-commandmoved",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                commands: Set::of(&[FIRST]),
                max_drops: 1,
                max_fails: 1,
                refusals_end_the_run: true,
                slow_answers: true,
                reads: Reads::WhileOpenCodeMoves,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-death",
            RULES,
            Consts {
                max_interrupts: 1,
                max_drops: 1,
                max_downs: 1,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-gap",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                max_drops: 1,
                max_fails: 1,
                max_lost: 1,
                refusals_end_the_run: true,
                slow_answers: true,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-moved",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                max_drops: 1,
                max_fails: 1,
                refusals_end_the_run: true,
                slow_answers: true,
                reads: Reads::WhileOpenCodeMoves,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-now",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                composer: Set::of(&[FIRST, SECOND]),
                agent: Set::EMPTY,
                max_interrupts: 1,
                max_nows: 1,
                max_fails: 1,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-nowgap",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                max_nows: 1,
                max_drops: 1,
                max_fails: 1,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-stop",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                max_interrupts: 1,
                max_fails: 1,
                slow_answers: true,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-takeback",
            RULES_WITH_TAKE_BACKS,
            Consts {
                composer: Set::of(&[FIRST, SECOND]),
                asks: Set::EMPTY,
                max_takes: 1,
                max_fails: 1,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-takecommand",
            RULES_WITH_TAKE_BACKS,
            Consts {
                asks: Set::EMPTY,
                commands: Set::of(&[FIRST]),
                max_takes: 1,
                max_drops: 1,
                max_fails: 1,
                slow_answers: true,
                reads: Reads::WhileOpenCodeMoves,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-three",
            RULES_WITH_NOTHING_PARKED,
            Consts {
                composer: Set::of(&[FIRST, SECOND]),
                asks: Set::EMPTY,
                max_nows: 1,
                max_fails: 2,
                ..one_message_each()
            },
        ),
        config(
            "OpenCodeTurns-twogaps",
            RULES,
            Consts {
                agent: Set::EMPTY,
                max_interrupts: 1,
                max_drops: 2,
                max_wakes: 1,
                refusals_end_the_run: true,
                slow_answers: true,
                ..one_message_each()
            },
        ),
    ]
}
