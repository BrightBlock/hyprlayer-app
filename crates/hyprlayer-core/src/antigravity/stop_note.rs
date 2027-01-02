use std::collections::HashSet;

use hyprlayer_models::Harness;
use hyprlayer_models::session::{ExitOutcome, SessionEvent, SessionLogEntry, TurnStatus};

use crate::contract::turns::SessionStop;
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

// WHY: agy runs these itself, only as a prompt's sole block on one line; `/usage` with arguments goes
// to the model.
pub fn is_own_command(text: &str) -> bool {
    text.starts_with('/')
        && !text.contains(['\n', '\r'])
        && slash::invocation(text).is_some_and(|(name, args)| {
            slash::find(Harness::Antigravity, name)
                .is_some_and(|builtin| builtin.action == slash::Action::Passthrough)
                && (args.is_empty() || name == "compact")
        })
}

pub fn debt_after(log: Vec<SessionLogEntry>, stops: Vec<SessionStop>) -> Debt {
    Ledger::read(log, stops).cut_off().owed
}

pub fn stop_unanswered(log: Vec<SessionLogEntry>, stops: Vec<SessionStop>) -> bool {
    Ledger::read(log, stops).stopped()
}

#[derive(Default)]
struct Ledger {
    conversation: Option<String>,
    asked: bool,
    owed: Debt,
    open: Option<OpenTurn>,
    sent: HashSet<String>,
    // WHY: a Stop is stored ahead of events still on their way to the log, so its prompts can follow it.
    stopped_unlogged: HashSet<Option<String>>,
}

#[derive(Clone, Copy, Default)]
struct OpenTurn {
    settles: bool,
    answered: bool,
    stopped: bool,
}

impl Ledger {
    fn read(log: Vec<SessionLogEntry>, stops: Vec<SessionStop>) -> Self {
        let mut stops = stops.into_iter().peekable();
        let ledger = log.into_iter().fold(Self::default(), |ledger, row| {
            std::iter::from_fn(|| stops.next_if(|stop| stop.seq <= row.seq))
                .fold(ledger, Self::stop)
                .after(row.event)
        });
        stops.fold(ledger, Self::stop)
    }

    fn stop(self, stop: SessionStop) -> Self {
        let logged = self.open.is_some()
            && (stop.client_message_id.as_ref()).is_none_or(|id| self.sent.contains(id));
        let mut stopped_unlogged = self.stopped_unlogged;
        stopped_unlogged.extend((!logged).then_some(stop.client_message_id));
        Self {
            open: self.open.map(|open| OpenTurn {
                stopped: open.stopped || logged,
                ..open
            }),
            stopped_unlogged,
            ..self
        }
    }

    fn stopped(&self) -> bool {
        !self.stopped_unlogged.is_empty() || self.open.is_some_and(|open| open.stopped)
    }

    fn after(self, event: SessionEvent) -> Self {
        match event {
            SessionEvent::UserMessage {
                text,
                client_message_id,
                ..
            } => {
                let open = self.open.unwrap_or_default();
                let joins = !open.settles && !is_own_command(&text);
                let mut stopped_unlogged = self.stopped_unlogged;
                let stopped =
                    stopped_unlogged.remove(&client_message_id) || stopped_unlogged.remove(&None);
                let mut sent = self.sent;
                sent.extend(client_message_id);
                Self {
                    asked: true,
                    open: Some(OpenTurn {
                        settles: open.settles || joins,
                        answered: open.answered && !joins,
                        stopped,
                    }),
                    stopped_unlogged,
                    sent,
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
                match turn_status.as_deref().map(TurnStatus::parse) {
                    Some(TurnStatus::Interrupted) => self.closed(Debt::Stopped),
                    Some(TurnStatus::Completed) if settles => self.closed(Debt::None),
                    _ => {
                        let owed = self.owed;
                        self.closed(owed)
                    }
                }
            }
            SessionEvent::Exited {
                outcome: ExitOutcome::SpawnFailed | ExitOutcome::Detached,
                ..
            }
            | SessionEvent::Relaunched { .. } => self.cut_off().all_logged(),
            SessionEvent::Exited { .. } => {
                let owed = if self.open.is_some() || self.stopped() {
                    Debt::Stopped
                } else {
                    self.owed
                };
                self.closed(owed).all_logged()
            }
            SessionEvent::Rewound { .. } => self.closed(Debt::Stopped).all_logged(),
            SessionEvent::CommandLifecycle {
                command_uuid,
                state,
                ..
            } if state == "cancelled" => self.declined(command_uuid),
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

    fn declined(mut self, id: String) -> Self {
        let owed = if self.stopped_unlogged.remove(&Some(id)) {
            Debt::Stopped
        } else {
            self.owed
        };
        Self { owed, ..self }
    }

    fn all_logged(self) -> Self {
        Self {
            stopped_unlogged: HashSet::new(),
            ..self
        }
    }

    fn cut_off(self) -> Self {
        let owed = match self.open {
            _ if self.stopped() => Debt::Stopped,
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
                stopped: self.stopped(),
            }),
            stopped_unlogged: if resent {
                HashSet::new()
            } else {
                self.stopped_unlogged
            },
            ..self
        }
    }
}
