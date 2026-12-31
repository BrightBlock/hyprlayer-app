use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const MESSAGES: [u8; 2] = [1, 2];
const ON_THE_WAY: usize = 8;
const TOLD: usize = 16;
const WAITING: usize = 8;
const MAX_UNHEARD_REWINDS: usize = 2;
const UP_TO_DATE: u8 = 1;
const NOT_THE_LAST: u8 = u8::MAX;

type Messages = Seq<u8, WAITING>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    KeepsNoRow,
    StopLeavesRow,
    SendsBeforeAnswer,
    NeverAsksAgain,
    TakesKnownIds,
    RewindNamesNothing,
    AsksBeforeReply,
    AskedPassesRefused,
    TakesDeclinedIds,
    HidesLeftoverReads,
    ForgetsHeldRow,
    DropsRowBeforeLog,
    ClearsRowAfterStop,
    CutsLogOnly,
    ForgetsEarlierDeclines,
    OnlyReplyTellsTakenBack,
    LogsNoWithdrawal,
    LogsRewindAfterCut,
    ClearsRowAfterMark,
    LateReplyFlushesNothing,
    PassesEarlyDecline,
}

impl Design {
    fn piles_up_sends(self) -> bool {
        matches!(
            self,
            Self::KeepsNoRow | Self::TakesKnownIds | Self::ForgetsHeldRow | Self::DropsRowBeforeLog
        )
    }

    fn piles_up_asks(self) -> bool {
        self == Self::AsksBeforeReply
    }
}

