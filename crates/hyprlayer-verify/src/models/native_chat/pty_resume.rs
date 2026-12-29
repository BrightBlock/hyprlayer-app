use crate::check::{Check, Config, Model, Rule};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    LaunchesOverAnEndedProcess,
    LocksInOneOrderAndReadsTheRowUnderBoth,
}

#[derive(Debug)]
pub struct Consts {
    max_resumes: u8,
    max_restarts: u8,
    max_acts: u8,
    archive_can_roll_back: bool,
    design: Design,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Row {
    Stored,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pass {
    Idle,
    Start,
    Due,
    Locked,
    Go,
    Launch,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Cause {
    Restart,
    Reopen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Message {
    Idle,
    Want,
    Locked,
    Go,
    Launch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Desk {
    Idle,
    Want,
    WantsTheTerminal,
    WantsTheWorkstream,
    Locked,
    Launch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SupersededNudge {
    None,
    MidTurn,
    ForItsTasks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum User {
    Idle,
    Want,
    Locked,
    End,
    Go,
    Launch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Archive {
    Idle,
    Holds,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Lock {
    Free,
    Pass,
    Message,
    Desk,
    User,
    Archive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PtyResume {
    restarts: u8,
    processes: u8,
    dying: bool,
    row: Row,
    exited: bool,
    working: bool,
    tasks: bool,
    resumes: u8,
    nudge_owed: bool,
    archived: bool,
    pass: Pass,
    pass_why: Cause,
    message: Message,
    desk: Desk,
    desk_takes: SupersededNudge,
    user: User,
    archive: Archive,
    lock: Lock,
    workstream: Lock,
    its_row_went: bool,
    acts: u8,
    received: u8,
    resumed_idle: bool,
    resumed_over_held: bool,
    resumed_exited: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    StartTurn,
    FinishTurn,
    TaskStart,
    TaskDone,
    ExitsOnItsOwn,
    Dies,
    Restart,
    PassCheck,
    PassLock,
    PassRecheck,
    PassHold,
    PassLaunch,
    MsgWant,
    MsgLock,
    MsgRecheck,
    MsgHold,
    MsgLaunch,
    DeskWant,
    DeskHold,
    DeskLock,
    DeskEnd,
    DeskLaunch,
    UserWant,
    UserLock,
    UserCheck,
    UserEnd,
    UserHold,
    UserLaunch,
    Close,
    ArchiveHold,
    ArchiveStops { drops_the_row: bool },
    ArchiveWrites,
    ArchiveGivesUp,
}

const FROM_OUTSIDE: [Action; 11] = [
    Action::StartTurn,
    Action::FinishTurn,
    Action::TaskStart,
    Action::TaskDone,
    Action::ExitsOnItsOwn,
    Action::Restart,
    Action::MsgWant,
    Action::DeskWant,
    Action::UserWant,
    Action::Close,
    Action::ArchiveHold,
];

const ONCE_BEGUN: [Action; 23] = [
    Action::Dies,
    Action::PassCheck,
    Action::PassLock,
    Action::PassRecheck,
    Action::PassHold,
    Action::PassLaunch,
    Action::MsgLock,
    Action::MsgRecheck,
    Action::MsgHold,
    Action::MsgLaunch,
    Action::DeskHold,
    Action::DeskLock,
    Action::DeskEnd,
    Action::DeskLaunch,
    Action::UserLock,
    Action::UserCheck,
    Action::UserEnd,
    Action::UserHold,
    Action::UserLaunch,
    Action::ArchiveStops {
        drops_the_row: true,
    },
    Action::ArchiveStops {
        drops_the_row: false,
    },
    Action::ArchiveWrites,
    Action::ArchiveGivesUp,
];

impl PtyResume {
    fn stored(&self) -> bool {
        self.row == Row::Stored
    }

    fn owed(&self) -> bool {
        self.working || self.tasks
    }

    fn restart_due(&self, consts: &Consts) -> bool {
        self.owed() && self.resumes < consts.max_resumes
    }

    fn let_go(&self, consts: &Consts) -> bool {
        !self.dying || consts.design == Design::LaunchesOverAnEndedProcess
    }

    fn can_run_a_turn(&self) -> bool {
        self.processes == 1 && !self.nudge_owed
    }

    fn at_rest(&self) -> bool {
        matches!(self.pass, Pass::Idle | Pass::Done)
            && self.message == Message::Idle
            && self.desk == Desk::Idle
            && self.user == User::Idle
            && self.archive == Archive::Idle
            && !self.dying
    }

    fn moves_by_itself(&self, consts: &Consts) -> bool {
        ONCE_BEGUN
            .iter()
            .any(|action| self.next(consts, action).is_some())
    }

    fn turn_done(&mut self) {
        self.resumes = 0;
        self.received = 0;
    }

    fn end_processes(&mut self) {
        self.dying |= self.processes > 0;
        self.processes = 0;
    }

    fn lock_is_held_by_a_resume(&self) -> bool {
        matches!(self.lock, Lock::Pass | Lock::Message | Lock::User)
    }

    fn release(&mut self) {
        self.exited |= self.processes > 0 && self.stored();
        self.end_processes();
    }

    fn forget(&mut self) {
        self.end_processes();
        self.its_row_went |= self.lock_is_held_by_a_resume();
        self.row = Row::Gone;
        self.exited = false;
    }

    fn launch(&mut self) {
        self.resumed_over_held |= self.dying;
        self.processes += 1;
        self.row = Row::Stored;
        self.exited = false;
    }

    fn launch_with_a_nudge(&mut self) {
        self.launch();
        self.resumes += 1;
        self.nudge_owed = true;
    }

    fn launch_afresh(&mut self, nudge: SupersededNudge) {
        self.launch();
        self.turn_done();
        self.working = nudge == SupersededNudge::MidTurn;
        self.tasks = nudge == SupersededNudge::ForItsTasks;
        self.nudge_owed = nudge != SupersededNudge::None;
    }

    fn act(&mut self, consts: &Consts) -> Option<()> {
        (self.acts < consts.max_acts).then(|| self.acts += 1)
    }

    fn take_lock(&mut self, who: Lock) -> Option<()> {
        (self.lock == Lock::Free).then(|| self.lock = who)
    }

    fn hold_workstream(&mut self, who: Lock) -> Option<()> {
        (self.workstream == Lock::Free).then(|| self.workstream = who)
    }

    fn hold_unarchived(&mut self, who: Lock) -> Option<bool> {
        self.hold_workstream(who)?;
        if self.archived {
            self.workstream = Lock::Free;
            if self.lock == who {
                self.let_go_of_the_terminal();
            }
        }
        Some(!self.archived)
    }

    fn hold_for_the_row(&mut self, consts: &Consts, who: Lock) -> Option<bool> {
        let unarchived = self.hold_unarchived(who)?;
        let refused =
            consts.design == Design::LocksInOneOrderAndReadsTheRowUnderBoth && self.its_row_went;
        if unarchived && refused {
            self.let_go_of_both();
        }
        Some(unarchived && !refused)
    }

    fn let_go_of_the_terminal(&mut self) {
        self.lock = Lock::Free;
        self.its_row_went = false;
    }

    fn let_go_of_both(&mut self) {
        self.let_go_of_the_terminal();
        self.workstream = Lock::Free;
    }

    fn pass_check(&mut self, consts: &Consts) {
        let bound_reached = self.resumes >= consts.max_resumes;
        self.pass = Pass::Done;
        match self.row {
            Row::Stored if self.exited => {}
            Row::Stored if !self.archived && !self.owed() => {
                self.pass = Pass::Due;
                self.pass_why = Cause::Reopen;
            }
            Row::Stored if !self.archived && !bound_reached => {
                self.pass = Pass::Due;
                self.pass_why = Cause::Restart;
            }
            Row::Stored | Row::Gone => {
                if self.archived {
                    self.row = Row::Gone;
                }
                if bound_reached {
                    self.working = false;
                    self.tasks = false;
                }
            }
        }
    }

    fn pass_recheck(&mut self, consts: &Consts) {
        let down = self.processes == 0 && self.stored();
        let due = self.pass_why == Cause::Reopen || self.restart_due(consts);
        if down && !self.archived && !self.exited && due {
            self.pass = Pass::Go;
        } else {
            self.pass = Pass::Done;
            self.let_go_of_the_terminal();
            if down && self.archived {
                self.row = Row::Gone;
            }
        }
    }

    fn pass_launch(&mut self) {
        self.pass = Pass::Done;
        self.let_go_of_both();
        let was_owed = self.owed();
        self.resumed_exited |= self.exited;
        match self.pass_why {
            Cause::Restart => {
                self.launch_with_a_nudge();
                self.received += 1;
            }
            Cause::Reopen => self.launch_afresh(SupersededNudge::None),
        }
        self.resumed_idle |= self.nudge_owed && !was_owed;
    }

    fn supersede(&mut self) {
        let owes_a_nudge =
            self.stored() && self.owed() && (self.processes == 0 || self.resumes > 0);
        self.desk_takes = match (owes_a_nudge, self.working) {
            (false, _) => SupersededNudge::None,
            (true, true) => SupersededNudge::MidTurn,
            (true, false) => SupersededNudge::ForItsTasks,
        };
        self.forget();
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let when = |guard: bool| guard.then_some(());
        match action {
            Action::StartTurn => {
                when(self.processes == 1 && (!self.working || self.nudge_owed))?;
                self.working = true;
                self.tasks &= !self.nudge_owed;
                self.nudge_owed = false;
            }
            Action::FinishTurn => {
                when(self.can_run_a_turn() && self.working)?;
                self.working = false;
                if !self.tasks {
                    self.turn_done();
                }
            }
            Action::TaskStart => {
                when(self.can_run_a_turn() && self.working && !self.tasks)?;
                self.tasks = true;
            }
            Action::TaskDone => {
                when(self.can_run_a_turn() && self.tasks)?;
                self.tasks = false;
                if !self.working {
                    self.turn_done();
                }
            }
            Action::ExitsOnItsOwn => {
                when(self.processes == 1)?;
                self.exited = self.stored();
                self.end_processes();
            }
            Action::Dies => {
                when(self.dying)?;
                self.dying = false;
            }
            Action::Restart => {
                when(self.restarts < consts.max_restarts)?;
                self.restarts += 1;
                self.end_processes();
                self.dying &= consts.design == Design::LaunchesOverAnEndedProcess;
                self.pass = Pass::Start;
                self.message = Message::Idle;
                self.desk = Desk::Idle;
                self.user = User::Idle;
                self.archive = Archive::Idle;
                self.let_go_of_both();
            }
            Action::PassCheck => {
                when(self.pass == Pass::Start)?;
                self.pass_check(consts);
            }
            Action::PassLock => {
                when(self.pass == Pass::Due)?;
                self.take_lock(Lock::Pass)?;
                self.pass = Pass::Locked;
            }
            Action::PassRecheck => {
                when(self.pass == Pass::Locked)?;
                self.pass_recheck(consts);
            }
            Action::PassHold => {
                when(self.pass == Pass::Go)?;
                self.pass = match self.hold_for_the_row(consts, Lock::Pass)? {
                    true => Pass::Launch,
                    false => Pass::Done,
                };
            }
            Action::PassLaunch => {
                when(self.pass == Pass::Launch && self.let_go(consts))?;
                self.pass_launch();
            }
            Action::MsgWant => {
                when(self.message == Message::Idle && self.stored() && self.processes == 0)?;
                self.act(consts)?;
                self.message = Message::Want;
            }
            Action::MsgLock => {
                when(self.message == Message::Want)?;
                self.take_lock(Lock::Message)?;
                self.message = Message::Locked;
            }
            Action::MsgRecheck => {
                when(self.message == Message::Locked)?;
                if self.processes == 0 && self.stored() && !self.archived {
                    self.message = Message::Go;
                } else {
                    self.message = Message::Idle;
                    self.let_go_of_the_terminal();
                }
            }
            Action::MsgHold => {
                when(self.message == Message::Go)?;
                self.message = match self.hold_for_the_row(consts, Lock::Message)? {
                    true => Message::Launch,
                    false => Message::Idle,
                };
            }
            Action::MsgLaunch => {
                when(self.message == Message::Launch && self.let_go(consts))?;
                self.message = Message::Idle;
                self.let_go_of_both();
                self.launch_with_a_nudge();
            }
            Action::DeskWant => {
                when(self.desk == Desk::Idle && self.stored())?;
                self.act(consts)?;
                self.desk = Desk::Want;
            }
            Action::DeskHold => {
                let next = match self.desk {
                    Desk::WantsTheWorkstream => Desk::Locked,
                    Desk::Want if !self.stored() => Desk::Launch,
                    Desk::Want
                        if consts.design != Design::LocksInOneOrderAndReadsTheRowUnderBoth =>
                    {
                        Desk::WantsTheTerminal
                    }
                    _ => return None,
                };
                self.desk_takes = SupersededNudge::None;
                self.desk = match self.hold_unarchived(Lock::Desk)? {
                    true => next,
                    false => Desk::Idle,
                };
            }
            Action::DeskLock => {
                let next = match self.desk {
                    Desk::WantsTheTerminal => Desk::Locked,
                    Desk::Want
                        if self.stored()
                            && consts.design == Design::LocksInOneOrderAndReadsTheRowUnderBoth =>
                    {
                        Desk::WantsTheWorkstream
                    }
                    _ => return None,
                };
                self.take_lock(Lock::Desk)?;
                self.desk = next;
            }
            Action::DeskEnd => {
                when(self.desk == Desk::Locked)?;
                self.supersede();
                self.let_go_of_the_terminal();
                self.desk = Desk::Launch;
            }
            Action::DeskLaunch => {
                when(self.desk == Desk::Launch && self.let_go(consts))?;
                self.desk = Desk::Idle;
                self.workstream = Lock::Free;
                self.launch_afresh(self.desk_takes);
            }
            Action::UserWant => {
                when(self.user == User::Idle && (self.processes > 0 || self.stored()))?;
                self.act(consts)?;
                self.user = User::Want;
            }
            Action::UserLock => {
                when(self.user == User::Want)?;
                self.take_lock(Lock::User)?;
                self.user = User::Locked;
            }
            Action::UserCheck => {
                when(self.user == User::Locked)?;
                if self.stored() && !self.archived {
                    self.user = User::End;
                } else {
                    self.user = User::Idle;
                    self.let_go_of_the_terminal();
                }
            }
            Action::UserEnd => {
                when(self.user == User::End)?;
                self.release();
                self.user = User::Go;
            }
            Action::UserHold => {
                when(self.user == User::Go)?;
                self.user = match self.hold_for_the_row(consts, Lock::User)? {
                    true => User::Launch,
                    false => User::Idle,
                };
            }
            Action::UserLaunch => {
                when(self.user == User::Launch && self.let_go(consts))?;
                self.user = User::Idle;
                self.let_go_of_both();
                self.launch_afresh(SupersededNudge::None);
            }
            Action::Close => {
                when(self.lock == Lock::Free && (self.processes > 0 || self.stored()))?;
                self.act(consts)?;
                self.forget();
            }
            Action::ArchiveHold => {
                when(self.archive == Archive::Idle && !self.archived)?;
                self.hold_workstream(Lock::Archive)?;
                self.archive = Archive::Holds;
            }
            Action::ArchiveStops { drops_the_row } => {
                when(self.archive == Archive::Holds)?;
                self.archive = Archive::Stopped;
                if drops_the_row {
                    self.forget();
                } else {
                    self.release();
                }
            }
            Action::ArchiveWrites => {
                when(self.archive == Archive::Stopped)?;
                self.archive = Archive::Idle;
                self.archived = true;
                self.workstream = Lock::Free;
            }
            Action::ArchiveGivesUp => {
                when(match self.archive {
                    Archive::Idle => false,
                    Archive::Holds => true,
                    Archive::Stopped => consts.archive_can_roll_back,
                })?;
                self.archive = Archive::Idle;
                self.workstream = Lock::Free;
            }
        }
        Some(())
    }
}

impl Model for PtyResume {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;
    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, _| s.processes <= 2,
        },
        Rule {
            name: "NoDoubleResume",
            means: "No conversation ever has two live processes: nothing resumes a live agent, and a desktop's relaunch or a person's Restart ends the running one before it starts its own.",
            holds: |s, _| s.processes <= 1,
        },
        Rule {
            name: "ResumeBounded",
            means: "Restarts resume an agent a bounded number of times before it finishes a turn, a person relaunches it, or a restart reopens it idle.",
            holds: |s, c| s.received <= c.max_resumes,
        },
        Rule {
            name: "NoResumeWhenArchived",
            means: "No agent runs in an archived workstream: nothing starts one while it is being archived or after.",
            holds: |s, _| !s.archived || s.processes == 0,
        },
        Rule {
            name: "NoResumeOfIdle",
            means: "A restart nudges only an agent that was mid-turn, waiting on background work or still owed its nudge; an idle one comes back with no first turn.",
            holds: |s, _| !s.resumed_idle,
        },
        Rule {
            name: "NoResumeOverHeld",
            means: "No resume launches while a process that was ended still holds the conversation: codex would show \"This conversation is open in another app\" and load nothing until a person retries.",
            holds: |s, _| !s.resumed_over_held,
        },
        Rule {
            name: "ExitedStaysDown",
            means: "A restart leaves down an agent that exited while the server ran, even one brought back that exited again after the startup pass read the rows.",
            holds: |s, _| !s.resumed_exited,
        },
        Rule {
            name: "NothingHangs",
            means: "Whatever has begun, a launch, a message, a Restart or an archive, always has a next step that waits for no server restart.",
            holds: |s, c| s.at_rest() || s.moves_by_itself(c),
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            restarts: 0,
            processes: 1,
            dying: false,
            row: Row::Stored,
            exited: false,
            working: false,
            tasks: false,
            resumes: 0,
            nudge_owed: false,
            archived: false,
            pass: Pass::Idle,
            pass_why: Cause::Restart,
            message: Message::Idle,
            desk: Desk::Idle,
            desk_takes: SupersededNudge::None,
            user: User::Idle,
            archive: Archive::Idle,
            lock: Lock::Free,
            workstream: Lock::Free,
            its_row_went: false,
            acts: 0,
            received: 0,
            resumed_idle: false,
            resumed_over_held: false,
            resumed_exited: false,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend(FROM_OUTSIDE);
        out.extend(ONCE_BEGUN);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        Self {
            its_row_went: self.its_row_went
                && consts.design == Design::LocksInOneOrderAndReadsTheRowUnderBoth,
            ..*self
        }
    }

    fn say(action: &Action) -> String {
        match action {
            Action::StartTurn => "the agent starts a turn",
            Action::FinishTurn => "the agent finishes its turn",
            Action::TaskStart => "the turn starts a background task",
            Action::TaskDone => "the background task stops",
            Action::ExitsOnItsOwn => {
                "the agent exits while the server runs, and its row is marked exited"
            }
            Action::Dies => "the ended codex exits and lets go of the conversation",
            Action::Restart => "the server restarts",
            Action::PassCheck => "the startup pass looks at the row",
            Action::PassLock => "the startup pass takes the terminal's lock",
            Action::PassRecheck => {
                "the startup pass checks again under the lock, leaving down a row marked exited"
            }
            Action::PassHold => "the startup pass takes the workstream's lock",
            Action::PassLaunch => {
                "the startup pass brings it back in place (an idle one with no first turn)"
            }
            Action::MsgWant => "its spawner messages the exited agent",
            Action::MsgLock => "the message takes the terminal's lock",
            Action::MsgRecheck => "the message checks again under the lock",
            Action::MsgHold => "the message takes the workstream's lock",
            Action::MsgLaunch => "the message resumes it in place",
            Action::DeskWant => "a desktop relaunches the conversation",
            Action::DeskHold => "the desktop's launch takes the workstream's lock",
            Action::DeskLock => "the desktop's launch takes the terminal's lock",
            Action::DeskEnd => "the desktop's launch ends the stored agent",
            Action::DeskLaunch => "the desktop launches its own agent",
            Action::UserWant => "you press Restart",
            Action::UserLock => "the Restart takes the terminal's lock",
            Action::UserCheck => "the Restart checks the row under the lock",
            Action::UserEnd => "the Restart ends the running agent",
            Action::UserHold => "the Restart takes the workstream's lock",
            Action::UserLaunch => "the Restart relaunches it in place",
            Action::Close => "you close the tab",
            Action::ArchiveHold => "you archive the workstream, which takes its lock",
            Action::ArchiveStops {
                drops_the_row: true,
            } => "the archive stops the agents and drops their rows",
            Action::ArchiveStops {
                drops_the_row: false,
            } => "the archive stops the agents but fails to drop their rows",
            Action::ArchiveWrites => "the workstream is marked archived",
            Action::ArchiveGivesUp => "the archive fails and the workstream stays",
        }
        .into()
    }

    fn scene(&self) -> String {
        let live = match self.processes {
            0 => "no process".into(),
            1 => "one process".into(),
            many => format!("{many} processes"),
        };
        let kept = match (self.working, self.tasks) {
            (true, _) => "stored mid-turn",
            (false, true) => "stored waiting on background tasks",
            (false, false) => "stored idle",
        };
        let row = match (self.row, self.exited) {
            (Row::Gone, _) => "no row".into(),
            (Row::Stored, true) => format!("{kept}, marked exited"),
            (Row::Stored, false) => kept.into(),
        };
        let holder = |lock: Lock, what: &str| match lock {
            Lock::Free => String::new(),
            Lock::Pass => format!(", the startup pass holds the {what}'s lock"),
            Lock::Message => format!(", the message holds the {what}'s lock"),
            Lock::Desk => format!(", the desktop holds the {what}'s lock"),
            Lock::User => format!(", your Restart holds the {what}'s lock"),
            Lock::Archive => format!(", the archive holds the {what}'s lock"),
        };
        let lock = holder(self.lock, "terminal") + &holder(self.workstream, "workstream");
        let held = if self.dying {
            ", an ended codex still holds the conversation"
        } else {
            ""
        };
        let workstream = if self.archived {
            ", workstream archived"
        } else {
            ""
        };
        format!(
            "{live}{held}, {row}, {} resumes{lock}{workstream}",
            self.resumes
        )
    }
}

fn config(name: &'static str, design: Design, archive_can_roll_back: bool) -> Box<dyn Check> {
    Box::new(Config::<PtyResume> {
        name,
        consts: Consts {
            max_resumes: 3,
            max_restarts: 5,
            max_acts: 3,
            archive_can_roll_back,
            design,
        },
        rules: &[
            "TypeOK",
            "NoDoubleResume",
            "ResumeBounded",
            "NoResumeWhenArchived",
            "NoResumeOfIdle",
            "NoResumeOverHeld",
            "ExitedStaysDown",
            "NothingHangs",
        ],
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config("PtyResume", Design::Current, false),
        config(
            "PtyResume-nowait",
            Design::LaunchesOverAnEndedProcess,
            false,
        ),
        config("PtyResume-rolledback", Design::Current, true),
        config(
            "PtyResume-fixed",
            Design::LocksInOneOrderAndReadsTheRowUnderBoth,
            true,
        ),
    ]
}
