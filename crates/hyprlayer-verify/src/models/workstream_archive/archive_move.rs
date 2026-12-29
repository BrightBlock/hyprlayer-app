use crate::check::{Check, Config, Model, Rule};
use crate::kit::Set;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    AsksWithoutWaiting,
    WaitsUntilReleased,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    max_retries: u8,
    max_outside_opens: u8,
    move_may_fail: bool,
    watch_may_stay_off: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    Watch,
    Terminal,
    Script,
    ArchiveScript,
    Harness,
    Outside,
}

const APP_HOLDERS: [Holder; 5] = [
    Holder::Watch,
    Holder::Terminal,
    Holder::Script,
    Holder::ArchiveScript,
    Holder::Harness,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Hold {
    Held,
    Releasing,
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Active,
    Stopping,
    Moving,
    Archived,
    RollingBack,
    RolledBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ArchiveMove {
    holds: [Hold; APP_HOLDERS.len()],
    outside_holds: bool,
    outside_opens: u8,
    phase: Phase,
    refusals: u8,
    refused_by: Set,
    backing_off: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Start,
    Released(Holder),
    Stopped,
    ExternalOpens,
    ExternalCloses,
    Move,
    MoveFails,
    Rearmed,
    RearmFails,
}

impl Consts {
    fn retries(&self) -> u8 {
        match self.design {
            Design::AsksWithoutWaiting => 0,
            Design::WaitsUntilReleased => self.max_retries,
        }
    }
}

impl Holder {
    fn describe(self) -> &'static str {
        match self {
            Self::Watch => "the file watcher",
            Self::Terminal => "a terminal",
            Self::Script => "a script",
            Self::ArchiveScript => "the archive script",
            Self::Harness => "an agent",
            Self::Outside => "an outside process",
        }
    }
}

impl ArchiveMove {
    fn holding(&self) -> impl Iterator<Item = Holder> {
        APP_HOLDERS
            .into_iter()
            .zip(self.holds)
            .filter(|(_, hold)| *hold != Hold::Free)
            .map(|(holder, _)| holder)
            .chain(self.outside_holds.then_some(Holder::Outside))
    }

    fn try_move(&mut self, consts: &Consts) {
        let holding: Set = self.holding().map(|holder| holder as u8).collect();
        if holding.is_empty() {
            self.phase = Phase::Archived;
            return;
        }
        if self.refusals < consts.retries() {
            self.backing_off = self.outside_holds && !consts.move_may_fail;
        } else {
            self.phase = Phase::RollingBack;
        }
        self.refusals += 1;
        self.refused_by = self.refused_by.or(holding);
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Start => {
                self.holds = [Hold::Releasing; APP_HOLDERS.len()];
                self.phase = Phase::Stopping;
            }
            Action::Released(holder) => {
                let hold = &mut self.holds[holder as usize];
                if *hold != Hold::Releasing {
                    return None;
                }
                *hold = Hold::Free;
            }
            Action::Stopped => {
                let all_free = self.holds.iter().all(|hold| *hold == Hold::Free);
                if consts.design == Design::WaitsUntilReleased && !all_free {
                    return None;
                }
                self.phase = Phase::Moving;
            }
            Action::ExternalOpens => {
                if self.outside_holds || self.outside_opens >= consts.max_outside_opens {
                    return None;
                }
                self.outside_holds = true;
                self.outside_opens += 1;
            }
            Action::ExternalCloses => {
                self.outside_holds = false;
                self.backing_off = false;
            }
            Action::Move => {
                if self.backing_off {
                    return None;
                }
                self.try_move(consts);
            }
            Action::MoveFails => {
                if !consts.move_may_fail {
                    return None;
                }
                self.phase = Phase::RollingBack;
            }
            Action::Rearmed => {
                self.holds[Holder::Watch as usize] = Hold::Held;
                self.phase = Phase::RolledBack;
            }
            Action::RearmFails => {
                if !consts.watch_may_stay_off {
                    return None;
                }
                self.phase = Phase::RolledBack;
            }
        }
        Some(())
    }
}

