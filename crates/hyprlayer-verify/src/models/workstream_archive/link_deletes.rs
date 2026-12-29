use crate::check::{Check, Config, Model, Rule};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    GitDeletesEverything,
    AppDeletesWithoutHolding,
    AppDeletesWithoutAskingGit,
    AppDeletes,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    max_crashes: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    OutsideIgnored,
    InsideIgnored,
}

const PLACES: [Place; 2] = [Place::OutsideIgnored, Place::InsideIgnored];

type Each<T> = [T; PLACES.len()];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Route {
    Prune,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Found {
    Link,
    Folder,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pruned {
    Todo,
    SeenFolder,
    SeenLink,
    Past,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Running,
    Stopped,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LinkDeletes {
    route: Route,
    locked: bool,
    git_follows: Each<bool>,
    at: Each<Found>,
    began: Each<Found>,
    outside_files: Each<bool>,
    stuck: Each<bool>,
    pruned: Each<Pruned>,
    phase: Phase,
    crashes: u8,
    git_met_link: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    GitDeletesAll,
    Look(Place),
    Prune(Place),
    PruneDone,
    Swap(Place),
    Refuse,
    TakeOut(Place),
    Remove,
    Crash,
}

impl Design {
    fn holds_folders(self) -> bool {
        matches!(self, Self::AppDeletes | Self::AppDeletesWithoutAskingGit)
    }

    fn asks_git_first(self) -> bool {
        matches!(self, Self::AppDeletes | Self::AppDeletesWithoutHolding)
    }
}

fn each_of<T: Copy>(choices: [T; 2]) -> impl Iterator<Item = Each<T>> + Clone {
    (0..4).map(move |pick| [choices[pick & 1], choices[pick >> 1]])
}

impl LinkDeletes {
    fn git_refuses(&self) -> bool {
        self.route == Route::Remove && self.locked
    }

    fn git_deletes(&mut self) {
        if self.git_refuses() {
            self.phase = Phase::Stopped;
            return;
        }
        for at in 0..PLACES.len() {
            let is_link = self.at[at] == Found::Link;
            let follows = self.git_follows[at];
            self.git_met_link |= is_link;
            self.outside_files[at] &= !(is_link && follows);
            if self.at[at] == Found::Folder || follows {
                self.at[at] = Found::Gone;
            }
        }
        self.phase = Phase::Done;
    }

    fn prune(&mut self, place: Place) -> Option<()> {
        let at = place as usize;
        match self.pruned[at] {
            Pruned::SeenFolder => {
                self.outside_files[at] &= self.at[at] != Found::Link;
                self.at[at] = Found::Gone;
            }
            Pruned::SeenLink => {
                if place == Place::InsideIgnored && !self.stuck[at] {
                    self.at[at] = Found::Gone;
                }
            }
            Pruned::Todo | Pruned::Past => return None,
        }
        self.pruned[at] = Pruned::Past;
        Some(())
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let may_touch = !(self.git_refuses() && consts.design.asks_git_first());
        match action {
            Action::GitDeletesAll => self.git_deletes(),
            Action::Look(place) => {
                let at = place as usize;
                if self.pruned[at] != Pruned::Todo {
                    return None;
                }
                self.pruned[at] = match self.at[at] {
                    Found::Folder => Pruned::SeenFolder,
                    Found::Link | Found::Gone => Pruned::SeenLink,
                };
            }
            Action::Prune(place) => self.prune(place)?,
            Action::PruneDone => {
                if self.pruned != [Pruned::Past; PLACES.len()] {
                    return None;
                }
                self.phase = Phase::Done;
            }
            Action::Swap(place) => {
                let at = place as usize;
                let held = consts.design.holds_folders() && self.pruned[at] == Pruned::SeenFolder;
                if self.at[at] != Found::Folder || held {
                    return None;
                }
                self.at[at] = Found::Link;
            }
            Action::Refuse => {
                if !(self.git_refuses() && consts.design.asks_git_first()) {
                    return None;
                }
                self.phase = Phase::Stopped;
            }
            Action::TakeOut(place) => {
                let at = place as usize;
                if !may_touch || self.at[at] != Found::Link {
                    return None;
                }
                if self.stuck[at] {
                    self.phase = Phase::Stopped;
                } else {
                    self.at[at] = Found::Gone;
                }
            }
            Action::Remove => {
                if !may_touch || self.at.contains(&Found::Link) {
                    return None;
                }
                self.git_deletes();
            }
            Action::Crash => {
                if self.crashes >= consts.max_crashes {
                    return None;
                }
                self.crashes += 1;
                self.pruned = [Pruned::Todo; PLACES.len()];
                self.phase = Phase::Running;
            }
        }
        Some(())
    }
}

impl Model for LinkDeletes {
    type Consts = Consts;
    type Action = Action;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| s.crashes <= c.max_crashes && !s.began.contains(&Found::Gone),
        },
        Rule {
            name: "OutsideFilesStay",
            means: "No delete reaches a file outside the worktree.",
            holds: |s, _| s.outside_files == [true; PLACES.len()],
        },
        Rule {
            name: "GitMeetsNoLink",
            means: "Git never deletes in a worktree that still holds a link.",
            holds: |s, _| !s.git_met_link,
        },
        Rule {
            name: "PruneKeepsLinks",
            means: "A link outside every ignored folder is still there after a prune, so a restore has it.",
            holds: |s, _| {
                let outside = Place::OutsideIgnored as usize;
                s.route != Route::Prune
                    || s.began[outside] != Found::Link
                    || s.at[outside] == Found::Link
            },
        },
        Rule {
            name: "RefusedKeepsLinks",
            means: "A worktree git refuses to remove keeps every link it had.",
            holds: |s, _| !s.git_refuses() || s.at == s.began,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let flags = || each_of([false, true]);
        let mut starts = Vec::new();
        for route in [Route::Prune, Route::Remove] {
            for locked in [false, true] {
                for git_follows in flags() {
                    for at in each_of([Found::Link, Found::Folder]) {
                        starts.extend(flags().map(|stuck| Self {
                            route,
                            locked,
                            git_follows,
                            at,
                            began: at,
                            outside_files: [true; PLACES.len()],
                            stuck,
                            pruned: [Pruned::Todo; PLACES.len()],
                            phase: Phase::Running,
                            crashes: 0,
                            git_met_link: false,
                        }));
                    }
                }
            }
        }
        starts
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if self.phase != Phase::Done {
            out.push(Action::Crash);
        }
        if self.phase != Phase::Running {
            return;
        }
        if self.route == Route::Prune {
            out.extend(PLACES.map(Action::Swap));
        }
        match (consts.design, self.route) {
            (Design::GitDeletesEverything, _) => out.push(Action::GitDeletesAll),
            (_, Route::Prune) => {
                out.extend(PLACES.map(Action::Look));
                out.extend(PLACES.map(Action::Prune));
                out.push(Action::PruneDone);
            }
            (_, Route::Remove) => {
                out.push(Action::Refuse);
                out.extend(PLACES.map(Action::TakeOut));
                out.push(Action::Remove);
            }
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::GitDeletesAll => "git deletes with every link still in place".into(),
            Action::Look(place) => format!("the prune looks at {}", place.describe()),
            Action::Prune(place) => format!("the prune deletes {}", place.describe()),
            Action::PruneDone => "the prune ends".into(),
            Action::Swap(place) => {
                format!("another process swaps {} for a link", place.describe())
            }
            Action::Refuse => "git would refuse the worktree, so nothing is touched".into(),
            Action::TakeOut(place) => format!("the app takes out {}", place.describe()),
            Action::Remove => "git worktree remove runs".into(),
            Action::Crash => "the server dies, and the next try starts over".into(),
        }
    }

    fn scene(&self) -> String {
        let route = match self.route {
            Route::Prune => "Pruning ignored files",
            Route::Remove if self.locked => "Removing a locked worktree",
            Route::Remove => "Removing a worktree",
        };
        let phase = match self.phase {
            Phase::Running => "",
            Phase::Stopped => ", stopped",
            Phase::Done => ", done",
        };
        let [outside, inside] = self.at.map(|found| match found {
            Found::Link => "a link",
            Found::Folder => "a folder",
            Found::Gone => "nothing",
        });
        let lost = if self.outside_files.contains(&false) {
            "; files outside the worktree are gone"
        } else {
            ""
        };
        format!("{route}{phase}: {outside} outside the ignored folders, {inside} inside one{lost}")
    }
}

impl Place {
    fn describe(self) -> &'static str {
        match self {
            Self::OutsideIgnored => "the entry outside every ignored folder",
            Self::InsideIgnored => "the entry inside an ignored folder",
        }
    }
}

fn check(name: &'static str, design: Design) -> Box<dyn Check> {
    Box::new(Config::<LinkDeletes> {
        name,
        consts: Consts {
            design,
            max_crashes: 2,
        },
        rules: &[
            "TypeOK",
            "OutsideFilesStay",
            "GitMeetsNoLink",
            "PruneKeepsLinks",
            "RefusedKeepsLinks",
        ],
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        check("app_deletes", Design::AppDeletes),
        check("git_deletes", Design::GitDeletesEverything),
        check("unchecked", Design::AppDeletesWithoutAskingGit),
        check("unheld", Design::AppDeletesWithoutHolding),
    ]
}
