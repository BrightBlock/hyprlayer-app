use crate::check::{Check, Config, Model, Rule};
use crate::kit::Set;

const PEOPLE: usize = 2;
const NOBODY: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    LaunchesGoneOrNot,
    LetsRestartsOverlap,
    LaunchesGoneOrNotAndExitDropsAnyEntry,
    KillsByPidAlone,
}

#[derive(Debug)]
pub struct Consts {
    max_launches: u8,
    design: Design,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Restart {
    Idle,
    Waits,
    Launches,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OldHarness {
    alive: Set,
    leaving: Set,
    ended_unheard: Set,
    live: u8,
    next: u8,
    restarts: [Restart; PEOPLE],
    refused: bool,
    pid_reused: Set,
    stranger_killed: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Restart { person: usize },
    Force,
    Gone { person: usize },
    GivesUp { person: usize },
    Launch { person: usize },
    Dies { harness: u8 },
    RelayEnds { harness: u8 },
    PidReused { harness: u8 },
    Done,
}

impl Design {
    fn launches_gone_or_not(self) -> bool {
        matches!(
            self,
            Self::LaunchesGoneOrNot | Self::LaunchesGoneOrNotAndExitDropsAnyEntry
        )
    }

    fn exit_drops_any_entry(self) -> bool {
        self == Self::LaunchesGoneOrNotAndExitDropsAnyEntry
    }
}

impl OldHarness {
    fn under_way(&self) -> u8 {
        self.restarts
            .iter()
            .map(|restart| u8::from(*restart != Restart::Idle))
            .sum()
    }

    fn restart(&mut self, consts: &Consts, person: usize) -> Option<()> {
        let under_way = self.under_way();
        let may_begin = self.restarts[person] == Restart::Idle
            && self.next + under_way <= consts.max_launches
            && (under_way == 0 || consts.design == Design::LetsRestartsOverlap);
        may_begin.then(|| {
            if self.live != NOBODY {
                self.leaving.insert(self.live);
            }
            self.restarts[person] = Restart::Waits;
        })
    }

    fn force(&mut self, consts: &Consts) {
        if self.alive.has(self.live) {
            self.alive.remove(self.live);
            self.ended_unheard.insert(self.live);
        }
        self.stranger_killed |=
            consts.design == Design::KillsByPidAlone && self.pid_reused.has(self.live);
    }

    fn give_up(&mut self, consts: &Consts, person: usize) {
        self.restarts[person] = if consts.design.launches_gone_or_not() {
            Restart::Launches
        } else {
            Restart::Idle
        };
        self.refused = true;
    }

    fn launch(&mut self, person: usize) {
        self.alive.insert(self.next);
        self.live = self.next;
        self.next += 1;
        self.restarts[person] = Restart::Idle;
    }

    fn relay_ends(&mut self, consts: &Consts, harness: u8) {
        self.ended_unheard.remove(harness);
        if self.live == harness || consts.design.exit_drops_any_entry() {
            self.live = NOBODY;
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Restart { person } => self.restart(consts, person)?,
            Action::Force => self.force(consts),
            Action::Gone { person } => self.restarts[person] = Restart::Launches,
            Action::GivesUp { person } => self.give_up(consts, person),
            Action::Launch { person } => self.launch(person),
            Action::Dies { harness } => {
                self.alive.remove(harness);
                self.ended_unheard.insert(harness);
            }
            Action::RelayEnds { harness } => self.relay_ends(consts, harness),
            Action::PidReused { harness } => self.pid_reused.insert(harness),
            Action::Done => {}
        }
        Some(())
    }
}

impl Model for OldHarness {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                let harnesses: Set = (1..=c.max_launches).collect();
                s.alive.within(harnesses)
                    && s.live <= c.max_launches
                    && (1..=c.max_launches + 1).contains(&s.next)
                    && s.pid_reused.within(harnesses)
            },
        },
        Rule {
            name: "OneHarness",
            means: "A session never has two harnesses running at once.",
            holds: |s, _| s.alive.len() <= 1,
        },
        Rule {
            name: "Reachable",
            means: "A harness that runs and was not told to end takes messages: the registry holds it.",
            holds: |s, _| {
                s.alive
                    .iter()
                    .all(|harness| s.leaving.has(harness) || s.live == harness)
            },
        },
        Rule {
            name: "StrangersLive",
            means: "No other program that got a dead harness's pid is ever killed.",
            holds: |s, _| !s.stranger_killed,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            alive: Set::of(&[1]),
            leaving: Set::EMPTY,
            ended_unheard: Set::EMPTY,
            live: 1,
            next: 2,
            restarts: [Restart::Idle; PEOPLE],
            refused: false,
            pid_reused: Set::EMPTY,
            stranger_killed: false,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        for (person, restart) in self.restarts.iter().enumerate() {
            match restart {
                Restart::Idle => out.push(Action::Restart { person }),
                Restart::Waits if self.live == NOBODY => out.push(Action::Gone { person }),
                Restart::Waits => out.push(Action::GivesUp { person }),
                Restart::Launches => out.push(Action::Launch { person }),
            }
        }
        if self.live != NOBODY && self.restarts.contains(&Restart::Waits) {
            out.push(Action::Force);
        }
        let dying = self.alive.and(self.leaving);
        out.extend(dying.iter().map(|harness| Action::Dies { harness }));
        let unheard = self.ended_unheard.iter();
        out.extend(unheard.map(|harness| Action::RelayEnds { harness }));
        let pid_free = |harness: &u8| !self.alive.or(self.pid_reused).has(*harness);
        let freed = (1..self.next).filter(pid_free);
        out.extend(freed.map(|harness| Action::PidReused { harness }));
        let nothing_left =
            self.under_way() == 0 && dying.is_empty() && self.ended_unheard.is_empty();
        if nothing_left {
            out.push(Action::Done);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        (next != *self || matches!(action, Action::Done)).then_some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Restart { .. } => "someone presses Restart",
            Action::Force => "hyprlayer force-kills the old process",
            Action::Gone { .. } => "the Restart sees it gone",
            Action::GivesUp { .. } => "the Restart stops waiting",
            Action::Launch { .. } => "the new process starts",
            Action::Dies { .. } => "the old process ends",
            Action::RelayEnds { .. } => "the server hears that it ended",
            Action::PidReused { .. } => "another program gets a dead process's pid",
            Action::Done => "nothing more happens",
        }
        .into()
    }