impl Model for ArchiveMove {
    type Consts = Consts;
    type Action = Action;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| s.outside_opens <= c.max_outside_opens,
        },
        Rule {
            name: "NoAppHolderAtMove",
            means: "A move is never refused because of something the app itself still holds open.",
            holds: |s, _| s.refused_by.without(Holder::Outside as u8).is_empty(),
        },
        Rule {
            name: "NeverRolledBack",
            means: "With the app's holders gone and outside holders transient, the archive succeeds.",
            holds: |s, _| !matches!(s.phase, Phase::RollingBack | Phase::RolledBack),
        },
        Rule {
            name: "RollbackRearms",
            means: "A rolled-back archive leaves the workstream watched again.",
            holds: |s, _| {
                s.phase != Phase::RolledBack || s.holds[Holder::Watch as usize] == Hold::Held
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            holds: [Hold::Held; APP_HOLDERS.len()],
            outside_holds: false,
            outside_opens: 0,
            phase: Phase::Active,
            refusals: 0,
            refused_by: Set::EMPTY,
            backing_off: false,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend(APP_HOLDERS.map(Action::Released));
        if self.outside_holds {
            out.push(Action::ExternalCloses);
        }
        match self.phase {
            Phase::Active => out.push(Action::Start),
            Phase::Stopping => out.extend([Action::Stopped, Action::ExternalOpens]),
            Phase::Moving => {
                out.extend([Action::Move, Action::MoveFails, Action::ExternalOpens]);
            }
            Phase::RollingBack => out.extend([Action::Rearmed, Action::RearmFails]),
            Phase::Archived | Phase::RolledBack => {}
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Start => "you archive, and everything in the worktree is asked to stop".into(),
            Action::Released(holder) => format!("{} closes its handles", holder.describe()),
            Action::Stopped => "archive goes on to the move".into(),
            Action::ExternalOpens => "an indexer or virus scanner opens a file in the tree".into(),
            Action::ExternalCloses => "the outside process closes the file".into(),
            Action::Move => "git worktree move runs".into(),
            Action::MoveFails => "git worktree move fails for a reason it isn't retried for".into(),
            Action::Rearmed => "the rollback watches the worktree again".into(),
            Action::RearmFails => "the watch can't be opened again, and it stays off".into(),
        }
    }

    fn scene(&self) -> String {
        let open: Vec<_> = self.holding().map(Holder::describe).collect();
        let phase = match (self.phase, self.refusals) {
            (Phase::Active, _) => "Active".into(),
            (Phase::Stopping, _) => "Stopping its processes".into(),
            (Phase::Moving, 0) => "Moving".into(),
            (Phase::Moving, refusals) => format!("Moving, {refusals} refused"),
            (Phase::Archived, _) => "Archived".into(),
            (Phase::RollingBack, _) => "Rolling back".into(),
            (Phase::RolledBack, _) => "Not archived, rolled back".into(),
        };
        if open.is_empty() {
            phase
        } else {
            format!("{phase} (open: {})", open.join(", "))
        }
    }
}

fn check(
    name: &'static str,
    design: Design,
    [move_may_fail, watch_may_stay_off]: [bool; 2],
    rules: &'static [&'static str],
) -> Box<dyn Check> {
    Box::new(Config::<ArchiveMove> {
        name,
        consts: Consts {
            design,
            max_retries: 3,
            max_outside_opens: 2,
            move_may_fail,
            watch_may_stay_off,
        },
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let all = &[
        "TypeOK",
        "NoAppHolderAtMove",
        "NeverRolledBack",
        "RollbackRearms",
    ];
    let waits = Design::WaitsUntilReleased;
    vec![
        check("fixed", waits, [false, false], all),
        check("v0_9_0", Design::AsksWithoutWaiting, [false, false], all),
        check(
            "fixed_refused",
            waits,
            [true, false],
            &["TypeOK", "NoAppHolderAtMove", "RollbackRearms"],
        ),
        check(
            "fixed_unwatchable",
            waits,
            [true, true],
            &["RollbackRearms"],
        ),
    ]
}
