use std::cmp::Ordering;

use crate::check::{Check, Config, LeadsTo, Model, Rule};
use crate::kit::{Seq, Set};

const MESSAGES: usize = 4;
const CAP: u8 = 2;
const PROJECTS: [Project; 2] = [Project::A, Project::B];

type Id = u8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    ClearsEveryMessage,
    LeadsDecide,
    IgnoresChangedModes,
    ChecksBeforeTheLaunch,
    ResendsUnchecked,
    PullsFromRunningLead,
    PullsFromReplacedLead,
    AcceptsSentBack,
    SentCountsAsDelivered,
    ShownCountsAsDelivered,
    AnyReaderCounts,
    IgnoresWhoSits,
    OnlyRelaunchResends,
    WaitsForever,
    BusyCountsAsFailure,
    HandsSameIdTwice,
    GivesReadMessageAgain,
    SettlesHeldOnly,
    PicksAnyMessage,
    CountsNothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Crash,
    ReadGap,
    ReadRecovered,
    Drop,
    Busy,
    SeatChange,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    max_messages: u8,
    max_crashes: u8,
    max_changes: u8,
    handovers: bool,
    faults: &'static [Fault],
    tells_messages_apart: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Project {
    #[default]
    A,
    B,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    #[default]
    None,
    Message,
    Handover,
    Report,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Progress {
    #[default]
    Unsent,
    Waiting,
    Sending,
    Delivered,
    Declined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ClearedBy {
    Modes,
    Thread,
    User,
    Report,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Handover {
    Offered,
    SentBack,
    Accepted,
    Declined,
    Done,
    Removed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Message {
    from: Project,
    kind: Kind,
    marked: bool,
    progress: Progress,
    order: u8,
    cleared: Option<ClearedBy>,
    handover: Option<Handover>,
    returned: bool,
    approved: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Lead {
    bypass: bool,
    live: bool,
    given: Seq<Id, 3>,
    claimed: Set,
    held: Set,
    resent: Set,
    flight: Option<Id>,
    picked: bool,
    gave_up: bool,
    moved: bool,
    taking: bool,
    seen: Set,
    read: Set,
    last_read: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeadThreads {
    stored: u8,
    messages: [Message; MESSAGES],
    allowed: bool,
    unattended: u8,
    leads: [Lead; 2],
    crashes: u8,
    changes: u8,
    streak: u8,
    read_twice: bool,
    read_out_of_order: bool,
    ungated: bool,
    early: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decider {
    User,
    Lead,
}

#[derive(Clone, Copy, Debug)]
pub enum Answer {
    Accept,
    SendBack,
    Decline,
    Finish,
    Remove,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Send {
        from: Project,
        kind: Kind,
        marked: bool,
    },
    Decide {
        message: Id,
        by: Decider,
        allows_thread: bool,
    },
    OfferAgain {
        message: Id,
        by: Decider,
    },
    Decline(Id),
    DeclineSentBack(Id),
    Withdraw(Id),
    Answer {
        message: Id,
        answer: Answer,
    },
    DisallowThread,
    ChangeMode(Project),
    ServerDies,
    PullBack(Project),
    CountRead(Project),
    Pick {
        project: Project,
        message: Id,
    },
    HandOver(Project),
    Relaunch(Project),
    Show(Project),
    Read(Project),
    ReadAndDie(Project),
    ReadAsServerDies {
        project: Project,
        found_later: bool,
    },
    Drop {
        project: Project,
        forgets_held: bool,
    },
    Retry(Project),
    WaitTimeout(Project),
    Settle(Project),
    LeadDies(Project),
    SwitchEngine(Project),
    ChooseEngine(Project),
    TakeSeat(Project),
    SeatDone(Project),
    SeatBack(Project),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hearer {
    Server,
    Nobody,
}

#[derive(Clone, Copy)]
enum Duty {
    PullBack,
    Pick,
    HandOver,
    Start,
    Read,
    Settle,
    Retry,
    CountRead,
    SeatDone,
    TakeSeat,
}

impl Consts {
    fn is(&self, design: Design) -> bool {
        self.design == design
    }

    fn has(&self, fault: Fault) -> bool {
        self.faults.contains(&fault)
    }
}

impl Project {
    fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }
}

impl Message {
    fn is_sending(&self) -> bool {
        self.progress == Progress::Sending
    }

    fn close(&mut self) {
        self.progress = Progress::Declined;
        self.handover = self.handover.map(|_| Handover::Declined);
    }

    fn agrees(&self) -> bool {
        match self.progress {
            Progress::Unsent => false,
            Progress::Waiting => self.order == 0 && self.cleared.is_none(),
            Progress::Sending => self.order > 0 && self.cleared.is_some(),
            Progress::Delivered | Progress::Declined => true,
        }
    }

    fn is_settled(&self) -> bool {
        matches!(self.progress, Progress::Delivered | Progress::Declined)
    }

    fn still_asks_the_rules(&self, consts: &Consts) -> bool {
        !self.marked
            && match self.progress {
                Progress::Waiting => consts.is(Design::LeadsDecide),
                Progress::Sending => self.kind != Kind::Report && !self.approved,
                Progress::Unsent | Progress::Delivered | Progress::Declined => false,
            }
    }

    fn without_dead_values(&self) -> Self {
        match self.progress {
            Progress::Unsent => *self,
            Progress::Waiting => Self {
                approved: false,
                ..*self
            },
            Progress::Sending => Self {
                marked: self.marked && !self.approved,
                cleared: match self.cleared {
                    Some(ClearedBy::Thread) => Some(ClearedBy::Modes),
                    cleared => cleared,
                },
                ..*self
            },
            Progress::Delivered | Progress::Declined => self.settled_without_dead_values(),
        }
    }

    fn settled_without_dead_values(&self) -> Self {
        let read = Self {
            from: self.from,
            progress: self.progress,
            order: self.order,
            ..Self::default()
        };
        let unapproved = (self.marked || self.returned) && !self.approved;
        match self.handover {
            Some(Handover::Offered) => Self {
                handover: self.handover,
                marked: unapproved && !self.returned,
                returned: self.returned,
                approved: self.returned && !unapproved,
                ..read
            },
            Some(Handover::SentBack | Handover::Accepted) => Self {
                handover: self.handover,
                ..read
            },
            Some(Handover::Declined | Handover::Done | Handover::Removed) | None => read,
        }
    }
}

impl Lead {
    fn sits(&self) -> bool {
        !self.moved && !self.taking
    }

    fn agrees(&self, consts: &Consts) -> bool {
        (self.live || (self.given.is_empty() && self.claimed.is_empty()))
            && (self.flight.is_some() || !self.picked)
            && self.given.iter().all(|id| self.claimed.has(*id))
            && (self.resent.within(self.held) || consts.is(Design::OnlyRelaunchResends))
    }

    fn forget(&mut self, message: Id) {
        self.held.remove(message);
        self.resent.remove(message);
    }

    fn lose_harness(&mut self) {
        self.live = false;
        self.given.clear();
        self.claimed = Set::EMPTY;
    }

    fn drop_flight(&mut self) {
        self.flight = None;
        self.picked = false;
    }

    fn drop_settled(&mut self, settled: Set, consts: &Consts) {
        let done = self
            .flight
            .map_or(settled, |flight| settled.without(flight));
        let unread: Set = self.given.iter().copied().collect();
        self.claimed = self.claimed.minus(done);
        self.seen = self.seen.minus(done.minus(unread));
        if !consts.is(Design::ResendsUnchecked) {
            self.held = self.held.minus(settled);
            self.resent = self.resent.minus(done);
        }
    }

    fn drop_message(&mut self, id: Id) {
        self.forget(id);
        self.claimed.remove(id);
        self.seen.remove(id);
        self.read.remove(id);
    }

    fn may_still_read(&self, id: Id) -> bool {
        self.flight == Some(id) || self.given.has(&id) || self.held.has(id)
    }

    fn rename_messages(&mut self, renamed: impl Fn(Id) -> Id) {
        let rename = |ids: Set| {
            (1..=MESSAGES as Id)
                .filter(|id| ids.has(*id))
                .map(&renamed)
                .collect()
        };
        self.claimed = rename(self.claimed);
        self.held = rename(self.held);
        self.resent = rename(self.resent);
        self.seen = rename(self.seen);
        self.read = rename(self.read);
        self.flight = self.flight.map(&renamed);
        for id in self.given.as_mut_slice() {
            *id = renamed(*id);
        }
    }

    fn start_new_row(&mut self) {
        self.live = true;
        self.given.clear();
        self.claimed = Set::EMPTY;
        self.held = Set::EMPTY;
        self.resent = Set::EMPTY;
        self.seen = Set::EMPTY;
        self.gave_up = false;
    }
}

impl LeadThreads {
    fn message(&self, id: Id) -> &Message {
        &self.messages[usize::from(id) - 1]
    }

    fn message_mut(&mut self, id: Id) -> &mut Message {
        &mut self.messages[usize::from(id) - 1]
    }

    fn lead(&self, project: Project) -> &Lead {
        &self.leads[project as usize]
    }

    fn lead_mut(&mut self, project: Project) -> &mut Lead {
        &mut self.leads[project as usize]
    }

    fn receiver(&self, id: Id) -> Project {
        self.message(id).from.other()
    }

    fn ids(&self) -> impl Iterator<Item = Id> {
        1..=self.stored
    }

    fn next_order(&self) -> u8 {
        let given = self.messages.iter().map(|message| message.order);
        let read = self.leads.iter().map(|lead| lead.last_read);
        given.chain(read).fold(0, u8::max) + 1
    }

    fn both_bypass(&self) -> bool {
        self.leads.iter().all(|lead| lead.bypass)
    }

    fn gate(&self, consts: &Consts, kind: Kind, marked: bool) -> Option<ClearedBy> {
        if consts.is(Design::ClearsEveryMessage) {
            Some(ClearedBy::Modes)
        } else if marked || (self.unattended >= CAP && !consts.is(Design::CountsNothing)) {
            None
        } else if self.both_bypass() {
            Some(ClearedBy::Modes)
        } else {
            (kind == Kind::Message && self.allowed).then_some(ClearedBy::Thread)
        }
    }

    fn rules_let_go(&self, message: &Message) -> bool {
        !message.marked && (self.both_bypass() || (message.kind == Kind::Message && self.allowed))
    }

    fn is_legitimate(&self, id: Id) -> bool {
        let message = self.message(id);
        message.is_sending()
            && self.lead(message.from.other()).sits()
            && (message.kind == Kind::Report || message.approved || self.rules_let_go(message))
    }

    fn may_go(&self, consts: &Consts, id: Id) -> bool {
        let message = self.message(id);
        message.is_sending()
            && (matches!(message.cleared, Some(ClearedBy::User | ClearedBy::Report))
                || matches!(
                    consts.design,
                    Design::ClearsEveryMessage | Design::IgnoresChangedModes
                )
                || self.rules_let_go(message))
    }

    fn passes_last_check(&self, consts: &Consts, project: Project, id: Id) -> bool {
        let lead = self.lead(project);
        self.may_go(consts, id)
            && (lead.sits() || consts.is(Design::IgnoresWhoSits))
            && (!lead.seen.has(id) || consts.is(Design::GivesReadMessageAgain))
    }

    fn harness_has(&self, consts: &Consts, project: Project, id: Id) -> bool {
        let lead = self.lead(project);
        lead.live
            && lead.claimed.has(id)
            && !(consts.is(Design::PullsFromReplacedLead) && lead.taking)
    }

    fn may_be_given(&self, consts: &Consts, project: Project, id: Id) -> bool {
        let lead = self.lead(project);
        !lead.seen.has(id) || lead.taking || consts.is(Design::GivesReadMessageAgain)
    }

    fn owed(&self, project: Project) -> impl Iterator<Item = Id> {
        self.ids().filter(move |id| {
            let message = self.message(*id);
            message.from != project && message.is_sending()
        })
    }

    fn next_owed(&self, project: Project) -> Option<Id> {
        self.owed(project).min_by_key(|id| self.message(*id).order)
    }

    fn next_for_postman(&self, project: Project) -> Option<Id> {
        let free = self.lead(project).flight.is_none();
        free.then(|| self.next_owed(project)).flatten()
    }

    fn store(&mut self, message: Message) {
        self.stored += 1;
        *self.message_mut(self.stored) = message;
    }

    fn report(&mut self, consts: &Consts, from: Project) {
        if self.stored < consts.max_messages {
            self.store(Message {
                from,
                kind: Kind::Report,
                progress: Progress::Sending,
                order: self.next_order(),
                cleared: Some(ClearedBy::Report),
                ..Message::default()
            });
        }
    }

    fn send(&mut self, consts: &Consts, from: Project, kind: Kind, marked: bool) -> Option<()> {
        let sender = self.lead(from);
        if self.stored >= consts.max_messages || !sender.live || sender.taking {
            return None;
        }
        let cleared = self.gate(consts, kind, marked);
        let (progress, order) = match cleared {
            Some(_) => (Progress::Sending, self.next_order()),
            None => (Progress::Waiting, 0),
        };
        self.store(Message {
            from,
            kind,
            marked,
            progress,
            order,
            cleared,
            handover: (kind == Kind::Handover).then_some(Handover::Offered),
            returned: false,
            approved: false,
        });
        if cleared.is_some() {
            self.unattended += 1;
            self.streak += 1;
            self.lead_mut(from.other()).gave_up = false;
        }
        Some(())
    }

    fn decision_by(&mut self, id: Id, by: Decider) {
        let by_user = by == Decider::User;
        self.message_mut(id).approved = by_user;
        self.unattended = 0;
        if by_user {
            self.streak = 0;
        }
    }

    fn decide(&mut self, id: Id, by: Decider, allows_thread: bool) -> Option<()> {
        let message = *self.message(id);
        let may_allow = by == Decider::User
            && message.kind == Kind::Message
            && !message.marked
            && !self.allowed;
        if message.progress != Progress::Waiting || (allows_thread && !may_allow) {
            return None;
        }
        let order = self.next_order();
        self.decision_by(id, by);
        let message = self.message_mut(id);
        message.progress = Progress::Sending;
        message.order = order;
        message.cleared = Some(ClearedBy::User);
        self.allowed |= allows_thread;
        self.lead_mut(self.receiver(id)).gave_up = false;
        Some(())
    }

    fn offer_again(&mut self, consts: &Consts, id: Id, by: Decider) -> Option<()> {
        if self.message(id).handover != Some(Handover::SentBack) {
            return None;
        }
        self.decision_by(id, by);
        self.message_mut(id).handover = Some(Handover::Offered);
        self.report(consts, self.message(id).from);
        Some(())
    }

    fn person_stepped_in(&mut self) {
        self.unattended = 0;
        self.streak = 0;
    }

    fn withdraw(&mut self, id: Id) -> Option<()> {
        let message = self.message_mut(id);
        if message.kind == Kind::Report
            || !matches!(message.progress, Progress::Waiting | Progress::Sending)
        {
            return None;
        }
        message.close();
        self.changes += 1;
        self.lead_mut(self.receiver(id)).forget(id);
        Some(())
    }

    fn was_read_by_sitting_lead(&self, id: Id) -> bool {
        let reader = self.lead(self.receiver(id));
        reader.read.has(id) && reader.live && !reader.taking
    }

    fn answer(&mut self, consts: &Consts, id: Id, answer: Answer) -> Option<()> {
        let message = *self.message(id);
        let handover = message.handover?;
        if message.progress != Progress::Delivered || !self.was_read_by_sitting_lead(id) {
            return None;
        }
        let stored = self.message_mut(id);
        stored.handover = Some(match (answer, handover) {
            (Answer::Accept, Handover::Offered) => Handover::Accepted,
            (Answer::Accept, Handover::SentBack) if consts.is(Design::AcceptsSentBack) => {
                Handover::Accepted
            }
            (Answer::SendBack, Handover::Offered) if !message.returned => {
                stored.returned = true;
                stored.approved = false;
                Handover::SentBack
            }
            (Answer::Decline, Handover::Offered) => Handover::Declined,
            (Answer::Finish, Handover::Accepted) => Handover::Done,
            (Answer::Remove, Handover::Accepted) => Handover::Removed,
            _ => return None,
        });
        match answer {
            Answer::Accept => {
                let needs_approval = message.marked || message.returned;
                self.early |=
                    handover == Handover::SentBack || (needs_approval && !message.approved);
            }
            Answer::Finish => self.person_stepped_in(),
            Answer::SendBack | Answer::Decline | Answer::Remove => {}
        }
        self.report(consts, self.receiver(id));
        Some(())
    }

    fn pull_back(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let id = self.next_for_postman(project)?;
        let stays = self.may_go(consts, id)
            || (self.harness_has(consts, project, id) && !consts.is(Design::PullsFromRunningLead));
        if stays || !self.may_be_given(consts, project, id) {
            return None;
        }
        let message = self.message_mut(id);
        message.progress = Progress::Waiting;
        message.cleared = None;
        message.order = 0;
        self.lead_mut(project).forget(id);
        Some(())
    }

    fn count_read(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let id = self.next_for_postman(project)?;
        let lead = self.lead(project);
        if lead.taking || !lead.seen.has(id) || consts.is(Design::GivesReadMessageAgain) {
            return None;
        }
        self.count_as_read(project, id);
        self.message_mut(id).progress = Progress::Delivered;
        Some(())
    }

    fn pick(&mut self, consts: &Consts, project: Project, id: Id) -> Option<()> {
        let goes = self.may_go(consts, id) || self.harness_has(consts, project, id);
        if !goes || !self.may_be_given(consts, project, id) {
            return None;
        }
        let lead = self.lead_mut(project);
        lead.flight = Some(id);
        lead.picked = true;
        Some(())
    }

    fn hand_over(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let lead = self.lead(project);
        let id = lead.flight?;
        if !lead.picked || !lead.live || !lead.sits() {
            return None;
        }
        let already_handed = lead.claimed.has(id) && !consts.is(Design::HandsSameIdTwice);
        let goes =
            self.passes_last_check(consts, project, id) || consts.is(Design::ChecksBeforeTheLaunch);
        let legitimate = self.is_legitimate(id);
        let lead = self.lead_mut(project);
        lead.picked = false;
        if already_handed {
            return Some(());
        }
        if !goes {
            lead.flight = None;
            return Some(());
        }
        if consts.is(Design::OnlyRelaunchResends) {
            if !lead.resent.has(id) {
                lead.given.push(id);
            }
        } else {
            lead.given.push(id);
            lead.resent.remove(id);
        }
        lead.claimed.insert(id);
        lead.held.insert(id);
        self.ungated |= !legitimate;
        if consts.is(Design::SentCountsAsDelivered) {
            self.message_mut(id).progress = Progress::Delivered;
        }
        Some(())
    }

    fn relaunch(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let lead = self.lead(project);
        if lead.live || lead.taking {
            return None;
        }
        let mut again: Seq<Id, 3> = self
            .ids()
            .filter(|id| lead.held.has(*id) && !lead.resent.has(*id))
            .filter(|id| {
                consts.is(Design::ResendsUnchecked) || self.passes_last_check(consts, project, *id)
            })
            .collect();
        again
            .as_mut_slice()
            .sort_by_key(|id| self.message(*id).order);
        let resent: Set = again.iter().copied().collect();
        self.ungated |= again.iter().any(|id| !self.is_legitimate(*id));
        let lead = self.lead_mut(project);
        lead.live = true;
        lead.given = again;
        lead.claimed = resent;
        lead.held = resent;
        lead.resent = if consts.is(Design::OnlyRelaunchResends) {
            lead.resent.or(resent)
        } else {
            resent
        };
        lead.gave_up = false;
        Some(())
    }

    fn show(&mut self, project: Project) -> Option<()> {
        let lead = self.lead(project);
        let id = lead.given.first().filter(|_| lead.live)?;
        if !self.message(id).is_sending() {
            return None;
        }
        self.message_mut(id).progress = Progress::Delivered;
        Some(())
    }

    fn note_order(&mut self, project: Project, id: Id) {
        let order = self.message(id).order;
        let lead = self.lead_mut(project);
        let late = order > 0 && order < lead.last_read;
        if order > 0 {
            lead.last_read = order;
        }
        self.read_out_of_order |= late;
    }

    fn count_as_read(&mut self, project: Project, id: Id) {
        let lead = self.lead_mut(project);
        let again = lead.read.has(id);
        lead.read.insert(id);
        self.read_twice |= again;
    }

    fn read_next(&mut self, project: Project, hearer: Hearer) -> Option<Id> {
        let lead = self.lead_mut(project);
        if !lead.live {
            return None;
        }
        let id = lead.given.pop()?;
        let (sits, was_seen) = (!lead.taking, lead.seen.has(id));
        if !sits && hearer == Hearer::Server {
            lead.seen.insert(id);
        }
        if sits && was_seen {
            self.count_as_read(project, id);
        }
        if sits {
            self.count_as_read(project, id);
        }
        self.note_order(project, id);
        Some(id)
    }

    fn read(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let id = self.read_next(project, Hearer::Server)?;
        let lead = self.lead_mut(project);
        lead.forget(id);
        let counts = !lead.taking || consts.is(Design::AnyReaderCounts);
        let message = self.message_mut(id);
        if message.is_sending() && counts {
            message.progress = Progress::Delivered;
        }
        Some(())
    }

    fn read_and_die(&mut self, project: Project) -> Option<()> {
        self.read_next(project, Hearer::Nobody)?;
        let lead = self.lead_mut(project);
        lead.lose_harness();
        lead.drop_flight();
        self.crashes += 1;
        Some(())
    }

    fn read_as_server_dies(
        &mut self,
        consts: &Consts,
        project: Project,
        found_later: bool,
    ) -> Option<()> {
        let id = self.read_next(project, Hearer::Nobody)?;
        self.server_dies();
        let lead = self.lead_mut(project);
        if found_later {
            if !lead.held.has(id) {
                return None;
            }
            lead.forget(id);
            if !consts.is(Design::SettlesHeldOnly) {
                let message = self.message_mut(id);
                if message.is_sending() {
                    message.progress = Progress::Delivered;
                }
            }
        }
        Some(())
    }

    fn give_back(&mut self, project: Project, forgets_held: bool) -> Option<()> {
        let lead = self.lead_mut(project);
        if !lead.live {
            return None;
        }
        let id = lead.given.pop()?;
        if forgets_held && !lead.held.has(id) {
            return None;
        }
        lead.claimed.remove(id);
        if forgets_held {
            lead.forget(id);
        }
        lead.gave_up = false;
        self.crashes += 1;
        Some(())
    }

    fn waited_on(&self, project: Project) -> Option<Id> {
        let lead = self.lead(project);
        lead.flight.filter(|_| !lead.picked && lead.live)
    }

    fn is_unread(&self, project: Project, id: Id) -> bool {
        let lead = self.lead(project);
        lead.claimed.has(id) && !lead.seen.has(id)
    }

    fn retry(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let id = self.waited_on(project)?;
        if consts.is(Design::WaitsForever) || self.is_unread(project, id) {
            return None;
        }
        self.lead_mut(project).flight = None;
        Some(())
    }

    fn wait_timeout(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let id = self.waited_on(project)?;
        if !self.is_unread(project, id) {
            return None;
        }
        self.crashes += 1;
        let lead = self.lead_mut(project);
        lead.flight = None;
        lead.gave_up |= consts.is(Design::BusyCountsAsFailure);
        Some(())
    }

    fn settle(&mut self, project: Project) -> Option<()> {
        let id = self.lead(project).flight?;
        if self.message(id).is_sending() {
            return None;
        }
        self.lead_mut(project).drop_flight();
        Some(())
    }

    fn lead_dies(&mut self, project: Project) -> Option<()> {
        self.crashes += 1;
        let lead = self.lead_mut(project);
        if !lead.live {
            return None;
        }
        lead.lose_harness();
        if !(lead.picked && lead.taking) {
            lead.drop_flight();
        }
        Some(())
    }

    fn switch_engine(&mut self, project: Project) -> Option<()> {
        self.crashes += 1;
        let lead = self.lead_mut(project);
        if lead.taking {
            return None;
        }
        lead.start_new_row();
        lead.drop_flight();
        lead.moved = false;
        Some(())
    }

    fn choose_engine(&mut self, consts: &Consts, project: Project) -> Option<()> {
        let lead = self.lead(project);
        let (goes_back, taking) = (lead.moved, lead.taking);
        if taking || (!goes_back && self.crashes >= consts.max_crashes) {
            return None;
        }
        self.crashes += u8::from(!goes_back);
        self.lead_mut(project).moved = !goes_back;
        Some(())
    }

    fn seat_done(&mut self, project: Project) {
        let lead = self.lead_mut(project);
        lead.taking = false;
        lead.start_new_row();
        if !lead.picked {
            lead.flight = None;
        }
    }

    fn seat_back(&mut self, project: Project) {
        self.crashes += 1;
        let lead = self.lead_mut(project);
        lead.taking = false;
        lead.moved = true;
        if lead.picked {
            lead.drop_flight();
        }
    }

    fn server_dies(&mut self) {
        self.crashes += 1;
        for lead in &mut self.leads {
            lead.lose_harness();
            lead.drop_flight();
            lead.gave_up = false;
            if lead.taking {
                lead.taking = false;
                lead.held = Set::EMPTY;
                lead.resent = Set::EMPTY;
                lead.seen = Set::EMPTY;
            }
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Send { from, kind, marked } => self.send(consts, from, kind, marked),
            Action::Decide {
                message,
                by,
                allows_thread,
            } => self.decide(message, by, allows_thread),
            Action::OfferAgain { message, by } => self.offer_again(consts, message, by),
            Action::Decline(id) => {
                self.person_stepped_in();
                let message = self.message_mut(id);
                (message.progress == Progress::Waiting).then(|| message.close())?;
                self.report(consts, self.receiver(id));
                Some(())
            }
            Action::DeclineSentBack(id) => {
                self.person_stepped_in();
                let handover = &mut self.message_mut(id).handover;
                (*handover == Some(Handover::SentBack))
                    .then(|| *handover = Some(Handover::Declined))?;
                self.report(consts, self.receiver(id));
                self.report(consts, self.message(id).from);
                Some(())
            }
            Action::Withdraw(id) => self.withdraw(id),
            Action::Answer { message, answer } => self.answer(consts, message, answer),
            Action::DisallowThread => {
                self.changes += 1;
                self.allowed.then(|| self.allowed = false)
            }
            Action::ChangeMode(project) => {
                self.changes += 1;
                self.lead_mut(project).bypass ^= true;
                Some(())
            }
            Action::ServerDies => {
                self.server_dies();
                Some(())
            }
            Action::PullBack(project) => self.pull_back(consts, project),
            Action::CountRead(project) => self.count_read(consts, project),
            Action::Pick { project, message } => self.pick(consts, project, message),
            Action::HandOver(project) => self.hand_over(consts, project),
            Action::Relaunch(project) => self.relaunch(consts, project),
            Action::Show(project) => self.show(project),
            Action::Read(project) => self.read(consts, project),
            Action::ReadAndDie(project) => self.read_and_die(project),
            Action::ReadAsServerDies {
                project,
                found_later,
            } => self.read_as_server_dies(consts, project, found_later),
            Action::Drop {
                project,
                forgets_held,
            } => self.give_back(project, forgets_held),
            Action::Retry(project) => self.retry(consts, project),
            Action::WaitTimeout(project) => self.wait_timeout(consts, project),
            Action::Settle(project) => self.settle(project),
            Action::LeadDies(project) => self.lead_dies(project),
            Action::SwitchEngine(project) => self.switch_engine(project),
            Action::ChooseEngine(project) => self.choose_engine(consts, project),
            Action::TakeSeat(project) => {
                let lead = self.lead_mut(project);
                lead.moved = false;
                lead.taking = true;
                Some(())
            }
            Action::SeatDone(project) => {
                self.seat_done(project);
                Some(())
            }
            Action::SeatBack(project) => {
                self.seat_back(project);
                Some(())
            }
        }
    }

    fn send_actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if self.stored >= consts.max_messages {
            return;
        }
        let kinds: &[Kind] = if consts.handovers {
            &[Kind::Message, Kind::Handover]
        } else {
            &[Kind::Message]
        };
        for from in PROJECTS {
            for kind in kinds.iter().copied() {
                out.extend([false, true].map(|marked| Action::Send { from, kind, marked }));
            }
        }
    }

    fn message_actions(&self, consts: &Consts, id: Id, out: &mut Vec<Action>) {
        let message = self.message(id);
        let deciders: &[Decider] = if consts.is(Design::LeadsDecide) {
            &[Decider::User, Decider::Lead]
        } else {
            &[Decider::User]
        };
        if message.progress == Progress::Waiting {
            for by in deciders.iter().copied() {
                out.extend([false, true].map(|allows_thread| Action::Decide {
                    message: id,
                    by,
                    allows_thread,
                }));
            }
            out.push(Action::Decline(id));
        }
        if message.handover == Some(Handover::SentBack) {
            out.extend(deciders.iter().map(|by| Action::OfferAgain {
                message: id,
                by: *by,
            }));
            out.push(Action::DeclineSentBack(id));
        }
        if self.changes < consts.max_changes {
            out.push(Action::Withdraw(id));
        }
        let answers: &[Answer] = match message.handover {
            Some(Handover::Offered) => &[Answer::Accept, Answer::SendBack, Answer::Decline],
            Some(Handover::SentBack) => &[Answer::Accept],
            Some(Handover::Accepted) => &[Answer::Finish, Answer::Remove],
            Some(Handover::Declined | Handover::Done | Handover::Removed) | None => &[],
        };
        out.extend(answers.iter().map(|answer| Action::Answer {
            message: id,
            answer: *answer,
        }));
    }

    fn postman_actions(&self, consts: &Consts, project: Project, out: &mut Vec<Action>) {
        let lead = self.lead(project);
        match lead.flight {
            Some(_) if lead.picked => {
                out.extend([Action::HandOver(project), Action::Settle(project)]);
            }
            Some(_) => out.extend([Action::Retry(project), Action::Settle(project)]),
            None => {
                out.extend([Action::PullBack(project), Action::CountRead(project)]);
                let pick = |message| Action::Pick { project, message };
                match consts.design {
                    _ if lead.gave_up => {}
                    Design::PicksAnyMessage => out.extend(self.owed(project).map(pick)),
                    _ => out.extend(self.next_owed(project).map(pick)),
                }
            }
        }
    }

    fn lead_actions(&self, project: Project, out: &mut Vec<Action>) {
        let lead = self.lead(project);
        if !lead.live && !lead.taking {
            out.push(Action::Relaunch(project));
        }
        if lead.live && !lead.given.is_empty() {
            out.push(Action::Read(project));
        }
        if lead.moved {
            out.push(Action::TakeSeat(project));
        }
        if lead.taking {
            out.push(Action::SeatDone(project));
        }
    }

    fn fault_actions(&self, consts: &Consts, project: Project, out: &mut Vec<Action>) {
        if consts.has(Fault::SeatChange) {
            out.push(Action::ChooseEngine(project));
        }
        if self.crashes >= consts.max_crashes {
            return;
        }
        if self.lead(project).taking {
            out.push(Action::SeatBack(project));
        }
        for fault in consts.faults {
            match fault {
                Fault::Crash => {
                    out.extend([Action::LeadDies(project), Action::SwitchEngine(project)]);
                }
                Fault::ReadGap => {
                    out.push(Action::ReadAndDie(project));
                    out.push(Action::ReadAsServerDies {
                        project,
                        found_later: false,
                    });
                }
                Fault::ReadRecovered => {
                    out.push(Action::ReadAsServerDies {
                        project,
                        found_later: true,
                    });
                }
                Fault::Drop => out.extend([false, true].map(|forgets_held| Action::Drop {
                    project,
                    forgets_held,
                })),
                Fault::Busy => out.push(Action::WaitTimeout(project)),
                Fault::SeatChange => {}
            }
        }
    }

    fn duty(&self, action: &Action) -> Option<(Duty, Project)> {
        match *action {
            Action::PullBack(project) => Some((Duty::PullBack, project)),
            Action::Pick { project, .. } => Some((Duty::Pick, project)),
            Action::HandOver(project) => Some((Duty::HandOver, project)),
            Action::Relaunch(project) => {
                let lead = self.lead(project);
                (lead.picked && !lead.moved).then_some((Duty::Start, project))
            }
            Action::Read(project)
            | Action::ReadAndDie(project)
            | Action::ReadAsServerDies { project, .. } => Some((Duty::Read, project)),
            Action::Settle(project) => Some((Duty::Settle, project)),
            Action::Retry(project) => Some((Duty::Retry, project)),
            Action::CountRead(project) => Some((Duty::CountRead, project)),
            Action::SeatDone(project) => Some((Duty::SeatDone, project)),
            Action::TakeSeat(project) => self
                .lead(project)
                .picked
                .then_some((Duty::TakeSeat, project)),
            _ => None,
        }
    }
}

impl Model for LeadThreads {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;

    const HAS_LEADS_TO: bool = true;
    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "What the parts of the server know of a message agree: one being sent has its place and who cleared it, one that waits has neither, and a harness that is gone has nothing.",
            holds: |s, c| {
                s.stored <= c.max_messages
                    && s.ids().all(|id| s.message(id).agrees())
                    && s.leads.iter().all(|lead| lead.agrees(c))
            },
        },
        Rule {
            name: "ReadOnce",
            means: "No Lead reads a message twice.",
            holds: |s, _| !s.read_twice,
        },
        Rule {
            name: "InOrder",
            means: "A Lead reads messages in the order they were cleared.",
            holds: |s, _| !s.read_out_of_order,
        },
        Rule {
            name: "DeliveredWasRead",
            means: "Nothing is marked delivered that the Lead that sat has not read.",
            holds: |s, _| {
                s.ids().all(|id| {
                    s.message(id).progress != Progress::Delivered
                        || s.lead(s.receiver(id)).read.has(id)
                })
            },
        },
        Rule {
            name: "OnlyWhatMayGo",
            means: "Nothing is handed over that was withdrawn, or that the user's rules don't allow at that moment, or to a Lead that is replaced or runs on an engine the user left.",
            holds: |s, _| !s.ungated,
        },
        Rule {
            name: "WaitsUnread",
            means: "A message that waits for the user is with no Lead: not read, and not on its way.",
            holds: |s, _| {
                s.ids().all(|id| {
                    let receiver = s.lead(s.receiver(id));
                    s.message(id).progress != Progress::Waiting
                        || !(receiver.read.has(id) || receiver.given.has(&id))
                })
            },
        },
        Rule {
            name: "NoEarlyStart",
            means: "No handover is accepted while it waits for the user.",
            holds: |s, _| !s.early,
        },
        Rule {
            name: "Bounded",
            means: "Two Leads left alone stop at the cap.",
            holds: |s, _| s.streak <= CAP,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let start = |[a, b]: [bool; 2]| {
            let lead = |bypass| Lead {
                bypass,
                live: true,
                ..Lead::default()
            };
            Self {
                stored: 0,
                messages: [Message::default(); MESSAGES],
                allowed: false,
                unattended: 0,
                leads: [lead(a), lead(b)],
                crashes: 0,
                changes: 0,
                streak: 0,
                read_twice: false,
                read_out_of_order: false,
                ungated: false,
                early: false,
            }
        };
        [[false, false], [false, true], [true, false], [true, true]]
            .map(start)
            .to_vec()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        self.send_actions(consts, out);
        for id in self.ids() {
            self.message_actions(consts, id, out);
        }
        if self.changes < consts.max_changes {
            out.push(Action::DisallowThread);
            out.extend(PROJECTS.map(Action::ChangeMode));
        }
        if consts.has(Fault::Crash) && self.crashes < consts.max_crashes {
            out.push(Action::ServerDies);
        }
        for project in PROJECTS {
            self.postman_actions(consts, project, out);
            self.lead_actions(project, out);
            self.fault_actions(consts, project, out);
            if consts.is(Design::ShownCountsAsDelivered) {
                out.push(Action::Show(project));
            }
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn leads_to(consts: &Consts) -> Vec<LeadsTo<Self>> {
        let settles = |id: Id| LeadsTo {
            name: "NeverLost",
            means: "Every cleared message is settled: read, held back for the user, or declined.",
            from: Box::new(move |s: &Self, _: &Consts| s.message(id).is_sending()),
            to: Box::new(move |s: &Self, _: &Consts| !s.message(id).is_sending()),
        };
        (1..=consts.max_messages).map(settles).collect()
    }

    fn weakly_fair(&self, _: &Consts, action: &Action, _: &Self, out: &mut Vec<u16>) {
        out.extend(
            self.duty(action)
                .map(|(duty, project)| duty as u16 * 2 + project as u16),
        );
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        live.drop_what_is_settled(consts);
        live.drop_what_no_send_reads(consts);
        for project in PROJECTS {
            live.rank_orders(project);
        }
        if consts.tells_messages_apart {
            live
        } else {
            live.in_standard_order()
        }
    }

    fn say(action: &Action) -> String {
        match *action {
            Action::Send { from, kind, marked } => {
                let what = match kind {
                    Kind::Handover => "hands work over to the other Lead",
                    _ => "writes to the other Lead",
                };
                let asks = if marked {
                    ", asking for your review"
                } else {
                    ""
                };
                format!("{}'s Lead {what}{asks}", from.name())
            }
            Action::Decide {
                message,
                by,
                allows_thread,
            } => match (by, allows_thread) {
                (Decider::User, false) => format!("you approve message {message}"),
                (Decider::User, true) => format!("you approve message {message} and the thread"),
                (Decider::Lead, _) => format!("a Lead approves message {message}"),
            },
            Action::OfferAgain { message, by } => match by {
                Decider::User => format!("you offer handover {message} again"),
                Decider::Lead => format!("a Lead offers handover {message} again"),
            },
            Action::Decline(message) => format!("you decline message {message}"),
            Action::DeclineSentBack(message) => format!("you drop handover {message}"),
            Action::Withdraw(message) => {
                format!("message {message} is taken back for a newer one, or with its project")
            }
            Action::Answer { message, answer } => {
                let does = match answer {
                    Answer::Accept => "accepts",
                    Answer::SendBack => "sends back",
                    Answer::Decline => "declines",
                    Answer::Finish => "finishes",
                    Answer::Remove => "has removed",
                };
                format!("the other Lead {does} handover {message}")
            }
            Action::DisallowThread => "you no longer allow the thread".into(),
            Action::ChangeMode(p) => format!("you change the mode of {}'s Lead", p.name()),
            Action::ServerDies => "the server stops".into(),
            Action::PullBack(p) => {
                format!("{}'s postman gives the message back to you", p.name())
            }
            Action::CountRead(p) => {
                format!("{}'s postman sees that its Lead read the message", p.name())
            }
            Action::Pick { project, message } => {
                format!("{}'s postman picks message {message}", project.name())
            }
            Action::HandOver(p) => format!(
                "{}'s postman checks the message a last time and hands it over",
                p.name()
            ),
            Action::Relaunch(p) => {
                format!("{}'s Lead starts and is given what was held", p.name())
            }
            Action::Show(p) => format!("{}'s chat shows the message", p.name()),
            Action::Read(p) => format!("{}'s Lead reads the message", p.name()),
            Action::ReadAndDie(p) => format!(
                "{}'s Lead reads the message and dies before the server stores that",
                p.name()
            ),
            Action::ReadAsServerDies {
                project,
                found_later,
            } => {
                let found = if found_later {
                    ", which finds that out when it starts again"
                } else {
                    ""
                };
                format!(
                    "{}'s Lead reads the message as the server stops{found}",
                    project.name()
                )
            }
            Action::Drop {
                project,
                forgets_held,
            } => {
                let refused = if forgets_held {
                    ", and it is not given again"
                } else {
                    ""
                };
                format!(
                    "{}'s Lead gives the message back unread{refused}",
                    project.name()
                )
            }
            Action::Retry(p) => format!("{}'s postman starts the message over", p.name()),
            Action::WaitTimeout(p) => {
                format!(
                    "{}'s postman has waited long enough on a busy Lead",
                    p.name()
                )
            }
            Action::Settle(p) => format!("{}'s postman is done with the message", p.name()),
            Action::LeadDies(p) => format!("{}'s Lead dies", p.name()),
            Action::SwitchEngine(p) => format!("{}'s Lead is replaced on another engine", p.name()),
            Action::ChooseEngine(p) => format!("you choose the engine of {}'s Lead", p.name()),
            Action::TakeSeat(p) => format!("a new Lead takes the seat in {}", p.name()),
            Action::SeatDone(p) => {
                format!(
                    "the new Lead of {} runs, and the old one is stopped",
                    p.name()
                )
            }
            Action::SeatBack(p) => {
                format!(
                    "the new Lead of {} fails to start, and the old one sits again",
                    p.name()
                )
            }
        }
    }

    fn scene(&self) -> String {
        let messages = self.ids().map(|id| {
            let message = self.message(id);
            let progress = match message.progress {
                Progress::Unsent => "unsent",
                Progress::Waiting => "waits for you",
                Progress::Sending => "is being sent",
                Progress::Delivered => "is delivered",
                Progress::Declined => "is declined",
            };
            let handover = message.handover.map_or("", |handover| match handover {
                Handover::Offered => " (work offered)",
                Handover::SentBack => " (work sent back)",
                Handover::Accepted => " (work accepted)",
                Handover::Declined => " (work declined)",
                Handover::Done => " (work done)",
                Handover::Removed => " (work removed)",
            });
            format!(
                "message {id} from {} {progress}{handover}",
                message.from.name()
            )
        });
        let leads = PROJECTS.map(|project| {
            let lead = self.lead(project);
            let runs = match (lead.taking, lead.live) {
                (true, _) => "is being replaced",
                (false, true) => "runs",
                (false, false) => "is down",
            };
            let engine = if lead.moved {
                " on an engine you left"
            } else {
                ""
            };
            let queue = if lead.given.is_empty() {
                String::new()
            } else {
                format!(", has yet to read {:?}", lead.given.as_slice())
            };
            format!("{}'s Lead {runs}{engine}{queue}", project.name())
        });
        messages.chain(leads).collect::<Vec<_>>().join("; ")
    }
}

const TALK_RULES: &[&str] = &[
    "TypeOK",
    "ReadOnce",
    "InOrder",
    "DeliveredWasRead",
    "OnlyWhatMayGo",
    "WaitsUnread",
    "Bounded",
];

const TALK_RULES_AND_NEVER_LOST: &[&str] = &[
    "TypeOK",
    "ReadOnce",
    "InOrder",
    "DeliveredWasRead",
    "OnlyWhatMayGo",
    "WaitsUnread",
    "Bounded",
    "NeverLost",
];

const SAFETY_RULES: &[&str] = &[
    "TypeOK",
    "ReadOnce",
    "InOrder",
    "DeliveredWasRead",
    "OnlyWhatMayGo",
    "WaitsUnread",
    "NoEarlyStart",
    "Bounded",
];

const RULES_BELOW_THE_CAP: &[&str] = &[
    "TypeOK",
    "ReadOnce",
    "InOrder",
    "DeliveredWasRead",
    "OnlyWhatMayGo",
    "WaitsUnread",
    "NoEarlyStart",
];

const RULES_BELOW_THE_CAP_AND_NEVER_LOST: &[&str] = &[
    "TypeOK",
    "ReadOnce",
    "InOrder",
    "DeliveredWasRead",
    "OnlyWhatMayGo",
    "WaitsUnread",
    "NoEarlyStart",
    "NeverLost",
];

impl LeadThreads {
    fn drop_what_is_settled(&mut self, consts: &Consts) {
        for message in &mut self.messages {
            *message = message.without_dead_values();
        }
        let settled: Set = self
            .ids()
            .filter(|id| self.message(*id).is_settled())
            .collect();
        for lead in &mut self.leads {
            lead.drop_settled(settled, consts);
        }
        for id in (1..=self.stored).filter(|id| settled.has(*id)) {
            let message = *self.message(id);
            let receiver = self.lead_mut(message.from.other());
            let is_known_read = message.progress == Progress::Declined || receiver.read.has(id);
            if message.handover.is_none() && is_known_read && !receiver.may_still_read(id) {
                receiver.drop_message(id);
                *self.message_mut(id) = Message::default();
            }
        }
    }

    fn drop_what_no_send_reads(&mut self, consts: &Consts) {
        let sends_left = consts.max_messages - self.stored;
        if self.unattended + sends_left <= CAP {
            self.unattended = 0;
        }
        if self.streak + sends_left <= CAP {
            self.streak = 0;
        }
        let asked = |message: &Message| message.still_asks_the_rules(consts);
        if sends_left == 0 && !self.messages.iter().any(asked) {
            self.allowed = false;
            self.leads.iter_mut().for_each(|lead| lead.bypass = false);
        } else if self.changes == consts.max_changes {
            let both = self.both_bypass();
            self.leads.iter_mut().for_each(|lead| lead.bypass = both);
        }
    }

    fn rank_orders(&mut self, project: Project) {
        let lead = *self.lead(project);
        let mut pending: Seq<u8, MESSAGES> = Seq::default();
        for id in 1..=self.stored {
            let message = self.message_mut(id);
            if message.from == project {
                continue;
            }
            if !message.is_sending() && !lead.may_still_read(id) {
                message.order = 0;
            }
            if message.order > 0 {
                pending.push(message.order);
            }
        }
        let last_read = match pending.iter().any(|order| *order < lead.last_read) {
            true => lead.last_read,
            false => 0,
        };
        let counts_apart = last_read > 0 && !pending.has(&last_read);
        let rank = |order: u8| {
            let earlier = pending.iter().filter(|other| **other < order).count() as u8;
            earlier + 1 + u8::from(counts_apart && last_read < order)
        };
        for message in &mut self.messages {
            if message.from != project && message.order > 0 {
                message.order = rank(message.order);
            }
        }
        self.lead_mut(project).last_read = match last_read {
            0 => 0,
            order => rank(order),
        };
    }

    fn standing(&self, project: Project) -> [u8; 7] {
        let lead = self.lead(project);
        [
            u8::from(lead.bypass),
            u8::from(lead.live),
            u8::from(lead.picked),
            u8::from(lead.gave_up),
            u8::from(lead.moved),
            u8::from(lead.taking),
            lead.last_read,
        ]
    }

    fn whereabouts(&self, id: Id) -> (Message, [bool; 6], [bool; 3]) {
        let message = *self.message(id);
        let receiver = self.lead(message.from.other());
        let known = [
            receiver.claimed.has(id),
            receiver.held.has(id),
            receiver.resent.has(id),
            receiver.seen.has(id),
            receiver.read.has(id),
            receiver.flight == Some(id),
        ];
        let given = |at| receiver.given.as_slice().get(at) == Some(&id);
        (message, known, [0, 1, 2].map(given))
    }

    fn with_projects_swapped(mut self) -> Self {
        self.leads.swap(0, 1);
        for message in &mut self.messages {
            if message.progress != Progress::Unsent {
                message.from = message.from.other();
            }
        }
        self
    }

    fn with_messages_sorted(mut self) -> Self {
        let mut ids: Seq<Id, MESSAGES> = self.ids().collect();
        ids.as_mut_slice().sort_by_key(|id| self.whereabouts(*id));
        if ids.as_slice().is_sorted() {
            return self;
        }
        let place = |id: Id| ids.iter().position(|old| *old == id);
        let renamed = |id: Id| place(id).map_or(id, |at| at as Id + 1);
        let messages = self.messages;
        for (message, id) in self.messages.iter_mut().zip(ids.iter()) {
            *message = messages[usize::from(*id) - 1];
        }
        for lead in &mut self.leads {
            lead.rename_messages(renamed);
        }
        self
    }

    fn in_standard_order(self) -> Self {
        let kept = || self.with_messages_sorted();
        let swapped = || self.with_projects_swapped().with_messages_sorted();
        match self.standing(Project::A).cmp(&self.standing(Project::B)) {
            Ordering::Less => kept(),
            Ordering::Greater => swapped(),
            Ordering::Equal => {
                let order = |state: &Self| [1, 2, 3, 4].map(|id| state.whereabouts(id));
                std::cmp::min_by_key(kept(), swapped(), order)
            }
        }
    }
}

fn check(name: &'static str, consts: Consts, rules: &'static [&'static str]) -> Box<dyn Check> {
    Box::new(Config::<LeadThreads> {
        name,
        consts: Consts {
            tells_messages_apart: rules.contains(&"NeverLost"),
            ..consts
        },
        rules,
    })
}

fn talk(design: Design, max_messages: u8) -> Consts {
    Consts {
        design,
        max_messages,
        max_crashes: 0,
        max_changes: 0,
        handovers: false,
        faults: &[],
        tells_messages_apart: false,
    }
}

fn handover(design: Design) -> Consts {
    Consts {
        handovers: true,
        ..talk(design, 3)
    }
}

fn faults(design: Design, faults: &'static [Fault], max_crashes: u8, max_changes: u8) -> Consts {
    Consts {
        max_crashes,
        max_changes,
        faults,
        ..talk(design, 2)
    }
}

fn code(
    max_messages: u8,
    handovers: bool,
    given_faults: &'static [Fault],
    max_crashes: u8,
    max_changes: u8,
) -> Consts {
    Consts {
        max_messages,
        handovers,
        ..faults(Design::Current, given_faults, max_crashes, max_changes)
    }
}

fn checks_of_the_code() -> Vec<Box<dyn Check>> {
    use Fault::{Busy, Crash, Drop, SeatChange};
    vec![
        check("current-talk", code(4, false, &[], 0, 2), TALK_RULES),
        check("current-handover", code(4, true, &[], 0, 2), SAFETY_RULES),
        check(
            "current-handover_crash",
            code(3, true, &[Crash], 2, 1),
            SAFETY_RULES,
        ),
        check("current-crash", code(4, false, &[Crash], 1, 1), TALK_RULES),
        check(
            "current-crash_twice",
            code(3, true, &[Crash], 2, 2),
            SAFETY_RULES,
        ),
        check(
            "current-lost",
            code(3, false, &[Crash], 2, 1),
            &["NeverLost"],
        ),
        check(
            "current-drop",
            code(3, false, &[Drop], 2, 1),
            TALK_RULES_AND_NEVER_LOST,
        ),
        check(
            "current-busy",
            code(3, false, &[Busy, Drop], 2, 1),
            TALK_RULES_AND_NEVER_LOST,
        ),
        check(
            "current-seat",
            code(2, true, &[Crash, SeatChange], 3, 2),
            RULES_BELOW_THE_CAP,
        ),
        check(
            "current-seat_lost",
            code(2, true, &[Crash, Drop, Busy, SeatChange], 2, 2),
            RULES_BELOW_THE_CAP_AND_NEVER_LOST,
        ),
        check(
            "current-everything",
            code(3, true, &[Crash, Drop, SeatChange], 2, 1),
            SAFETY_RULES,
        ),
    ]
}

fn checks_of_the_read_gap() -> Vec<Box<dyn Check>> {
    use Fault::{Busy, Crash, Drop, ReadGap, ReadRecovered, SeatChange};
    const RECOVERED_FAULTS: &[Fault] = &[Crash, ReadRecovered, Drop, Busy, SeatChange];
    const EVERY_FAULT: &[Fault] = &[Crash, ReadGap, ReadRecovered, Drop, Busy, SeatChange];
    vec![
        check(
            "current-recovered",
            code(2, true, &[ReadRecovered], 1, 1),
            RULES_BELOW_THE_CAP_AND_NEVER_LOST,
        ),
        check(
            "current-recovered_everything",
            code(3, true, RECOVERED_FAULTS, 1, 1),
            SAFETY_RULES,
        ),
        check(
            "current-recovered_twice",
            code(2, true, RECOVERED_FAULTS, 2, 1),
            RULES_BELOW_THE_CAP_AND_NEVER_LOST,
        ),
        check(
            "current-gap",
            code(2, true, &[ReadGap], 1, 0),
            &[
                "ReadOnce",
                "InOrder",
                "DeliveredWasRead",
                "OnlyWhatMayGo",
                "NeverLost",
            ],
        ),
        check(
            "current-gap_change",
            code(2, true, &[ReadGap], 1, 1),
            RULES_BELOW_THE_CAP_AND_NEVER_LOST,
        ),
        check(
            "current-gap_everything",
            code(3, true, EVERY_FAULT, 1, 1),
            SAFETY_RULES,
        ),
        check(
            "current-gap_twice",
            code(2, true, EVERY_FAULT, 2, 1),
            RULES_BELOW_THE_CAP_AND_NEVER_LOST,
        ),
    ]
}

fn checks_of_broken_gates() -> Vec<Box<dyn Check>> {
    use Fault::{Crash, SeatChange};
    vec![
        check(
            "no_gate-talk",
            talk(Design::ClearsEveryMessage, 3),
            &["OnlyWhatMayGo"],
        ),
        check(
            "lead_approves-talk",
            talk(Design::LeadsDecide, 4),
            &["Bounded"],
        ),
        check(
            "lead_approves-handover",
            handover(Design::LeadsDecide),
            &["OnlyWhatMayGo", "NoEarlyStart"],
        ),
        check(
            "accept_waiting-handover",
            handover(Design::AcceptsSentBack),
            &["NoEarlyStart"],
        ),
        check("no_cap-talk", talk(Design::CountsNothing, 3), &["Bounded"]),
        check(
            "no_recheck-talk",
            faults(Design::IgnoresChangedModes, &[], 0, 1),
            &["OnlyWhatMayGo"],
        ),
        check(
            "check_apart-talk",
            faults(Design::ChecksBeforeTheLaunch, &[], 0, 1),
            &["OnlyWhatMayGo"],
        ),
        check(
            "resend_unchecked-crash",
            faults(Design::ResendsUnchecked, &[Crash], 1, 1),
            &["OnlyWhatMayGo"],
        ),
        check(
            "any_seat-seat",
            faults(Design::IgnoresWhoSits, &[Crash, SeatChange], 2, 0),
            &["OnlyWhatMayGo"],
        ),
    ]
}

fn checks_of_broken_deliveries() -> Vec<Box<dyn Check>> {
    use Fault::{Busy, Crash, Drop, ReadRecovered, SeatChange};
    vec![
        check(
            "pulled_from_live-crash",
            faults(Design::PullsFromRunningLead, &[Crash], 1, 1),
            &["WaitsUnread"],
        ),
        check(
            "pulled_from_old-seat",
            faults(Design::PullsFromReplacedLead, &[Crash, SeatChange], 2, 1),
            &["WaitsUnread"],
        ),
        check(
            "delivered_on_send-crash",
            faults(Design::SentCountsAsDelivered, &[Crash], 1, 0),
            &["DeliveredWasRead"],
        ),
        check(
            "delivered_on_show-crash",
            faults(Design::ShownCountsAsDelivered, &[Crash], 1, 0),
            &["DeliveredWasRead"],
        ),
        check(
            "any_reader-seat",
            faults(Design::AnyReaderCounts, &[SeatChange], 1, 0),
            &["DeliveredWasRead"],
        ),
        check(
            "held_only-crash",
            faults(Design::OnlyRelaunchResends, &[Crash], 2, 0),
            &["NeverLost"],
        ),
        check(
            "waits_forever-drop",
            faults(Design::WaitsForever, &[Drop], 1, 1),
            &["NeverLost"],
        ),
        check(
            "busy_gives_up-busy",
            faults(Design::BusyCountsAsFailure, &[Busy], 1, 0),
            &["NeverLost"],
        ),
        check(
            "no_claim-crash",
            faults(Design::HandsSameIdTwice, &[Crash], 2, 0),
            &["ReadOnce"],
        ),
        check(
            "read_again-seat",
            faults(Design::GivesReadMessageAgain, &[Crash, SeatChange], 3, 0),
            &["ReadOnce"],
        ),
        check(
            "settle_held_only-recovered",
            faults(Design::SettlesHeldOnly, &[ReadRecovered], 1, 1),
            &["ReadOnce", "WaitsUnread"],
        ),
        check(
            "any_order-talk",
            talk(Design::PicksAnyMessage, 3),
            &["InOrder"],
        ),
    ]
}

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        checks_of_the_code(),
        checks_of_the_read_gap(),
        checks_of_broken_gates(),
        checks_of_broken_deliveries(),
    ]
    .into_iter()
    .flatten()
    .collect()
}