    fn scene(&self) -> String {
        let told = |harness| {
            if self.leaving.has(harness) {
                " (told to end)"
            } else {
                ""
            }
        };
        let alive: Vec<_> = self
            .alive
            .iter()
            .map(|harness| format!("{harness}{}", told(harness)))
            .collect();
        let running = if alive.is_empty() {
            "none".into()
        } else {
            alive.join(", ")
        };
        let reached = match self.live {
            NOBODY => "nobody".into(),
            live => live.to_string(),
        };
        let restarts: String = self
            .restarts
            .iter()
            .map(|restart| match restart {
                Restart::Idle => "",
                Restart::Waits => ", a Restart waits",
                Restart::Launches => ", a Restart launches",
            })
            .collect();
        let pids: Vec<_> = self.pid_reused.iter().map(|pid| pid.to_string()).collect();
        let reused = if pids.is_empty() {
            String::new()
        } else {
            format!("; other programs now have the pids of {}", pids.join(", "))
        };
        let killed = if self.stranger_killed {
            "; one of them was killed"
        } else {
            ""
        };
        format!("running: {running}; messages go to {reached}{restarts}{reused}{killed}")
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        ("OldHarness", Design::Current),
        ("OldHarness-gone", Design::LaunchesGoneOrNot),
        ("OldHarness-lock", Design::LetsRestartsOverlap),
        (
            "OldHarness-own",
            Design::LaunchesGoneOrNotAndExitDropsAnyEntry,
        ),
        ("OldHarness-who", Design::KillsByPidAlone),
    ]
    .map(|(name, design)| -> Box<dyn Check> {
        Box::new(Config::<OldHarness> {
            name,
            consts: Consts {
                max_launches: 4,
                design,
            },
            rules: &["TypeOK", "OneHarness", "Reachable", "StrangersLive"],
        })
    })
    .into()
}
