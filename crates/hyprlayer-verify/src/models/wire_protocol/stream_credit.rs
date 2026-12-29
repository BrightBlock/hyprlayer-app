use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

const FRAMES: usize = 6;
const MESSAGES: usize = FRAMES + 1;

#[derive(Debug)]
pub struct Consts {
    window: i16,
    announced: u8,
    sizes: &'static [u8],
    max_frames: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Preparing,
    Spawning,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Entry {
    None,
    Reserved,
    ReservedCancelled,
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Forwarder {
    Unborn,
    Running,
    Pushing,
    Aborting,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Inbox {
    None,
    Open,
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Receiver {
    None,
    Alive,
    Dropped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum ToClient {
    #[default]
    Response,
    Frame(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum ToServer {
    #[default]
    Cancel,
    Credit(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamCredit {
    phase: Phase,
    entry: Entry,
    forwarder: Forwarder,
    credit: i16,
    sent: u8,
    to_client: Seq<ToClient, MESSAGES>,
    to_server: Seq<ToServer, MESSAGES>,
    inbox: Inbox,
    receiver: Receiver,
    unread: Seq<u8, FRAMES>,
    owed: u8,
    cancel_read: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    SrvRespond,
    SrvSpawn,
    SrvReady,
    SrvPush(u8),
    SrvSourceEnds,
    SrvReadCredit,
    SrvReadCancel,
    CliReadResp,
    CliReadData,
    CliRecv,
    CliDrop,
    Done,
}

impl Consts {
    fn batch(&self) -> u8 {
        (self.announced / 4).max(1)
    }
}

impl ToClient {
    fn frame_bytes(self) -> Option<u8> {
        match self {
            Self::Response => None,
            Self::Frame(bytes) => Some(bytes),
        }
    }
}

impl ToServer {
    fn credit_bytes(self) -> Option<u8> {
        match self {
            Self::Cancel => None,
            Self::Credit(bytes) => Some(bytes),
        }
    }
}

fn total(bytes: impl Iterator<Item = u8>) -> i16 {
    bytes.map(i16::from).sum()
}

impl StreamCredit {
    fn read_cancel(&mut self) {
        self.cancel_read = true;
        match self.entry {
            Entry::Reserved => self.entry = Entry::ReservedCancelled,
            Entry::Open => {
                self.entry = Entry::None;
                self.forwarder = match self.forwarder {
                    Forwarder::Running => Forwarder::Done,
                    Forwarder::Pushing => Forwarder::Aborting,
                    other => other,
                };
            }
            Entry::None | Entry::ReservedCancelled => {}
        }
    }

    fn receive(&mut self, bytes: u8) {
        match (self.inbox, self.receiver) {
            (Inbox::Open, Receiver::Alive) => self.unread.push(bytes),
            (Inbox::Open, _) => self.inbox = Inbox::Removed,
            _ => {}
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::SrvRespond => {
                self.entry = Entry::Reserved;
                self.to_client.push(ToClient::Response);
                self.phase = Phase::Spawning;
            }
            Action::SrvSpawn => {
                self.phase = Phase::Finished;
                if self.entry == Entry::ReservedCancelled {
                    self.entry = Entry::None;
                } else {
                    self.entry = Entry::Open;
                    self.forwarder = Forwarder::Running;
                    self.credit = consts.window;
                }
            }
            Action::SrvReady => {
                if self.credit < 1 || self.sent >= consts.max_frames {
                    return None;
                }
                self.forwarder = Forwarder::Pushing;
            }
            Action::SrvPush(bytes) => {
                self.credit -= i16::from(bytes);
                self.sent += 1;
                self.to_client.push(ToClient::Frame(bytes));
                self.forwarder = match self.forwarder {
                    Forwarder::Aborting => Forwarder::Done,
                    _ => Forwarder::Running,
                };
            }
            Action::SrvSourceEnds => {
                self.forwarder = Forwarder::Done;
                if self.entry == Entry::Open {
                    self.entry = Entry::None;
                }
            }
            Action::SrvReadCredit => {
                let bytes = self.to_server.first()?.credit_bytes()?;
                self.to_server.pop();
                if self.entry == Entry::Open {
                    self.credit += i16::from(bytes);
                }
            }
            Action::SrvReadCancel => {
                self.to_server
                    .first()
                    .filter(|message| *message == ToServer::Cancel)?;
                self.to_server.pop();
                self.read_cancel();
            }
            Action::CliReadResp => {
                self.to_client
                    .first()
                    .filter(|message| *message == ToClient::Response)?;
                self.to_client.pop();
                self.inbox = Inbox::Open;
                self.receiver = Receiver::Alive;
            }
            Action::CliReadData => {
                let bytes = self.to_client.first()?.frame_bytes()?;
                self.to_client.pop();
                self.receive(bytes);
            }
            Action::CliRecv => {
                let due = self.owed + self.unread.pop()?;
                if due >= consts.batch() {
                    self.to_server.push(ToServer::Credit(due));
                    self.owed = 0;
                } else {
                    self.owed = due;
                }
            }
            Action::CliDrop => {
                self.receiver = Receiver::Dropped;
                self.unread.clear();
                self.owed = 0;
                self.to_server.push(ToServer::Cancel);
            }
            Action::Done => {
                if !self.is_over() {
                    return None;
                }
            }
        }
        Some(())
    }

    fn is_over(&self) -> bool {
        self.phase == Phase::Finished
            && matches!(self.forwarder, Forwarder::Unborn | Forwarder::Done)
            && self.receiver == Receiver::Dropped
            && self.to_client.is_empty()
            && self.to_server.is_empty()
    }

    fn frames_in_flight(&self) -> impl Iterator<Item = u8> {
        self.to_client
            .iter()
            .filter_map(|message| message.frame_bytes())
    }

    fn credit_in_flight(&self) -> impl Iterator<Item = u8> {
        self.to_server
            .iter()
            .filter_map(|message| message.credit_bytes())
    }

    fn everything_sent_was_read(&self) -> bool {
        self.frames_in_flight().next().is_none()
            && self.unread.is_empty()
            && self.credit_in_flight().next().is_none()
    }

    fn has_more_to_send(&self, consts: &Consts) -> bool {
        self.entry == Entry::Open
            && self.forwarder == Forwarder::Running
            && self.receiver == Receiver::Alive
            && self.sent < consts.max_frames
    }

    fn window_accounted_for(&self) -> i16 {
        self.credit
            + total(self.frames_in_flight())
            + total(self.unread.iter().copied())
            + i16::from(self.owed)
            + total(self.credit_in_flight())
    }

    fn server_can_send_nothing_more(&self) -> bool {
        self.forwarder == Forwarder::Done
            || (self.phase == Phase::Finished && self.forwarder == Forwarder::Unborn)
    }
}

impl Model for StreamCredit {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| s.sent <= c.max_frames,
        },
        Rule {
            name: "NoStall",
            means: "While a stream is open and you keep reading it, the server has credit once everything it sent has been read.",
            holds: |s, c| !(s.has_more_to_send(c) && s.everything_sent_was_read()) || s.credit >= 1,
        },
        Rule {
            name: "CreditBalance",
            means: "While a stream is open and read, the server's credit and every byte not yet returned to it add up to the window.",
            holds: |s, c| {
                !(s.entry == Entry::Open && s.receiver == Receiver::Alive)
                    || s.window_accounted_for() == c.window
            },
        },
        Rule {
            name: "CancelLeaksNoCredit",
            means: "Once the server has read a cancel, no registry entry holds the stream's credit and no forwarder waits for more.",
            holds: |s, _| {
                !s.cancel_read
                    || (s.entry != Entry::Open
                        && matches!(
                            s.forwarder,
                            Forwarder::Unborn | Forwarder::Aborting | Forwarder::Done
                        ))
            },
        },
        Rule {
            name: "CancelReleasesInbox",
            means: "Once you have dropped a stream and the server can send nothing more for it, the client holds no inbox for it.",
            holds: |s, _| {
                !(s.receiver == Receiver::Dropped
                    && s.server_can_send_nothing_more()
                    && s.frames_in_flight().next().is_none())
                    || s.inbox != Inbox::Open
            },
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(
            usize::from(consts.max_frames) <= FRAMES,
            "each frame needs a place on the wire"
        );
        vec![Self {
            phase: Phase::Preparing,
            entry: Entry::None,
            forwarder: Forwarder::Unborn,
            credit: 0,
            sent: 0,
            to_client: Seq::default(),
            to_server: Seq::default(),
            inbox: Inbox::None,
            receiver: Receiver::None,
            unread: Seq::default(),
            owed: 0,
            cancel_read: false,
        }]
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        match self.phase {
            Phase::Preparing => out.push(Action::SrvRespond),
            Phase::Spawning => out.push(Action::SrvSpawn),
            Phase::Finished => {}
        }
        match self.forwarder {
            Forwarder::Running => out.extend([Action::SrvReady, Action::SrvSourceEnds]),
            Forwarder::Pushing | Forwarder::Aborting => {
                out.extend(consts.sizes.iter().copied().map(Action::SrvPush));
            }
            Forwarder::Unborn | Forwarder::Done => {}
        }
        if self.receiver == Receiver::Alive {
            out.extend([Action::CliRecv, Action::CliDrop]);
        }
        out.extend([
            Action::SrvReadCredit,
            Action::SrvReadCancel,
            Action::CliReadResp,
            Action::CliReadData,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::SrvRespond => "the server answers with the stream id",
            Action::SrvSpawn => "the server starts forwarding",
            Action::SrvReady => "the server has credit for a frame",
            Action::SrvPush(_) => "the server sends a frame",
            Action::SrvSourceEnds => "the source ends",
            Action::SrvReadCredit => "the server reads your credit",
            Action::SrvReadCancel => "the server reads your cancel",
            Action::CliReadResp => "the answer arrives",
            Action::CliReadData => "a frame arrives",
            Action::CliRecv => "you read a frame",
            Action::CliDrop => "you stop reading",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let server = match (self.entry, self.forwarder) {
            (Entry::Open, _) if self.credit >= 1 => "server streaming",
            (Entry::Open, _) => "server waiting for credit",
            (_, Forwarder::Aborting) => "server finishing its last frame",
            (Entry::None, Forwarder::Unborn) => "server preparing",
            (Entry::Reserved | Entry::ReservedCancelled, _) => "server about to start",
            (Entry::None, _) => "server stopped",
        };
        let client = match (self.receiver, self.inbox) {
            (Receiver::Alive, _) => "you are reading",
            (Receiver::Dropped, Inbox::Open) => "you stopped; the inbox is still held",
            (Receiver::Dropped, _) => "you stopped",
            (Receiver::None, _) => "waiting for the answer",
        };
        format!("{server}, {client}")
    }
}

pub fn check() -> Box<dyn Check> {
    Box::new(Config::<StreamCredit> {
        name: "StreamCredit",
        consts: Consts {
            window: 8,
            announced: 8,
            sizes: &[1, 3, 9],
            max_frames: 6,
        },
        rules: &[
            "TypeOK",
            "NoStall",
            "CreditBalance",
            "CancelLeaksNoCredit",
            "CancelReleasesInbox",
        ],
    })
}
