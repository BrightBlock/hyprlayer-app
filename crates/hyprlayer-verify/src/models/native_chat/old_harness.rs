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
    ResumesDuringStop,
    StopMissedDuringWait,
}

#[derive(Debug)]
pub struct Consts {
    max_launches: u8,
    max_kills: u8,
    design: Design,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Op {
    Idle,
    RestartWaits { stop_at: u8 },
    ResumeWaits { stop_at: u8 },
    Launches { stop_at: Option<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OldHarness {
    alive: Set,
    leaving: Set,
    ended_unheard: Set,
    live: u8,
    stopping: bool,
    stop_seq: u8,
    next: u8,
    ops: [Op; PEOPLE],
    refused: bool,
    pid_reused: Set,
    stranger_killed: bool,
    attached_to_dying: bool,
    launched_past_stop: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Restart { person: usize },
    Kill,
    Resume { person: usize },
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
        self.ops.iter().map(|op| u8::from(*op != Op::Idle)).sum()
    }

    fn is_waiting(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, Op::RestartWaits { .. } | Op::ResumeWaits { .. }))
    }

    fn restart(&mut self, consts: &Consts, person: usize) -> Option<()> {
        let under_way = self.under_way();
        let may_begin = self.ops[person] == Op::Idle
            && self.next + under_way <= consts.max_launches
            && (under_way == 0 || consts.design == Design::LetsRestartsOverlap);
        may_begin.then(|| {
            if self.live != NOBODY {
                self.leaving.insert(self.live);
                self.stopping = true;
            }
            self.ops[person] = Op::RestartWaits {
                stop_at: self.stop_seq,
            };
        })
    }

    fn kill(&mut self, consts: &Consts) -> Option<()> {
        let can_stop = self.live != NOBODY || self.under_way() > 0;
        let may_kill = can_stop && self.stop_seq < consts.max_kills;
        may_kill.then(|| {
            if self.live != NOBODY {
                self.leaving.insert(self.live);
                self.stopping = true;
            }
            self.stop_seq += 1;
        })
    }

    fn resume(&mut self, consts: &Consts, person: usize) -> Option<()> {
        let under_way = self.under_way();
        let may_begin = self.ops[person] == Op::Idle
            && self.next + under_way <= consts.max_launches
            && under_way == 0;
        if !may_begin {
            return None;
        }
        if self.live == NOBODY {
            self.ops[person] = Op::Launches {
                stop_at: Some(self.stop_seq),
            };
            return Some(());
        }
        if !self.stopping {
            return None;
        }
        if consts.design == Design::ResumesDuringStop {
            self.attached_to_dying = true;
            return Some(());
        }
        self.ops[person] = Op::ResumeWaits {
            stop_at: self.stop_seq,
        };
        Some(())
    }

    fn force(&mut self, consts: &Consts) {
        if self.alive.has(self.live) {
            self.alive.remove(self.live);
            self.ended_unheard.insert(self.live);
        }
        self.stranger_killed |=
            consts.design == Design::KillsByPidAlone && self.pid_reused.has(self.live);
    }

    fn gone(&mut self, consts: &Consts, person: usize) -> Option<()> {
        match self.ops[person] {
            Op::RestartWaits { stop_at } if self.stop_seq > stop_at => {
                if consts.design == Design::StopMissedDuringWait {
                    if self.live != NOBODY {
                        return None;
                    }
                    self.ops[person] = Op::Launches {
                        stop_at: Some(stop_at),
                    };
                } else {
                    self.ops[person] = Op::Idle;
                    self.refused = true;
                }
                Some(())
            }
            Op::RestartWaits { stop_at } if self.live == NOBODY => {
                self.ops[person] = Op::Launches {
                    stop_at: (consts.max_kills > 0).then_some(stop_at),
                };
                Some(())
            }
            Op::ResumeWaits { stop_at } if self.stop_seq > stop_at => {
                if consts.design == Design::StopMissedDuringWait {
                    if self.live != NOBODY {
                        return None;
                    }
                    self.ops[person] = Op::Launches {
                        stop_at: Some(stop_at),
                    };
                } else {
                    self.ops[person] = Op::Idle;
                    self.refused = true;
                }
                Some(())
            }
            Op::ResumeWaits { stop_at } if self.live == NOBODY => {
                self.ops[person] = Op::Launches {
                    stop_at: Some(stop_at),
                };
                Some(())
            }
            _ => None,
        }
    }

    fn give_up(&mut self, consts: &Consts, person: usize) -> Option<()> {
        match self.ops[person] {
            Op::RestartWaits { stop_at }
                if self.live != NOBODY
                    && (self.stop_seq == stop_at
                        || consts.design == Design::StopMissedDuringWait) =>
            {
                self.ops[person] = if consts.design.launches_gone_or_not() {
                    Op::Launches { stop_at: None }
                } else {
                    Op::Idle
                };
                self.refused = true;
                Some(())
            }
            Op::ResumeWaits { stop_at }
                if self.live != NOBODY
                    && (self.stop_seq == stop_at
                        || consts.design == Design::StopMissedDuringWait) =>
            {
                self.ops[person] = Op::Idle;
                self.refused = true;
                Some(())
            }
            _ => None,
        }
    }

