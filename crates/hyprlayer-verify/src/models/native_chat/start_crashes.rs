use crate::check::{Check, Config, Model, Rule};

#[derive(Debug)]
pub struct Consts {
    crash_limit: u8,
    guarded: bool,
    max_launches: u8,
    max_retries: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Link {
    Detached,
    Attached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Message {
    Queued,
    InFlight,
    Delivered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StartCrashes {
    binary_ok: bool,
    alive: bool,
    came_up: bool,
    crashes: u8,
    card: bool,
    link: Link,
    message: Message,
    deliveries: u8,
    launches: u8,
    auto_launches: u8,
    retries: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    ClientResume,
    ClientSend,
    HarnessCrash,
    HarnessUp,
    HarnessTakes,
    FixBinary,
    PersonRetry,
    Done,
}

impl StartCrashes {
    fn refused(&self, consts: &Consts) -> bool {
        consts.guarded && self.crashes >= consts.crash_limit
    }

    fn is_settled(&self, consts: &Consts) -> bool {
        let out_of_launches = self.launches == consts.max_launches;
        self.message == Message::Delivered
            || (self.link == Link::Detached && (self.refused(consts) || out_of_launches))
    }

    fn launch(&mut self) {
        self.alive = true;
        self.came_up = false;
        self.link = Link::Attached;
        self.launches += 1;
    }

    fn crash(&mut self, consts: &Consts) {
        self.alive = false;
        self.link = Link::Detached;
        self.crashes += 1;
        self.card |= consts.guarded && self.crashes == consts.crash_limit;
        if self.message == Message::InFlight {
            self.message = Message::Queued;
        }
    }

    fn can_happen(&self, consts: &Consts, action: Action) -> bool {
        let detached = self.link == Link::Detached;
        let can_launch = detached && self.launches < consts.max_launches;
        match action {
            Action::ClientResume => {
                can_launch && self.message == Message::Queued && !self.refused(consts)
            }
            Action::ClientSend => !detached && self.alive && self.message == Message::Queued,
            Action::HarnessCrash => self.alive && !self.came_up && !self.binary_ok,
            Action::HarnessUp => self.alive && !self.came_up && self.binary_ok,
            Action::HarnessTakes => self.alive && self.came_up && self.message == Message::InFlight,
            Action::FixBinary => !self.binary_ok,
            Action::PersonRetry => can_launch && self.retries < consts.max_retries,
            Action::Done => self.is_settled(consts),
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) {
        match action {
            Action::ClientResume => {
                self.launch();
                self.auto_launches += 1;
            }
            Action::ClientSend => self.message = Message::InFlight,
            Action::HarnessCrash => self.crash(consts),
            Action::HarnessUp => {
                self.came_up = true;
                self.crashes = 0;
            }
            Action::HarnessTakes => {
                self.message = Message::Delivered;
                self.deliveries += 1;
            }
            Action::FixBinary => self.binary_ok = true,
            Action::PersonRetry => {
                self.retries += 1;
                self.crashes = 0;
                self.card = false;
                self.auto_launches = 0;
                self.launch();
            }
            Action::Done => {}
        }
    }
}

impl Model for StartCrashes {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| s.launches <= c.max_launches && s.retries <= c.max_retries,
        },
        Rule {
            name: "StormBounded",
            means: "The queue's resends relaunch a harness that keeps exiting before it comes up at most as often as the crash limit before a person asks again.",
            holds: |s, c| s.auto_launches <= c.crash_limit,
        },
        Rule {
            name: "StopShown",
            means: "A harness that exited at its start as often as the crash limit, in a row, has its failed-start card in the log.",
            holds: |s, c| s.crashes < c.crash_limit || s.card,
        },
        Rule {
            name: "MessageKept",
            means: "Until a harness takes it, the message waits in the queue.",
            holds: |s, _| s.deliveries > 0 || s.message != Message::Delivered,
        },
        Rule {
            name: "NoDoubleSend",
            means: "The harness takes the message at most once.",
            holds: |s, _| s.deliveries <= 1,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            binary_ok: false,
            alive: false,
            came_up: false,
            crashes: 1,
            card: true,
            link: Link::Detached,
            message: Message::Queued,
            deliveries: 0,
            launches: 1,
            auto_launches: 0,
            retries: 0,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend([
            Action::ClientResume,
            Action::ClientSend,
            Action::HarnessCrash,
            Action::HarnessUp,
            Action::HarnessTakes,
            Action::FixBinary,
            Action::PersonRetry,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        if !self.can_happen(consts, *action) {
            return None;
        }
        let mut next = *self;
        next.take(consts, *action);
        (next != *self || matches!(action, Action::Done)).then_some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::ClientResume => "the queue resends, resuming the session",
            Action::ClientSend => "the queue sends the message",
            Action::HarnessCrash => "the harness exits before it comes up",
            Action::HarnessUp => "the harness comes up",
            Action::HarnessTakes => "the harness takes the message",
            Action::FixBinary => "you fix the binary",
            Action::PersonRetry => "you press Retry or send",
            Action::Done => "nothing more happens",
        }
        .into()
    }

    fn scene(&self) -> String {
        let binary = if self.binary_ok {
            "binary works"
        } else {
            "binary exits at start"
        };
        let harness = if self.alive { ", harness up" } else { "" };
        let card = if self.card {
            ", failed-start card shown"
        } else {
            ""
        };
        format!(
            "{binary}{harness}, {} crashes in a row, {} resend launches{card}, message {:?}",
            self.crashes, self.auto_launches, self.message
        )
    }
}

fn config(name: &'static str, guarded: bool) -> Box<dyn Check> {
    Box::new(Config::<StartCrashes> {
        name,
        consts: Consts {
            crash_limit: 3,
            guarded,
            max_launches: 8,
            max_retries: 2,
        },
        rules: &[
            "TypeOK",
            "StormBounded",
            "StopShown",
            "MessageKept",
            "NoDoubleSend",
        ],
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config("StartCrashes", true),
        config("StartCrashes-main", false),
    ]
}
