use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

const LOGGED: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Fixed,
    StartupSkipsAnyLoggedStart,
    RetryLeavesTheLeftover,
    RetryReusesTheId,
    RetryResumesABareConversation,
    RetryRepeatsThePrompt,
    WakeIgnoresTheConversation,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    max_stops: u8,
    max_retries: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Server {
    Up,
    Down,
    Recovered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Row {
    Starting,
    Running,
    Idle,
    SpawnFailed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    Prompt,
    Init,
    Exit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Harness {
    None,
    Starting,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Leftover {
    None,
    PromptUnread,
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Transcript {
    None,
    Bare,
    HoldsPrompt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FailedStart {
    server: Server,
    pending: bool,
    row: Row,
    conversation_known: bool,
    log: Seq<Event, LOGGED>,
    queue: Seq<Event, 3>,
    harness: Harness,
    orphan: bool,
    given: bool,
    left: Leftover,
    transcript: Transcript,
    taken: u8,
    wake: bool,
    unprompted: bool,
    alone: bool,
    refused: bool,
    beside: bool,
    stops: u8,
    retries: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    FailStart,
    Launch,
    Boots,
    HarnessUp,
    LeftoverGoesOn,
    Store,
    Stop { harness_outlives_it: bool },
    Recover { harness_outlasts_the_kill: bool },
    Settle,
    Wake,
    Retry,
    RetryRefused,
    Done,
}

impl FailedStart {
    fn has(&self, event: Event) -> bool {
        self.log.has(&event)
    }

    fn owes_first_turn(&self) -> bool {
        !self.has(Event::Init) && self.has(Event::Exit)
    }

    fn at_rest_unstarted(&self) -> bool {
        self.server == Server::Up
            && !self.pending
            && self.queue.is_empty()
            && self.harness == Harness::None
            && !self.has(Event::Init)
    }

    fn is_quiet(&self) -> bool {
        self.server == Server::Up
            && !self.pending
            && self.queue.is_empty()
            && !self.wake
            && self.harness != Harness::Starting
            && self.left != Leftover::PromptUnread
    }

    fn row_is_live(&self) -> bool {
        matches!(self.row, Row::Starting | Row::Running)
    }

    fn can_happen(&self, consts: &Consts, action: Action) -> bool {
        let up = self.server == Server::Up;
        let retriable = self.at_rest_unstarted() && self.retries < consts.max_retries;
        let turned_away = match consts.design {
            Design::RetryReusesTheId => self.transcript != Transcript::None,
            Design::RetryResumesABareConversation => self.transcript == Transcript::Bare,
            _ => false,
        };
        match action {
            Action::FailStart | Action::Launch => up && self.pending,
            Action::Boots => {
                self.harness == Harness::Starting && self.transcript == Transcript::None
            }
            Action::HarnessUp => {
                self.harness == Harness::Starting && self.transcript != Transcript::None
            }
            Action::LeftoverGoesOn => self.left == Leftover::PromptUnread,
            Action::Store => up && !self.queue.is_empty(),
            Action::Stop {
                harness_outlives_it,
            } => {
                self.stops < consts.max_stops
                    && (!harness_outlives_it || self.harness != Harness::None)
            }
            Action::Recover { .. } => self.server == Server::Down,
            Action::Settle => self.server == Server::Recovered,
            Action::Wake => up && self.wake,
            Action::Retry => retriable && !turned_away,
            Action::RetryRefused => retriable && turned_away,
            Action::Done => self.is_quiet(),
        }
    }

    fn harness_is_gone(&mut self) {
        self.harness = Harness::None;
        self.orphan = false;
        self.given = false;
    }

    fn read_prompt(&mut self) {
        self.transcript = Transcript::HoldsPrompt;
        self.taken += 1;
    }

    fn come_up(&mut self) {
        self.harness = Harness::Up;
        if std::mem::take(&mut self.given) {
            self.read_prompt();
        }
        if !self.orphan {
            self.queue.push(Event::Init);
        }
    }

    fn store(&mut self) {
        let Some(event) = self.queue.pop() else {
            return;
        };
        self.log.push(event);
        match event {
            Event::Init => {
                self.row = Row::Running;
                self.conversation_known = true;
            }
            Event::Exit => self.row = Row::SpawnFailed,
            Event::Prompt => {}
        }
    }

    fn recover(&mut self, consts: &Consts, harness_outlasts_the_kill: bool) {
        self.server = Server::Recovered;
        self.wake |= self.orphan && self.has(Event::Prompt);
        self.left = match (harness_outlasts_the_kill, self.orphan, self.given) {
            (false, ..) => Leftover::None,
            (true, false, _) => self.left,
            (true, true, true) => Leftover::PromptUnread,
            (true, true, false) => Leftover::Idle,
        };
        self.harness_is_gone();
        let only_prompt = self.log.as_slice() == [Event::Prompt]
            && consts.design != Design::StartupSkipsAnyLoggedStart;
        if self.row == Row::Starting && (self.log.is_empty() || only_prompt) {
            self.row = Row::SpawnFailed;
            self.log = Seq::of(&[Event::Prompt, Event::Exit]);
        }
    }

    fn settle(&mut self) {
        self.server = Server::Up;
        if self.row_is_live() {
            self.wake |= self.has(Event::Prompt);
            self.row = Row::Idle;
        }
    }

    fn end_leftover(&mut self, consts: &Consts) {
        if consts.design == Design::RetryLeavesTheLeftover {
            self.beside |= self.left != Leftover::None;
        } else {
            self.left = Leftover::None;
        }
    }

    fn wake_up(&mut self, consts: &Consts) {
        self.wake = false;
        let resumable = self.row != Row::SpawnFailed
            && (self.conversation_known || consts.design == Design::WakeIgnoresTheConversation);
        if self.harness == Harness::None && resumable {
            self.harness = Harness::Up;
            self.row = Row::Running;
            self.alone |= !self.has(Event::Init);
            self.end_leftover(consts);
        }
    }

    fn retry(&mut self, consts: &Consts) {
        let holds_prompt = self.transcript == Transcript::HoldsPrompt;
        let repeats = consts.design == Design::RetryRepeatsThePrompt;
        self.retries += 1;
        self.end_leftover(consts);
        self.harness = Harness::Starting;
        self.row = Row::Running;
        let replays = !self.conversation_known && self.owes_first_turn();
        self.given = replays && (!holds_prompt || repeats);
        self.unprompted |= !self.given && !holds_prompt;
        if self.transcript == Transcript::Bare {
            self.transcript = Transcript::None;
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) {
        match action {
            Action::FailStart => {
                self.pending = false;
                self.queue = Seq::of(&[Event::Prompt, Event::Exit]);
            }
            Action::Launch => {
                self.pending = false;
                self.queue = Seq::of(&[Event::Prompt]);
                self.harness = Harness::Starting;
                self.given = true;
            }
            Action::Boots => self.transcript = Transcript::Bare,
            Action::HarnessUp => self.come_up(),
            Action::LeftoverGoesOn if self.transcript == Transcript::None => {
                self.transcript = Transcript::Bare;
            }
            Action::LeftoverGoesOn => {
                self.left = Leftover::Idle;
                self.read_prompt();
            }
            Action::Store => self.store(),
            Action::Stop {
                harness_outlives_it,
            } => {
                self.server = Server::Down;
                self.stops += 1;
                self.pending = false;
                self.queue.clear();
                if harness_outlives_it {
                    self.orphan = true;
                } else {
                    self.harness_is_gone();
                }
            }
            Action::Recover {
                harness_outlasts_the_kill,
            } => self.recover(consts, harness_outlasts_the_kill),
            Action::Settle => self.settle(),
            Action::Wake => self.wake_up(consts),
            Action::Retry => self.retry(consts),
            Action::RetryRefused => {
                self.retries += 1;
                self.refused = true;
                self.row = Row::Running;
                self.queue = Seq::of(&[Event::Exit]);
            }
            Action::Done => {}
        }
    }
}

impl Model for FailedStart {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| s.stops <= c.max_stops && s.retries <= c.max_retries,
        },
        Rule {
            name: "RetrySendsPrompt",
            means: "A Retry of a start that never came up gives the harness the prompt, or the conversation that holds it.",
            holds: |s, _| !s.unprompted,
        },
        Rule {
            name: "FailureShown",
            means: "Once nothing is in flight, a start that never came up says it failed.",
            holds: |s, _| !s.at_rest_unstarted() || s.has(Event::Exit),
        },
        Rule {
            name: "PromptOnce",
            means: "Whatever stopped where, the log holds the prompt once, and an exit never without it.",
            holds: |s, _| {
                let prompts = s.log.iter().filter(|event| **event == Event::Prompt);
                prompts.count() <= 1 && (!s.has(Event::Exit) || s.has(Event::Prompt))
            },
        },
        Rule {
            name: "TakenOnce",
            means: "No harness conversation is given the prompt twice.",
            holds: |s, _| s.taken <= 1,
        },
        Rule {
            name: "NeverAlone",
            means: "Only a person starts again a start that never came up.",
            holds: |s, _| !s.alone,
        },
        Rule {
            name: "RetryGoesThrough",
            means: "A Retry starts a harness, whatever the last one left behind.",
            holds: |s, _| !s.refused,
        },
        Rule {
            name: "OneHarness",
            means: "No two harnesses work in one worktree.",
            holds: |s, _| !s.beside,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            server: Server::Up,
            pending: true,
            row: Row::Starting,
            conversation_known: false,
            log: Seq::default(),
            queue: Seq::default(),
            harness: Harness::None,
            orphan: false,
            given: false,
            left: Leftover::None,
            transcript: Transcript::None,
            taken: 0,
            wake: false,
            unprompted: false,
            alone: false,
            refused: false,
            beside: false,
            stops: 0,
            retries: 0,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend([
            Action::FailStart,
            Action::Launch,
            Action::Boots,
            Action::HarnessUp,
            Action::LeftoverGoesOn,
            Action::Store,
            Action::Settle,
            Action::Wake,
            Action::Retry,
            Action::RetryRefused,
            Action::Done,
        ]);
        out.extend([false, true].map(|harness_outlives_it| Action::Stop {
            harness_outlives_it,
        }));
        out.extend(
            [false, true].map(|harness_outlasts_the_kill| Action::Recover {
                harness_outlasts_the_kill,
            }),
        );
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
            Action::FailStart => "the app leaves before the launch, or the launch fails",
            Action::Launch => "the harness is started and given the prompt",
            Action::Boots => "claude makes its conversation file",
            Action::HarnessUp => "the harness comes up",
            Action::LeftoverGoesOn => "the leftover goes on",
            Action::Store => "the server stores the next event",
            Action::Stop {
                harness_outlives_it: false,
            } => "the server stops, and its harness with it",
            Action::Stop {
                harness_outlives_it: true,
            } => "the server crashes, and its harness goes on",
            Action::Recover { .. } => "the next server records the starts that never ran",
            Action::Settle => "the next server settles the rows left live",
            Action::Wake => "the next server wakes the sessions it cut off",
            Action::Retry => "you press Retry",
            Action::RetryRefused => "you press Retry and claude refuses it",
            Action::Done => "nothing more happens",
        }
        .into()
    }

    fn scene(&self) -> String {
        let orphan = if self.orphan { "leftover " } else { "" };
        let harness = match self.harness {
            Harness::None => String::new(),
            harness => format!(", {orphan}harness {harness:?}"),
        };
        let said = [
            (self.pending, ", start waiting for its launch"),
            (
                self.left != Leftover::None,
                ", a leftover startup could not end",
            ),
            (
                self.transcript == Transcript::Bare,
                ", claude's conversation has no message in it",
            ),
            (self.unprompted, ", a retry ran without the prompt"),
            (self.alone, ", the server relaunched it by itself"),
        ]
        .into_iter()
        .filter_map(|(is_so, words)| is_so.then_some(words))
        .collect::<String>();
        let taken = match self.taken {
            0 => String::new(),
            times => format!(", prompt read {times}x"),
        };
        format!(
            "server {:?}, row {:?}, log {:?}{harness}{said}{taken}",
            self.server,
            self.row,
            self.log.as_slice()
        )
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        ("FailedStart", Design::Fixed),
        ("FailedStart-main", Design::StartupSkipsAnyLoggedStart),
        ("FailedStart-leftover", Design::RetryLeavesTheLeftover),
        ("FailedStart-resume", Design::RetryReusesTheId),
        ("FailedStart-aside", Design::RetryResumesABareConversation),
        ("FailedStart-carry", Design::RetryRepeatsThePrompt),
        ("FailedStart-alone", Design::WakeIgnoresTheConversation),
    ]
    .map(|(name, design)| -> Box<dyn Check> {
        Box::new(Config::<FailedStart> {
            name,
            consts: Consts {
                design,
                max_stops: 3,
                max_retries: 2,
            },
            rules: &[
                "TypeOK",
                "RetrySendsPrompt",
                "FailureShown",
                "PromptOnce",
                "TakenOnce",
                "NeverAlone",
                "RetryGoesThrough",
                "OneHarness",
            ],
        })
    })
    .into()
}
