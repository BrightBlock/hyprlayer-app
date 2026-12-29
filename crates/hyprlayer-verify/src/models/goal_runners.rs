use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

const GENS: usize = 4;
const MAX_RESTARTS: u8 = (GENS - 2) as u8;

#[derive(Debug)]
pub struct Consts {
    max_iterations: u8,
    max_restarts: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Pc {
    #[default]
    Absent,
    Exited,
    Dead,
    Chain,
    Open,
    Resume,
    Boundary,
    Gate,
    Working,
    Checking,
    Finish,
    Lock,
    Drain,
    Write,
    Lift,
    Exit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Mode {
    #[default]
    Normal,
    Resume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Status {
    Running,
    Paused,
    Ended,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum GoalStep {
    #[default]
    None,
    Working,
    Checking,
    Pausing,
    Stopping,
    Resuming,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Control {
    #[default]
    None,
    Pause,
    Stop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Conclusion {
    #[default]
    None,
    Pause,
    EndUser,
    EndOther,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Lock {
    Free,
    Runner(u8),
    Pause,
    Stop,
    Resume,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Call {
    Idle,
    Lock,
    Act,
    Wait,
    Spawn,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Waker {
    Off,
    Check,
    Wake,
    Done,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Runner {
    pc: Pc,
    mode: Mode,
    left_at: GoalStep,
    earlier: u8,
    finishing: bool,
    pause_pending: bool,
    inbox: Seq<Control, 3>,
    how: Conclusion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GoalRunners {
    status: Status,
    step: GoalStep,
    iterations: u8,
    request: Control,
    live: u8,
    next: u8,
    runners: [Runner; GENS],
    lock: Lock,
    pause: Call,
    pause_tries: u8,
    pause_waits_for: u8,
    stop: Call,
    stop_tries: u8,
    stop_waits_for: u8,
    resume: Call,
    server: Call,
    server_step: GoalStep,
    waker: Waker,
    cut: bool,
    woken: bool,
    goal_resumed: bool,
    handed: bool,
    restarts: u8,
    pause_acked: bool,
    sends_since_pause: u8,
    stop_acked: bool,
    sends_since_stop: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    RunnerChain(u8),
    RunnerOpen(u8),
    RunnerResume(u8),
    RunnerApply(u8),
    RunnerToGate(u8),
    RunnerGate(u8),
    RunnerTurnEnds(u8),
    RunnerJudge { runner: u8, met: bool },
    RunnerFinishing(u8),
    RunnerLock(u8),
    RunnerDrain(u8),
    RunnerWrite(u8),
    RunnerLift(u8),
    RunnerExit(u8),
    PauseStart,
    PauseLock,
    PauseAct,
    PauseWait,
    StopStart,
    StopLock,
    StopAct,
    StopWait,
    ResumeStart,
    ResumeLock,
    ResumeAct,
    ResumeSpawn,
    Restart { cuts_a_turn: bool },
    SrvLock,
    SrvAct,
    SrvSpawn,
    WakerCheck,
    WakerWake,
}

impl Pc {
    fn is_gone(self) -> bool {
        matches!(self, Self::Absent | Self::Exited | Self::Dead)
    }

    fn drives(self) -> bool {
        !self.is_gone() && !matches!(self, Self::Chain | Self::Exit)
    }

    fn concludes(self) -> bool {
        matches!(self, Self::Finish | Self::Lock | Self::Drain | Self::Write)
    }
}

impl Call {
    fn settled(self) -> bool {
        matches!(self, Self::Idle | Self::Done)
    }

    fn after_restart(self) -> Self {
        if self == Self::Idle {
            Self::Idle
        } else {
            Self::Done
        }
    }

    fn after_wait(tries: u8) -> Self {
        if tries < 1 { Self::Lock } else { Self::Done }
    }
}

impl Runner {
    fn conclude(&mut self, how: Conclusion) {
        self.pc = Pc::Finish;
        self.how = how;
    }
}

impl GoalRunners {
    fn runner(&mut self, id: u8) -> &mut Runner {
        &mut self.runners[usize::from(id) - 1]
    }

    fn live_runner(&self) -> Option<&Runner> {
        self.live
            .checked_sub(1)
            .map(|at| &self.runners[usize::from(at)])
    }

    fn is_quiet(&self) -> bool {
        self.runners.iter().all(|runner| runner.pc.is_gone())
            && [self.pause, self.stop, self.resume, self.server]
                .into_iter()
                .all(Call::settled)
            && matches!(self.waker, Waker::Off | Waker::Done)
    }

    fn spawn(&mut self, mode: Mode, left_at: GoalStep) -> Option<()> {
        if self.live_runner().is_some_and(|live| !live.finishing) {
            return Some(());
        }
        if usize::from(self.next) > GENS {
            return None;
        }
        let (id, earlier) = (self.next, self.live);
        let runner = self.runner(id);
        runner.pc = Pc::Chain;
        runner.mode = mode;
        runner.left_at = left_at;
        runner.earlier = earlier;
        self.live = id;
        self.next += 1;
        Some(())
    }

    fn take_lock(&mut self, holder: Lock) -> Option<()> {
        (self.lock == Lock::Free).then(|| self.lock = holder)
    }

    fn settle_row(&mut self, status: Status) {
        self.status = status;
        self.step = GoalStep::None;
        self.request = Control::None;
    }

    fn ack_pause(&mut self) {
        self.pause = Call::Done;
        self.pause_acked = true;
        self.sends_since_pause = 0;
    }

    fn ack_stop(&mut self) {
        self.stop = Call::Done;
        self.stop_acked = true;
        self.sends_since_stop = 0;
    }

    fn send(&mut self, id: u8) {
        self.iterations += 1;
        self.step = GoalStep::Working;
        self.sends_since_pause += u8::from(self.pause_acked);
        self.sends_since_stop += u8::from(self.stop_acked);
        self.runner(id).pc = Pc::Working;
    }

    fn open(&mut self, id: u8) -> Option<()> {
        let (status, request) = (self.status, self.request);
        if self.lock != Lock::Free {
            return None;
        }
        let runner = self.runner(id);
        match (status, request) {
            (Status::Paused | Status::Ended, _) => {
                runner.pc = Pc::Exit;
                runner.finishing = true;
            }
            (Status::Running, Control::Pause) => runner.conclude(Conclusion::Pause),
            (Status::Running, Control::Stop) => runner.conclude(Conclusion::EndUser),
            (Status::Running, Control::None) => {
                runner.pc = match runner.mode {
                    Mode::Resume => Pc::Resume,
                    Mode::Normal => Pc::Boundary,
                }
            }
        }
        Some(())
    }

    fn apply(&mut self, id: u8) -> Option<()> {
        let runner = self.runner(id);
        match runner.inbox.pop()? {
            Control::Stop => {
                runner.conclude(Conclusion::EndUser);
                self.step = GoalStep::Stopping;
            }
            Control::Pause | Control::None => {
                runner.pause_pending = true;
                if self.step == GoalStep::Working {
                    self.step = GoalStep::Pausing;
                }
            }
        }
        Some(())
    }

    fn act_on_pause(&mut self) {
        self.lock = Lock::Free;
        match (self.status, self.live_runner().map(|live| live.finishing)) {
            (Status::Paused, _) => self.ack_pause(),
            (Status::Running, None) => {
                self.settle_row(match self.request {
                    Control::Stop => Status::Ended,
                    Control::Pause | Control::None => Status::Paused,
                });
                self.ack_pause();
            }
            (Status::Running, Some(true)) => {
                self.pause = Call::Wait;
                self.pause_waits_for = self.live;
            }
            (Status::Running, Some(false)) => {
                self.runner(self.live).inbox.push(Control::Pause);
                if self.request != Control::Stop {
                    self.request = Control::Pause;
                }
                self.ack_pause();
            }
            (Status::Ended, _) => self.pause = Call::Done,
        }
    }

    fn act_on_stop(&mut self) {
        self.lock = Lock::Free;
        match (self.status, self.live_runner().map(|live| live.finishing)) {
            (Status::Ended, _) => self.ack_stop(),
            (Status::Running, Some(true)) => {
                self.stop = Call::Wait;
                self.stop_waits_for = self.live;
            }
            (Status::Running, Some(false)) => {
                self.runner(self.live).inbox.push(Control::Stop);
                self.request = Control::Stop;
                self.ack_stop();
            }
            (Status::Running, None) | (Status::Paused, _) => {
                self.settle_row(Status::Ended);
                self.ack_stop();
            }
        }
    }

    fn restart(&mut self, cuts_a_turn: bool) {
        self.restarts += 1;
        for runner in &mut self.runners {
            runner.inbox.clear();
            if !runner.pc.is_gone() {
                runner.pc = Pc::Dead;
            }
        }
        self.live = 0;
        self.lock = Lock::Free;
        self.pause = self.pause.after_restart();
        self.stop = self.stop.after_restart();
        self.resume = self.resume.after_restart();
        self.server = Call::Lock;
        self.waker = Waker::Check;
        self.cut = cuts_a_turn;
        self.woken = false;
        self.goal_resumed = false;
        self.handed = false;
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::RunnerChain(id) => {
                let earlier = self.runner(id).earlier;
                if earlier != 0 && !self.runner(earlier).pc.is_gone() {
                    return None;
                }
                self.runner(id).pc = Pc::Open;
            }
            Action::RunnerOpen(id) => self.open(id)?,
            Action::RunnerResume(id) => {
                let sent = self.iterations > 0;
                let runner = self.runner(id);
                match runner.left_at {
                    GoalStep::Checking if sent => runner.pc = Pc::Checking,
                    GoalStep::Pausing => runner.conclude(Conclusion::Pause),
                    GoalStep::Stopping => runner.conclude(Conclusion::EndUser),
                    _ => runner.pc = Pc::Boundary,
                }
            }
            Action::RunnerApply(id) => self.apply(id)?,
            Action::RunnerToGate(id) => {
                let runner = self.runner(id);
                if !runner.inbox.is_empty() {
                    return None;
                }
                runner.pc = Pc::Gate;
            }
            Action::RunnerGate(id) => {
                let spent = self.iterations >= consts.max_iterations;
                let runner = self.runner(id);
                match (spent, runner.pause_pending) {
                    (true, _) => runner.conclude(Conclusion::EndOther),
                    (false, true) => runner.conclude(Conclusion::Pause),
                    (false, false) => self.send(id),
                }
            }
            Action::RunnerTurnEnds(id) => {
                self.step = GoalStep::Checking;
                self.runner(id).pc = Pc::Checking;
            }
            Action::RunnerJudge { runner, met } => {
                let spent = self.iterations >= consts.max_iterations;
                let runner = self.runner(runner);
                match (met, spent, runner.pause_pending) {
                    (true, ..) => runner.conclude(Conclusion::EndOther),
                    (false, true, _) => return None,
                    (false, false, true) => runner.conclude(Conclusion::Pause),
                    (false, false, false) => runner.pc = Pc::Boundary,
                }
            }
            Action::RunnerFinishing(id) => {
                let runner = self.runner(id);
                runner.finishing = true;
                runner.pc = Pc::Lock;
            }
            Action::RunnerLock(id) => {
                self.take_lock(Lock::Runner(id))?;
                self.runner(id).pc = Pc::Drain;
            }
            Action::RunnerDrain(id) => {
                let stop_waits = self.request == Control::Stop;
                let runner = self.runner(id);
                if runner.how == Conclusion::Pause && stop_waits {
                    runner.how = Conclusion::EndUser;
                }
                runner.pc = Pc::Write;
            }
            Action::RunnerWrite(id) => {
                let runner = self.runner(id);
                runner.pc = Pc::Lift;
                let status = match runner.how {
                    Conclusion::Pause => Status::Paused,
                    _ => Status::Ended,
                };
                self.settle_row(status);
                self.lock = Lock::Free;
            }
            Action::RunnerLift(id) => self.runner(id).pc = Pc::Exit,
            Action::RunnerExit(id) => {
                if self.live == id {
                    self.live = 0;
                }
                self.runner(id).pc = Pc::Exited;
            }
            Action::PauseStart => self.pause = Call::Lock,
            Action::PauseLock => {
                self.take_lock(Lock::Pause)?;
                self.pause = Call::Act;
            }
            Action::PauseAct => self.act_on_pause(),
            Action::PauseWait => {
                self.pause = Call::after_wait(self.pause_tries);
                self.pause_tries += 1;
            }
            Action::StopStart => self.stop = Call::Lock,
            Action::StopLock => {
                self.take_lock(Lock::Stop)?;
                self.stop = Call::Act;
            }
            Action::StopAct => self.act_on_stop(),
            Action::StopWait => {
                self.stop = Call::after_wait(self.stop_tries);
                self.stop_tries += 1;
            }
            Action::ResumeStart => self.resume = Call::Lock,
            Action::ResumeLock => {
                self.take_lock(Lock::Resume)?;
                self.resume = Call::Act;
            }
            Action::ResumeAct => {
                self.lock = Lock::Free;
                self.resume = match self.status {
                    Status::Ended => Call::Done,
                    Status::Running | Status::Paused => Call::Spawn,
                };
                if self.status == Status::Paused {
                    self.status = Status::Running;
                    self.step = GoalStep::Working;
                    self.pause_acked = false;
                    self.sends_since_pause = 0;
                }
            }
            Action::ResumeSpawn => {
                self.spawn(Mode::Normal, GoalStep::None)?;
                self.resume = Call::Done;
                self.goal_resumed = true;
            }
            Action::Restart { cuts_a_turn } => self.restart(cuts_a_turn),
            Action::SrvLock => {
                self.take_lock(Lock::Server)?;
                self.server = Call::Act;
            }
            Action::SrvAct => {
                self.lock = Lock::Free;
                if self.status == Status::Running && self.live == 0 {
                    self.server_step = self.step;
                    self.step = GoalStep::Resuming;
                    self.server = Call::Spawn;
                } else {
                    self.server = Call::Done;
                    self.handed = self.live != 0;
                }
            }
            Action::SrvSpawn => {
                self.spawn(Mode::Resume, self.server_step)?;
                self.server = Call::Done;
                self.goal_resumed = true;
                self.handed = true;
            }
            Action::WakerCheck => {
                if self.server != Call::Done {
                    return None;
                }
                let wakes = self.cut && self.status != Status::Running && !self.handed;
                self.waker = if wakes { Waker::Wake } else { Waker::Done };
            }
            Action::WakerWake => {
                self.waker = Waker::Done;
                self.woken = true;
            }
        }
        Some(())
    }
}

fn runner_actions(id: u8, runner: &Runner, out: &mut Vec<Action>) {
    if matches!(runner.pc, Pc::Boundary | Pc::Working | Pc::Checking) {
        out.push(Action::RunnerApply(id));
    }
    match runner.pc {
        Pc::Absent | Pc::Exited | Pc::Dead => {}
        Pc::Chain => out.push(Action::RunnerChain(id)),
        Pc::Open => out.push(Action::RunnerOpen(id)),
        Pc::Resume => out.push(Action::RunnerResume(id)),
        Pc::Boundary => out.push(Action::RunnerToGate(id)),
        Pc::Gate => out.push(Action::RunnerGate(id)),
        Pc::Working => out.push(Action::RunnerTurnEnds(id)),
        Pc::Checking => {
            out.extend([true, false].map(|met| Action::RunnerJudge { runner: id, met }));
        }
        Pc::Finish => out.push(Action::RunnerFinishing(id)),
        Pc::Lock => out.push(Action::RunnerLock(id)),
        Pc::Drain => out.push(Action::RunnerDrain(id)),
        Pc::Write => out.push(Action::RunnerWrite(id)),
        Pc::Lift => out.push(Action::RunnerLift(id)),
        Pc::Exit => out.push(Action::RunnerExit(id)),
    }
}

impl Model for GoalRunners {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| usize::from(s.live) <= GENS && s.restarts <= c.max_restarts,
        },
        Rule {
            name: "SingleDriver",
            means: "At most one runner drives a goal at a time: it is the only writer of its state.",
            holds: |s, _| s.runners.iter().filter(|runner| runner.pc.drives()).count() <= 1,
        },
        Rule {
            name: "PauseHonored",
            means: "A pause the person was told about lets at most the iteration being sent go out.",
            holds: |s, _| !s.pause_acked || s.sends_since_pause <= 1,
        },
        Rule {
            name: "StopHonored",
            means: "A stop the person was told about lets at most the iteration being sent go out, and the goal never shows paused after it.",
            holds: |s, _| !s.stop_acked || (s.sends_since_stop <= 1 && s.status != Status::Paused),
        },
        Rule {
            name: "IterationCap",
            means: "The goal never runs more iterations than its limit.",
            holds: |s, c| s.iterations <= c.max_iterations,
        },
        Rule {
            name: "NoStrandedGoal",
            means: "Once everything has settled, a running goal has a runner.",
            holds: |s, _| !s.is_quiet() || s.status != Status::Running,
        },
        Rule {
            name: "CutOffSessionPickedUp",
            means: "A session cut off by a restart is picked up again: woken by the waker, or its goal resumed by the goal resumer or by a person.",
            holds: |s, _| !(s.is_quiet() && s.cut) || s.woken || s.goal_resumed,
        },
        Rule {
            name: "GoalSessionLeftToGoal",
            means: "The session of a goal a runner took after the restart is that runner's to launch, or to leave down when the goal ends first.",
            holds: |s, _| !(s.woken && s.handed),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(
            consts.max_restarts <= MAX_RESTARTS,
            "each restart needs a runner of its own"
        );
        let mut runners = [Runner::default(); GENS];
        runners[0].pc = Pc::Chain;
        vec![Self {
            status: Status::Running,
            step: GoalStep::Working,
            iterations: 0,
            request: Control::None,
            live: 1,
            next: 2,
            runners,
            lock: Lock::Free,
            pause: Call::Idle,
            pause_tries: 0,
            pause_waits_for: 0,
            stop: Call::Idle,
            stop_tries: 0,
            stop_waits_for: 0,
            resume: Call::Idle,
            server: Call::Idle,
            server_step: GoalStep::None,
            waker: Waker::Off,
            cut: false,
            woken: false,
            goal_resumed: false,
            handed: false,
            restarts: 0,
            pause_acked: false,
            sends_since_pause: 0,
            stop_acked: false,
            sends_since_stop: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        for (id, runner) in (1..).zip(&self.runners) {
            runner_actions(id, runner, out);
        }
        match self.pause {
            Call::Idle => out.push(Action::PauseStart),
            Call::Lock => out.push(Action::PauseLock),
            Call::Act => out.push(Action::PauseAct),
            Call::Wait => out.push(Action::PauseWait),
            Call::Spawn | Call::Done => {}
        }
        match self.stop {
            Call::Idle => out.push(Action::StopStart),
            Call::Lock => out.push(Action::StopLock),
            Call::Act => out.push(Action::StopAct),
            Call::Wait => out.push(Action::StopWait),
            Call::Spawn | Call::Done => {}
        }
        match self.resume {
            Call::Idle => out.push(Action::ResumeStart),
            Call::Lock => out.push(Action::ResumeLock),
            Call::Act => out.push(Action::ResumeAct),
            Call::Spawn => out.push(Action::ResumeSpawn),
            Call::Wait | Call::Done => {}
        }
        if self.restarts < consts.max_restarts {
            out.extend([false, true].map(|cuts_a_turn| Action::Restart { cuts_a_turn }));
        }
        match self.server {
            Call::Lock => out.push(Action::SrvLock),
            Call::Act => out.push(Action::SrvAct),
            Call::Spawn => out.push(Action::SrvSpawn),
            Call::Idle | Call::Wait | Call::Done => {}
        }
        match self.waker {
            Waker::Check => out.push(Action::WakerCheck),
            Waker::Wake => out.push(Action::WakerWake),
            Waker::Off | Waker::Done => {}
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, _: &Consts) -> Self {
        let mut live = *self;
        for runner in &mut live.runners {
            let pc = runner.pc;
            if pc.is_gone() {
                *runner = Runner {
                    pc: if pc == Pc::Absent {
                        Pc::Absent
                    } else {
                        Pc::Dead
                    },
                    ..Runner::default()
                };
                continue;
            }
            if pc != Pc::Chain {
                runner.earlier = 0;
            }
            if !matches!(pc, Pc::Chain | Pc::Open) {
                runner.mode = Mode::Normal;
            }
            if !matches!(pc, Pc::Chain | Pc::Open | Pc::Resume) {
                runner.left_at = GoalStep::None;
            }
            if !pc.concludes() {
                runner.how = Conclusion::None;
            }
            if pc.concludes() || matches!(pc, Pc::Lift | Pc::Exit) {
                runner.pause_pending = false;
                runner.inbox.clear();
            }
        }
        live.pause_waits_for = 0;
        live.stop_waits_for = 0;
        if live.pause == Call::Done {
            live.pause_tries = 0;
        }
        if live.stop == Call::Done {
            live.stop_tries = 0;
        }
        if live.server != Call::Spawn {
            live.server_step = GoalStep::None;
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::RunnerChain(_) => "the new runner stops waiting for the old one",
            Action::RunnerOpen(_) => "the runner starts",
            Action::RunnerResume(_) => "the runner picks up after a restart",
            Action::RunnerApply(_) => "the runner takes your request",
            Action::RunnerToGate(_) => "the runner gets ready to send",
            Action::RunnerGate(_) => "the agent is sent the next iteration, or the goal concludes",
            Action::RunnerTurnEnds(_) => "the agent's turn ends; checks run",
            Action::RunnerJudge { .. } => "the checks decide",
            Action::RunnerFinishing(_) => "the runner starts finishing",
            Action::RunnerLock(_) => "the runner takes the goal lock",
            Action::RunnerDrain(_) => "the runner reads its last requests",
            Action::RunnerWrite(_) => "the runner writes how the goal ends or pauses",
            Action::RunnerLift(_) => "the runner restores the agent's spend cap",
            Action::RunnerExit(_) => "the runner exits",
            Action::PauseStart => "you press pause",
            Action::PauseLock => "your pause takes the goal lock",
            Action::PauseAct => "the server answers your pause",
            Action::PauseWait => "your pause waits for the runner to finish",
            Action::StopStart => "you press stop",
            Action::StopLock => "your stop takes the goal lock",
            Action::StopAct => "the server answers your stop",
            Action::StopWait => "your stop waits for the runner to finish",
            Action::ResumeStart => "you press resume",
            Action::ResumeLock => "your resume takes the goal lock",
            Action::ResumeAct => "the server answers your resume",
            Action::ResumeSpawn => "a runner is started for your resume",
            Action::Restart { .. } => "the server restarts",
            Action::SrvLock => "the restarted server takes the goal lock",
            Action::SrvAct => "the restarted server looks for running goals",
            Action::SrvSpawn => "the restarted server starts a runner",
            Action::WakerCheck => "the restarted server looks for cut-off sessions",
            Action::WakerWake => "the session is woken",
        }
        .into()
    }

    fn scene(&self) -> String {
        let driven = self.runners.iter().any(|runner| !runner.pc.is_gone());
        let who = if driven {
            "a runner is on it"
        } else {
            "no runner"
        };
        let told = match (self.stop_acked, self.pause_acked) {
            (true, _) => ", you were told it is stopping",
            (false, true) => ", you were told it will pause",
            (false, false) => "",
        };
        format!("{:?}, {who}{told}", self.status)
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![Box::new(Config::<GoalRunners> {
        name: "",
        consts: Consts {
            max_iterations: 2,
            max_restarts: 2,
        },
        rules: &[
            "TypeOK",
            "SingleDriver",
            "PauseHonored",
            "StopHonored",
            "IterationCap",
            "NoStrandedGoal",
            "CutOffSessionPickedUp",
            "GoalSessionLeftToGoal",
        ],
    })]
}
