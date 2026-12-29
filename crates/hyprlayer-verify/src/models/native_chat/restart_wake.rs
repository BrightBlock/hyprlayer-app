use crate::check::{Check, Config, Model, Rule};

#[derive(Debug)]
pub struct Consts {
    max_restart_resumes: u8,
    max_restarts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LastRow {
    UserMessage,
    WakeMessage,
    TurnDone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Waker {
    Idle,
    Start,
    Due,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RestartWake {
    restarts: u8,
    alive: bool,
    row_live: bool,
    last_row: LastRow,
    wakes: u8,
    echoing: bool,
    ended: bool,
    wake_pending: bool,
    waker: Waker,
    archived: bool,
    received: u8,
    woke_archived: bool,
    person_stopped: bool,
    exiting: bool,
    woke_stopped: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Restart,
    WakerCheck,
    WakerWake,
    StoreEcho,
    ClaudeFinishes,
    Archive,
    PersonStop,
    StoreExit,
    PersonResume,
    Done,
}

impl RestartWake {
    fn cut_mid_turn(&self) -> bool {
        self.row_live && self.last_row != LastRow::TurnDone
    }

    fn enabled(&self, consts: &Consts, action: Action) -> bool {
        match action {
            Action::Restart => self.restarts < consts.max_restarts,
            Action::WakerCheck => self.waker == Waker::Start,
            Action::WakerWake => self.waker == Waker::Due,
            Action::StoreEcho => self.echoing,
            Action::ClaudeFinishes => {
                self.alive && !self.echoing && self.last_row != LastRow::TurnDone
            }
            Action::Archive => !self.archived,
            Action::PersonStop => self.alive,
            Action::StoreExit => self.exiting,
            Action::PersonResume => !self.alive && !self.exiting && !self.archived,
            Action::Done => {
                let works = self.alive && self.last_row != LastRow::TurnDone;
                matches!(self.waker, Waker::Idle | Waker::Done)
                    && !self.echoing
                    && !self.exiting
                    && !works
            }
        }
    }

    fn restart(&mut self) {
        self.restarts += 1;
        self.wake_pending |= self.cut_mid_turn();
        self.alive = false;
        self.echoing = false;
        self.row_live = false;
        self.exiting = false;
        self.waker = Waker::Start;
    }

    fn check(&mut self, consts: &Consts) {
        let wakes = self.wake_pending
            && !self.ended
            && !self.archived
            && self.wakes < consts.max_restart_resumes;
        self.waker = if wakes { Waker::Due } else { Waker::Done };
        self.wake_pending = wakes;
    }

    fn wake(&mut self) {
        self.waker = Waker::Done;
        self.wake_pending = false;
        if !self.alive && !self.archived && !self.person_stopped {
            self.alive = true;
            self.row_live = true;
            self.woke_archived |= self.archived;
            self.woke_stopped |= self.person_stopped;
            self.wakes += 1;
            self.echoing = true;
            self.received += 1;
        }
    }

    fn archive(&mut self) {
        self.archived = true;
        if self.alive {
            self.alive = false;
            self.ended = true;
            self.row_live = false;
            self.echoing = false;
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) {
        match action {
            Action::Restart => self.restart(),
            Action::WakerCheck => self.check(consts),
            Action::WakerWake => self.wake(),
            Action::StoreEcho => {
                self.echoing = false;
                self.last_row = LastRow::WakeMessage;
            }
            Action::ClaudeFinishes => {
                self.last_row = LastRow::TurnDone;
                self.wakes = 0;
                self.received = 0;
            }
            Action::Archive => self.archive(),
            Action::PersonStop => {
                self.alive = false;
                self.person_stopped = true;
                self.exiting = true;
            }
            Action::StoreExit => {
                self.exiting = false;
                self.row_live = false;
            }
            Action::PersonResume => {
                self.alive = true;
                self.row_live = true;
                self.person_stopped = false;
            }
            Action::Done => {}
        }
    }
}

impl Model for RestartWake {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.restarts <= c.max_restarts && !(s.alive && s.exiting) && !(s.archived && s.alive)
            },
        },
        Rule {
            name: "WakeBounded",
            means: "A session cut off mid-turn is woken at most MAX_RESTART_RESUMES times before it finishes a turn.",
            holds: |s, c| s.received <= c.max_restart_resumes,
        },
        Rule {
            name: "NoWakeWhenArchived",
            means: "No wake starts a harness in an archived workstream.",
            holds: |s, _| !s.woke_archived,
        },
        Rule {
            name: "NoWakeWhenPersonStopped",
            means: "No wake starts a harness a person stopped.",
            holds: |s, _| !s.woke_stopped,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            restarts: 0,
            alive: true,
            row_live: true,
            last_row: LastRow::UserMessage,
            wakes: 0,
            echoing: false,
            ended: false,
            wake_pending: false,
            waker: Waker::Idle,
            archived: false,
            received: 0,
            woke_archived: false,
            person_stopped: false,
            exiting: false,
            woke_stopped: false,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let all = [
            Action::Restart,
            Action::WakerCheck,
            Action::WakerWake,
            Action::StoreEcho,
            Action::ClaudeFinishes,
            Action::Archive,
            Action::PersonStop,
            Action::StoreExit,
            Action::PersonResume,
            Action::Done,
        ];
        out.extend(
            all.into_iter()
                .filter(|action| self.enabled(consts, *action)),
        );
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action);
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Restart => "the server restarts",
            Action::WakerCheck => "the waker checks the session",
            Action::WakerWake => "the waker resumes it and sends the wake turn",
            Action::StoreEcho => "the wake turn is stored",
            Action::ClaudeFinishes => "claude finishes a turn",
            Action::Archive => "you archive the workstream",
            Action::PersonStop => "you stop the session",
            Action::StoreExit => "its exit is stored",
            Action::PersonResume => "you resume the session",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let harness = if self.alive {
            "claude running"
        } else {
            "no claude"
        };
        let waker = if self.waker == Waker::Due {
            ", a wake is due"
        } else {
            ""
        };
        let archived = if self.archived {
            ", workstream archived"
        } else {
            ""
        };
        let stopped = if self.person_stopped {
            ", stopped by you"
        } else {
            ""
        };
        format!(
            "{harness}{waker}{archived}{stopped}, {} unanswered wakes",
            self.received
        )
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![Box::new(Config::<RestartWake> {
        name: "RestartWake",
        consts: Consts {
            max_restart_resumes: 3,
            max_restarts: 5,
        },
        rules: &[
            "TypeOK",
            "WakeBounded",
            "NoWakeWhenArchived",
            "NoWakeWhenPersonStopped",
        ],
    })]
}
