use crate::check::{Check, Config, LeadsTo, Model, Rule};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Release {
    TooOld,
    Older,
    Newer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewerBinary {
    Works,
    CannotRun,
    CannotServe,
}

#[derive(Clone, Copy, Debug)]
pub struct Consts {
    first_release: Release,
    newer_binary: NewerBinary,
    remote: bool,
    stops_only_when_idle: bool,
    idle_counts_shells: bool,
    spawns_newest: bool,
    rolls_back: bool,
    keeps_replaced: bool,
    toast_checks_version: bool,
    spawn_takes_lock: bool,
    stop_hangs_up: bool,
    service: bool,
    service_restarts_clean_exit: bool,
    service_follows_swap: bool,
    service_off_stops: bool,
    service_off_only_when_idle: bool,
    frees_lock_first: bool,
    waits_for_older_runs: bool,
    slow_start: bool,
    slow_triggers_fallback: bool,
    desktops: usize,
}

#[derive(Clone, Copy, Debug)]
pub enum Who {
    A,
    B,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Connection {
    #[default]
    None,
    Attached(Release),
    Closed(Release),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Desktop {
    connection: Connection,
    found_idle: bool,
    held: bool,
    announces_update: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SwapRecord {
    target: Release,
    replaced: Option<Release>,
    failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StoppedFor {
    Update,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RepoRun {
    None,
    Running,
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ServerSwitchOver {
    server: Option<Release>,
    starting: Option<Release>,
    stopping: u8,
    record: Option<SwapRecord>,
    kept: Option<Release>,
    work: bool,
    shell: bool,
    desktops: [Desktop; 2],
    updates: u8,
    confirmed_stops: u8,
    stopped_for: Option<StoppedFor>,
    killed_work: bool,
    killed_shell: bool,
    bad_toast: bool,
    dead_update: bool,
    dead_restart: bool,
    reverted: bool,
    false_failure: bool,
    launcher: Release,
    service_ran_it: bool,
    service_due: bool,
    boots: u8,
    crashes: u8,
    slow_starts: u8,
    service_off: bool,
    repo_run: RepoRun,
    lingering: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum DesktopStep {
    Check,
    Swap,
    ConfirmedUpdate,
    Restart,
    Ended,
    RetryElapses,
    Attach,
    ReplaceTooOld,
    Spawn,
    SlowSpawn,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    StartWork,
    EndWork,
    StartShell,
    EndShell,
    ServerExits,
    ServerListens,
    Reboot,
    Crash,
    ServiceStart,
    ServiceOff,
    LingerEnds,
    StartGit,
    GitResumes,
    EndGit,
    Desktop { who: Who, step: DesktopStep },
}

impl Who {
    const ALL: [Self; 2] = [Self::A, Self::B];

    fn ships(self) -> Release {
        match self {
            Self::A => Release::Newer,
            Self::B => Release::Older,
        }
    }
}

impl DesktopStep {
    const ALL: [Self; 10] = [
        Self::Check,
        Self::Swap,
        Self::ConfirmedUpdate,
        Self::Restart,
        Self::Ended,
        Self::RetryElapses,
        Self::Attach,
        Self::ReplaceTooOld,
        Self::Spawn,
        Self::SlowSpawn,
    ];

    fn turn(self) -> Option<u16> {
        match self {
            Self::Ended => Some(3),
            Self::Attach => Some(5),
            Self::ReplaceTooOld => Some(7),
            Self::Spawn => Some(9),
            _ => None,
        }
    }
}

impl Connection {
    fn release(self) -> Option<Release> {
        match self {
            Self::None => None,
            Self::Attached(release) | Self::Closed(release) => Some(release),
        }
    }

    fn attached_to(self) -> Option<Release> {
        match self {
            Self::Attached(release) => Some(release),
            Self::None | Self::Closed(_) => None,
        }
    }

    fn hung_up(self) -> Self {
        self.attached_to().map_or(self, Self::Closed)
    }
}

impl Consts {
    fn desktops(&self) -> impl Iterator<Item = Who> + use<> {
        Who::ALL.into_iter().take(self.desktops)
    }

    fn serves(&self, release: Release) -> bool {
        release != Release::Newer || self.newer_binary == NewerBinary::Works
    }

    fn fails_preflight(&self, who: Who) -> bool {
        self.rolls_back
            && !self.remote
            && who.ships() == Release::Newer
            && self.newer_binary == NewerBinary::CannotRun
    }

    fn keeps_a_copy(&self) -> bool {
        self.keeps_replaced && !self.remote
    }
}

fn when(allowed: bool) -> Option<()> {
    allowed.then_some(())
}

fn flip(flag: &mut bool, to: bool) -> Option<()> {
    when(*flag != to)?;
    *flag = to;
    Some(())
}

fn one_less(count: &mut u8) -> Option<()> {
    *count = count.checked_sub(1)?;
    Some(())
}

impl ServerSwitchOver {
    fn desktop(&self, who: Who) -> &Desktop {
        &self.desktops[who as usize]
    }

    fn desktop_mut(&mut self, who: Who) -> &mut Desktop {
        &mut self.desktops[who as usize]
    }

    fn is_idle(&self, consts: &Consts) -> bool {
        !self.work && !(consts.idle_counts_shells && self.shell)
    }

    fn can_start(&self, consts: &Consts) -> bool {
        self.server.is_none()
            && (self.starting.is_none() || !consts.spawn_takes_lock)
            && (self.stopping == 0 || !consts.spawn_takes_lock)
    }

    fn end_repo_run(&mut self, consts: &Consts) {
        if consts.frees_lock_first && self.repo_run == RepoRun::Running {
            self.lingering += 1;
        }
        self.repo_run = RepoRun::None;
    }

    fn end_sessions(&mut self) {
        self.work = false;
        self.shell = false;
    }

    fn hang_up(&mut self) {
        for desktop in &mut self.desktops {
            desktop.connection = desktop.connection.hung_up();
        }
    }

    fn end_server(&mut self, consts: &Consts, confirmed: bool) {
        self.server = None;
        self.stopping += 1;
        self.killed_work |= self.work && !confirmed;
        self.killed_shell |= self.shell && !confirmed;
        self.service_ran_it = false;
        self.end_repo_run(consts);
        self.end_sessions();
        if consts.stop_hangs_up {
            self.hang_up();
        }
    }

    fn stop_for(&mut self, consts: &Consts, why: StoppedFor, confirmed: bool) {
        self.stopped_for = Some(why);
        self.service_due |=
            consts.service && self.service_ran_it && consts.service_restarts_clean_exit;
        self.end_server(consts, confirmed);
    }

    fn write_record(&mut self, consts: &Consts, who: Who, replaced: Option<Release>, failed: bool) {
        self.record = Some(SwapRecord {
            target: who.ships(),
            replaced,
            failed,
        });
        self.point_launcher(consts, who);
    }

    fn fallback_without_record(&self, consts: &Consts, chosen: Release) -> Option<Release> {
        if consts.remote {
            (consts.first_release < chosen && consts.first_release != Release::TooOld)
                .then_some(consts.first_release)
        } else {
            self.kept.filter(|kept| *kept < chosen)
        }
    }

    fn mark_failed(&mut self, consts: &Consts, who: Who, release: Release) {
        let fallback = (release == who.ships())
            .then(|| self.fallback_without_record(consts, release))
            .flatten();
        if let Some(record) = &mut self.record
            && record.target == release
        {
            record.failed = true;
            if record.replaced.is_none() {
                record.replaced = fallback;
            }
            self.point_launcher(consts, who);
        } else if !self.record.is_some_and(|record| record.failed)
            && let Some(fallback) = fallback
        {
            self.write_record(consts, who, Some(fallback), true);
        }
    }

    fn point_launcher(&mut self, consts: &Consts, who: Who) {
        if consts.service && consts.service_follows_swap {
            self.launcher = self.release_to_start(consts, who);
        }
    }

    fn can_reach(&self, consts: &Consts, who: Who, release: Release) -> bool {
        consts.remote || release == who.ships() || self.kept == Some(release)
    }

    fn release_to_start(&self, consts: &Consts, who: Who) -> Release {
        let own = who.ships();
        match self.record {
            Some(record) if consts.rolls_back && record.failed => record
                .replaced
                .filter(|replaced| self.can_reach(consts, who, *replaced))
                .unwrap_or(own),
            Some(record) if consts.spawns_newest => record.target.max(own),
            _ => own,
        }
    }

    fn declines_update(&self, consts: &Consts, who: Who, running: Release) -> bool {
        consts.rolls_back
            && self.record.is_some_and(|record| {
                record.target == who.ships() && (record.failed || record.replaced == Some(running))
            })
    }

    fn check(&mut self, consts: &Consts, who: Who) -> Option<()> {
        let desktop = *self.desktop(who);
        let running = desktop.connection.attached_to()?;
        when(
            !desktop.found_idle
                && !desktop.held
                && running < who.ships()
                && !self.declines_update(consts, who, running)
                && self.is_idle(consts),
        )?;
        self.desktop_mut(who).found_idle = true;
        Some(())
    }

    fn fail_preflight(&mut self, consts: &Consts, who: Who, running: Release) {
        self.desktop_mut(who).announces_update = false;
        self.write_record(consts, who, Some(running), true);
    }

    fn stop_for_update(&mut self, consts: &Consts, who: Who, confirmed: bool) {
        let own = who.ships();
        let running = match consts.rolls_back && consts.remote {
            true => self.server,
            false => self.desktop(who).connection.release(),
        };
        let replaced = running.filter(|r| *r != own).or_else(|| {
            consts
                .rolls_back
                .then(|| self.fallback_without_record(consts, own))
                .flatten()
        });
        self.write_record(consts, who, replaced, false);
        self.stop_for(consts, StoppedFor::Update, confirmed);
    }

    fn swap(&mut self, consts: &Consts, who: Who) -> Option<()> {
        flip(&mut self.desktop_mut(who).found_idle, false)?;
        self.desktop_mut(who).held = true;
        let attached_to = self.desktop(who).connection.attached_to();
        if let Some(running) = attached_to.filter(|_| consts.fails_preflight(who)) {
            self.fail_preflight(consts, who, running);
            return Some(());
        }
        let reaches = consts.remote || attached_to.is_some();
        let agrees = !consts.stops_only_when_idle || self.is_idle(consts);
        let stops = reaches && self.server.is_some() && agrees;
        let finds_none = consts.remote && self.server.is_none();
        self.desktop_mut(who).announces_update = stops || finds_none;
        if stops {
            self.stop_for_update(consts, who, false);
            self.updates += 1;
        }
        Some(())
    }

    fn confirm_stop(&mut self, who: Who, announces_update: bool) -> Option<Release> {
        self.server?;
        let desktop = self.desktop_mut(who);
        let running = desktop.connection.attached_to()?;
        when(!desktop.found_idle)?;
        desktop.held = true;
        desktop.announces_update = announces_update;
        self.confirmed_stops += 1;
        Some(running)
    }

    fn update_as_confirmed(&mut self, consts: &Consts, who: Who) -> Option<()> {
        let running = self.confirm_stop(who, true)?;
        when(running < who.ships())?;
        if consts.fails_preflight(who) {
            self.fail_preflight(consts, who, running);
        } else {
            self.stop_for_update(consts, who, true);
        }
        Some(())
    }

    fn restart(&mut self, consts: &Consts, who: Who) -> Option<()> {
        let running = self.confirm_stop(who, false)?;
        if consts.rolls_back && running < who.ships() {
            if consts.fails_preflight(who) {
                self.fail_preflight(consts, who, running);
                return Some(());
            }
            self.write_record(consts, who, Some(running), false);
        }
        self.stop_for(consts, StoppedFor::Restart, true);
        Some(())
    }

    fn attach(&mut self, consts: &Consts, who: Who) -> Option<()> {
        let running = self.server?;
        when(self.desktop(who).connection == Connection::None && running != Release::TooOld)?;
        let is_own = running == who.ships();
        let desktop = self.desktop_mut(who);
        desktop.connection = Connection::Attached(running);
        let announces = std::mem::take(&mut desktop.announces_update);
        self.bad_toast |= announces && !consts.toast_checks_version && !is_own;
        if is_own && consts.keeps_a_copy() {
            self.kept = Some(running);
        }
        self.point_launcher(consts, who);
        let follows_it = consts.service_follows_swap && self.can_reach(consts, who, running);
        if consts.service && (is_own || follows_it) {
            self.launcher = running;
        }
        Some(())
    }

    fn replace_too_old(&mut self, consts: &Consts, who: Who) -> Option<()> {
        let running = self.server.filter(|running| *running == Release::TooOld)?;
        let gave_up = consts.keeps_replaced && self.declines_update(consts, who, running);
        when(self.desktop(who).connection == Connection::None && !consts.remote && !gave_up)?;
        if consts.keeps_replaced {
            self.write_record(consts, who, Some(running), false);
        }
        self.stop_for(consts, StoppedFor::Update, false);
        Some(())
    }

    fn spawn(&mut self, consts: &Consts, who: Who) -> Option<()> {
        when(self.desktop(who).connection == Connection::None && self.can_start(consts))?;
        let chosen = self.release_to_start(consts, who);
        if consts.serves(chosen) {
            self.serve(chosen);
            return Some(());
        }
        if consts.rolls_back {
            self.mark_failed(consts, who, chosen);
        }
        let fallback = self.release_to_start(consts, who);
        if consts.serves(fallback) {
            self.serve(fallback);
        } else if !self.can_come_back(consts) {
            self.dead_update |= self.stopped_for == Some(StoppedFor::Update);
            self.dead_restart |= self.stopped_for == Some(StoppedFor::Restart);
        }
        Some(())
    }

    fn slow_spawn(&mut self, consts: &Consts, who: Who) -> Option<()> {
        when(
            consts.slow_start
                && self.slow_starts == 0
                && self.desktop(who).connection == Connection::None
                && self.server.is_none(),
        )?;
        let chosen = self.release_to_start(consts, who);
        when(consts.serves(chosen))?;
        let lock_held = self.starting.is_some() || self.stopping > 0;
        if lock_held && !consts.remote {
            return None;
        }
        if !lock_held {
            self.starting = Some(chosen);
        }
        self.slow_starts += 1;
        let has_record = self.record.is_some_and(|r| r.target == chosen);
        let falls_back = consts.slow_triggers_fallback || (!consts.remote && has_record);
        if falls_back && consts.rolls_back {
            self.mark_failed(consts, who, chosen);
            if consts.remote || !has_record {
                self.false_failure = true;
            }
            let fallback = self.release_to_start(consts, who);
            if !consts.remote {
                self.starting = None;
            }
            if consts.serves(fallback) && fallback != chosen {
                self.serve(fallback);
            }
        }
        Some(())
    }

    fn server_listens(&mut self) -> Option<()> {
        let release = self.starting.take()?;
        self.serve(release);
        Some(())
    }

    fn can_come_back(&self, consts: &Consts) -> bool {
        self.starting.is_some()
            || (self.service_due && consts.serves(self.launcher))
            || consts
                .desktops()
                .any(|who| consts.serves(self.release_to_start(consts, who)))
    }

    fn serve(&mut self, release: Release) {
        self.reverted |= self
            .record
            .is_some_and(|record| release < record.target && !record.failed);
        self.server = Some(release);
        self.stopped_for = None;
    }

    fn start_service(&mut self, consts: &Consts) -> Option<()> {
        flip(&mut self.service_due, false)?;
        if self.can_start(consts) && consts.serves(self.launcher) {
            self.serve(self.launcher);
            self.service_ran_it = true;
        }
        Some(())
    }

    fn switch_service_off(&mut self, consts: &Consts) -> Option<()> {
        when(consts.service)?;
        flip(&mut self.service_off, true)?;
        self.service_due = false;
        let agrees = !consts.service_off_only_when_idle || self.is_idle(consts);
        if consts.service_off_stops && self.service_ran_it && self.server.is_some() && agrees {
            self.end_server(consts, false);
        }
        Some(())
    }

    fn reboot(&mut self, consts: &Consts) {
        self.server = None;
        self.starting = None;
        self.stopping = 0;
        self.repo_run = RepoRun::None;
        self.lingering = 0;
        self.end_sessions();
        self.hang_up();
        self.service_ran_it = false;
        self.service_due = consts.service && !self.service_off;
        self.boots += 1;
    }

    fn crash(&mut self, consts: &Consts) -> Option<()> {
        self.server.take()?;
        self.end_sessions();
        self.hang_up();
        self.service_due |= std::mem::take(&mut self.service_ran_it);
        self.crashes += 1;
        self.end_repo_run(consts);
        Some(())
    }

    fn start_repo_run(&mut self, consts: &Consts) -> Option<()> {
        when(self.server.is_some() && self.repo_run == RepoRun::None)?;
        self.repo_run = if self.lingering > 0 && consts.waits_for_older_runs {
            RepoRun::Waiting
        } else {
            RepoRun::Running
        };
        Some(())
    }

    fn take_desktop_step(&mut self, consts: &Consts, who: Who, step: DesktopStep) -> Option<()> {
        match step {
            DesktopStep::Check => self.check(consts, who),
            DesktopStep::Swap => self.swap(consts, who),
            DesktopStep::ConfirmedUpdate => self.update_as_confirmed(consts, who),
            DesktopStep::Restart => self.restart(consts, who),
            DesktopStep::Ended => {
                let desktop = self.desktop_mut(who);
                when(matches!(desktop.connection, Connection::Closed(_)))?;
                desktop.connection = Connection::None;
                Some(())
            }
            DesktopStep::RetryElapses => flip(&mut self.desktop_mut(who).held, false),
            DesktopStep::Attach => self.attach(consts, who),
            DesktopStep::ReplaceTooOld => self.replace_too_old(consts, who),
            DesktopStep::Spawn => self.spawn(consts, who),
            DesktopStep::SlowSpawn => self.slow_spawn(consts, who),
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::StartWork => {
                self.server?;
                flip(&mut self.work, true)
            }
            Action::EndWork => flip(&mut self.work, false),
            Action::StartShell => {
                self.server?;
                flip(&mut self.shell, true)
            }
            Action::EndShell => flip(&mut self.shell, false),
            Action::ServerExits => one_less(&mut self.stopping),
            Action::ServerListens => self.server_listens(),
            Action::Reboot => {
                self.reboot(consts);
                Some(())
            }
            Action::Crash => self.crash(consts),
            Action::ServiceStart => self.start_service(consts),
            Action::ServiceOff => self.switch_service_off(consts),
            Action::LingerEnds => one_less(&mut self.lingering),
            Action::StartGit => self.start_repo_run(consts),
            Action::GitResumes => {
                when(self.repo_run == RepoRun::Waiting && self.lingering == 0)?;
                self.repo_run = RepoRun::Running;
                Some(())
            }
            Action::EndGit => {
                when(self.repo_run == RepoRun::Running)?;
                self.repo_run = RepoRun::None;
                Some(())
            }
            Action::Desktop { who, step } => self.take_desktop_step(consts, who, step),
        }
    }

    fn runs_nothing_while_down(&self) -> bool {
        self.server.is_some()
            || !(self.work || self.shell || self.service_ran_it || self.repo_run != RepoRun::None)
    }

    fn shows_the_live_server(&self) -> bool {
        self.desktops
            .iter()
            .filter_map(|desktop| desktop.connection.attached_to())
            .all(|shown| self.server == Some(shown))
    }

    fn is_back(&self, consts: &Consts) -> bool {
        let is_served = |running| {
            running == Release::TooOld
                || consts
                    .desktops()
                    .all(|who| self.desktop(who).connection == Connection::Attached(running))
        };
        !self.within_bounds(consts)
            || (self.starting.is_none() && self.server.is_some_and(is_served))
    }
}

impl Model for ServerSwitchOver {
    type Consts = Consts;
    type Action = Action;

    const HAS_LEADS_TO: bool = true;
    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "Agents, shells and repo runs exist only in a server that runs, and only one that runs is the service's.",
            holds: |s, _| s.runs_nothing_while_down(),
        },
        Rule {
            name: "NoSwapUnderWork",
            means: "A server is never stopped while an agent is in progress unless the person confirmed.",
            holds: |s, _| !s.killed_work,
        },
        Rule {
            name: "NoSwapUnderPtys",
            means: "A server is never stopped under a running script or plain shell unless the person confirmed.",
            holds: |s, _| !s.killed_shell,
        },
        Rule {
            name: "NoEvictLoop",
            means: "Each auto-update moves the host to a newer server, so with two versions there is at most one.",
            holds: |s, _| s.updates <= 1,
        },
        Rule {
            name: "OneServer",
            means: "Never two servers for one profile, at any crash or stop point.",
            holds: |s, _| {
                u8::from(s.server.is_some()) + u8::from(s.starting.is_some()) + s.stopping <= 1
            },
        },
        Rule {
            name: "NoDeadSwap",
            means: "An update whose replacement cannot start still leaves a server running.",
            holds: |s, _| !s.dead_update,
        },
        Rule {
            name: "NoDeadRestart",
            means: "A restart the person asked for still leaves a server running when this app's own cannot start.",
            holds: |s, _| !s.dead_restart,
        },
        Rule {
            name: "AttachedIsLive",
            means: "A desktop that shows itself connected is connected to the server that runs, at the version it shows.",
            holds: |s, _| s.shows_the_live_server(),
        },
        Rule {
            name: "HonestToast",
            means: "\"Server updated\" is said only over the server this desktop ships.",
            holds: |s, _| !s.bad_toast,
        },
        Rule {
            name: "NoGitClash",
            means: "The running server's run in a repo never overlaps a stopped server's run there.",
            holds: |s, _| s.repo_run != RepoRun::Running || s.lingering == 0,
        },
        Rule {
            name: "NoRevert",
            means: "No start, by a desktop or a service, brings back a version older than the update's target unless that target failed.",
            holds: |s, _| !s.reverted,
        },
        Rule {
            name: "NoFalseFailure",
            means: "A healthy server that is only slow to start or waiting on the profile lock is never marked failed.",
            holds: |s, _| !s.false_failure,
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        let first = consts.first_release;
        vec![Self {
            server: Some(first),
            starting: None,
            stopping: 0,
            record: None,
            kept: consts.keeps_a_copy().then_some(first),
            work: false,
            shell: false,
            desktops: [Desktop::default(); 2],
            updates: 0,
            confirmed_stops: 0,
            stopped_for: None,
            killed_work: false,
            killed_shell: false,
            bad_toast: false,
            dead_update: false,
            dead_restart: false,
            reverted: false,
            false_failure: false,
            launcher: first,
            service_ran_it: false,
            service_due: false,
            boots: 0,
            crashes: 0,
            slow_starts: 0,
            service_off: false,
            repo_run: RepoRun::None,
            lingering: 0,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        out.extend([
            Action::StartWork,
            Action::EndWork,
            Action::StartShell,
            Action::EndShell,
            Action::ServerExits,
            Action::ServerListens,
            Action::Reboot,
            Action::Crash,
            Action::ServiceStart,
            Action::ServiceOff,
            Action::LingerEnds,
            Action::StartGit,
            Action::GitResumes,
            Action::EndGit,
        ]);
        for who in consts.desktops() {
            out.extend(DesktopStep::ALL.map(|step| Action::Desktop { who, step }));
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn within_bounds(&self, _: &Consts) -> bool {
        self.updates <= 2
            && self.confirmed_stops <= 1
            && self.stopping <= 2
            && self.boots <= 1
            && self.crashes <= 1
            && self.lingering <= 2
    }

    fn leads_to(_: &Consts) -> Vec<LeadsTo<Self>> {
        vec![LeadsTo {
            name: "AlwaysComesBack",
            means: "Again and again a server runs with every desktop connected to it, or one too old to use.",
            from: Box::new(|_, _| true),
            to: Box::new(Self::is_back),
        }]
    }

    fn weakly_fair(&self, _: &Consts, action: &Action, next: &Self, out: &mut Vec<u16>) {
        if self == next {
            return;
        }
        match action {
            Action::ServerExits => out.push(0),
            Action::ServerListens => out.push(1),
            Action::ServiceStart => out.push(2),
            Action::Desktop { who, step } => out.extend(step.turn().map(|turn| turn + *who as u16)),
            _ => {}
        }
    }

    fn say(action: &Action) -> String {
        match action {
            Action::StartWork => "an agent starts working".into(),
            Action::EndWork => "the agent finishes".into(),
            Action::StartShell => "a script or shell starts".into(),
            Action::EndShell => "the script or shell ends".into(),
            Action::ServerExits => "the stopped server frees the profile lock".into(),
            Action::ServerListens => "the slow-starting server binds its socket".into(),
            Action::Reboot => "the host restarts".into(),
            Action::Crash => "the server crashes".into(),
            Action::ServiceStart => "the service starts its server".into(),
            Action::ServiceOff => "you switch off starting servers at login".into(),
            Action::LingerEnds => "a stopped server's run in the repo ends".into(),
            Action::StartGit => {
                "the server starts a run in the repo, or waits for an older one".into()
            }
            Action::GitResumes => "the older runs are over, so the waiting run starts".into(),
            Action::EndGit => "the server's run in the repo ends".into(),
            Action::Desktop { who, step } => {
                let does = match step {
                    DesktopStep::Check => "finds its server older and idle",
                    DesktopStep::Swap => "asks the server to stop for its update",
                    DesktopStep::ConfirmedUpdate => "updates the server because you confirmed it",
                    DesktopStep::Restart => "restarts the server because you asked for it",
                    DesktopStep::Ended => "sees its connection end",
                    DesktopStep::RetryElapses => "may try an update again",
                    DesktopStep::Attach => "connects to the server",
                    DesktopStep::ReplaceTooOld => "stops a server too old to use",
                    DesktopStep::Spawn => "finds no server and starts one",
                    DesktopStep::SlowSpawn => "times out waiting on a slow or busy server start",
                };
                format!("desktop {who:?} {does}")
            }
        }
    }

    fn scene(&self) -> String {
        let server = match (self.server, self.starting, self.stopping) {
            (Some(release), _, _) => format!("{release:?} server up"),
            (None, Some(release), _) => format!("{release:?} server starting"),
            (None, None, 0) => "No server".into(),
            (None, None, _) => "Server stopping".into(),
        };
        let busy = match (self.work, self.shell) {
            (true, true) => " (an agent at work, a shell)",
            (true, false) => " (an agent at work)",
            (false, true) => " (a shell)",
            (false, false) => "",
        };
        let desktops = Who::ALL.map(|who| match self.desktop(who).connection {
            Connection::Attached(release) => format!("{who:?} on {release:?}"),
            Connection::Closed(_) => format!("{who:?} closed"),
            Connection::None => format!("{who:?} none"),
        });
        format!("{server}{busy}; {}", desktops.join(", "))
    }
}

const FIXED: Consts = Consts {
    first_release: Release::Older,
    newer_binary: NewerBinary::Works,
    remote: false,
    stops_only_when_idle: true,
    idle_counts_shells: false,
    spawns_newest: true,
    rolls_back: true,
    keeps_replaced: true,
    toast_checks_version: true,
    spawn_takes_lock: true,
    stop_hangs_up: true,
    service: false,
    service_restarts_clean_exit: false,
    service_follows_swap: true,
    service_off_stops: false,
    service_off_only_when_idle: false,
    frees_lock_first: true,
    waits_for_older_runs: true,
    slow_start: false,
    slow_triggers_fallback: false,
    desktops: 2,
};

const FIXED_WITH_SERVICE: Consts = Consts {
    service: true,
    service_off_stops: true,
    service_off_only_when_idle: true,
    ..FIXED
};

const SHIPPED: Consts = Consts {
    stops_only_when_idle: false,
    spawns_newest: false,
    rolls_back: false,
    keeps_replaced: false,
    toast_checks_version: false,
    frees_lock_first: false,
    waits_for_older_runs: false,
    ..FIXED
};

const EVERY_RULE: &[&str] = &[
    "TypeOK",
    "NoSwapUnderWork",
    "NoSwapUnderPtys",
    "NoEvictLoop",
    "OneServer",
    "NoDeadSwap",
    "NoDeadRestart",
    "AttachedIsLive",
    "NoRevert",
    "HonestToast",
    "NoGitClash",
    "NoFalseFailure",
    "AlwaysComesBack",
];

const WITHOUT_SHELLS: &[&str] = &[
    "TypeOK",
    "NoSwapUnderWork",
    "NoEvictLoop",
    "OneServer",
    "NoDeadSwap",
    "NoDeadRestart",
    "AttachedIsLive",
    "NoRevert",
    "HonestToast",
    "NoGitClash",
    "NoFalseFailure",
    "AlwaysComesBack",
];

fn config(name: &'static str, rules: &'static [&'static str], consts: Consts) -> Box<dyn Check> {
    Box::new(Config::<ServerSwitchOver> {
        name,
        consts,
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config(
            "fixed-badnew",
            WITHOUT_SHELLS,
            Consts {
                newer_binary: NewerBinary::CannotRun,
                desktops: 1,
                ..FIXED
            },
        ),
        config(
            "fixed-badremote",
            WITHOUT_SHELLS,
            Consts {
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                remote: true,
                ..FIXED
            },
        ),
        config(
            "fixed-badserve",
            WITHOUT_SHELLS,
            Consts {
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                ..FIXED
            },
        ),
        config("fixed-local", EVERY_RULE, FIXED),
        config(
            "fixed-remote",
            EVERY_RULE,
            Consts {
                remote: true,
                ..FIXED
            },
        ),
        config(
            "fixed-svcbadremote",
            WITHOUT_SHELLS,
            Consts {
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                remote: true,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "fixed-svcbadserve",
            WITHOUT_SHELLS,
            Consts {
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "fixed-slowlocal",
            WITHOUT_SHELLS,
            Consts {
                slow_start: true,
                desktops: 1,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "fixed-slowremote",
            WITHOUT_SHELLS,
            Consts {
                remote: true,
                slow_start: true,
                desktops: 1,
                ..FIXED_WITH_SERVICE
            },
        ),
        config("fixed-svclocal", EVERY_RULE, FIXED_WITH_SERVICE),
        config(
            "fixed-svcremote",
            EVERY_RULE,
            Consts {
                remote: true,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "fixed-remotetoooldbad",
            EVERY_RULE,
            Consts {
                first_release: Release::TooOld,
                newer_binary: NewerBinary::CannotServe,
                remote: true,
                desktops: 1,
                ..FIXED
            },
        ),
        config(
            "fixed-tooold",
            EVERY_RULE,
            Consts {
                first_release: Release::TooOld,
                desktops: 1,
                ..FIXED
            },
        ),
        config(
            "fixed-toooldbad",
            EVERY_RULE,
            Consts {
                first_release: Release::TooOld,
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                ..FIXED
            },
        ),
        config(
            "mut-nokeep",
            WITHOUT_SHELLS,
            Consts {
                keeps_replaced: false,
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                ..FIXED
            },
        ),
        config(
            "mut-nolock",
            &["TypeOK", "OneServer"],
            Consts {
                idle_counts_shells: true,
                spawn_takes_lock: false,
                ..FIXED
            },
        ),
        config(
            "mut-nowait",
            &["TypeOK", "OneServer", "NoGitClash"],
            Consts {
                waits_for_older_runs: false,
                ..FIXED
            },
        ),
        config(
            "mut-relay",
            &["TypeOK", "AttachedIsLive", "AlwaysComesBack"],
            Consts {
                remote: true,
                idle_counts_shells: true,
                stop_hangs_up: false,
                ..FIXED
            },
        ),
        config(
            "mut-slowlocal",
            WITHOUT_SHELLS,
            Consts {
                slow_start: true,
                slow_triggers_fallback: true,
                desktops: 1,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "mut-slowremote",
            WITHOUT_SHELLS,
            Consts {
                remote: true,
                slow_start: true,
                slow_triggers_fallback: true,
                desktops: 1,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "mut-svcoffnow",
            EVERY_RULE,
            Consts {
                service_off_only_when_idle: false,
                ..FIXED_WITH_SERVICE
            },
        ),
        config(
            "mut-svcpinned",
            EVERY_RULE,
            Consts {
                service: true,
                service_follows_swap: false,
                ..FIXED
            },
        ),
        config(
            "mut-svcrace",
            EVERY_RULE,
            Consts {
                service: true,
                service_restarts_clean_exit: true,
                service_follows_swap: false,
                ..FIXED
            },
        ),
        config(
            "shipped-badnew",
            WITHOUT_SHELLS,
            Consts {
                newer_binary: NewerBinary::CannotRun,
                desktops: 1,
                ..SHIPPED
            },
        ),
        config("shipped-local", EVERY_RULE, SHIPPED),
        config(
            "shipped-remote",
            EVERY_RULE,
            Consts {
                remote: true,
                ..SHIPPED
            },
        ),
        config(
            "shipped-tooold",
            EVERY_RULE,
            Consts {
                first_release: Release::TooOld,
                stops_only_when_idle: true,
                idle_counts_shells: true,
                desktops: 1,
                ..SHIPPED
            },
        ),
        config(
            "shipped-toooldbad",
            EVERY_RULE,
            Consts {
                first_release: Release::TooOld,
                stops_only_when_idle: true,
                idle_counts_shells: true,
                newer_binary: NewerBinary::CannotServe,
                desktops: 1,
                ..SHIPPED
            },
        ),
    ]
}
