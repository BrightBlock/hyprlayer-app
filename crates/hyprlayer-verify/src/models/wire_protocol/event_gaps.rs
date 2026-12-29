use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const SEQS: usize = 6;

#[derive(Debug)]
pub struct Consts {
    seqs: u8,
    queue_frames: usize,
    max_lag: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Kind {
    #[default]
    Event,
    Missed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Item {
    kind: Kind,
    first: u8,
    count: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventGaps {
    gap_markers: bool,
    next_seq: u8,
    queue: Seq<Item, SEQS>,
    wire: Seq<Item, SEQS>,
    client_next: u8,
    missed: u8,
    missed_of: [u8; SEQS],
    seen: [u8; SEQS],
    lost_at_server: Set,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    SrvQueue,
    SrvDrop,
    SrvLag(u8),
    SrvWrite,
    CliEventKept,
    CliEventFull,
    CliEventSkipped,
    CliMissed,
    Done,
}

fn seqs(from: u8, until: u8) -> Set {
    (from..until).collect()
}

fn count_each(counts: &mut [u8; SEQS], seqs: Set) {
    for seq in seqs.iter() {
        counts[usize::from(seq)] += 1;
    }
}

impl EventGaps {
    fn open_gap(&mut self) -> Option<&mut Item> {
        self.queue
            .as_mut_slice()
            .last_mut()
            .filter(|item| item.kind == Kind::Missed)
    }

    fn has_room(&self, consts: &Consts) -> bool {
        let queued = |kind| self.queue.iter().filter(|item| item.kind == kind).count();
        let gap_open = self
            .queue
            .last()
            .is_some_and(|item| item.kind == Kind::Missed);
        let frames = queued(Kind::Event);
        !gap_open && (frames == 0 || frames < consts.queue_frames)
    }

    fn note_missed(&mut self, consts: &Consts, count: u8) -> Option<()> {
        let first = self.next_seq;
        let until = first + count;
        if until > consts.seqs {
            return None;
        }
        match self.open_gap() {
            Some(gap) => gap.count += count,
            None => self.queue.push(Item {
                kind: Kind::Missed,
                first,
                count,
            }),
        }
        self.next_seq = until;
        self.lost_at_server = self.lost_at_server.or(seqs(first, until));
        Some(())
    }

    fn arrive(&mut self, kind: Kind) -> Option<Item> {
        self.wire.first().filter(|item| item.kind == kind)?;
        self.wire.pop()
    }

    fn skip_to(&mut self, seq: u8) -> Set {
        let gap = seqs(self.client_next, seq);
        self.client_next = self.client_next.max(seq);
        gap
    }

    fn count_missed(&mut self, seqs: Set) {
        self.missed += seqs.iter().map(|_| 1).sum::<u8>();
        count_each(&mut self.missed_of, seqs);
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::SrvQueue => {
                if self.next_seq >= consts.seqs || !self.has_room(consts) {
                    return None;
                }
                self.queue.push(Item {
                    kind: Kind::Event,
                    first: self.next_seq,
                    count: 1,
                });
                self.next_seq += 1;
            }
            Action::SrvDrop => self.note_missed(consts, 1)?,
            Action::SrvLag(count) => self.note_missed(consts, count)?,
            Action::SrvWrite => {
                let item = self.queue.pop()?;
                if item.kind == Kind::Event || self.gap_markers {
                    self.wire.push(item);
                }
            }
            Action::CliEventKept => {
                let seq = self.arrive(Kind::Event)?.first;
                let gap = self.skip_to(seq);
                self.skip_to(seq + 1);
                self.count_missed(gap);
                count_each(&mut self.seen, Set::of(&[seq]));
            }
            Action::CliEventFull => {
                let seq = self.arrive(Kind::Event)?.first;
                let gap = self.skip_to(seq);
                self.skip_to(seq + 1);
                self.count_missed(gap.with(seq));
            }
            Action::CliEventSkipped => {
                let seq = self.arrive(Kind::Event)?.first;
                self.skip_to(seq + 1);
                count_each(&mut self.seen, Set::of(&[seq]));
            }
            Action::CliMissed => {
                let marker = self.arrive(Kind::Missed)?;
                let gap = self.skip_to(marker.first + marker.count);
                self.count_missed(gap);
            }
            Action::Done => {
                if self.next_seq != consts.seqs || !self.is_settled() {
                    return None;
                }
            }
        }
        Some(())
    }

    fn is_settled(&self) -> bool {
        self.queue.is_empty() && self.wire.is_empty()
    }

    fn times_counted(&self, seq: u8) -> u8 {
        self.missed_of[usize::from(seq)] + self.seen[usize::from(seq)]
    }

    fn each_counted_once(&self, consts: &Consts) -> bool {
        self.missed == self.missed_of.iter().sum::<u8>()
            && (0..consts.seqs).all(|seq| self.times_counted(seq) <= 1)
            && self
                .lost_at_server
                .iter()
                .all(|seq| self.seen[usize::from(seq)] == 0)
            && (0..self.client_next).all(|seq| self.times_counted(seq) == 1)
    }
}

impl Model for EventGaps {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.next_seq <= c.seqs
                    && s.client_next <= c.seqs
                    && s.lost_at_server.within(seqs(0, c.seqs))
            },
        },
        Rule {
            name: "GapsCountedOnce",
            means: "With gap markers, every seq the server numbered is counted exactly once on the client: read, skipped on purpose, or missed.",
            holds: |s, c| {
                !s.gap_markers
                    || (s.each_counted_once(c) && (!s.is_settled() || s.client_next == s.next_seq))
            },
        },
        Rule {
            name: "GapsCountedOnceWithoutFlowControl",
            means: "Without gap markers, every seq below the client's next one is still counted exactly once.",
            holds: |s, c| s.gap_markers || s.each_counted_once(c),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(
            usize::from(consts.seqs) <= SEQS,
            "each seq needs a count of its own"
        );
        [false, true]
            .map(|gap_markers| Self {
                gap_markers,
                next_seq: 0,
                queue: Seq::default(),
                wire: Seq::default(),
                client_next: 0,
                missed: 0,
                missed_of: [0; SEQS],
                seen: [0; SEQS],
                lost_at_server: Set::EMPTY,
            })
            .to_vec()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        out.extend([Action::SrvQueue, Action::SrvDrop, Action::SrvWrite]);
        out.extend((1..=consts.max_lag).map(Action::SrvLag));
        out.extend([
            Action::CliEventKept,
            Action::CliEventFull,
            Action::CliEventSkipped,
            Action::CliMissed,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::SrvQueue => "an event is queued",
            Action::SrvDrop => "an event is dropped at the server",
            Action::SrvLag(_) => "the server's forwarder falls behind",
            Action::SrvWrite => "the writer sends the next item",
            Action::CliEventKept => "an event arrives",
            Action::CliEventFull => "an event arrives while the app's queue is full",
            Action::CliEventSkipped => "an event this build cannot decode arrives",
            Action::CliMissed => "a gap marker arrives",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let markers = if self.gap_markers { "on" } else { "off" };
        let behind = match self.next_seq.saturating_sub(self.client_next) {
            0 => String::new(),
            unread => format!(", {unread} not yet read"),
        };
        format!(
            "gap markers {markers}: {} lost at the server, {} counted{behind}",
            self.lost_at_server.len(),
            self.missed
        )
    }
}

pub fn check() -> Box<dyn Check> {
    Box::new(Config::<EventGaps> {
        name: "EventGaps",
        consts: Consts {
            seqs: 6,
            queue_frames: 2,
            max_lag: 2,
        },
        rules: &[
            "TypeOK",
            "GapsCountedOnce",
            "GapsCountedOnceWithoutFlowControl",
        ],
    })
}
