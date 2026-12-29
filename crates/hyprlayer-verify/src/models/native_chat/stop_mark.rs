use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const SENT: [Kind; 4] = [Kind::Person, Kind::Agent, Kind::Notice, Kind::Command];
const INSTRUCTIONS: &[Kind] = &[Kind::Person, Kind::Agent];

#[derive(Debug)]
pub struct Consts {
    max_messages: u8,
    max_stops: u8,
    max_ends: u8,
    max_restarts: u8,
    ends_stop: &'static [Kind],
    log_ends_stop: &'static [Kind],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    #[default]
    Person,
    Agent,
    Notice,
    Command,
    Wake,
    Background,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum ToClaude {
    #[default]
    Hook,
    Interrupt,
    Message(Kind),
    Answer {
        hook: u8,
        remind: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum FromClaude {
    #[default]
    Cut,
    CommandStarted,
    Ask {
        hook: u8,
        prompt: Set,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StopMark {
    stdin: Seq<ToClaude, 12>,
    stdout: Seq<FromClaude, 12>,
    running: bool,
    asking: bool,
    prompt: Set,
    hook: u8,
    queued: Seq<Kind, 4>,
    ended: u8,
    claude_hooked: bool,
    stop_stands: bool,
    driver_hooked: bool,
    logged: bool,
    stopped: bool,
    missed_reminder: bool,
    false_reminder: bool,
    sent: u8,
    stops: u8,
    ends: u8,
    restarts: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Send(Kind),
    Stop,
    DriverReads,
    TakeIn,
    RunCommand,
    BackgroundEnds,
    BeginBackground,
    EndTurn,
    ClaudeReads,
    Restart,
    Done,
}

fn holds_any(prompt: Set, kinds: &[Kind]) -> bool {
    kinds.iter().any(|kind| prompt.has(*kind as u8))
}

impl StopMark {
    fn stop(&mut self) {
        self.stops += 1;
        if !self.driver_hooked {
            self.stdin.push(ToClaude::Hook);
        }
        self.driver_hooked = true;
        self.stdin.push(ToClaude::Interrupt);
    }

    fn driver_reads(&mut self, consts: &Consts) -> Option<()> {
        match self.stdout.pop()? {
            FromClaude::Cut => self.stop_stands = true,
            FromClaude::CommandStarted => {
                self.stop_stands &= !consts.ends_stop.contains(&Kind::Command);
            }
            FromClaude::Ask { hook, prompt } => {
                self.stop_stands &= !holds_any(prompt, consts.ends_stop);
                self.stdin.push(ToClaude::Answer {
                    hook,
                    remind: self.stop_stands,
                });
            }
        }
        Some(())
    }

    fn give_prompt(&mut self, consts: &Consts, prompt: Set) {
        self.running = true;
        self.prompt = prompt;
        self.asking = self.claude_hooked;
        self.hook += 1;
        if self.claude_hooked {
            self.stdout.push(FromClaude::Ask {
                hook: self.hook,
                prompt,
            });
        }
        self.stopped &= !holds_any(prompt, INSTRUCTIONS);
        self.logged &= !holds_any(prompt, consts.log_ends_stop);
        self.missed_reminder |= !self.claude_hooked && self.stopped;
    }

    fn take_in(&mut self, consts: &Consts) -> Option<()> {
        let waiting = self.queued;
        let ahead = waiting
            .iter()
            .take_while(|kind| **kind != Kind::Command)
            .count();
        if self.asking || ahead == 0 {
            return None;
        }
        let (joined, rest) = waiting.as_slice().split_at(ahead);
        self.queued = Seq::of(rest);
        self.give_prompt(consts, joined.iter().map(|kind| *kind as u8).collect());
        Some(())
    }

    fn run_command(&mut self) -> Option<()> {
        (!self.running && self.queued.first() == Some(Kind::Command)).then(|| {
            self.queued.remove(0);
            self.running = true;
            self.stdout.push(FromClaude::CommandStarted);
        })
    }

    fn claude_reads(&mut self) -> Option<()> {
        match self.stdin.pop()? {
            ToClaude::Hook => self.claude_hooked = true,
            ToClaude::Interrupt if self.running => {
                self.running = false;
                self.asking = false;
                self.stdout.push(FromClaude::Cut);
                self.stopped = true;
                self.logged = true;
            }
            ToClaude::Interrupt => {}
            ToClaude::Message(kind) => self.queued.push(kind),
            ToClaude::Answer { hook, remind } if self.asking && hook == self.hook => {
                self.asking = false;
                self.missed_reminder |= self.stopped && !remind;
                self.false_reminder |= !self.stopped && remind;
            }
            ToClaude::Answer { .. } => {}
        }
        Some(())
    }

    fn restart(&mut self) {
        self.restarts += 1;
        self.running = false;
        self.asking = false;
        self.queued.clear();
        self.ended = 0;
        self.claude_hooked = false;
        self.stop_stands = self.logged;
        self.driver_hooked = self.logged;
        if self.logged {
            self.stdin.push(ToClaude::Hook);
        }
        self.stdin.push(ToClaude::Message(Kind::Wake));
    }

    fn pipes_are_empty(&self) -> bool {
        self.stdin.is_empty() && self.stdout.is_empty()
    }

    fn answer_is_coming(&self) -> bool {
        let asked =
            |line: &FromClaude| matches!(line, FromClaude::Ask { hook, .. } if *hook == self.hook);
        let answered =
            |line: &ToClaude| matches!(line, ToClaude::Answer { hook, .. } if *hook == self.hook);
        self.stdout.iter().any(asked) || self.stdin.iter().any(answered)
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Send(kind) => {
                self.sent += 1;
                self.stdin.push(ToClaude::Message(kind));
            }
            Action::Stop => self.stop(),
            Action::DriverReads => self.driver_reads(consts)?,
            Action::TakeIn => self.take_in(consts)?,
            Action::RunCommand => self.run_command()?,
            Action::BackgroundEnds => {
                self.ends += 1;
                self.ended += 1;
            }
            Action::BeginBackground => {
                self.ended -= 1;
                self.give_prompt(consts, Set::of(&[Kind::Background as u8]));
            }
            Action::EndTurn => self.running = false,
            Action::ClaudeReads => self.claude_reads()?,
            Action::Restart => self.restart(),
            Action::Done => {}
        }
        Some(())
    }
}

impl Model for StopMark {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.ended <= c.max_ends
                    && s.sent <= c.max_messages
                    && s.stops <= c.max_stops
                    && s.ends <= c.max_ends
                    && s.restarts <= c.max_restarts
            },
        },
        Rule {
            name: "StopRemembered",
            means: "Every prompt the model is given after a stop, until a new instruction reaches it, comes with the reminder not to go on with the stopped work.",
            holds: |s, _| !s.missed_reminder,
        },
        Rule {
            name: "NoFalseReminder",
            means: "No prompt gets the reminder when no stop stands.",
            holds: |s, _| !s.false_reminder,
        },
        Rule {
            name: "HookAnswered",
            means: "No prompt waits for a hook answer that is not on its way.",
            holds: |s, _| !s.asking || s.answer_is_coming(),
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            stdin: Seq::default(),
            stdout: Seq::default(),
            running: false,
            asking: false,
            prompt: Set::EMPTY,
            hook: 0,
            queued: Seq::default(),
            ended: 0,
            claude_hooked: false,
            stop_stands: false,
            driver_hooked: false,
            logged: false,
            stopped: false,
            missed_reminder: false,
            false_reminder: false,
            sent: 0,
            stops: 0,
            ends: 0,
            restarts: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if self.sent < consts.max_messages {
            out.extend(SENT.map(Action::Send));
        }
        if self.stops < consts.max_stops {
            out.push(Action::Stop);
        }
        out.extend([
            Action::DriverReads,
            Action::TakeIn,
            Action::RunCommand,
            Action::ClaudeReads,
        ]);
        let waking = self.stdin.has(&ToClaude::Message(Kind::Wake));
        if self.ends < consts.max_ends && !waking {
            out.push(Action::BackgroundEnds);
        }
        if !self.running && self.ended > 0 {
            out.push(Action::BeginBackground);
        }
        if self.running && !self.asking {
            out.push(Action::EndTurn);
        }
        if self.pipes_are_empty() {
            if self.restarts < consts.max_restarts {
                out.push(Action::Restart);
            }
            if !self.running && self.queued.is_empty() && self.ended == 0 {
                out.push(Action::Done);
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
            Action::Send(Kind::Person) => "you send a message",
            Action::Send(Kind::Agent) => "another session sends a message",
            Action::Send(Kind::Command) => "you send a command claude answers itself",
            Action::Send(_) => "hyprlayer sends a notice",
            Action::Stop => "you press stop",
            Action::DriverReads => "the app reads a line from claude",
            Action::TakeIn => "claude gives the model the waiting messages",
            Action::RunCommand => "claude answers a command itself",
            Action::BackgroundEnds => "a background command ends",
            Action::BeginBackground => "claude begins a turn for a command that ended",
            Action::EndTurn => "the turn ends by itself",
            Action::ClaudeReads => "claude reads a line from the app",
            Action::Restart => "the server restarts and wakes the session",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let named = [
            (Kind::Person, "your message"),
            (Kind::Agent, "another session's message"),
            (Kind::Notice, "a notice from hyprlayer"),
            (Kind::Wake, "the restart's wake"),
            (Kind::Background, "a background command that ended"),
        ];
        let given: Vec<_> = named
            .into_iter()
            .filter(|(kind, _)| self.prompt.has(*kind as u8))
            .map(|(_, words)| words)
            .collect();
        let turn = match (self.running, given.as_slice()) {
            (false, _) => "claude idle".into(),
            (true, []) => "claude working, last given a command it answers itself".into(),
            (true, given) => format!("claude working, last given {}", given.join(" and ")),
        };
        let marks: String = [
            (self.asking, ", waiting for the hook"),
            (self.stopped, ", your request is stopped"),
            (self.stop_stands, ", the app remembers the stop"),
        ]
        .into_iter()
        .filter_map(|(shown, words)| shown.then_some(words))
        .collect();
        format!("{turn}{marks}, {} ended commands waiting", self.ended)
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    [
        ("StopMark", INSTRUCTIONS, INSTRUCTIONS),
        ("StopMark-agent", INSTRUCTIONS, &[Kind::Person]),
        (
            "StopMark-command",
            &[Kind::Person, Kind::Agent, Kind::Command],
            INSTRUCTIONS,
        ),
        (
            "StopMark-notice",
            &[Kind::Person, Kind::Agent, Kind::Notice],
            INSTRUCTIONS,
        ),
    ]
    .map(|(name, ends_stop, log_ends_stop)| -> Box<dyn Check> {
        Box::new(Config::<StopMark> {
            name,
            consts: Consts {
                max_messages: 3,
                max_stops: 2,
                max_ends: 2,
                max_restarts: 1,
                ends_stop,
                log_ends_stop,
            },
            rules: &[
                "TypeOK",
                "StopRemembered",
                "NoFalseReminder",
                "HookAnswered",
            ],
        })
    })
    .into()
}
