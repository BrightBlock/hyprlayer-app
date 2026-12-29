use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const TURNS: usize = 4;
const REWINDS: usize = 3;

type Turns = Seq<u8, TURNS>;
type Counts = Seq<u8, { REWINDS + 1 }>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    RemembersNothing,
    CountsOnlyTheLastRewind,
    CountsOnlyTheFirstRewind,
    CutsNothingWhenHalfRefused,
    UndoesAHalfRewind,
    CanFailOnceReverted,
    DropsAStoredRewindAfterAnyMessage,
    RestartsFromAnEarlyRead,
    LetsTheHarnessGoOnUncut,
    AsksBeforeStoring,
}

#[derive(Debug)]
pub struct Consts {
    max_turns: u8,
    max_rewinds: u8,
    max_deaths: u8,
    max_fails: u8,
    design: Design,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Harness {
    Claude,
    Codex,
    CutIntoAFork,
    OpenCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Stage {
    Idle,
    Asking,
    Cutting,
    Launching,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Reach {
    None,
    Part,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EarlyRestart {
    None,
    ReadTheSession,
    LeftBehind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Log {
    chat: Turns,
    owed: Counts,
    removed: Set,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Opened {
    turns: Turns,
    is_new: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RewindOwed {
    harness: Harness,
    server_up: bool,
    harness_runs: bool,
    stage: Stage,
    reach: Reach,
    log: Log,
    asked: Option<u8>,
    undo: Option<Log>,
    launch_brings_back: Turns,
    in_mind: Turns,
    goal: u8,
    logged_since_asked: bool,
    opened: Option<Opened>,
    early: EarlyRestart,
    left_behind: Turns,
    next_turn: u8,
    rewinds: u8,
    deaths: u8,
    fails: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Say,
    Rewind { keeps: u8 },
    Peel,
    Reverts { answers: bool, cuts: bool },
    Refuses { a_message_waits: bool },
    Echoes,
    CutLog,
    CutFails,
    FinishesCut,
    RevertsAtRest,
    Launches,
    Inits,
    Reads,
    Restarts,
    LaunchFails,
    Dies,
    Starts,
}

const ONE_WAY: [Action; 19] = [
    Action::Say,
    Action::Peel,
    Action::Reverts {
        answers: true,
        cuts: true,
    },
    Action::Reverts {
        answers: false,
        cuts: true,
    },
    Action::Reverts {
        answers: false,
        cuts: false,
    },
    Action::Refuses {
        a_message_waits: true,
    },
    Action::Refuses {
        a_message_waits: false,
    },
    Action::Echoes,
    Action::CutLog,
    Action::CutFails,
    Action::FinishesCut,
    Action::RevertsAtRest,
    Action::Launches,
    Action::Inits,
    Action::Reads,
    Action::Restarts,
    Action::LaunchFails,
    Action::Dies,
    Action::Starts,
];

fn first(turns: Turns, count: usize) -> Turns {
    turns.iter().copied().take(count).collect()
}

fn set(turns: Turns) -> Set {
    turns.iter().copied().collect()
}

fn count(turns: Turns) -> u8 {
    turns.iter().map(|_| 1).sum()
}

impl RewindOwed {
    fn settled(&self) -> bool {
        self.server_up && self.harness_runs && self.stage == Stage::Idle
    }

    fn at_rest(&self) -> bool {
        self.settled() && self.opened.is_none()
    }

    fn moves_by_itself(&self, consts: &Consts) -> bool {
        [
            Action::Peel,
            Action::Reverts {
                answers: true,
                cuts: true,
            },
            Action::CutLog,
            Action::FinishesCut,
            Action::RevertsAtRest,
            Action::Launches,
            Action::Inits,
            Action::Starts,
        ]
        .iter()
        .any(|action| self.next(consts, action).is_some())
    }

    fn launching(&self) -> bool {
        self.server_up
            && !self.harness_runs
            && self.asked.is_none()
            && matches!(self.stage, Stage::Idle | Stage::Launching)
    }

    fn launch_cuts(&self) -> bool {
        !self.log.chat.is_empty() && self.log.owed.has(&count(self.launch_brings_back))
    }

    fn before_the_first_removed(&self) -> Turns {
        self.launch_brings_back
            .iter()
            .copied()
            .take_while(|turn| !self.log.removed.has(*turn))
            .collect()
    }

    fn launched_with(&self) -> Turns {
        let brings_back = self.launch_brings_back;
        match self.harness {
            Harness::Claude => self.before_the_first_removed(),
            _ if !self.log.owed.is_empty() && self.log.chat.is_empty() => Turns::default(),
            _ if self.launch_cuts() => first(brings_back, self.log.chat.len()),
            _ => brings_back,
        }
    }

    fn cut(&mut self, consts: &Consts, keeps: u8, in_place: bool) {
        let held = count(self.log.chat);
        let kept = first(self.log.chat, usize::from(keeps));
        let remembers = consts.design != Design::RemembersNothing;
        if remembers {
            let gone = set(self.log.chat).minus(set(kept));
            self.log.removed = self.log.removed.or(gone);
        }
        match consts.design {
            _ if in_place || !remembers => self.log.owed.clear(),
            Design::CountsOnlyTheLastRewind => self.log.owed = Counts::of(&[held]),
            Design::CountsOnlyTheFirstRewind if !self.log.owed.is_empty() => {}
            _ => self.log.owed.push(held),
        }
        self.log.chat = kept;
        self.asked = None;
    }

    fn stop_harness(&mut self) {
        self.harness_runs = false;
        self.in_mind.clear();
    }

    fn let_go_of_the_launch(&mut self) {
        self.reach = Reach::None;
        self.undo = None;
    }

    fn rewind(&mut self, consts: &Consts, keeps: u8) {
        let asks = match self.harness {
            Harness::Codex => true,
            Harness::Claude => keeps > 0,
            Harness::CutIntoAFork | Harness::OpenCode => false,
        };
        self.goal = keeps;
        self.rewinds += 1;
        self.reach = Reach::None;
        self.stage = if self.harness_runs && asks {
            Stage::Asking
        } else {
            Stage::Cutting
        };
        let stores = self.harness_runs && consts.design != Design::AsksBeforeStoring;
        self.asked = stores.then_some(keeps);
        self.logged_since_asked = false;
    }

    fn peel(&mut self) {
        let left = self.in_mind.len().checked_sub(1);
        self.in_mind = first(self.in_mind, left.unwrap_or(0));
        if left == Some(usize::from(self.goal)) {
            self.reach = Reach::All;
            self.stage = Stage::Cutting;
        } else {
            self.reach = Reach::Part;
        }
    }

    fn refuse(&mut self, consts: &Consts, a_message_waits: bool) {
        let gives_up = match self.reach {
            Reach::Part => consts.design == Design::CutsNothingWhenHalfRefused,
            Reach::None | Reach::All => a_message_waits,
        };
        if gives_up {
            self.stage = Stage::Idle;
            self.asked = None;
        } else {
            self.stage = Stage::Cutting;
        }
    }

    fn cut_log(&mut self, consts: &Consts) {
        let in_place = self.reach == Reach::All;
        self.undo = Some(self.log);
        self.cut(consts, self.goal, in_place);
        self.logged_since_asked = false;
        if in_place {
            self.stage = Stage::Idle;
        } else {
            self.stage = Stage::Launching;
            self.stop_harness();
        }
    }

    fn launch(&mut self) {
        let brings_back = self.launch_brings_back;
        let in_mind = self.launched_with();
        let is_claude = self.harness == Harness::Claude;
        self.opened = Some(Opened {
            turns: if is_claude && !in_mind.is_empty() {
                brings_back
            } else {
                in_mind
            },
            is_new: !is_claude && in_mind != brings_back,
        });
        self.in_mind = in_mind;
        self.harness_runs = true;
        self.stage = Stage::Idle;
        self.let_go_of_the_launch();
    }

    fn init_reaches_the_log(&mut self, opened: Opened) {
        if self.early == EarlyRestart::ReadTheSession && opened.is_new {
            self.early = EarlyRestart::LeftBehind;
            self.left_behind = self.launch_brings_back;
        }
        self.launch_brings_back = opened.turns;
        self.log.owed.clear();
        self.opened = None;
    }

    fn launch_can_fail(&self, consts: &Consts) -> bool {
        let reverted =
            !self.log.owed.is_empty() && self.launch_brings_back.len() == self.log.chat.len();
        self.stage == Stage::Launching
            && !self.harness_runs
            && self.fails < consts.max_fails
            && !(self.harness == Harness::OpenCode
                && consts.design != Design::CanFailOnceReverted
                && reverted)
    }

    fn fail_launch(&mut self, consts: &Consts) {
        let keeps_the_cut = self.reach == Reach::Part && consts.design != Design::UndoesAHalfRewind;
        self.fails += 1;
        self.stage = Stage::Idle;
        match self.undo {
            Some(before) if !keeps_the_cut => self.log = before,
            _ => {}
        }
        self.let_go_of_the_launch();
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let when = |guard: bool| guard.then_some(());
        when(self.server_up != matches!(action, Action::Starts))?;
        match action {
            Action::Say => {
                when(self.at_rest())?;
                when(self.next_turn <= consts.max_turns)?;
                self.log.chat.push(self.next_turn);
                self.in_mind.push(self.next_turn);
                self.launch_brings_back = self.in_mind;
                self.next_turn += 1;
            }
            Action::Rewind { keeps } => {
                when(self.stage == Stage::Idle && self.opened.is_none())?;
                when(self.asked.is_none() || consts.design == Design::LetsTheHarnessGoOnUncut)?;
                when(keeps < count(self.log.chat) && self.rewinds < consts.max_rewinds)?;
                self.rewind(consts, keeps);
            }
            Action::Peel => {
                when(self.stage == Stage::Asking && self.harness == Harness::Claude)?;
                self.peel();
            }
            Action::Reverts { answers, cuts } => {
                when(self.stage == Stage::Asking && self.harness == Harness::Codex)?;
                if cuts {
                    self.in_mind = first(self.in_mind, usize::from(self.goal));
                }
                self.launch_brings_back = self.in_mind;
                self.reach = if answers { Reach::All } else { Reach::Part };
                self.stage = Stage::Cutting;
            }
            Action::Refuses { a_message_waits } => {
                when(self.stage == Stage::Asking)?;
                self.refuse(consts, a_message_waits);
            }
            Action::Echoes => {
                when(self.stage == Stage::Cutting && self.asked.is_some())?;
                when(!self.logged_since_asked)?;
                self.logged_since_asked = true;
            }
            Action::CutLog => {
                when(self.stage == Stage::Cutting)?;
                self.cut_log(consts);
            }
            Action::CutFails => {
                when(self.stage == Stage::Cutting && self.fails < consts.max_fails)?;
                self.fails += 1;
                self.stage = Stage::Idle;
                self.reach = Reach::None;
                if self.asked.is_some() && consts.design != Design::LetsTheHarnessGoOnUncut {
                    self.stop_harness();
                }
            }
            Action::FinishesCut => {
                when(!self.harness_runs)?;
                when(matches!(self.stage, Stage::Idle | Stage::Launching))?;
                self.cut(consts, self.asked?, false);
                self.logged_since_asked = false;
            }
            Action::RevertsAtRest => {
                when(self.launching() && self.harness == Harness::OpenCode)?;
                let kept = self.log.chat.len();
                when(self.launch_cuts() && kept < self.launch_brings_back.len())?;
                self.launch_brings_back = first(self.launch_brings_back, kept);
                self.stage = Stage::Launching;
            }
            Action::Launches => {
                let must_revert = self.harness == Harness::OpenCode
                    && self.launch_cuts()
                    && self.log.chat.len() != self.launch_brings_back.len();
                when(self.launching() && !must_revert)?;
                self.launch();
            }
            Action::Inits => {
                when(self.harness_runs)?;
                self.init_reaches_the_log(self.opened?);
            }
            Action::Reads => {
                when(self.early == EarlyRestart::None)?;
                self.early = EarlyRestart::ReadTheSession;
            }
            Action::Restarts => {
                when(self.stage == Stage::Idle && self.opened.is_none())?;
                when(self.early != EarlyRestart::None)?;
                if self.early == EarlyRestart::LeftBehind
                    && consts.design == Design::RestartsFromAnEarlyRead
                {
                    self.launch_brings_back = self.left_behind;
                }
                self.stage = Stage::Launching;
                self.stop_harness();
                self.let_go_of_the_launch();
                self.early = EarlyRestart::None;
                self.left_behind.clear();
            }
            Action::LaunchFails => {
                when(self.launch_can_fail(consts))?;
                self.fail_launch(consts);
            }
            Action::Dies => {
                when(self.deaths < consts.max_deaths)?;
                self.deaths += 1;
                self.server_up = false;
                self.stage = Stage::Idle;
                self.stop_harness();
                self.let_go_of_the_launch();
                self.opened = None;
                self.early = EarlyRestart::None;
                self.left_behind.clear();
            }
            Action::Starts => {
                self.server_up = true;
                let drops = self.logged_since_asked
                    && consts.design == Design::DropsAStoredRewindAfterAnyMessage;
                match self.asked {
                    Some(_) if drops => self.asked = None,
                    Some(keeps) => self.cut(consts, keeps, false),
                    None => {}
                }
                self.logged_since_asked = false;
            }
        }
        Some(())
    }
}

impl Model for RewindOwed {
    type Consts = Consts;
    type Action = Action;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.log.owed.len() <= usize::from(c.max_rewinds)
                    && count(s.log.chat) <= c.max_turns
                    && count(s.launch_brings_back) <= c.max_turns
                    && (!s.harness_runs || s.server_up)
                    && (s.opened.is_none() || s.harness_runs)
                    && (!s.logged_since_asked || s.asked.is_some())
            },
        },
        Rule {
            name: "AgentForgets",
            means: "An agent that can take a message has in mind no turn a rewind removed.",
            holds: |s, _| !s.settled() || set(s.in_mind).within(set(s.log.chat)),
        },
        Rule {
            name: "AgentKeeps",
            means: "An agent that can take a message has lost no turn the chat still shows.",
            holds: |s, _| !s.settled() || set(s.log.chat).within(set(s.in_mind)),
        },
        Rule {
            name: "NothingHangs",
            means: "Until the agent runs and the chat knows its conversation, the server has a next step that needs neither a person nor a failure.",
            holds: |s, c| s.at_rest() || s.moves_by_itself(c),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(
            usize::from(consts.max_turns) <= TURNS && usize::from(consts.max_rewinds) <= REWINDS,
            "the turns and the counts need a place each"
        );
        [
            Harness::Claude,
            Harness::Codex,
            Harness::CutIntoAFork,
            Harness::OpenCode,
        ]
        .map(|harness| Self {
            harness,
            server_up: true,
            harness_runs: true,
            stage: Stage::Idle,
            reach: Reach::None,
            log: Log::default(),
            asked: None,
            undo: None,
            launch_brings_back: Turns::default(),
            in_mind: Turns::default(),
            goal: 0,
            logged_since_asked: false,
            opened: None,
            early: EarlyRestart::None,
            left_behind: Turns::default(),
            next_turn: 1,
            rewinds: 0,
            deaths: 0,
            fails: 0,
        })
        .into()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        out.extend(ONE_WAY);
        out.extend((0..=consts.max_turns).map(|keeps| Action::Rewind { keeps }));
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Say => "someone sends a message and it is answered".into(),
            Action::Rewind { keeps } => format!("someone rewinds the chat to {keeps} turns"),
            Action::Peel => "claude drops its newest turn".into(),
            Action::Reverts {
                answers: true,
                cuts: _,
            } => "codex cuts its thread".into(),
            Action::Reverts {
                answers: false,
                cuts: true,
            } => "codex cuts its thread, and its answer is lost".into(),
            Action::Reverts {
                answers: false,
                cuts: false,
            } => "codex cuts nothing, and never answers".into(),
            Action::Refuses {
                a_message_waits: false,
            } => "the agent refuses".into(),
            Action::Refuses {
                a_message_waits: true,
            } => "the agent refuses, and a message waits".into(),
            Action::Echoes => "a message the agent had read reaches the chat".into(),
            Action::CutLog => "the chat is cut".into(),
            Action::CutFails => "the chat cannot be cut, and the rewind is refused".into(),
            Action::FinishesCut => "the stored rewind cuts the chat".into(),
            Action::RevertsAtRest => "OpenCode reverts its session".into(),
            Action::Launches => "the agent starts".into(),
            Action::Inits => "the chat learns which conversation the agent opened".into(),
            Action::Reads => "someone restarts the agent, and waits for their turn".into(),
            Action::Restarts => "the restart stops the agent".into(),
            Action::LaunchFails => "the agent does not start".into(),
            Action::Dies => "the server dies".into(),
            Action::Starts => "the server starts again".into(),
        }
    }

    fn scene(&self) -> String {
        let list = |numbers: &[u8], between: &str| {
            let numbers: Vec<_> = numbers.iter().map(u8::to_string).collect();
            numbers.join(between)
        };
        let turns = |turns: Turns| match turns.is_empty() {
            true => "none".into(),
            false => list(turns.as_slice(), ", "),
        };
        let agent = if self.harness_runs {
            format!("running, with turns {} in mind", turns(self.in_mind))
        } else {
            format!(
                "not running; a launch brings back {}",
                turns(self.launch_brings_back)
            )
        };
        let owed = match self.log.owed.as_slice() {
            [] => String::new(),
            counts => format!(
                "; it still has to drop turns (it held {})",
                list(counts, " or ")
            ),
        };
        let asked = self.asked.map_or(String::new(), |keeps| {
            format!("; a rewind to {keeps} turns is stored")
        });
        let down = if self.server_up {
            ""
        } else {
            "; the server is down"
        };
        format!(
            "the chat shows turns {}; {:?} is {agent}{owed}{asked}{down}",
            turns(self.log.chat),
            self.harness
        )
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let config = |(name, design)| -> Box<dyn Check> {
        Box::new(Config::<RewindOwed> {
            name,
            consts: Consts {
                max_turns: 4,
                max_rewinds: 3,
                max_deaths: 2,
                max_fails: 2,
                design,
            },
            rules: &["TypeOK", "AgentForgets", "AgentKeeps", "NothingHangs"],
        })
    };
    [
        ("RewindOwed", Design::Current),
        ("RewindOwed-again", Design::CountsOnlyTheLastRewind),
        ("RewindOwed-early", Design::RestartsFromAnEarlyRead),
        ("RewindOwed-echo", Design::DropsAStoredRewindAfterAnyMessage),
        ("RewindOwed-first", Design::CountsOnlyTheFirstRewind),
        ("RewindOwed-gap", Design::AsksBeforeStoring),
        ("RewindOwed-half", Design::CutsNothingWhenHalfRefused),
        ("RewindOwed-main", Design::RemembersNothing),
        ("RewindOwed-revert", Design::CanFailOnceReverted),
        ("RewindOwed-uncut", Design::LetsTheHarnessGoOnUncut),
        ("RewindOwed-undo", Design::UndoesAHalfRewind),
    ]
    .map(config)
    .into()
}