#[derive(Debug)]
pub struct Consts {
    max_drops: Option<u8>,
    max_rewinds: Option<u8>,
    events_pass_replies: bool,
    design: Design,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Chip {
    New,
    Queued,
    Sent,
    Gone,
    Back,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Id {
    message: u8,
    attempt: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Ids(Set);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Conversation {
    times: [u8; 2],
    in_order: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Sent {
    id: Id,
    rewind_read: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Told {
    #[default]
    TurnEnded,
    Rewound,
    Echo(Id),
    TookIn(Id),
    Refused(Id),
    Declined(Id),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopKind {
    Heard,
    LinkLost,
    Forced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeptSends {
    connected: bool,
    sees_turn: bool,
    rewind_read: u8,
    attempts: [u8; 2],
    chips: [Chip; 2],
    ask_later: Set,
    waits_for_event: bool,
    net: Seq<Sent, ON_THE_WAY>,
    told: Seq<Told, TOLD>,
    server_up: bool,
    claude_up: bool,
    leftover: Messages,
    inbox: Messages,
    turn: bool,
    tracked: Set,
    unstored: Messages,
    releasing: Set,
    log: Messages,
    taken: [u8; 2],
    declined: Ids,
    removed: Set,
    taken_back: Ids,
    resets: u8,
    rows: Set,
    given: Conversation,
    unwanted: Set,
    doubled: bool,
    revived: bool,
    remembers: bool,
    drops: u8,
    rewinds: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Type(u8),
    Send(u8),
    LosesTrack(u8),
    TurnEnds { declines: bool },
    ServerStops { clean: bool },
    Rewind { keeps: u8, claude_agrees: bool },
    RewindTorn { keeps: u8 },
    Wake,
    Serve,
    ClaudeReads,
    Stores,
    Releases,
    DeskReads,
    EventPassesReply,
    LinkDrops,
    Reconnects,
    LeftoverReads,
    Stop(StopKind),
    ServerStarts,
    Done,
}

struct Reload {
    unanswered: Set,
    taken_back: Ids,
}

impl Chip {
    fn label(self) -> &'static str {
        match self {
            Self::New => "not typed",
            Self::Queued => "waiting here",
            Self::Sent => "sent, unanswered",
            Self::Gone => "handled",
            Self::Back => "back in the composer",
        }
    }
}

impl Default for Conversation {
    fn default() -> Self {
        Self {
            times: [0; 2],
            in_order: true,
        }
    }
}

impl Conversation {
    fn messages(self) -> Set {
        MESSAGES
            .into_iter()
            .filter(|message| self.times[at(*message)] > 0)
            .collect()
    }

    fn read(&mut self, message: u8) {
        self.in_order &= self.messages().max().is_none_or(|last| last <= message);
        self.times[at(message)] = 2.min(self.times[at(message)] + 1);
    }

    fn keep(&mut self, kept: Set) {
        for message in self.messages().minus(kept).iter() {
            self.times[at(message)] = 0;
            self.in_order = true;
        }
    }
}

impl Id {
    fn place(self) -> u8 {
        assert!(self.attempt < 16, "a message was sent 16 times");
        (self.message - 1) * 16 + self.attempt
    }
}

impl Ids {
    fn has(self, id: Id) -> bool {
        self.0.has(id.place())
    }

    fn has_message(self, message: u8) -> bool {
        (0..16).any(|attempt| self.has(Id { message, attempt }))
    }

    fn without(self, message: u8) -> Self {
        let all = (0..16).map(|attempt| Id { message, attempt }.place());
        Self(self.0.minus(all.collect()))
    }

    fn with(self, ids: &[Id]) -> Self {
        Self(ids.iter().fold(self.0, |all, id| all.with(id.place())))
    }
}

impl Told {
    fn renamed(self, rename: impl Fn(Id) -> Id) -> Self {
        match self {
            Self::Echo(id) => Self::Echo(rename(id)),
            Self::TookIn(id) => Self::TookIn(rename(id)),
            Self::Refused(id) => Self::Refused(rename(id)),
            Self::Declined(id) => Self::Declined(rename(id)),
            Self::TurnEnded | Self::Rewound => self,
        }
    }

    fn answers(self) -> Option<Id> {
        match self {
            Self::TookIn(id) | Self::Refused(id) => Some(id),
            Self::TurnEnded | Self::Rewound | Self::Echo(_) | Self::Declined(_) => None,
        }
    }

    fn about(self) -> Option<Id> {
        match self {
            Self::Echo(id) | Self::TookIn(id) | Self::Refused(id) | Self::Declined(id) => Some(id),
            Self::TurnEnded | Self::Rewound => None,
        }
    }
}

fn has_left(spent: u8, limit: Option<u8>) -> bool {
    limit.is_none_or(|limit| spent < limit)
}

fn at(message: u8) -> usize {
    usize::from(message) - 1
}

fn all_of<const N: usize>(messages: &Seq<u8, N>) -> Set {
    messages.iter().copied().collect()
}

fn in_order(messages: Set) -> Messages {
    messages.iter().collect()
}

fn earlier_than(message: u8) -> impl Iterator<Item = u8> {
    1..message
}

impl KeptSends {
    fn chip(&self, message: u8) -> Chip {
        self.chips[at(message)]
    }

    fn with_chip(&self, chip: Chip) -> Set {
        MESSAGES
            .into_iter()
            .filter(|message| self.chip(*message) == chip)
            .collect()
    }

    fn set_chips(&mut self, messages: Set, chip: Chip) {
        for message in messages.iter() {
            self.chips[at(message)] = chip;
        }
    }

    fn attempt(&self, message: u8) -> Id {
        Id {
            message,
            attempt: self.attempts[at(message)],
        }
    }

    fn taken_in(&self, message: u8) -> Id {
        Id {
            message,
            attempt: self.taken[at(message)],
        }
    }

    fn taken_ids(&self, messages: Set) -> Seq<Id, 2> {
        messages
            .iter()
            .map(|message| self.taken_in(message))
            .collect()
    }

    fn shown(&self) -> Set {
        all_of(&self.log)
    }

    fn waiting(&self) -> Set {
        all_of(&self.inbox).minus(self.shown())
    }

    fn harness_runs(&self) -> bool {
        self.server_up && self.claude_up
    }

    fn is_quiet(&self) -> bool {
        self.harness_runs()
            && self.connected
            && self.net.is_empty()
            && self.told.is_empty()
            && self.inbox.is_empty()
            && self.unstored.is_empty()
            && !self.turn
    }

    fn tell(&mut self, told: impl IntoIterator<Item = Told>) {
        if self.connected {
            self.told.extend(told);
        }
    }

    fn lose_link(&mut self) {
        self.connected = false;
        self.net.clear();
        self.told.clear();
    }

    fn lose_server(&mut self) {
        self.lose_link();
        self.server_up = false;
        self.claude_up = false;
        self.inbox.clear();
        self.turn = false;
        self.tracked = Set::EMPTY;
        self.releasing = Set::EMPTY;
    }

    fn type_message(&mut self, message: u8) -> Option<()> {
        let earlier_typed = earlier_than(message).all(|n| self.chip(n) != Chip::New);
        (self.chip(message) == Chip::New && earlier_typed)
            .then(|| self.chips[at(message)] = Chip::Queued)
    }

    fn send(&mut self, consts: &Consts, message: u8) -> Option<()> {
        let is_next = self.chip(message) == Chip::Queued
            && earlier_than(message).all(|n| self.chip(n) != Chip::Queued);
        let may_go = if self.sees_turn {
            !MESSAGES
                .into_iter()
                .any(|n| self.told.has(&Told::Declined(self.attempt(n))))
        } else {
            consts.design == Design::SendsBeforeAnswer || self.with_chip(Chip::Sent).is_empty()
        };
        let awaits_hand_back = consts.design != Design::PassesEarlyDecline
            && !self.ask_later.and(self.with_chip(Chip::Sent)).is_empty();
        (self.connected && is_next && may_go && !awaits_hand_back && !self.waits_for_event).then(
            || {
                self.chips[at(message)] = Chip::Sent;
                self.attempts[at(message)] += 1;
                self.net.push(Sent {
                    id: self.attempt(message),
                    rewind_read: self.rewind_read,
                });
                self.sees_turn = true;
            },
        )
    }

    fn launch(&mut self, again: Set) {
        self.claude_up = true;
        self.inbox = in_order(again);
        self.tracked = again;
        self.rows = again;
        self.turn = !again.is_empty();
    }

    fn wake(&mut self) -> Option<()> {
        (self.server_up && !self.claude_up && self.releasing.is_empty()).then(|| {
            self.launch(self.rows.and(self.shown()));
            self.leftover.clear();
        })
    }

    fn lose_track(&mut self, message: u8) -> Option<()> {
        let held = self.tracked.and(all_of(&self.inbox));
        (held.has(message) && self.may_be_asked_about(message))
            .then(|| self.tracked.remove(message))
    }

    fn knows(&self, consts: &Consts, id: Id) -> bool {
        let has_row = consts.design != Design::ForgetsHeldRow && self.rows.has(id.message);
        let has_it = self.tracked.has(id.message) || self.log.has(&id.message) || has_row;
        let was_declined = consts.design != Design::TakesDeclinedIds && self.declined.has(id);
        (self.taken_in(id.message) == id && has_it) || was_declined
    }

    fn serve(&mut self, consts: &Consts) -> Option<()> {
        if !self.harness_runs() {
            return None;
        }
        let Sent { id, rewind_read } = self.net.pop()?;
        if consts.design != Design::TakesKnownIds && self.knows(consts, id) {
            self.told.push(Told::TookIn(id));
        } else if rewind_read != self.resets {
            self.told.push(Told::Refused(id));
        } else {
            self.take_in(consts, id);
        }
        Some(())
    }

    fn take_in(&mut self, consts: &Consts, id: Id) {
        let idle = !self.turn && self.inbox.is_empty();
        let has_it = self
            .tracked
            .or(all_of(&self.inbox))
            .or(self.shown())
            .or(self.given.messages())
            .minus(self.unwanted)
            .has(id.message);
        self.doubled |= self.taken_in(id.message) != id && has_it;
        self.taken[at(id.message)] = id.attempt;
        self.tracked.insert(id.message);
        self.inbox.push(id.message);
        if consts.design != Design::KeepsNoRow {
            self.rows.insert(id.message);
        }
        if idle {
            if !self.log.has(&id.message) {
                self.log.push(id.message);
            }
            self.told.push(Told::Echo(id));
        }
        self.told.push(Told::TookIn(id));
        self.turn = true;
    }

    fn read(&mut self, message: u8) {
        self.given.read(message);
        self.revived |= self.unwanted.has(message);
    }

    fn claude_reads(&mut self, consts: &Consts) -> Option<()> {
        if !self.claude_up {
            return None;
        }
        let message = self.inbox.pop()?;
        let is_shown = self.log.has(&message);
        self.turn = true;
        self.read(message);
        if is_shown || consts.design == Design::DropsRowBeforeLog {
            self.rows.remove(message);
        }
        if !is_shown {
            self.unstored.push(message);
        }
        Some(())
    }

    fn store(&mut self) -> Option<()> {
        let message = self.unstored.pop()?;
        self.log.push(message);
        self.rows.remove(message);
        self.tell([Told::Echo(self.taken_in(message))]);
        Some(())
    }

    fn end_turn(&mut self, declines: bool) -> Option<()> {
        let waiting = self.waiting();
        let may_decline = !waiting.is_empty() && self.net.is_empty();
        let ends = self.claude_up
            && self.turn
            && self.unstored.is_empty()
            && all_of(&self.inbox).and(self.shown()).is_empty();
        if !ends || (declines && !may_decline) {
            return None;
        }
        self.tell([Told::TurnEnded]);
        if declines {
            self.decline(waiting);
            self.inbox.retain(|message| !waiting.has(*message));
            self.tracked = self.tracked.minus(waiting);
            self.rows = self.rows.minus(waiting);
        }
        self.turn = false;
        Some(())
    }

    fn decline(&mut self, messages: Set) {
        let ids = self.taken_ids(messages);
        self.declined = self.declined.with(ids.as_slice());
        self.tell(ids.iter().copied().map(Told::Declined));
    }

    fn refused_before(&self, consts: &Consts, asked: Set) -> Set {
        if consts.design == Design::AskedPassesRefused {
            return Set::EMPTY;
        }
        let passed = |message: &u8| asked.iter().any(|later| *message < later);
        self.with_chip(Chip::Queued).iter().filter(passed).collect()
    }

    fn ask(&mut self, again: Set, refused_before: Set) {
        for message in refused_before.iter() {
            self.chips[at(message)] = Chip::Sent;
            self.attempts[at(message)] += 1;
        }
        for message in again.or(refused_before).iter() {
            self.net.push(Sent {
                id: self.attempt(message),
                rewind_read: self.rewind_read,
            });
        }
    }

    fn settled_by_log(&self, consts: &Consts, taken_back: Ids, message: u8) -> Chip {
        let sent = self.attempt(message);
        let removed = consts.design != Design::RewindNamesNothing && self.removed.has(message);
        if taken_back.has(sent) {
            Chip::Back
        } else if sent == self.taken_in(message) && (self.log.has(&message) || removed) {
            Chip::Gone
        } else if self.declined.has(sent) {
            Chip::Queued
        } else {
            Chip::Sent
        }
    }

    fn reload(&mut self, consts: &Consts, known: &Reload) {
        for message in self.with_chip(Chip::Sent).iter() {
            let settled = self.settled_by_log(consts, known.taken_back, message);
            let waits = consts.events_pass_replies && known.unanswered.has(message);
            if settled == Chip::Gone || !waits {
                self.chips[at(message)] = settled;
            }
        }
        let asked = match consts.design {
            Design::NeverAsksAgain => Set::EMPTY,
            _ => self.with_chip(Chip::Sent),
        };
        let later = match consts.design {
            Design::AsksBeforeReply => Set::EMPTY,
            _ => asked.and(known.unanswered),
        };
        let now = asked.minus(later);
        self.rewind_read = self.resets;
        self.sees_turn = self.turn;
        self.waits_for_event = false;
        self.ask_later = later;
        self.ask(now, self.refused_before(consts, now));
    }

    fn unanswered(&self) -> Set {
        let on_the_way = self.net.iter().map(|sent| sent.id);
        let replies = self.told.iter().filter_map(|told| told.answers());
        on_the_way
            .chain(replies)
            .filter(|id| self.attempt(id.message) == *id)
            .map(|id| id.message)
            .collect()
    }

    fn settle_late_reply(&mut self, consts: &Consts, message: u8) {
        let hears_decline_later = self.told.has(&Told::Declined(self.attempt(message)));
        let settled = self.settled_by_log(consts, self.taken_back, message);
        let is_settled = settled != Chip::Sent && !(settled == Chip::Queued && hears_decline_later);
        if consts.events_pass_replies && is_settled {
            self.chips[at(message)] = settled;
            self.waits_for_event = consts.design == Design::LateReplyFlushesNothing
                && settled == Chip::Queued
                && !self.sees_turn;
        } else {
            let asked = Set::EMPTY.with(message);
            self.ask(asked, self.refused_before(consts, asked));
        }
    }

    fn hear(&mut self, consts: &Consts, place: usize) -> Option<()> {
        if !self.connected {
            return None;
        }
        let told = *self.told.as_slice().get(place)?;
        self.told.remove(place);
        self.waits_for_event &= told.answers().is_some();
        if told == Told::Rewound {
            let known = Reload {
                unanswered: self.unanswered(),
                taken_back: self.taken_back,
            };
            self.reload(consts, &known);
            return Some(());
        }
        let mine = told
            .about()
            .filter(|id| self.attempt(id.message) == *id)
            .map(|id| id.message);
        let unanswered = mine.filter(|message| self.chip(*message) == Chip::Sent);
        let was_to_ask = mine.is_some_and(|message| self.ask_later.has(message));
        if let (Some(message), Some(_)) = (mine, told.answers()) {
            self.ask_later.remove(message);
        }
        match (told, unanswered) {
            (Told::TookIn(_), Some(message)) if was_to_ask => {
                self.settle_late_reply(consts, message);
            }
            (Told::Declined(_), Some(message))
                if consts.events_pass_replies && self.unanswered().has(message) =>
            {
                self.ask_later.insert(message);
            }
            (Told::Echo(_), Some(message)) => self.chips[at(message)] = Chip::Gone,
            (Told::Refused(_) | Told::Declined(_), Some(message)) => {
                self.chips[at(message)] = Chip::Queued;
            }
            _ => {}
        }
        match told {
            Told::Echo(_) => self.sees_turn = true,
            Told::TurnEnded | Told::Refused(_) => self.sees_turn = false,
            Told::Rewound | Told::TookIn(_) | Told::Declined(_) => {}
        }
        Some(())
    }

    fn reconnect(&mut self, consts: &Consts) -> Option<()> {
        if self.connected || !self.harness_runs() {
            return None;
        }
        self.connected = true;
        let known = Reload {
            unanswered: Set::EMPTY,
            taken_back: match consts.design {
                Design::OnlyReplyTellsTakenBack => Ids::default(),
                _ => self.taken_back,
            },
        };
        self.reload(consts, &known);
        Some(())
    }

    fn stop_server(&mut self, clean: bool) -> Option<()> {
        (self.server_up).then(|| {
            self.leftover = if clean {
                Messages::default()
            } else {
                self.inbox
            };
            self.unstored.clear();
            self.lose_server();
        })
    }

    fn start_server(&mut self, consts: &Consts) -> Option<()> {
        (!self.server_up).then(|| {
            self.server_up = true;
            self.leftover.clear();
            if consts.design != Design::HidesLeftoverReads {
                let read = self.rows.and(self.given.messages());
                self.log.extend(read.minus(self.shown()).iter());
                self.rows = self.rows.minus(read);
            }
        })
    }

    fn cut_log(&mut self, keeps: u8) -> Set {
        let (kept, past) = self.log.as_slice().split_at(usize::from(keeps));
        let past = past.iter().copied().collect();
        self.log = Seq::of(kept);
        self.unwanted = self.unwanted.or(past);
        past
    }

    fn unheard_rewinds(&self) -> usize {
        let rewound = |told: &&Told| **told == Told::Rewound;
        self.told.iter().filter(rewound).count()
    }

    fn may_rewind(&self, consts: &Consts, keeps: u8) -> bool {
        self.harness_runs()
            && self.unstored.is_empty()
            && has_left(self.rewinds, consts.max_rewinds)
            && self.unheard_rewinds() < MAX_UNHEARD_REWINDS
            && usize::from(keeps) <= self.log.len()
    }

    fn rewind(&mut self, consts: &Consts, keeps: u8, claude_agrees: bool) -> Option<()> {
        let waiting = self.waiting();
        let cuts_log_only = consts.design == Design::CutsLogOnly;
        let withdrawn = if cuts_log_only { Set::EMPTY } else { waiting };
        let cuts = claude_agrees || waiting.is_empty() || cuts_log_only;
        let hands_back = !withdrawn.is_empty() && !cuts;
        if !self.may_rewind(consts, keeps) || (hands_back && !self.net.is_empty()) {
            return None;
        }
        self.rewinds += u8::from(consts.max_rewinds.is_some());
        let relaunches = cuts && (!claude_agrees || (cuts_log_only && !waiting.is_empty()));
        if cuts {
            self.cut_and_tell(consts, keeps, waiting, withdrawn, relaunches);
        } else {
            self.withdraw(withdrawn);
        }
        self.decline(withdrawn);
        Some(())
    }

    fn withdraw(&mut self, messages: Set) {
        self.rows = self.rows.minus(messages);
        self.inbox.retain(|message| !messages.has(*message));
        self.tracked = self.tracked.minus(messages);
    }

    fn cut_and_tell(
        &mut self,
        consts: &Consts,
        keeps: u8,
        waiting: Set,
        withdrawn: Set,
        relaunches: bool,
    ) {
        let past = self.cut_log(keeps);
        let kept = self.shown();
        self.resets += 1;
        self.removed = self.removed.or(past);
        self.unwanted = self.unwanted.or(withdrawn);
        if consts.design == Design::ForgetsEarlierDeclines {
            self.taken_back = Ids::default();
            self.declined = Ids::default();
        }
        self.take_back(withdrawn);
        if relaunches {
            let read = self.given.messages();
            self.remembers |= !waiting.is_empty() && !read.and(past).is_empty();
            self.launch(self.rows.and(kept));
        } else {
            self.given.keep(kept);
            self.withdraw(past.or(withdrawn));
            self.turn = !self.inbox.is_empty();
        }
        self.tell([Told::Rewound]);
    }

    fn take_back(&mut self, messages: Set) {
        let ids = self.taken_ids(messages);
        self.taken_back = self.taken_back.with(ids.as_slice());
    }

    fn tear_rewind(&mut self, consts: &Consts, keeps: u8) -> Option<()> {
        let may = consts.design == Design::LogsRewindAfterCut
            && self.may_rewind(consts, keeps)
            && self.waiting().is_empty();
        may.then(|| {
            self.rewinds += u8::from(consts.max_rewinds.is_some());
            self.cut_log(keeps);
            self.declined = Ids::default();
            self.removed = Set::EMPTY;
            self.taken_back = Ids::default();
            self.leftover.clear();
            self.lose_server();
        })
    }

    fn may_stop(&self, consts: &Consts, kind: StopKind) -> bool {
        self.connected
            && self.harness_runs()
            && self.net.is_empty()
            && self.told.is_empty()
            && match kind {
                StopKind::Heard => true,
                StopKind::LinkLost => has_left(self.drops, consts.max_drops),
                StopKind::Forced => self.unstored.is_empty(),
            }
    }

    fn stop(&mut self, consts: &Consts, kind: StopKind) -> Option<()> {
        if !self.may_stop(consts, kind) {
            return None;
        }
        let forced = kind == StopKind::Forced;
        let waiting = self.waiting();
        let cut = match kind {
            StopKind::LinkLost => Set::EMPTY,
            StopKind::Heard | StopKind::Forced => all_of(&self.inbox).and(self.shown()),
        };
        self.settle_chips(kind, waiting);
        self.release_rows(consts, forced, waiting, cut);
        self.unwanted = self.unwanted.or(cut);
        self.tracked = self.tracked.minus(waiting);
        if !forced {
            self.unwanted = self.unwanted.or(waiting);
            if consts.design != Design::LogsNoWithdrawal {
                self.take_back(waiting);
                self.declined = self.declined.with(self.taken_ids(waiting).as_slice());
            }
        }
        if kind == StopKind::LinkLost {
            self.drops += u8::from(consts.max_drops.is_some());
            self.connected = false;
            self.inbox.retain(|message| !waiting.has(*message));
        } else {
            self.inbox.clear();
            self.turn = false;
            self.sees_turn = false;
            self.claude_up = !forced;
        }
        Some(())
    }

    fn settle_chips(&mut self, kind: StopKind, waiting: Set) {
        let unanswered = self.with_chip(Chip::Sent).and(waiting);
        let queued = self.with_chip(Chip::Queued);
        match kind {
            StopKind::Heard => self.set_chips(unanswered.or(queued), Chip::Back),
            StopKind::LinkLost => self.set_chips(queued, Chip::Back),
            StopKind::Forced => self.set_chips(unanswered, Chip::Queued),
        }
    }

    fn release_rows(&mut self, consts: &Consts, forced: bool, waiting: Set, cut: Set) {
        let all = if forced { self.rows } else { waiting.or(cut) };
        let releases_later = match consts.design {
            Design::ClearsRowAfterStop => true,
            Design::ClearsRowAfterMark => forced,
            _ => false,
        };
        if releases_later {
            self.releasing = all;
            return;
        }
        self.releasing = Set::EMPTY;
        self.rows = self.rows.minus(match consts.design {
            Design::StopLeavesRow => waiting,
            _ => all,
        });
    }

    fn changes_nothing(&self, consts: &Consts, earlier: &[Told], told: Told) -> bool {
        let is_next = earlier.is_empty();
        let mine = told.about().filter(|id| self.attempt(id.message) == *id);
        let answers = mine.is_some_and(|id| self.chip(id.message) == Chip::Sent);
        let to_ask = mine.is_some_and(|id| self.ask_later.has(id.message));
        match told {
            _ if self.settled() == Set::of(&MESSAGES) => true,
            _ if self.waits_for_event && told.answers().is_none() => false,
            Told::TookIn(_) if consts.events_pass_replies => !answers && !to_ask,
            Told::TookIn(id) if self.settled().has(id.message) => true,
            Told::TookIn(_) => !to_ask && !earlier.contains(&Told::Rewound),
            Told::Echo(_) => is_next && !answers && self.sees_turn,
            Told::TurnEnded => is_next && !self.sees_turn,
            Told::Refused(_) => is_next && !answers && !to_ask && !self.sees_turn,
            Told::Declined(_) => mine.is_none() || (is_next && !answers),
            Told::Rewound => false,
        }
    }

    fn skip_idle_news(&mut self, consts: &Consts) {
        let idle = |state: &Self| {
            let told = state.told.as_slice();
            (0..told.len()).find(|at| state.changes_nothing(consts, &told[..*at], told[*at]))
        };
        while let Some(at) = idle(self) {
            self.told.remove(at);
        }
    }

    fn close_done_desktop(&mut self) {
        if self.is_desktop_done() {
            self.sees_turn = false;
            self.rewind_read = self.resets;
        }
    }

    fn goes_on(&self, consts: &Consts) -> bool {
        [
            Action::Send(1),
            Action::Send(2),
            Action::TurnEnds { declines: false },
            Action::Wake,
            Action::Serve,
            Action::ClaudeReads,
            Action::Stores,
            Action::Releases,
            Action::DeskReads,
            Action::Reconnects,
            Action::ServerStarts,
        ]
        .iter()
        .any(|action| self.next(consts, action).is_some())
    }

    fn may_be_asked_about(&self, message: u8) -> bool {
        !self.settled().has(message) || self.net.iter().any(|sent| sent.id.message == message)
    }

    fn settled(&self) -> Set {
        self.with_chip(Chip::Gone).or(self.with_chip(Chip::Back))
    }

    fn is_desktop_done(&self) -> bool {
        self.settled() == Set::of(&MESSAGES) && self.net.is_empty()
    }

    fn compare_rewinds_only(&mut self) {
        let relative = |read| if read == self.resets { UP_TO_DATE } else { 0 };
        self.rewind_read = relative(self.rewind_read);
        for sent in self.net.as_mut_slice() {
            sent.rewind_read = relative(sent.rewind_read);
        }
        self.resets = UP_TO_DATE;
    }

    fn forget_spent_ids(&mut self, message: u8) {
        let current = self.attempt(message);
        let sent = self.chip(message) == Chip::Sent;
        let on_the_way: Set = self
            .net
            .iter()
            .filter(|sent| sent.id.message == message)
            .map(|sent| sent.id.attempt)
            .collect();
        let is_told = self.told.iter().any(|told| told.about() == Some(current));
        let server_has = self.rows.has(message)
            || self.inbox.has(&message)
            || self.unstored.has(&message)
            || self.leftover.has(&message);
        let mut live = on_the_way;
        if sent || is_told || server_has || !on_the_way.is_empty() {
            live.insert(current.attempt);
        }
        if !live.has(self.taken[at(message)]) {
            self.taken[at(message)] = 0;
        }
        live.remove(0);
        let rank = |attempt: u8| live.iter().filter(|other| *other <= attempt).count() as u8;
        let renumbered = |attempt| Id {
            message,
            attempt: rank(attempt),
        };
        let mut declined = self.declined.without(message);
        let mut taken_back = self.taken_back.without(message);
        for attempt in live.iter() {
            let id = Id { message, attempt };
            let is_read = on_the_way.has(attempt) || (sent && id == current);
            if is_read && self.declined.has(id) {
                declined = declined.with(&[renumbered(attempt)]);
            }
            if sent && id == current && self.taken_back.has(id) {
                taken_back = taken_back.with(&[renumbered(attempt)]);
            }
        }
        self.declined = declined;
        self.taken_back = taken_back;
        self.attempts[at(message)] = rank(current.attempt);
        self.taken[at(message)] = rank(self.taken[at(message)]);
        for sent in self.net.as_mut_slice() {
            if sent.id.message == message {
                sent.id = renumbered(sent.id.attempt);
            }
        }
        for told in self.told.as_mut_slice() {
            *told = told.renamed(|id| match id {
                _ if id.message != message => id,
                _ if id == current => renumbered(id.attempt),
                _ => Id {
                    message,
                    attempt: NOT_THE_LAST,
                },
            });
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Type(message) => self.type_message(message),
            Action::Send(message) => self.send(consts, message),
            Action::LosesTrack(message) => self.lose_track(message),
            Action::TurnEnds { declines } => self.end_turn(declines),
            Action::ServerStops { clean } => self.stop_server(clean),
            Action::Rewind {
                keeps,
                claude_agrees,
            } => self.rewind(consts, keeps, claude_agrees),
            Action::RewindTorn { keeps } => self.tear_rewind(consts, keeps),
            Action::Wake => self.wake(),
            Action::Serve => self.serve(consts),
            Action::ClaudeReads => self.claude_reads(consts),
            Action::Stores => self.store(),
            Action::Releases => (!self.releasing.is_empty()).then(|| {
                self.rows = self.rows.minus(self.releasing);
                self.releasing = Set::EMPTY;
            }),
            Action::DeskReads => self.hear(consts, 0),
            Action::EventPassesReply if consts.events_pass_replies => {
                let is_event = |told: &Told| told.answers().is_none();
                let first = self.told.iter().position(is_event).filter(|at| *at > 0)?;
                self.hear(consts, first)
            }
            Action::EventPassesReply => None,
            Action::LinkDrops => (self.connected
                && !self.is_desktop_done()
                && has_left(self.drops, consts.max_drops))
            .then(|| {
                self.drops += u8::from(consts.max_drops.is_some());
                self.lose_link();
            }),
            Action::Reconnects => self.reconnect(consts),
            Action::LeftoverReads => self.leftover.pop().map(|message| self.read(message)),
            Action::Stop(kind) => self.stop(consts, kind),
            Action::ServerStarts => self.start_server(consts),
            Action::Done => self.is_quiet().then_some(()),
        }
    }
}

impl Model for KeptSends {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "Nothing is on its way over a cut link or waits in a claude that is not running, and the server took in no send that was never made.",
            holds: |s, _| {
                let link_is_empty = s.net.is_empty() && s.told.is_empty();
                let claude_is_empty = s.inbox.is_empty() && !s.turn;
                (s.connected || link_is_empty)
                    && (s.claude_up || claude_is_empty)
                    && (s.server_up || !s.claude_up)
                    && MESSAGES
                        .into_iter()
                        .all(|message| s.taken[at(message)] <= s.attempts[at(message)])
            },
        },
        Rule {
            name: "NothingLost",
            means: "A message the desktop let go of was read by claude, or a Stop or a rewind took it.",
            holds: |s, _| {
                !s.is_quiet()
                    || s.with_chip(Chip::Gone)
                        .within(s.given.messages().or(s.unwanted))
            },
        },
        Rule {
            name: "NothingStuck",
            means: "Once all is quiet, no message waits for an answer that will not come, holding up those behind it.",
            holds: |s, _| !s.is_quiet() || s.with_chip(Chip::Sent).is_empty(),
        },
        Rule {
            name: "GoesOn",
            means: "Until everything has settled, something can happen that is neither a fault nor a person's doing.",
            holds: |s, c| (s.is_quiet() && s.with_chip(Chip::Queued).is_empty()) || s.goes_on(c),
        },
        Rule {
            name: "ReadOnce",
            means: "Claude's conversation holds each message once.",
            holds: |s, _| !s.doubled && s.given.times.iter().all(|times| *times <= 1),
        },
        Rule {
            name: "InTypedOrder",
            means: "Claude reads the messages in the order they were typed.",
            holds: |s, _| s.given.in_order,
        },
        Rule {
            name: "TakenBackStays",
            means: "Claude never reads a message that a Stop cut or a rewind removed.",
            holds: |s, _| !s.revived,
        },
        Rule {
            name: "ReadIsShown",
            means: "What claude read is in the chat, or a row still says that it should be.",
            holds: |s, _| {
                !s.harness_runs()
                    || s.given
                        .messages()
                        .minus(s.unwanted)
                        .within(s.shown().or(s.rows))
            },
        },
        Rule {
            name: "RewindReachesClaude",
            means: "A rewind that met a waiting message left claude without what it cut, or cut nothing.",
            holds: |s, _| !s.remembers,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            connected: true,
            sees_turn: true,
            rewind_read: 0,
            attempts: [0; 2],
            chips: [Chip::New; 2],
            ask_later: Set::EMPTY,
            waits_for_event: false,
            net: Seq::default(),
            told: Seq::default(),
            server_up: true,
            claude_up: true,
            leftover: Seq::default(),
            inbox: Seq::default(),
            turn: true,
            tracked: Set::EMPTY,
            unstored: Seq::default(),
            releasing: Set::EMPTY,
            log: Seq::default(),
            taken: [0; 2],
            declined: Ids::default(),
            removed: Set::EMPTY,
            taken_back: Ids::default(),
            resets: 0,
            rows: Set::EMPTY,
            given: Conversation::default(),
            unwanted: Set::EMPTY,
            doubled: false,
            revived: false,
            remembers: false,
            drops: 0,
            rewinds: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        for message in MESSAGES {
            out.extend([
                Action::Type(message),
                Action::Send(message),
                Action::LosesTrack(message),
            ]);
        }
        for choice in [false, true] {
            out.extend([
                Action::TurnEnds { declines: choice },
                Action::ServerStops { clean: choice },
            ]);
        }
        for keeps in (0..).take(self.log.len() + 1) {
            out.extend([false, true].map(|claude_agrees| Action::Rewind {
                keeps,
                claude_agrees,
            }));
            if consts.design == Design::LogsRewindAfterCut {
                out.push(Action::RewindTorn { keeps });
            }
        }
        out.extend([
            Action::Wake,
            Action::Serve,
            Action::ClaudeReads,
            Action::Stores,
            Action::Releases,
            Action::DeskReads,
            Action::EventPassesReply,
            Action::LinkDrops,
            Action::Reconnects,
            Action::LeftoverReads,
            Action::Stop(StopKind::Heard),
            Action::Stop(StopKind::LinkLost),
            Action::Stop(StopKind::Forced),
            Action::ServerStarts,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        next.skip_idle_news(consts);
        next.close_done_desktop();
        Some(next)
    }

    fn without_dead_values(&self, _: &Consts) -> Self {
        let mut live = *self;
        let settled = self.settled();
        live.ask_later = self.ask_later.minus(settled);
        live.removed = self.removed.minus(settled);
        live.tracked = self
            .tracked
            .iter()
            .filter(|message| self.may_be_asked_about(*message))
            .collect();
        live.compare_rewinds_only();
        for message in MESSAGES {
            live.forget_spent_ids(message);
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Type(_) => "you type a message",
            Action::Send(_) => "the app sends the next one",
            Action::LosesTrack(_) => "the server forgets that it sent a message on",
            Action::TurnEnds { .. } => "the turn ends",
            Action::ServerStops { .. } => "the server stops or crashes",
            Action::Rewind { .. } => "another device rewinds",
            Action::RewindTorn { .. } => "another device rewinds, and the server crashes halfway",
            Action::Wake => "the server starts claude again",
            Action::Serve => "the server takes a send",
            Action::ClaudeReads => "claude reads a message",
            Action::Stores => "the chat shows what claude read",
            Action::Releases => "the server forgets a stopped message",
            Action::DeskReads => "the app reads what the server said",
            Action::EventPassesReply => "the app reads an event ahead of the reply to a send",
            Action::LinkDrops => "the link drops, or you close the app",
            Action::Reconnects => "the app comes back and reads the chat",
            Action::LeftoverReads => "the claude that outlived the server reads a message",
            Action::Stop(StopKind::Heard) => "you press stop",
            Action::Stop(StopKind::LinkLost) => {
                "you press stop, and the link drops before the answer"
            }
            Action::Stop(StopKind::Forced) => "you press force stop",
            Action::ServerStarts => "the next server starts",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let chips = MESSAGES.map(|message| format!("{message} {}", self.chip(message).label()));
        let server = match (self.server_up, self.claude_up) {
            (false, _) => "server down",
            (true, true) => "server up, claude runs",
            (true, false) => "server up, claude is not running",
        };
        let taken_back = MESSAGES
            .into_iter()
            .filter(|message| self.taken_back.has_message(*message))
            .collect();
        let lists = [
            ("kept", self.rows.iter().collect()),
            ("claude has yet to read", self.inbox.as_slice().to_vec()),
            (
                "a leftover has yet to read",
                self.leftover.as_slice().to_vec(),
            ),
            ("shown", self.log.as_slice().to_vec()),
            ("read", self.given.messages().iter().collect()),
            (
                "read, and not yet in the chat",
                self.unstored.as_slice().to_vec(),
            ),
            ("stopped, and still kept", self.releasing.iter().collect()),
            ("taken back", taken_back),
        ]
        .into_iter()
        .filter(|(_, messages)| !messages.is_empty())
        .map(|(about, messages)| {
            let messages: Vec<_> = messages.iter().map(u8::to_string).collect();
            format!(", {about} {}", messages.join(", "))
        })
        .collect::<String>();
        format!(
            "app {}: {}; {server}{lists}{}",
            if self.connected { "connected" } else { "away" },
            chips.join(", "),
            if self.remembers {
                ", claude still knows what a rewind cut"
            } else {
                ""
            }
        )
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "NothingLost",
    "NothingStuck",
    "GoesOn",
    "ReadOnce",
    "InTypedOrder",
    "TakenBackStays",
    "ReadIsShown",
    "RewindReachesClaude",
];

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        ("KeptSends", Design::Current),
        ("KeptSends-overtaken", Design::Current),
        ("KeptSends-passed", Design::PassesEarlyDecline),
        ("KeptSends-ahead", Design::AskedPassesRefused),
        ("KeptSends-ask", Design::NeverAsksAgain),
        ("KeptSends-cutonly", Design::CutsLogOnly),
        ("KeptSends-early", Design::AsksBeforeReply),
        ("KeptSends-forgets", Design::ForgetsEarlierDeclines),
        ("KeptSends-gate", Design::SendsBeforeAnswer),
        ("KeptSends-held", Design::ForgetsHeldRow),
        ("KeptSends-late", Design::ClearsRowAfterStop),
        ("KeptSends-mark", Design::ClearsRowAfterMark),
        ("KeptSends-newid", Design::TakesKnownIds),
        ("KeptSends-removed", Design::RewindNamesNothing),
        ("KeptSends-reply", Design::OnlyReplyTellsTakenBack),
        ("KeptSends-row", Design::KeepsNoRow),
        ("KeptSends-spent", Design::TakesDeclinedIds),
        ("KeptSends-stop", Design::StopLeavesRow),
        ("KeptSends-twostep", Design::LogsRewindAfterCut),
        ("KeptSends-unflushed", Design::LateReplyFlushesNothing),
        ("KeptSends-unlogged", Design::LogsNoWithdrawal),
        ("KeptSends-unshown", Design::HidesLeftoverReads),
        ("KeptSends-unstored", Design::DropsRowBeforeLog),
    ]
    .into_iter()
    .map(|(name, design)| {
        Box::new(Config::<KeptSends> {
            name,
            consts: Consts {
                max_drops: design.piles_up_sends().then_some(2),
                max_rewinds: design.piles_up_asks().then_some(2),
                events_pass_replies: matches!(
                    name,
                    "KeptSends-overtaken" | "KeptSends-passed" | "KeptSends-unflushed"
                ),
                design,
            },
            rules: RULES,
        }) as Box<dyn Check>
    })
    .collect()
}
