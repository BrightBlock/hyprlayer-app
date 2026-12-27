use hyprlayer_models::Harness;
use hyprlayer_models::session::{ExitOutcome, SessionEvent, TurnStatus};

use crate::slash;

pub const STOP_NOTE: &str = "The user stopped the previous request before it finished. Do not resume it on your own: do not finish it or run any command it asked for, unless the user's message in the next block asks you to continue or redo it. Act only on the next block.";

// WHY: agy keeps a cancelled prompt open and carries it out on the next one. `Cut` is a turn only the
// server's own stop or a relaunch ended, which the app's restart message means to carry on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Debt {
    #[default]
    None,
    Cut,
    Stopped,
}

impl Debt {
    pub fn notes(self, from_person: bool) -> bool {
        match self {
            Debt::None => false,
            Debt::Cut => from_person,
            Debt::Stopped => true,
        }
    }
}

// WHY: agy runs these itself, and only as a prompt's sole block; `/usage` with arguments goes to the model.
pub fn is_own_command(text: &str) -> bool {
    text.starts_with('/')
        && slash::invocation(text).is_some_and(|(name, args)| {
            slash::find(Harness::Antigravity, name)
                .is_some_and(|builtin| builtin.action == slash::Action::Passthrough)
                && (args.is_empty() || name == "compact")
        })
}

pub fn debt_after(log: impl IntoIterator<Item = SessionEvent>, person_stopped: bool) -> Debt {
    let ledger = log.into_iter().fold(Ledger::default(), Ledger::after);
    if person_stopped && ledger.open.is_some() {
        Debt::Stopped
    } else {
        ledger.cut_off().owed
    }
}

#[derive(Default)]
struct Ledger {
    conversation: Option<String>,
    asked: bool,
    owed: Debt,
    open: Option<OpenTurn>,
}

#[derive(Clone, Copy, Default)]
struct OpenTurn {
    settles: bool,
    answered: bool,
}

impl Ledger {
    fn after(self, event: SessionEvent) -> Self {
        match event {
            SessionEvent::UserMessage { text, .. } => {
                let open = self.open.unwrap_or_default();
                let joins = !open.settles && !is_own_command(&text);
                Self {
                    asked: true,
                    open: Some(OpenTurn {
                        settles: open.settles || joins,
                        answered: open.answered && !joins,
                    }),
                    ..self
                }
            }
            SessionEvent::AssistantText {
                injected: false, ..
            }
            | SessionEvent::Thinking { .. }
            | SessionEvent::ToolUse { .. }
            | SessionEvent::PermissionAsk { .. }
            | SessionEvent::QuestionAsk { .. } => Self {
                open: self.open.map(|open| OpenTurn {
                    answered: true,
                    ..open
                }),
                ..self
            },
            SessionEvent::TurnDone { turn_status, .. } => {
                let settles = self.open.is_some_and(|open| open.settles);
                let owed = match turn_status.as_deref().map(TurnStatus::parse) {
                    Some(TurnStatus::Interrupted) => Debt::Stopped,
                    Some(TurnStatus::Completed) if settles => Debt::None,
                    _ => self.owed,
                };
                self.closed(owed)
            }
            SessionEvent::Exited {
                outcome: ExitOutcome::SpawnFailed | ExitOutcome::Detached,
                ..
            }
            | SessionEvent::Relaunched { .. } => self.cut_off(),
            SessionEvent::Exited { .. } => {
                let owed = self.open.map_or(self.owed, |_| Debt::Stopped);
                self.closed(owed)
            }
            SessionEvent::Rewound {} => self.closed(Debt::Stopped),
            SessionEvent::Init {
                provider_session_id,
                ..
            } => self.started(provider_session_id),
            _ => self,
        }
    }

    fn closed(self, owed: Debt) -> Self {
        Self {
            owed,
            open: None,
            ..self
        }
    }

    fn cut_off(self) -> Self {
        let owed = match self.open {
            None => self.owed,
            Some(open) if open.settles && open.answered => Debt::Cut,
            Some(_) => self.owed.max(Debt::Cut),
        };
        self.closed(owed)
    }

    fn started(self, conversation: String) -> Self {
        if self.conversation.as_ref() == Some(&conversation) {
            return self.cut_off();
        }
        // WHY: a first turn whose start failed is sent again after this without a second row.
        let resent = self.conversation.is_none() && self.asked;
        Self {
            conversation: Some(conversation),
            owed: Debt::None,
            open: resent.then_some(OpenTurn {
                settles: true,
                answered: false,
            }),
            ..self
        }
    }
}
