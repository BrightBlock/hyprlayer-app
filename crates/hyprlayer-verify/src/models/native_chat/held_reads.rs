use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Fixed,
    EchoReleasesTheCopy,
    LastTryWritesOrLaunches,
    RestartDropsWhatIsHeld,
    LeavingHarnessFailsTheSend,
    RepeatedEchoIsStored,
    CutMessageIsKept,
    WaitOutlastsTheServer,
    ReportResumesAStoppedSession,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    server_stops_before_storing_reads: bool,
    max_launches: u8,
    max_exits: u8,
    max_relaunches: u8,
    max_stops: u8,
    max_kills: u8,
    max_server_stops: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Item {
    #[default]
    Message,
    Report,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Server {
    Up,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Harness {
    None,
    Up,
    Leaving,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Status {
    #[default]
    New,
    TryingAgain,
    Sent,
    Refused,
    GoneTwice,
    Denied,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Event {
    #[default]
    TurnStopped,
    Echo(Item),
    Read(Item),
    ExitedItself,
    Detached,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Passage {
    status: Status,
    shown: bool,
    held: bool,
    resent: bool,
    rows: u8,
    reads: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeldReads {
    server: Server,
    harness: Harness,
    pipe: Seq<Item, 3>,
    bus: Seq<Event, 10>,
    message: Passage,
    report: Passage,
    sender_told: bool,
    message_cut: bool,
    report_given_up: bool,
    report_waits: bool,
    person_stopped: bool,
    stop_stands: bool,
    woke_stopped: bool,
    relaunching: bool,
    sweeping: bool,
    cut_again: bool,
    wrote_late: bool,
    launches: u8,
    exits: u8,
    relaunches: u8,
    stops: u8,
    kills: u8,
    server_stops: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Send(Item),
    Revive,
    LastTry,
    RefusedAsItStops,
    ClaudeReads,
    Relay,
    Exit,
    Stop,
    PersonKills,
    PersonResumes,
    Relaunch,
    Relaunched,
    ServerStops,
    ServerRestarts,
    Sweep,
    Done,
}

impl Status {
    fn unsettled(self) -> bool {
        matches!(self, Self::New | Self::TryingAgain)
    }
}

impl Passage {
    fn was_read_if_sent(&self) -> bool {
        self.status != Status::Sent || self.reads > 0
    }
}

impl HeldReads {
    fn of(&self, item: Item) -> &Passage {
        match item {
            Item::Message => &self.message,
            Item::Report => &self.report,
        }
    }

    fn of_mut(&mut self, item: Item) -> &mut Passage {
        match item {
            Item::Message => &mut self.message,
            Item::Report => &mut self.report,
        }
    }

    fn both(&self) -> [&Passage; 2] {
        [&self.message, &self.report]
    }

    fn both_mut(&mut self) -> [&mut Passage; 2] {
        [&mut self.message, &mut self.report]
    }

    fn can_launch(&self, consts: &Consts) -> bool {
        self.launches < consts.max_launches && !self.person_stopped
    }

    fn settled_server(&self) -> bool {
        self.server == Server::Up && !self.relaunching && !self.sweeping
    }

    fn is_quiet(&self) -> bool {
        self.settled_server()
            && self.bus.is_empty()
            && self.harness != Harness::Leaving
            && self.pipe.is_empty()
            && self
                .both()
                .iter()
                .all(|item| item.status != Status::TryingAgain)
    }

    fn message_accounted_for(&self) -> bool {
        self.message.was_read_if_sent()
            || self.sender_told
            || self.message_cut
            || (self.message.held && self.harness == Harness::None && self.person_stopped)
    }

    fn report_accounted_for(&self) -> bool {
        self.report.was_read_if_sent()
            || self.report_given_up
            || (self.report.held
                && self.harness == Harness::None
                && (self.person_stopped || self.report_waits))
    }

    fn write(&mut self, item: Item) {
        if self.pipe.is_empty() {
            self.of_mut(item).shown = true;
            self.bus.push(Event::Echo(item));
        }
        self.pipe.push(item);
    }

    fn launch(&mut self) {
        self.launches += 1;
        self.harness = Harness::Up;
        self.relaunching = false;
        self.report_waits = false;
        self.cut_again |= self.message.held && !self.message.resent && self.message_cut;
        self.sender_told |= self.message.held && self.message.resent;
        self.report_given_up |= self.report.held && self.report.resent;
        self.pipe.clear();
        self.bus.clear();
        for item in self.both_mut() {
            item.shown = false;
        }
        for item in [Item::Message, Item::Report] {
            let passage = self.of_mut(item);
            let again = passage.held && !passage.resent;
            passage.resent |= passage.held;
            passage.held = again;
            if again {
                self.write(item);
            }
        }
    }

    fn end_harness(&mut self, how: Event) {
        self.harness = Harness::Leaving;
        self.pipe.clear();
        for item in self.both_mut() {
            item.shown = false;
        }
        self.bus.push(how);
    }

    fn send(&mut self, consts: &Consts, item: Item) -> Option<()> {
        let status = self.of(item).status;
        if !self.settled_server() || !status.unsettled() {
            return None;
        }
        self.of_mut(item).status = match (self.harness, status) {
            (Harness::Up, _) => {
                self.write(item);
                self.of_mut(item).held = true;
                Status::Sent
            }
            (Harness::Leaving, Status::New) => match consts.design {
                Design::LeavingHarnessFailsTheSend => Status::Refused,
                _ => Status::TryingAgain,
            },
            (Harness::Leaving, _) => Status::GoneTwice,
            (Harness::None, _) if !self.can_launch(consts) => Status::Denied,
            (Harness::None, _) => return None,
        };
        Some(())
    }

    fn last_try(&mut self, consts: &Consts) -> Option<()> {
        let status = self.report.status;
        let waits_on = consts.design == Design::WaitOutlastsTheServer
            && status == Status::TryingAgain
            && self.harness == Harness::Leaving;
        if self.server != Server::Stopping || !status.unsettled() || waits_on {
            return None;
        }
        self.report.status = Status::Sent;
        self.report.held = true;
        if consts.design == Design::LastTryWritesOrLaunches {
            match self.harness {
                Harness::Up => {
                    self.write(Item::Report);
                    self.wrote_late = true;
                }
                Harness::None => self.wrote_late |= self.can_launch(consts),
                Harness::Leaving => {}
            }
        }
        Some(())
    }

    fn claude_reads(&mut self) -> Option<()> {
        if self.harness != Harness::Up {
            return None;
        }
        let item = self.pipe.pop()?;
        let was_cut = item == Item::Message && self.message_cut;
        let passage = self.of_mut(item);
        passage.reads += 1;
        let was_shown = std::mem::take(&mut passage.shown);
        if !was_shown && !was_cut {
            self.bus.push(Event::Echo(item));
        }
        self.bus.push(Event::Read(item));
        Some(())
    }

    fn relay(&mut self, consts: &Consts) -> Option<()> {
        match self.bus.pop()? {
            Event::Echo(item) => {
                let stores_repeats = consts.design == Design::RepeatedEchoIsStored;
                let passage = self.of_mut(item);
                let repeat = !stores_repeats && passage.resent && passage.rows > 0;
                passage.held &= consts.design != Design::EchoReleasesTheCopy;
                if !repeat {
                    passage.rows += 1;
                    self.stop_stands &= item != Item::Message;
                }
            }
            Event::Read(item) => self.of_mut(item).held = false,
            Event::TurnStopped => self.stop_stands = true,
            Event::ExitedItself => {
                self.harness = Harness::None;
                self.sender_told |= std::mem::take(&mut self.message.held);
                self.report_waits = self.report.held;
            }
            Event::Detached => self.harness = Harness::None,
        }
        Some(())
    }

    fn stop(&mut self, consts: &Consts) {
        self.stops += 1;
        self.message_cut |= self.message.shown;
        if consts.design != Design::CutMessageIsKept && std::mem::take(&mut self.message.shown) {
            self.bus.push(Event::Read(Item::Message));
        }
        self.bus.push(Event::TurnStopped);
    }

    fn server_restarts(&mut self, consts: &Consts) -> Option<()> {
        let trying_again = |item: &&Passage| item.status == Status::TryingAgain;
        let waited_out =
            consts.design == Design::WaitOutlastsTheServer || !self.both().iter().any(trying_again);
        let unstored = |event: &Event| matches!(event, Event::Read(_) | Event::TurnStopped);
        let stored = consts.server_stops_before_storing_reads || !self.bus.iter().any(unstored);
        if self.server != Server::Stopping || !waited_out || !stored {
            return None;
        }
        if self.message.status == Status::TryingAgain {
            self.message.status = Status::Denied;
        }
        if self.report.status == Status::TryingAgain {
            self.report.status = Status::Sent;
        }
        self.server = Server::Up;
        self.harness = Harness::None;
        self.pipe.clear();
        self.bus.clear();
        for item in self.both_mut() {
            item.shown = false;
        }
        self.sweeping = true;
        self.report_waits = false;
        Some(())
    }

    fn sweep(&mut self, consts: &Consts) {
        let drops = consts.design == Design::RestartDropsWhatIsHeld;
        let report_resumes = self.report.held
            && (!self.stop_stands || consts.design == Design::ReportResumesAStoppedSession);
        let resumes = (self.message.held || report_resumes) && self.can_launch(consts);
        self.sweeping = false;
        self.woke_stopped |= resumes && self.stop_stands && !self.message.held;
        if resumes && !drops {
            self.launch();
            return;
        }
        self.sender_told |= std::mem::take(&mut self.message.held);
        self.report_waits = self.report.held && !self.person_stopped && !drops;
        self.report.held &= !drops;
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let running = self.server == Server::Up && self.harness == Harness::Up;
        let down = self.settled_server() && self.harness == Harness::None;
        let launches_left = self.launches < consts.max_launches;
        match action {
            Action::Send(item) => self.send(consts, item)?,
            Action::Revive => {
                let wanted = self.both().iter().any(|item| item.status.unsettled());
                (down && wanted && self.can_launch(consts)).then(|| self.launch())?;
            }
            Action::LastTry => self.last_try(consts)?,
            Action::RefusedAsItStops => {
                let waits = self.message.status == Status::TryingAgain;
                (self.server == Server::Stopping && waits)
                    .then(|| self.message.status = Status::Denied)?;
            }
            Action::ClaudeReads => self.claude_reads()?,
            Action::Relay => self.relay(consts)?,
            Action::Exit if running && self.exits < consts.max_exits => {
                self.exits += 1;
                self.end_harness(Event::ExitedItself);
            }
            Action::Stop if running && self.stops < consts.max_stops => self.stop(consts),
            Action::PersonKills if running && self.kills < consts.max_kills => {
                self.kills += 1;
                self.person_stopped = true;
                self.end_harness(Event::ExitedItself);
            }
            Action::PersonResumes
                if down && launches_left && (self.person_stopped || self.report_waits) =>
            {
                self.person_stopped = false;
                self.launch();
            }
            Action::Relaunch
                if running && launches_left && self.relaunches < consts.max_relaunches =>
            {
                self.relaunches += 1;
                self.relaunching = true;
                self.end_harness(Event::Detached);
            }
            Action::Relaunched
                if self.server == Server::Up
                    && self.relaunching
                    && self.harness == Harness::None =>
            {
                self.launch();
            }
            Action::ServerStops
                if self.settled_server() && self.server_stops < consts.max_server_stops =>
            {
                self.server = Server::Stopping;
                self.server_stops += 1;
            }
            Action::ServerRestarts => self.server_restarts(consts)?,
            Action::Sweep if self.sweeping => self.sweep(consts),
            Action::Done if self.is_quiet() => {}
            _ => return None,
        }
        Some(())
    }
}

impl Model for HeldReads {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| (1..=c.max_launches).contains(&s.launches),
        },
        Rule {
            name: "ReadOrTold",
            means: "Once nothing is in flight, a message or report a send accepted was read, its sender heard that it was not, a Stop cut its turn, or it waits for the session's next launch.",
            holds: |s, _| !s.is_quiet() || (s.message_accounted_for() && s.report_accounted_for()),
        },
        Rule {
            name: "ReadOnce",
            means: "No harness, this one or the next, reads it a second time.",
            holds: |s, _| s.both().iter().all(|item| item.reads <= 1),
        },
        Rule {
            name: "ShownOnce",
            means: "The transcript shows it once, however often it is given.",
            holds: |s, _| s.both().iter().all(|item| item.rows <= 1),
        },
        Rule {
            name: "NotRefused",
            means: "No send fails because the harness was on its way out.",
            holds: |s, _| s.both().iter().all(|item| item.status != Status::Refused),
        },
        Rule {
            name: "CutStaysCut",
            means: "A message whose turn a Stop cut is not given to a later harness.",
            holds: |s, _| !s.cut_again,
        },
        Rule {
            name: "StoppedStaysDown",
            means: "Nothing but the person resumes a session a person ended.",
            holds: |s, _| !s.person_stopped || s.harness != Harness::Up,
        },
        Rule {
            name: "NoReportWakesStopped",
            means: "A restart doesn't resume a session for a report alone while a Stop of its last turn stands.",
            holds: |s, _| !s.woke_stopped,
        },
        Rule {
            name: "StoppingWritesNothing",
            means: "While the server stops, no report is written to a session or relaunches one.",
            holds: |s, _| !s.wrote_late,
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        vec![Self {
            server: Server::Up,
            harness: Harness::Up,
            pipe: Seq::default(),
            bus: Seq::default(),
            message: Passage::default(),
            report: Passage::default(),
            sender_told: false,
            message_cut: false,
            report_given_up: false,
            report_waits: false,
            person_stopped: false,
            stop_stands: false,
            woke_stopped: false,
            relaunching: false,
            sweeping: false,
            cut_again: false,
            wrote_late: false,
            launches: 1,
            exits: 0,
            relaunches: 0,
            stops: 0,
            kills: 0,
            server_stops: 0,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend([
            Action::Send(Item::Message),
            Action::Send(Item::Report),
            Action::Revive,
            Action::LastTry,
            Action::RefusedAsItStops,
            Action::ClaudeReads,
            Action::Relay,
            Action::Exit,
            Action::Stop,
            Action::PersonKills,
            Action::PersonResumes,
            Action::Relaunch,
            Action::Relaunched,
            Action::ServerStops,
            Action::ServerRestarts,
            Action::Sweep,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        (next != *self || matches!(action, Action::Done)).then_some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Send(Item::Message) => "the agent's message is sent to the session",
            Action::Send(Item::Report) => "the child's report is sent to the session",
            Action::Revive => "the send resumes the session",
            Action::LastTry => "the child's report is raised as the server stops",
            Action::RefusedAsItStops => "the agent hears that the server is stopping",
            Action::ClaudeReads => "claude reads what it was given",
            Action::Relay => "the server stores the event",
            Action::Exit => "claude exits",
            Action::Stop => "someone presses stop",
            Action::PersonKills => "you end the session",
            Action::PersonResumes => "you resume the session",
            Action::Relaunch => "the session is restarted",
            Action::Relaunched => "the new claude starts",
            Action::ServerStops => "the server begins to stop",
            Action::ServerRestarts => "the server is gone, and a new one starts",
            Action::Sweep => "the new server resumes a session it still keeps something for",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let server = match self.server {
            Server::Up => "",
            Server::Stopping => "the server is stopping, ",
        };
        let claude = match (self.harness, self.person_stopped) {
            (Harness::Up, _) => "claude is up",
            (Harness::Leaving, _) => "claude is on its way out",
            (Harness::None, true) => "you stopped the session",
            (Harness::None, false) => "no claude runs",
        };
        let held = match (self.message.held, self.report.held) {
            (true, true) => "the agent's message and the child's report",
            (true, false) => "the agent's message",
            (false, true) => "the child's report",
            (false, false) => "nothing",
        };
        format!("{server}{claude}, the server keeps {held}")
    }
}

fn config(name: &'static str, design: Design) -> Config<HeldReads> {
    Config {
        name,
        consts: Consts {
            design,
            server_stops_before_storing_reads: false,
            max_launches: 4,
            max_exits: 1,
            max_relaunches: 1,
            max_stops: 1,
            max_kills: 1,
            max_server_stops: 1,
        },
        rules: &[
            "TypeOK",
            "ReadOrTold",
            "ReadOnce",
            "ShownOnce",
            "NotRefused",
            "CutStaysCut",
            "StoppedStaysDown",
            "NoReportWakesStopped",
            "StoppingWritesNothing",
        ],
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let mut late_reads = config("HeldReads-latestop", Design::Fixed);
    late_reads.consts.server_stops_before_storing_reads = true;
    [
        config("HeldReads", Design::Fixed),
        config("HeldReads-echo", Design::EchoReleasesTheCopy),
        config("HeldReads-lasttry", Design::LastTryWritesOrLaunches),
        config("HeldReads-sweep", Design::RestartDropsWhatIsHeld),
        config("HeldReads-refuse", Design::LeavingHarnessFailsTheSend),
        config("HeldReads-store", Design::RepeatedEchoIsStored),
        config("HeldReads-cut", Design::CutMessageIsKept),
        config("HeldReads-wait", Design::WaitOutlastsTheServer),
        config("HeldReads-stopped", Design::ReportResumesAStoppedSession),
        late_reads,
    ]
    .map(|config| -> Box<dyn Check> { Box::new(config) })
    .into()
}
