use crate::check::{Check, Config, Model, Rule};

const TERMS: usize = 2;
const CONVERSATIONS: usize = 2;

#[derive(Clone, Copy, Debug)]
pub struct Consts {
    resume_lock: bool,
    tab_follows_session: bool,
    restart_hands_over: bool,
    idle_agents_stay_down: bool,
    tab_keeps_session: bool,
    conversations_unseen_on_disk: bool,
    row_names_resume: bool,
    launch_reads_transcript: bool,
    adopted_tab: bool,
    exit_keeps_row: bool,
    restart_skips_exited: bool,
    restart_reaches_unlisted: bool,
    max_restarts: u8,
    max_clicks: u8,
    max_desktop_restarts: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Term {
    Launched,
    Restarted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Conversation {
    Original,
    AfterClear,
    StartedByServer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Row {
    conversation: Option<Conversation>,
    reply: Option<Conversation>,
    exited: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Lock {
    Free,
    ServerResume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Tab {
    term: Option<Term>,
    session: Option<Conversation>,
    launch_session: Option<Conversation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Desk {
    Idle,
    Launching(Option<Conversation>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PtyReopen {
    up: bool,
    running: [bool; TERMS],
    rows: [Option<Row>; TERMS],
    locks: [Lock; TERMS],
    held: [Option<Row>; TERMS],
    pending: [bool; TERMS],
    current: Conversation,
    replies: [Option<Conversation>; CONVERSATIONS],
    tab: Tab,
    desk: Desk,
    exited: bool,
    silent: bool,
    refused: bool,
    closed: bool,
    restarts: u8,
    clicks: u8,
    desktop_restarts: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Turn(Term),
    Clear,
    CloseTab,
    Exit,
    DesktopRestart,
    Down,
    Up,
    ServerReads(Term),
    ServerLaunches(Term),
    Click,
    ClickInPlace,
    DeskLaunches { replaces: Option<Term> },
    Rest,
}

fn when(guard: bool) -> Option<()> {
    guard.then_some(())
}

impl Term {
    const ALL: [Self; TERMS] = [Self::Launched, Self::Restarted];

    fn at(self) -> usize {
        self as usize
    }
}

impl Row {
    fn new(conversation: Option<Conversation>, reply: Option<Conversation>) -> Self {
        Self {
            conversation,
            reply,
            exited: false,
        }
    }
}

impl PtyReopen {
    fn reply_of(&self, conversation: Option<Conversation>) -> Option<Conversation> {
        match conversation? {
            Conversation::StartedByServer => None,
            named => self.replies[named as usize],
        }
    }

    fn is_free(&self, consts: &Consts, term: Term) -> bool {
        !consts.resume_lock || self.locks[term.at()] == Lock::Free
    }

    fn tab_is_open_at_rest(&self) -> bool {
        !self.closed && self.desk == Desk::Idle
    }

    fn end(&mut self, term: Term) {
        self.running[term.at()] = false;
        self.rows[term.at()] = None;
    }

    fn turn(&mut self, term: Term) -> Option<()> {
        when(self.up && self.running[term.at()])?;
        let row = self.rows[term.at()].as_mut()?;
        let conversation = row
            .conversation
            .filter(|named| *named != Conversation::StartedByServer)?;
        let said = Some(conversation);
        when(row.reply != said || self.replies[conversation as usize] != said)?;
        row.reply = said;
        self.replies[conversation as usize] = said;
        Some(())
    }

    fn clear(&mut self) -> Option<()> {
        when(self.up && self.tab_is_open_at_rest() && self.current == Conversation::Original)?;
        let term = self.tab.term?.at();
        let in_original =
            self.rows[term].is_some_and(|row| row.conversation == Some(Conversation::Original));
        when(self.running[term] && in_original)?;
        self.rows[term] = Some(Row::new(Some(Conversation::AfterClear), None));
        self.tab.session = Some(Conversation::AfterClear);
        self.current = Conversation::AfterClear;
        Some(())
    }

    fn close_tab(&mut self, consts: &Consts) -> Option<()> {
        when(self.up && self.tab_is_open_at_rest())?;
        let term = self.tab.term?;
        when(self.is_free(consts, term))?;
        self.end(term);
        self.closed = true;
        self.tab.term = None;
        Some(())
    }

    fn exit(&mut self, consts: &Consts) -> Option<()> {
        when(self.up && self.tab_is_open_at_rest())?;
        let term = self.tab.term?;
        when(self.running[term.at()] && self.is_free(consts, term))?;
        let kept = self.rows[term.at()].filter(|_| consts.exit_keeps_row);
        self.end(term);
        self.rows[term.at()] = kept.map(|row| Row {
            exited: true,
            ..row
        });
        self.exited = true;
        Some(())
    }

    fn desktop_restart(&mut self, consts: &Consts) -> Option<()> {
        when(self.tab_is_open_at_rest() && self.desktop_restarts < consts.max_desktop_restarts)?;
        let running = self
            .tab
            .term
            .filter(|term| self.up && self.running[term.at()]);
        let session = match running {
            Some(term) => self.rows[term.at()].and_then(|row| row.conversation),
            None => self.tab.session.filter(|_| consts.tab_keeps_session),
        };
        self.tab.session = session;
        self.tab.launch_session = session;
        self.desktop_restarts += 1;
        Some(())
    }

    fn down(&mut self, consts: &Consts) -> Option<()> {
        when(self.up && self.restarts < consts.max_restarts)?;
        self.up = false;
        self.running = [false; TERMS];
        self.locks = [Lock::Free; TERMS];
        self.held = [None; TERMS];
        self.pending = [false; TERMS];
        self.desk = Desk::Idle;
        self.restarts += 1;
        Some(())
    }

    fn comes_back(consts: &Consts, row: Option<Row>) -> bool {
        row.is_some_and(|row| !(consts.restart_skips_exited && row.exited))
    }

    fn server_reads(&mut self, consts: &Consts, term: Term) -> Option<()> {
        when(self.up && self.pending[term.at()] && self.is_free(consts, term))?;
        self.pending[term.at()] = false;
        let row = self.rows[term.at()];
        if Self::comes_back(consts, row)
            && !self.running[term.at()]
            && !consts.idle_agents_stay_down
        {
            self.locks[term.at()] = Lock::ServerResume;
            self.held[term.at()] = row;
        }
        Some(())
    }

    fn server_launches(&mut self, consts: &Consts, term: Term) -> Option<()> {
        when(self.up && self.locks[term.at()] == Lock::ServerResume)?;
        let held = self.held[term.at()].take()?;
        let launched = if consts.conversations_unseen_on_disk && !consts.row_names_resume {
            Row::new(Some(Conversation::StartedByServer), None)
        } else {
            Row::new(held.conversation, held.reply)
        };
        self.rows[term.at()] = Some(launched);
        if self.tab.term == Some(term) {
            self.tab.session = launched.conversation;
        }
        self.running[term.at()] = true;
        self.locks[term.at()] = Lock::Free;
        Some(())
    }

    fn click(&mut self, consts: &Consts) -> Option<()> {
        when(self.up && self.tab_is_open_at_rest() && !consts.adopted_tab)?;
        when(self.clicks < consts.max_clicks)?;
        let term = self.tab.term?;
        let listed = self.running[term.at()];
        self.desk = Desk::Launching(if consts.tab_follows_session || listed {
            self.tab.session
        } else {
            self.tab.launch_session
        });
        if !consts.restart_hands_over {
            when(self.is_free(consts, term))?;
            self.end(term);
            self.tab.term = None;
        }
        self.clicks += 1;
        Some(())
    }

    fn click_in_place(&mut self, consts: &Consts) -> Option<()> {
        when(self.up && !self.closed && consts.adopted_tab)?;
        when(self.clicks < consts.max_clicks)?;
        let term = self.tab.term?;
        when(self.is_free(consts, term))?;
        self.clicks += 1;
        if self.running[term.at()] {
            return Some(());
        }
        match &mut self.rows[term.at()] {
            _ if !consts.restart_reaches_unlisted => self.silent = true,
            Some(row) => {
                row.exited = false;
                self.tab.session = row.conversation;
                self.running[term.at()] = true;
                self.exited = false;
            }
            None => self.refused = true,
        }
        Some(())
    }

    fn holders(&self, conversation: Option<Conversation>) -> impl Iterator<Item = Term> {
        Term::ALL.into_iter().filter(move |term| {
            conversation.is_some()
                && self.rows[term.at()].is_some_and(|row| row.conversation == conversation)
        })
    }

    fn desk_launches(&mut self, consts: &Consts, replaces: Option<Term>) -> Option<()> {
        let Desk::Launching(conversation) = self.desk else {
            return None;
        };
        when(self.up && replaces.is_none_or(|term| self.is_free(consts, term)))?;
        let reply = match replaces {
            Some(term) => self.rows[term.at()].and_then(|row| row.reply),
            None if consts.launch_reads_transcript => self.reply_of(conversation),
            None => None,
        };
        if let Some(term) = replaces {
            self.end(term);
        }
        self.running[Term::Restarted.at()] = true;
        self.rows[Term::Restarted.at()] = Some(Row::new(conversation, reply));
        self.tab = Tab {
            term: Some(Term::Restarted),
            session: conversation,
            launch_session: conversation,
        };
        self.desk = Desk::Idle;
        self.exited = false;
        Some(())
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Turn(term) => self.turn(term),
            Action::Clear => self.clear(),
            Action::CloseTab => self.close_tab(consts),
            Action::Exit => self.exit(consts),
            Action::DesktopRestart => self.desktop_restart(consts),
            Action::Down => self.down(consts),
            Action::Up => {
                when(!self.up)?;
                self.up = true;
                self.pending = self.rows.map(|row| Self::comes_back(consts, row));
                Some(())
            }
            Action::ServerReads(term) => self.server_reads(consts, term),
            Action::ServerLaunches(term) => self.server_launches(consts, term),
            Action::Click => self.click(consts),
            Action::ClickInPlace => self.click_in_place(consts),
            Action::DeskLaunches { replaces } => self.desk_launches(consts, replaces),
            Action::Rest => when(self.is_settled()),
        }
    }

    fn is_settled(&self) -> bool {
        self.up
            && self.pending == [false; TERMS]
            && self.locks == [Lock::Free; TERMS]
            && self.desk == Desk::Idle
    }

    fn is_down(&self) -> bool {
        self.running == [false; TERMS]
    }

    fn running_rows_all(&self, holds: impl Fn(Option<Row>) -> bool) -> bool {
        Term::ALL
            .into_iter()
            .filter(|term| self.running[term.at()])
            .all(|term| holds(self.rows[term.at()]))
    }
}

impl Model for PtyReopen {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.current != Conversation::StartedByServer
                    && s.rows
                        .iter()
                        .chain(&s.held)
                        .flatten()
                        .all(|row| row.reply != Some(Conversation::StartedByServer))
                    && s.restarts <= c.max_restarts
                    && s.clicks <= c.max_clicks
                    && s.desktop_restarts <= c.max_desktop_restarts
            },
        },
        Rule {
            name: "OneAgent",
            means: "One tab never has two agents running, whatever the server's resume and the tab's Restart do.",
            holds: |s, _| s.running != [true; TERMS],
        },
        Rule {
            name: "OpenTabsComeBack",
            means: "Once the server is back and nothing is in flight, an open tab runs its agent, unless the agent exited on its own.",
            holds: |s, _| {
                !s.is_settled()
                    || s.closed
                    || s.exited
                    || s.tab.term.is_some_and(|term| s.running[term.at()])
            },
        },
        Rule {
            name: "ClosedStaysDown",
            means: "A closed tab's agent never comes back.",
            holds: |s, _| !s.closed || s.is_down(),
        },
        Rule {
            name: "ResumesItsConversation",
            means: "Every agent that runs is in the conversation the person last had it in.",
            holds: |s, _| {
                s.running_rows_all(|row| row.is_some_and(|row| row.conversation == Some(s.current)))
            },
        },
        Rule {
            name: "KeepsItsReply",
            means: "Once settled, a running agent shows its conversation's last reply.",
            holds: |s, _| {
                !s.is_settled()
                    || s.running_rows_all(|row| {
                        row.is_some_and(|row| row.reply == s.reply_of(row.conversation))
                    })
            },
        },
        Rule {
            name: "ExitedStaysDown",
            means: "An agent that exited on its own stays down until a Restart brings it back: a server restart does not.",
            holds: |s, _| !s.exited || s.is_down(),
        },
        Rule {
            name: "RestartAnswers",
            means: "A Restart click always does something the person sees: the agent comes back, or the tab says why.",
            holds: |s, _| !s.silent,
        },
        Rule {
            name: "RestartResumes",
            means: "A Restart on an agent that exited on its own resumes it, rather than refusing.",
            holds: |s, _| !s.refused,
        },
        Rule {
            name: "NeverBack",
            means: "Not a rule: it must fail, which shows an agent runs again after a restart.",
            holds: |s, _| s.restarts == 0 || s.is_down(),
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let original = Some(Conversation::Original);
        vec![Self {
            up: true,
            running: [true, false],
            rows: [Some(Row::new(original, None)), None],
            locks: [Lock::Free; TERMS],
            held: [None; TERMS],
            pending: [false; TERMS],
            current: Conversation::Original,
            replies: [None; CONVERSATIONS],
            tab: Tab {
                term: Some(Term::Launched),
                session: original,
                launch_session: original,
            },
            desk: Desk::Idle,
            exited: false,
            silent: false,
            refused: false,
            closed: false,
            restarts: 0,
            clicks: 0,
            desktop_restarts: 0,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        for term in Term::ALL {
            out.extend([
                Action::Turn(term),
                Action::ServerReads(term),
                Action::ServerLaunches(term),
            ]);
        }
        out.extend([
            Action::Clear,
            Action::CloseTab,
            Action::Exit,
            Action::DesktopRestart,
            Action::Down,
            Action::Up,
            Action::Click,
            Action::ClickInPlace,
            Action::Rest,
        ]);
        if let Desk::Launching(conversation) = self.desk {
            let before = out.len();
            out.extend(self.holders(conversation).map(|term| Action::DeskLaunches {
                replaces: Some(term),
            }));
            if out.len() == before {
                out.push(Action::DeskLaunches { replaces: None });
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
            Action::Turn(_) => "the agent ends a turn with a reply",
            Action::Clear => "you type /clear",
            Action::CloseTab => "you close the tab",
            Action::Exit => "the agent exits on its own",
            Action::DesktopRestart => "you quit and reopen the desktop",
            Action::Down => "the server stops or crashes",
            Action::Up => "the server starts and reads the stored agents",
            Action::ServerReads(_) => "the server takes up a stored agent's row",
            Action::ServerLaunches(_) => "the server launches the stored agent again",
            Action::Click => "you press the tab's Restart",
            Action::ClickInPlace => "you press Restart in the adopted tab",
            Action::DeskLaunches { replaces: Some(_) } => {
                "the Restart launches in a new terminal and replaces the stored agent"
            }
            Action::DeskLaunches { replaces: None } => {
                "the Restart launches in a new terminal and finds no agent to replace"
            }
            Action::Rest => "nothing more happens",
        }
        .into()
    }

    fn scene(&self) -> String {
        let server = if self.up {
            "the server runs"
        } else {
            "the server is down"
        };
        let agents = match self.running.iter().filter(|running| **running).count() {
            0 => "no agent runs",
            1 => "one agent runs",
            _ => "two agents run",
        };
        let tab = match (self.closed, self.exited) {
            (true, _) => "the tab is closed",
            (false, true) => "the tab shows an agent that exited",
            (false, false) => "the tab is open",
        };
        format!("{server}, {agents}, {tab}")
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "OneAgent",
    "OpenTabsComeBack",
    "ClosedStaysDown",
    "ResumesItsConversation",
    "KeepsItsReply",
    "ExitedStaysDown",
    "RestartAnswers",
    "RestartResumes",
    "NeverBack",
];

const CODE: Consts = Consts {
    resume_lock: true,
    tab_follows_session: true,
    restart_hands_over: true,
    idle_agents_stay_down: false,
    tab_keeps_session: true,
    conversations_unseen_on_disk: false,
    row_names_resume: true,
    launch_reads_transcript: true,
    adopted_tab: false,
    exit_keeps_row: true,
    restart_skips_exited: true,
    restart_reaches_unlisted: true,
    max_restarts: 2,
    max_clicks: 1,
    max_desktop_restarts: 1,
};

const ADOPTED: Consts = Consts {
    adopted_tab: true,
    ..CODE
};

const MAIN_BEFORE_THE_FIXES: Consts = Consts {
    tab_follows_session: false,
    restart_hands_over: false,
    idle_agents_stay_down: true,
    tab_keeps_session: false,
    row_names_resume: false,
    launch_reads_transcript: false,
    exit_keeps_row: false,
    restart_reaches_unlisted: false,
    ..CODE
};

fn check(name: &'static str, consts: Consts) -> Box<dyn Check> {
    Box::new(Config::<PtyReopen> {
        name,
        consts,
        rules: RULES,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        check("PtyReopen", CODE),
        check("PtyReopen-main", MAIN_BEFORE_THE_FIXES),
        check(
            "PtyReopen-opencode",
            Consts {
                conversations_unseen_on_disk: true,
                ..CODE
            },
        ),
        check(
            "PtyReopen-unseen-fresh",
            Consts {
                conversations_unseen_on_disk: true,
                row_names_resume: false,
                ..CODE
            },
        ),
        check(
            "PtyReopen-tab-forgets",
            Consts {
                tab_keeps_session: false,
                ..CODE
            },
        ),
        check(
            "PtyReopen-no-transcript",
            Consts {
                launch_reads_transcript: false,
                exit_keeps_row: false,
                restart_reaches_unlisted: false,
                ..CODE
            },
        ),
        check(
            "PtyReopen-launch-session",
            Consts {
                tab_follows_session: false,
                ..CODE
            },
        ),
        check(
            "PtyReopen-close-first",
            Consts {
                restart_hands_over: false,
                ..CODE
            },
        ),
        check(
            "PtyReopen-idle-stays",
            Consts {
                idle_agents_stay_down: true,
                ..CODE
            },
        ),
        check(
            "PtyReopen-unlocked",
            Consts {
                resume_lock: false,
                ..CODE
            },
        ),
        check("PtyReopen-adopted", ADOPTED),
        check(
            "PtyReopen-adopted-drops",
            Consts {
                exit_keeps_row: false,
                ..ADOPTED
            },
        ),
        check(
            "PtyReopen-adopted-main",
            Consts {
                exit_keeps_row: false,
                restart_reaches_unlisted: false,
                ..ADOPTED
            },
        ),
        check(
            "PtyReopen-exit-reopens",
            Consts {
                restart_skips_exited: false,
                ..ADOPTED
            },
        ),
    ]
}