    fn launch(&mut self, consts: &Consts, person: usize) -> Option<()> {
        let Op::Launches { stop_at } = self.ops[person] else {
            return None;
        };
        if let Some(at) = stop_at
            && self.stop_seq > at
        {
            if consts.design == Design::StopMissedDuringWait {
                self.launched_past_stop = true;
            } else {
                self.ops[person] = Op::Idle;
                self.refused = true;
                return Some(());
            }
        }
        self.alive.insert(self.next);
        self.live = self.next;
        self.stopping = false;
        self.next += 1;
        self.ops[person] = Op::Idle;
        Some(())
    }

    fn relay_ends(&mut self, consts: &Consts, harness: u8) {
        self.ended_unheard.remove(harness);
        if self.live == harness || consts.design.exit_drops_any_entry() {
            self.live = NOBODY;
            self.stopping = false;
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Restart { person } => self.restart(consts, person)?,
            Action::Kill => self.kill(consts)?,
            Action::Resume { person } => self.resume(consts, person)?,
            Action::Force => self.force(consts),
            Action::Gone { person } => self.gone(consts, person)?,
            Action::GivesUp { person } => self.give_up(consts, person)?,
            Action::Launch { person } => self.launch(consts, person)?,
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
                    && s.stop_seq <= c.max_kills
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
        Rule {
            name: "ResumeReachesLive",
            means: "A resume never attaches to a harness that is already stopping.",
            holds: |s, _| !s.attached_to_dying,
        },
        Rule {
            name: "StoppedStaysStopped",
            means: "A stop that arrives while a resume is waiting never leaves that resume's new harness running.",
            holds: |s, _| !s.launched_past_stop,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            alive: Set::of(&[1]),
            leaving: Set::EMPTY,
            ended_unheard: Set::EMPTY,
            live: 1,
            stopping: false,
            stop_seq: 0,
            next: 2,
            ops: [Op::Idle; PEOPLE],
            refused: false,
            pid_reused: Set::EMPTY,
            stranger_killed: false,
            attached_to_dying: false,
            launched_past_stop: false,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if consts.max_kills > 0 {
            out.push(Action::Kill);
        }
        for (person, op) in self.ops.iter().enumerate() {
            match op {
                Op::Idle => {
                    out.push(Action::Restart { person });
                    if consts.max_kills > 0 {
                        out.push(Action::Resume { person });
                    }
                }
                Op::RestartWaits { stop_at } => {
                    if self.live == NOBODY
                        || (self.stop_seq > *stop_at
                            && consts.design != Design::StopMissedDuringWait)
                    {
                        out.push(Action::Gone { person });
                    }
                    if self.live != NOBODY {
                        out.push(Action::GivesUp { person });
                    }
                }
                Op::ResumeWaits { stop_at } => {
                    if self.live == NOBODY
                        || (self.stop_seq > *stop_at
                            && consts.design != Design::StopMissedDuringWait)
                    {
                        out.push(Action::Gone { person });
                    }
                    if self.live != NOBODY {
                        out.push(Action::GivesUp { person });
                    }
                }
                Op::Launches { .. } => out.push(Action::Launch { person }),
            }
        }
        if self.live != NOBODY && self.is_waiting() {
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
            Action::Kill => "someone stops the chat",
            Action::Resume { .. } => "someone resumes the chat",
            Action::Force => "hyprlayer force-kills the old process",
            Action::Gone { .. } => "the wait finishes",
            Action::GivesUp { .. } => "the wait times out and refuses",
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
            live if self.stopping => format!("{live} (stopping)"),
            live => live.to_string(),
        };
        let ops: String = self
            .ops
            .iter()
            .map(|op| match op {
                Op::Idle => "",
                Op::RestartWaits { .. } => ", a Restart waits",
                Op::ResumeWaits { .. } => ", a Resume waits",
                Op::Launches { .. } => ", a launch starts",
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
        format!("running: {running}; messages go to {reached}{ops}{reused}{killed}")
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let base: Vec<Box<dyn Check>> = [
        ("OldHarness", Design::Current),
        ("OldHarness-gone", Design::LaunchesGoneOrNot),
        ("OldHarness-lock", Design::LetsRestartsOverlap),
        (
            "OldHarness-own",
            Design::LaunchesGoneOrNotAndExitDropsAnyEntry,
        ),
        ("OldHarness-who", Design::KillsByPidAlone),
    ]
    .into_iter()
    .map(|(name, design)| -> Box<dyn Check> {
        Box::new(Config::<OldHarness> {
            name,
            consts: Consts {
                max_launches: 4,
                max_kills: 0,
                design,
            },
            rules: &["TypeOK", "OneHarness", "Reachable", "StrangersLive"],
        })
    })
    .collect();
    let stop_resume: Vec<Box<dyn Check>> = [
        ("OldHarness-stop-resume", Design::Current),
        ("OldHarness-resume-stop", Design::ResumesDuringStop),
        ("OldHarness-stop-wait", Design::StopMissedDuringWait),
    ]
    .into_iter()
    .map(|(name, design)| -> Box<dyn Check> {
        Box::new(Config::<OldHarness> {
            name,
            consts: Consts {
                max_launches: 3,
                max_kills: 2,
                design,
            },
            rules: &[
                "TypeOK",
                "OneHarness",
                "Reachable",
                "StrangersLive",
                "ResumeReachesLive",
                "StoppedStaysStopped",
            ],
        })
    })
    .collect();
    base.into_iter().chain(stop_resume).collect()
}
