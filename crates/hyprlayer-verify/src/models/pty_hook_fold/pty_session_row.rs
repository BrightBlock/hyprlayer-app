use std::fmt;

use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const MAX_PTY_RESUMES: u8 = 3;
const MOST_HOOKS: usize = 2;
const MOST_WRITES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Claude,
    CodexOverServer,
    CodexEmbedded,
}

#[derive(Clone, Copy, Debug)]
pub struct Consts {
    engine: Engine,
    hooks_in_any_order: bool,
    may_crash: bool,
    crash_safe_writes: bool,
    max_turns: u8,
    max_restarts: u8,
    max_reports: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Session {
    #[default]
    First,
    Second,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    SessionStart,
    UserPromptSubmit,
    PostToolUse,
    Stop,
    SessionEnd,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Hook {
    event: Event,
    session: Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Report {
    TranscriptRead,
    RolloutRead,
    StatusLine,
    TokenUsage,
    ThreadStarted,
    ThreadLoaded,
    ComposerShown,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Reports(Set);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Status {
    Starting,
    Idle,
    Working,
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Turn {
    Idle,
    Running,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Data {
    session: Option<Session>,
    reply: Option<Session>,
    tasks: Option<Session>,
    context: Option<Session>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Record {
    working: bool,
    data: Data,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Sync {
    record: Record,
    turn_done: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Stored {
    record: Record,
    resumes: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AfterRestart {
    NoneYet,
    Resumed,
    Reopened,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PtySessionRow {
    alive: bool,
    session: Session,
    began: bool,
    turn: Turn,
    owes_session_start: bool,
    up: bool,
    live: bool,
    status: Status,
    data: Data,
    nudge_owed: bool,
    saved: Record,
    pipe: Seq<Hook, MOST_HOOKS>,
    reports: Reports,
    queue: Seq<Sync, MOST_WRITES>,
    row: Stored,
    cut_session: Option<Session>,
    begun: Option<Session>,
    last_session: Option<Session>,
    resumed_session: Option<Session>,
    after_restart: AfterRestart,
    turns: u8,
    restarts: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Deliver { place: usize },
    Land(Report, Session),
    Write,
    Boot,
    Prompt,
    ListTool,
    TurnEnds,
    NewSession,
    StatusLine,
    Usage,
    Stop,
    Crash,
    Up,
    Rest,
}

fn when(guard: bool) -> Option<()> {
    guard.then_some(())
}

impl Session {
    const ALL: [Self; 2] = [Self::First, Self::Second];

    fn next(self) -> Option<Self> {
        match self {
            Self::First => Some(Self::Second),
            Self::Second => None,
        }
    }
}

impl Report {
    const ALL: [Self; 7] = [
        Self::TranscriptRead,
        Self::RolloutRead,
        Self::StatusLine,
        Self::TokenUsage,
        Self::ThreadStarted,
        Self::ThreadLoaded,
        Self::ComposerShown,
    ];

    fn place(self, session: Session) -> u8 {
        self as u8 * 2 + session as u8
    }
}

impl Reports {
    fn with(self, report: Report, session: Session) -> Self {
        Self(self.0.with(report.place(session)))
    }

    fn without(self, report: Report, session: Session) -> Self {
        Self(self.0.without(report.place(session)))
    }

    fn len(self) -> usize {
        self.0.len()
    }

    fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    fn iter(self) -> impl Iterator<Item = (Report, Session)> {
        Report::ALL
            .into_iter()
            .flat_map(|report| Session::ALL.map(|session| (report, session)))
            .filter(move |(report, session)| self.0.has(report.place(*session)))
    }
}

impl fmt::Debug for Reports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Status {
    fn started(self) -> Self {
        match self {
            Self::Starting | Self::Exited => Self::Idle,
            Self::Idle | Self::Working => self,
        }
    }
}

impl Data {
    fn of_new_session(session: Session) -> Self {
        Self {
            session: Some(session),
            ..Self::default()
        }
    }

    fn is_all_from(&self, session: Session) -> bool {
        self.session == Some(session)
            && [self.reply, self.tasks, self.context]
                .into_iter()
                .flatten()
                .all(|from| from == session)
    }
}

impl Stored {
    fn after(self, sync: Sync) -> Self {
        let mut record = sync.record;
        record.data.session = record.data.session.or(self.record.data.session);
        Self {
            record,
            resumes: if sync.turn_done { 0 } else { self.resumes },
        }
    }
}

impl PtySessionRow {
    fn next_saved(&self, status: Status, nudge_owed: bool, data: Data) -> Record {
        let working = match status {
            Status::Starting | Status::Exited => self.saved.working,
            Status::Idle => nudge_owed && self.saved.working,
            Status::Working => true,
        };
        Record {
            working,
            data: Data {
                session: data.session.or(self.saved.data.session),
                ..data
            },
        }
    }

    fn save(&mut self, status: Status, data: Data) {
        let nudge_owed = self.nudge_owed && status != Status::Working;
        let record = self.next_saved(status, nudge_owed, data);
        self.status = status;
        self.data = data;
        self.nudge_owed = nudge_owed;
        if record != self.saved {
            self.queue.push(Sync {
                record,
                turn_done: self.saved.working && !record.working,
            });
            self.saved = record;
        }
    }

    fn read_after(consts: &Consts, event: Event) -> Option<Report> {
        match consts.engine {
            Engine::Claude => matches!(
                event,
                Event::UserPromptSubmit | Event::PostToolUse | Event::Stop
            )
            .then_some(Report::TranscriptRead),
            Engine::CodexOverServer => None,
            Engine::CodexEmbedded => Some(Report::RolloutRead),
        }
    }

    fn fold(&self, consts: &Consts, hook: Hook) -> (Status, Data) {
        let from = Some(hook.session);
        let starts = hook.event == Event::SessionStart;
        let mut data = if starts && self.data.session.is_some_and(|held| Some(held) != from) {
            Data::of_new_session(hook.session)
        } else {
            self.data
        };
        if starts || data.session.is_none() {
            data.session = from;
        }
        let speaks_for = data.session == from;
        let status = match hook.event {
            Event::SessionStart => self.status.started(),
            Event::UserPromptSubmit => Status::Working,
            Event::PostToolUse => {
                if speaks_for && consts.engine != Engine::Claude {
                    data.tasks = from;
                }
                Status::Working
            }
            Event::Stop => {
                if speaks_for {
                    data.reply = from;
                }
                Status::Idle
            }
            Event::SessionEnd => Status::Exited,
        };
        (status, data)
    }

    fn deliver(&mut self, consts: &Consts, place: usize) -> Option<()> {
        when(self.up && self.live)?;
        let hook = *self.pipe.as_slice().get(place)?;
        self.pipe.remove(place);
        let (status, data) = self.fold(consts, hook);
        if data.session == Some(hook.session)
            && let Some(read) = Self::read_after(consts, hook.event)
        {
            self.reports = self.reports.with(read, hook.session);
        }
        when(self.reports.len() <= consts.max_reports)?;
        self.save(status, data);
        if hook.event == Event::SessionStart {
            self.begun = Some(hook.session);
        }
        Some(())
    }

    fn land(&mut self, report: Report, session: Session) {
        self.reports = self.reports.without(report, session);
        let (status, data, from) = (self.status, self.data, Some(session));
        let in_session = data.session == from;
        match report {
            Report::TranscriptRead if in_session => self.save(
                status,
                Data {
                    tasks: from,
                    ..data
                },
            ),
            Report::RolloutRead | Report::TokenUsage if in_session => self.save(
                status,
                Data {
                    context: from,
                    ..data
                },
            ),
            Report::StatusLine if in_session || data.session.is_none() => {
                self.save(
                    status,
                    Data {
                        session: from,
                        context: from,
                        ..data
                    },
                );
                if data.session.is_none() {
                    self.begun = from;
                }
            }
            Report::ThreadStarted if !in_session => {
                let data = match data.session {
                    Some(_) => Data::of_new_session(session),
                    None => Data {
                        session: from,
                        ..data
                    },
                };
                self.save(status.started(), data);
                self.begun = from;
            }
            Report::ThreadLoaded if in_session => {
                self.save(status.started(), data);
                self.begun = from;
            }
            Report::ComposerShown => {
                let shown = if status == Status::Starting {
                    Status::Idle
                } else {
                    status
                };
                self.save(shown, data);
            }
            _ => {}
        }
    }

    fn emit(&mut self, events: &[Event], session: Session) -> Option<()> {
        when(self.pipe.len() + events.len() <= MOST_HOOKS)?;
        let hook = |event: &Event| Hook {
            event: *event,
            session,
        };
        self.pipe.extend(events.iter().map(hook));
        Some(())
    }

    fn report(&mut self, consts: &Consts, report: Report, session: Session) -> Option<()> {
        when(self.reports.len() < consts.max_reports)?;
        self.reports = self.reports.with(report, session);
        Some(())
    }

    fn prompt(&mut self, consts: &Consts) -> Option<()> {
        let codex = consts.engine != Engine::Claude;
        when(self.alive && (self.began || codex) && self.turn == Turn::Idle)?;
        when(self.turns < consts.max_turns)?;
        when(
            !self.nudge_owed
                || self.status == Status::Idle
                || (codex && self.status == Status::Starting),
        )?;
        if codex && (!self.began || self.owes_session_start) {
            self.emit(
                &[Event::SessionStart, Event::UserPromptSubmit],
                self.session,
            )?;
        } else {
            self.emit(&[Event::UserPromptSubmit], self.session)?;
        }
        self.turn = Turn::Running;
        self.turns += 1;
        self.began = true;
        self.owes_session_start = false;
        Some(())
    }

    fn new_session(&mut self, consts: &Consts) -> Option<()> {
        when(self.alive && self.began && self.turn == Turn::Idle)?;
        let next = self.session.next()?;
        match consts.engine {
            Engine::Claude => {
                self.emit(&[Event::SessionEnd], self.session)?;
                self.emit(&[Event::SessionStart], next)?;
            }
            Engine::CodexOverServer => {
                self.report(consts, Report::ThreadStarted, next)?;
                self.owes_session_start = true;
            }
            Engine::CodexEmbedded => self.owes_session_start = true,
        }
        self.session = next;
        Some(())
    }

    fn down(&mut self, consts: &Consts, writes_land: bool) -> Option<()> {
        when(self.up && self.restarts < consts.max_restarts)?;
        if writes_land {
            self.row = self
                .queue
                .iter()
                .fold(self.row, |row, sync| row.after(*sync));
        }
        self.queue.clear();
        let mid_turn = self.status == Status::Working || (self.nudge_owed && self.saved.working);
        self.cut_session = (self.live && mid_turn).then_some(self.session);
        self.last_session = self.begun;
        self.up = false;
        self.live = false;
        self.alive = false;
        self.pipe.clear();
        self.reports = Reports::default();
        self.restarts += 1;
        self.after_restart = AfterRestart::NoneYet;
        Some(())
    }

    fn launched(consts: &Consts, session: Session, resumed: Option<Session>) -> Reports {
        match (consts.engine, resumed) {
            (Engine::Claude, _) => Reports::default(),
            (Engine::CodexOverServer, Some(resumed)) => {
                Reports::default().with(Report::ThreadLoaded, resumed)
            }
            (Engine::CodexEmbedded, Some(resumed)) => {
                Reports::default().with(Report::ComposerShown, resumed)
            }
            (_, None) => Reports::default().with(Report::ComposerShown, session),
        }
    }

    fn relaunch(&mut self, consts: &Consts) {
        let Record { data, .. } = self.row.record;
        self.live = true;
        self.alive = true;
        self.session = data.session.unwrap_or(self.session);
        self.began = false;
        self.owes_session_start = false;
        self.turn = Turn::Idle;
        self.status = Status::Starting;
        self.data = data;
        self.saved = self.row.record;
        self.resumed_session = data.session;
        self.begun = None;
        self.reports = Self::launched(consts, self.session, data.session);
    }

    fn come_up(&mut self, consts: &Consts) -> Option<()> {
        when(!self.up)?;
        self.up = true;
        let Record { working, data } = self.row.record;
        let resumable = data.session.is_some() && self.row.resumes < MAX_PTY_RESUMES;
        self.after_restart = match (working, resumable) {
            (true, true) => {
                self.relaunch(consts);
                self.nudge_owed = true;
                self.row.resumes += 1;
                AfterRestart::Resumed
            }
            (true, false) => AfterRestart::Skipped,
            (false, _) => {
                self.relaunch(consts);
                self.nudge_owed = false;
                AfterRestart::Reopened
            }
        };
        Some(())
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Deliver { place } => self.deliver(consts, place)?,
            Action::Land(report, session) => {
                when(self.up && self.live)?;
                self.land(report, session);
            }
            Action::Write => {
                let sync = self.queue.pop()?;
                self.row = self.row.after(sync);
            }
            Action::Boot => {
                when(consts.engine == Engine::Claude && self.alive && !self.began)?;
                self.emit(&[Event::SessionStart], self.session)?;
                self.began = true;
            }
            Action::Prompt => self.prompt(consts)?,
            Action::ListTool => {
                when(self.alive && self.turn == Turn::Running)?;
                self.emit(&[Event::PostToolUse], self.session)?;
            }
            Action::TurnEnds => {
                when(self.alive && self.turn == Turn::Running)?;
                self.emit(&[Event::Stop], self.session)?;
                self.turn = Turn::Idle;
            }
            Action::NewSession => self.new_session(consts)?,
            Action::StatusLine => {
                when(consts.engine == Engine::Claude && self.alive && self.began && self.up)?;
                self.report(consts, Report::StatusLine, self.session)?;
            }
            Action::Usage => {
                when(consts.engine == Engine::CodexOverServer && self.alive && self.up)?;
                when(self.turn == Turn::Running)?;
                self.report(consts, Report::TokenUsage, self.session)?;
            }
            Action::Stop => self.down(consts, true)?,
            Action::Crash => {
                when(consts.may_crash)?;
                self.down(consts, consts.crash_safe_writes)?;
            }
            Action::Up => self.come_up(consts)?,
            Action::Rest => {
                when(self.is_quiescent() && self.queue.is_empty() && self.turn == Turn::Idle)?;
            }
        }
        Some(())
    }

    fn is_quiescent(&self) -> bool {
        self.up && self.pipe.is_empty() && self.reports.is_empty()
    }

    fn is_back(&self) -> bool {
        matches!(
            self.after_restart,
            AfterRestart::Resumed | AfterRestart::Reopened
        )
    }

    fn sits_at_starting(&self, consts: &Consts) -> bool {
        self.is_quiescent()
            && self.live
            && self.turn == Turn::Idle
            && (consts.engine != Engine::Claude || self.began)
            && self.status == Status::Starting
    }
}

impl Model for PtySessionRow {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.turns <= c.max_turns
                    && s.restarts <= c.max_restarts
                    && s.row.resumes <= MAX_PTY_RESUMES
                    && s.reports.len() <= c.max_reports
            },
        },
        Rule {
            name: "SessionDataFresh",
            means: "Once everything in flight has landed, the agent's session id, last reply, task list and context all come from the session it is in.",
            holds: |s, _| !(s.is_quiescent() && s.live && s.began) || s.data.is_all_from(s.session),
        },
        Rule {
            name: "RowMatchesLive",
            means: "Once the writer is idle too, the stored row says what the live agent shows.",
            holds: |s, _| {
                let written = s.is_quiescent() && s.live && s.began && s.queue.is_empty();
                let turn_tells =
                    !s.nudge_owed && matches!(s.status, Status::Idle | Status::Working);
                let row = s.row.record;
                !written
                    || (row.data == s.data
                        && (!turn_tells || row.working == (s.status == Status::Working)))
            },
        },
        Rule {
            name: "ResumeMatchesCut",
            means: "A restart resumes the agent exactly when the stop or crash cut a turn the server knew was running.",
            holds: |s, _| {
                s.after_restart == AfterRestart::NoneYet
                    || (s.after_restart == AfterRestart::Resumed) == s.cut_session.is_some()
            },
        },
        Rule {
            name: "ResumesItsConversation",
            means: "A restart resumes the conversation the agent was last in.",
            holds: |s, _| !s.is_back() || s.resumed_session == s.last_session,
        },
        Rule {
            name: "ResumeSettles",
            means: "A resumed agent at rest, its TUI up, doesn't read Starting, so its tab and its spawner's waits see it ready.",
            holds: |s, c| !(s.is_back() && s.resumed_session.is_some() && s.sits_at_starting(c)),
        },
        Rule {
            name: "LaunchSettles",
            means: "Any launch at rest, its TUI up, doesn't read Starting: codex fires no hook until its first prompt.",
            holds: |s, c| !s.sits_at_starting(c),
        },
        Rule {
            name: "NeverResumed",
            means: "Not a rule: it must fail, which shows a restart resume is reachable, so the resume rules do not pass for want of one.",
            holds: |s, _| s.after_restart != AfterRestart::Resumed,
        },
        Rule {
            name: "NeverReopened",
            means: "Not a rule: it must fail, which shows an idle agent comes back after a restart.",
            holds: |s, _| s.after_restart != AfterRestart::Reopened,
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        vec![Self {
            alive: true,
            session: Session::First,
            began: false,
            turn: Turn::Idle,
            owes_session_start: false,
            up: true,
            live: true,
            status: Status::Starting,
            data: Data::default(),
            nudge_owed: false,
            saved: Record::default(),
            pipe: Seq::default(),
            reports: Self::launched(consts, Session::First, None),
            queue: Seq::default(),
            row: Stored {
                record: Record::default(),
                resumes: 0,
            },
            cut_session: None,
            begun: None,
            last_session: None,
            resumed_session: None,
            after_restart: AfterRestart::NoneYet,
            turns: 0,
            restarts: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let deliverable = if consts.hooks_in_any_order {
            self.pipe.len()
        } else {
            self.pipe.len().min(1)
        };
        out.extend((0..deliverable).map(|place| Action::Deliver { place }));
        out.extend(
            self.reports
                .iter()
                .map(|(report, session)| Action::Land(report, session)),
        );
        let agent_is_free = consts.hooks_in_any_order || self.pipe.is_empty();
        if agent_is_free {
            out.extend([
                Action::Boot,
                Action::Prompt,
                Action::ListTool,
                Action::TurnEnds,
                Action::NewSession,
            ]);
        }
        out.extend([
            Action::Write,
            Action::StatusLine,
            Action::Usage,
            Action::Stop,
            Action::Crash,
            Action::Up,
            Action::Rest,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Deliver { place: 0 } => "the server folds the oldest hook",
            Action::Deliver { .. } => "the server folds a hook ahead of an older one",
            Action::Land(report, _) => match report {
                Report::TranscriptRead => "the read of claude's transcript finishes",
                Report::RolloutRead => "the read of codex's rollout file finishes",
                Report::StatusLine => "claude's statusLine report arrives",
                Report::TokenUsage => "codex's app-server reports the context used",
                Report::ThreadStarted => "codex's app-server says a new thread started",
                Report::ThreadLoaded => "codex's app-server says the resumed thread is loaded",
                Report::ComposerShown => "the server sees codex's composer on screen",
            },
            Action::Write => "the writer stores the oldest queued change",
            Action::Boot => "claude starts its session",
            Action::Prompt => "a prompt is sent, yours or the restart's nudge",
            Action::ListTool => "the agent updates its task list",
            Action::TurnEnds => "the agent's turn ends",
            Action::NewSession => "you type /clear or /new",
            Action::StatusLine => "claude runs its statusLine",
            Action::Usage => "codex's app-server counts the turn's tokens",
            Action::Stop => "the server stops",
            Action::Crash => "the server crashes",
            Action::Up => "the server starts and brings the stored agent back",
            Action::Rest => "nothing more happens",
        }
        .into()
    }

    fn scene(&self) -> String {
        let server = match (self.up, self.live) {
            (false, _) => "the server is down",
            (true, false) => "the server runs and left the agent down",
            (true, true) => "the server runs",
        };
        let which = |session: Option<Session>| match session {
            None => "no session",
            Some(Session::First) => "the first session",
            Some(Session::Second) => "the second session",
        };
        format!(
            "{server}, the agent is in {} and the tab shows {:?} in {}, the row holds {}",
            which(Some(self.session)),
            self.status,
            which(self.data.session),
            which(self.row.record.data.session)
        )
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "SessionDataFresh",
    "RowMatchesLive",
    "ResumeMatchesCut",
    "ResumesItsConversation",
    "ResumeSettles",
    "LaunchSettles",
    "NeverResumed",
    "NeverReopened",
];

fn in_order(engine: Engine) -> Consts {
    Consts {
        engine,
        hooks_in_any_order: false,
        may_crash: false,
        crash_safe_writes: false,
        max_turns: 2,
        max_restarts: 1,
        max_reports: 2,
    }
}

fn with_crashes(engine: Engine) -> Consts {
    Consts {
        may_crash: true,
        ..in_order(engine)
    }
}

fn any_order(engine: Engine) -> Consts {
    Consts {
        hooks_in_any_order: true,
        ..with_crashes(engine)
    }
}

fn check(name: &'static str, consts: Consts) -> Box<dyn Check> {
    Box::new(Config::<PtySessionRow> {
        name,
        consts,
        rules: RULES,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        check("PtySessionRow-claude", in_order(Engine::Claude)),
        check("PtySessionRow-claude-crash", with_crashes(Engine::Claude)),
        check(
            "PtySessionRow-claude-fixed",
            Consts {
                crash_safe_writes: true,
                ..with_crashes(Engine::Claude)
            },
        ),
        check("PtySessionRow-claude-async", any_order(Engine::Claude)),
        check("PtySessionRow-codex", in_order(Engine::CodexOverServer)),
        check(
            "PtySessionRow-codex-embedded",
            in_order(Engine::CodexEmbedded),
        ),
        check(
            "PtySessionRow-codex-async",
            any_order(Engine::CodexOverServer),
        ),
    ]
}
