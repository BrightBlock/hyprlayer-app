use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const MESSAGES: u8 = 3;
const PLACES: usize = MESSAGES as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    PutsBackByPlace,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Chip {
    message: u8,
    for_turn_end: bool,
    sent: bool,
    reply_due: bool,
    refused_early: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Later {
    #[default]
    HandOver,
    Flush,
    Deliver,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Parked {
    message: u8,
    for_turn_end: bool,
    how: Later,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pulled {
    UpToDate,
    SendInFlight,
    MoreLanded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ParkedSends {
    typed: u8,
    queue: Seq<Chip, PLACES>,
    parked: Seq<Parked, PLACES>,
    flushing: bool,
    working: bool,
    handed_back: bool,
    pulling: bool,
    behind: bool,
    out: Set,
    overtook: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Type { for_turn_end: bool },
    PullStarts,
    PullEnds { pulled: Pulled, turn_runs: bool },
    TurnStarts,
    Replies(u8),
    Declines(u8),
    Reads(u8),
    TurnEnds,
    Done,
}

impl Chip {
    fn waiting(message: u8, for_turn_end: bool) -> Self {
        Self {
            message,
            for_turn_end,
            ..Self::default()
        }
    }
}

impl ParkedSends {
    fn first_waiting(&self) -> Option<usize> {
        self.queue.iter().position(|chip| !chip.sent)
    }

    fn place_of(&self, message: u8) -> Option<usize> {
        self.queue.iter().position(|chip| chip.message == message)
    }

    fn awaits_hand_back(&self) -> bool {
        self.queue.iter().any(|chip| chip.refused_early)
    }

    fn awaits_answer(&self) -> bool {
        self.queue.iter().any(|chip| chip.sent)
    }

    fn can_send(&self) -> bool {
        !self.pulling && !self.behind
    }

    fn put(&mut self, place: usize, chip: Chip) {
        let (before, after) = self.queue.as_slice().split_at(place);
        self.queue = (before.iter().copied())
            .chain([chip])
            .chain(after.iter().copied())
            .collect();
    }

    fn put_back(&mut self, chip: Chip) -> usize {
        let place = (self.queue.iter())
            .position(|other| other.message > chip.message)
            .unwrap_or(self.queue.len());
        self.put(place, chip);
        place
    }

    fn put_first(&mut self, chip: Chip) -> usize {
        let place = self.first_waiting().unwrap_or(self.queue.len());
        self.put(place, chip);
        place
    }

    fn park(&mut self, chip: Chip, how: Later) {
        self.join_parked(chip, how);
        self.pulling = true;
    }

    fn join_parked(&mut self, chip: Chip, how: Later) {
        self.parked.push(Parked {
            message: chip.message,
            for_turn_end: chip.for_turn_end,
            how,
        });
    }

    fn waits_before(&self, message: u8) -> bool {
        (self.queue.iter().filter(|chip| !chip.sent)).any(|chip| chip.message < message)
            || self.parked_before(message)
    }

    fn parked_before(&self, message: u8) -> bool {
        self.parked.iter().any(|parked| parked.message < message)
    }

    fn send(&mut self, place: usize) {
        let sent = self.queue.as_slice()[place];
        self.overtook |= (1..sent.message).any(|earlier| !self.out.has(earlier));
        self.out.insert(sent.message);
        self.queue.as_mut_slice()[place] = Chip {
            sent: true,
            reply_due: true,
            ..sent
        };
    }

    fn hand_over(&mut self, consts: &Consts) {
        while self.working && !self.handed_back && !self.awaits_hand_back() {
            let Some(place) = self.first_waiting() else {
                return;
            };
            let chip = self.queue.as_slice()[place];
            if chip.for_turn_end {
                return;
            }
            if !self.can_send() {
                self.queue.remove(place);
                self.park(chip, Later::HandOver);
            } else if consts.design == Design::Current && self.parked_before(chip.message) {
                self.queue.remove(place);
                self.join_parked(chip, Later::HandOver);
            } else {
                self.send(place);
            }
        }
    }

    fn flush(&mut self, consts: &Consts) {
        if self.working || self.flushing || self.awaits_answer() {
            return;
        }
        let Some(place) = self.first_waiting() else {
            return;
        };
        let chip = self.queue.as_slice()[place];
        if consts.design == Design::Current && self.waits_before(chip.message) {
            return;
        }
        self.queue.remove(place);
        self.flushing = true;
        if self.behind {
            self.park(chip, Later::Flush);
        } else {
            self.deliver(consts, chip, Later::Flush);
        }
    }

    fn deliver(&mut self, consts: &Consts, chip: Chip, how: Later) {
        self.flushing &= how != Later::Flush;
        if self.working || self.awaits_answer() {
            match (consts.design, how) {
                (Design::Current, _) => self.put_back(chip),
                (_, Later::Flush) => self.put_first(chip),
                _ => {
                    self.put(self.queue.len(), chip);
                    0
                }
            };
            self.hand_over(consts);
            return;
        }
        let place = self.put_back(chip);
        self.send(place);
        self.working = true;
        self.handed_back = false;
    }

    fn type_next(&mut self, consts: &Consts, for_turn_end: bool) -> Option<()> {
        if self.typed == MESSAGES {
            return None;
        }
        self.typed += 1;
        let chip = Chip::waiting(self.typed, for_turn_end);
        if self.working || self.awaits_answer() {
            self.queue.push(chip);
            self.hand_over(consts);
        } else if !self.can_send() {
            self.park(chip, Later::Deliver);
        } else {
            self.deliver(consts, chip, Later::Deliver);
        }
        Some(())
    }

    fn end_pull(&mut self, consts: &Consts, pulled: Pulled, turn_runs: bool) -> Option<()> {
        if !self.pulling {
            return None;
        }
        self.pulling = false;
        self.behind = pulled != Pulled::UpToDate;
        if pulled != Pulled::Failed {
            self.working = turn_runs;
            self.handed_back &= turn_runs;
            self.flush(consts);
        }
        match consts.design {
            Design::Current => self.resolve(consts, pulled),
            Design::PutsBackByPlace => self.resolve_by_place(consts, pulled),
        }
        Some(())
    }

    fn requeued(&mut self, pulled: Pulled) {
        self.flushing = false;
        self.pulling |= pulled == Pulled::MoreLanded;
    }

    fn resolve(&mut self, consts: &Consts, pulled: Pulled) {
        while let Some(parked) = self.parked.iter().copied().min_by_key(|p| p.message) {
            self.parked.retain(|other| *other != parked);
            let chip = Chip::waiting(parked.message, parked.for_turn_end);
            let waits_ahead = self.waits_before(chip.message);
            match parked.how {
                Later::Flush if self.behind => {
                    self.put_back(chip);
                    self.requeued(pulled);
                }
                Later::Deliver if self.behind && waits_ahead => {
                    self.put_back(chip);
                }
                Later::Flush | Later::Deliver => self.deliver(consts, chip, parked.how),
                Later::HandOver => {
                    let is_held = waits_ahead || self.awaits_hand_back();
                    let place = self.put_back(chip);
                    if !is_held {
                        self.send(place);
                    }
                }
            }
        }
    }

    fn resolve_by_place(&mut self, consts: &Consts, pulled: Pulled) {
        for parked in std::mem::take(&mut self.parked).iter() {
            let chip = Chip::waiting(parked.message, parked.for_turn_end);
            match parked.how {
                Later::Flush if self.behind => {
                    self.put(0, chip);
                    self.requeued(pulled);
                }
                Later::Flush | Later::Deliver => self.deliver(consts, chip, parked.how),
                Later::HandOver => {
                    let place = self.put_first(chip);
                    if !self.awaits_hand_back() {
                        self.send(place);
                    }
                }
            }
        }
    }

    fn hand_back(&mut self, consts: &Consts, place: usize) {
        let chip = &mut self.queue.as_mut_slice()[place];
        *chip = Chip::waiting(chip.message, chip.for_turn_end);
        self.handed_back |= self.working;
        self.flush(consts);
        self.hand_over(consts);
    }

    fn reply(&mut self, consts: &Consts, message: u8) -> Option<()> {
        let place = self.place_of(message)?;
        let chip = self.queue.as_slice()[place];
        if !chip.reply_due {
            return None;
        }
        self.queue.as_mut_slice()[place].reply_due = false;
        if chip.refused_early {
            self.hand_back(consts, place);
        }
        Some(())
    }

    fn decline(&mut self, consts: &Consts, message: u8) -> Option<()> {
        let place = self.place_of(message)?;
        let chip = self.queue.as_slice()[place];
        let is_last = (self.queue.iter()).all(|other| !other.sent || other.message <= message);
        if !chip.sent || chip.refused_early || !is_last {
            return None;
        }
        self.out.remove(message);
        if chip.reply_due {
            self.queue.as_mut_slice()[place].refused_early = true;
        } else {
            self.hand_back(consts, place);
        }
        Some(())
    }

    fn read(&mut self, consts: &Consts, message: u8) -> Option<()> {
        let place = self.place_of(message)?;
        let chip = self.queue.as_slice()[place];
        let is_next = (self.queue.iter()).all(|other| !other.sent || other.message >= message);
        if !chip.sent || chip.refused_early || !is_next {
            return None;
        }
        self.queue.remove(place);
        self.working = true;
        self.hand_over(consts);
        Some(())
    }

    fn end_turn(&mut self, consts: &Consts) -> Option<()> {
        if !self.working {
            return None;
        }
        self.working = false;
        self.handed_back = false;
        self.flush(consts);
        Some(())
    }

    fn is_done(&self) -> bool {
        self.typed == MESSAGES && self.queue.is_empty() && self.parked.is_empty()
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Type { for_turn_end } => self.type_next(consts, for_turn_end),
            Action::PullStarts => (!self.pulling).then(|| {
                self.pulling = true;
                self.behind = true;
            }),
            Action::PullEnds { pulled, turn_runs } => self.end_pull(consts, pulled, turn_runs),
            Action::TurnStarts => (!self.working).then(|| self.working = true),
            Action::Replies(message) => self.reply(consts, message),
            Action::Declines(message) => self.decline(consts, message),
            Action::Reads(message) => self.read(consts, message),
            Action::TurnEnds => self.end_turn(consts),
            Action::Done => self.is_done().then_some(()),
        }
    }

    fn goes_on(&self, consts: &Consts) -> bool {
        let answers = (1..=MESSAGES).flat_map(|m| [Action::Replies(m), Action::Reads(m)]);
        self.behind
            || [
                Action::PullEnds {
                    pulled: Pulled::UpToDate,
                    turn_runs: false,
                },
                Action::TurnEnds,
            ]
            .into_iter()
            .chain(answers)
            .any(|action| self.next(consts, &action).is_some())
    }
}

impl Model for ParkedSends {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "Every message typed is held in one place until the agent has it, and only a sent one can be answered.",
            holds: |s, _| {
                let held = |message: u8| {
                    s.queue.iter().filter(|c| c.message == message).count()
                        + s.parked.iter().filter(|p| p.message == message).count()
                };
                (1..=s.typed).all(|m| held(m) == 1 || held(m) == 0 && s.out.has(m))
                    && (s.queue.iter()).all(|c| c.sent || !(c.reply_due || c.refused_early))
            },
        },
        Rule {
            name: "InTypedOrder",
            means: "No message goes out while one typed before it has yet to go, or has come back.",
            holds: |s, _| !s.overtook,
        },
        Rule {
            name: "GoesOn",
            means: "While a message waits, something can happen that is not a person's doing.",
            holds: |s, c| s.queue.is_empty() && s.parked.is_empty() || s.goes_on(c),
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            typed: 0,
            queue: Seq::default(),
            parked: Seq::default(),
            flushing: false,
            working: true,
            handed_back: false,
            pulling: false,
            behind: false,
            out: Set::EMPTY,
            overtook: false,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend([
            Action::Type {
                for_turn_end: false,
            },
            Action::Type { for_turn_end: true },
            Action::PullStarts,
            Action::TurnStarts,
            Action::TurnEnds,
            Action::Done,
        ]);
        for pulled in [
            Pulled::UpToDate,
            Pulled::SendInFlight,
            Pulled::MoreLanded,
            Pulled::Failed,
        ] {
            out.extend([false, true].map(|turn_runs| Action::PullEnds { pulled, turn_runs }));
        }
        out.extend((1..=MESSAGES).flat_map(|message| {
            [
                Action::Replies(message),
                Action::Declines(message),
                Action::Reads(message),
            ]
        }));
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = self.clone();
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Type {
                for_turn_end: false,
            } => "you type a message".into(),
            Action::Type { for_turn_end: true } => "you type a message for the turn's end".into(),
            Action::PullStarts => "the app starts to read another device's turn".into(),
            Action::PullEnds { pulled, turn_runs } => {
                let read = match pulled {
                    Pulled::UpToDate => "the app has read it all",
                    Pulled::SendInFlight => {
                        "the app has read it, and another device is still sending"
                    }
                    Pulled::MoreLanded => "the app has read it, and more landed meanwhile",
                    Pulled::Failed => return "the read fails".into(),
                };
                let turn = if *turn_runs {
                    "a turn runs"
                } else {
                    "no turn runs"
                };
                format!("{read}: {turn}")
            }
            Action::TurnStarts => "another device starts a turn".into(),
            Action::Replies(message) => format!("the server answers the send of {message}"),
            Action::Declines(message) => format!("the agent hands {message} back unread"),
            Action::Reads(message) => format!("the agent reads {message}"),
            Action::TurnEnds => "the turn ends".into(),
            Action::Done => "everything settles".into(),
        }
    }

    fn scene(&self) -> String {
        let chips = self.queue.iter().map(|chip| {
            let state = match chip {
                Chip {
                    refused_early: true,
                    ..
                } => "handed back, its send unanswered",
                Chip { sent: true, .. } => "sent",
                _ => "waiting",
            };
            format!("{} {state}", chip.message)
        });
        let parked = self.parked.iter().map(|p| format!("{} parked", p.message));
        let messages: Vec<_> = chips.chain(parked).collect();
        format!(
            "{}{}; {}",
            if self.working {
                "a turn runs"
            } else {
                "no turn"
            },
            if self.pulling {
                ", the app is reading"
            } else {
                ""
            },
            match messages.is_empty() {
                true => "nothing waits".into(),
                false => messages.join(", "),
            }
        )
    }
}

const RULES: &[&str] = &["TypeOK", "InTypedOrder", "GoesOn"];

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        ("ParkedSends", Design::Current),
        ("ParkedSends-place", Design::PutsBackByPlace),
    ]
    .map(|(name, design)| -> Box<dyn Check> {
        Box::new(Config::<ParkedSends> {
            name,
            consts: Consts { design },
            rules: RULES,
        })
    })
    .into()
}
