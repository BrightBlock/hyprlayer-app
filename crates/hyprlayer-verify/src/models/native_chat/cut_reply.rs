use crate::check::{Check, Config, Model, Rule};
use crate::kit::Seq;

const REPLIES: usize = 3;
const DELTAS: usize = 3;

#[derive(Debug)]
pub struct Consts {
    replies: u8,
    deltas: u8,
    max_deaths: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Server {
    Up,
    Stopping,
    Down,
    Starting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Claude,
    Codex,
    OpenCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Piece {
    reply: u8,
    end: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Stored {
    reply: u8,
    deltas: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Promise {
    held: u8,
    owed: u8,
    due: u8,
    let_go: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CutReply {
    server: Server,
    kind: Kind,
    harness: bool,
    turn: bool,
    gone: bool,
    doomed: bool,
    in_turn: bool,
    unopened: bool,
    reply: u8,
    sent: u8,
    queued: u8,
    got: u8,
    rewound: bool,
    saved: u8,
    pieces: [Option<Piece>; DELTAS],
    log: Seq<Stored, 8>,
    deaths: u8,
    promises: [Promise; REPLIES],
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Begins {
        asked: bool,
    },
    Delta,
    ActorReads,
    SaveDue,
    Ends,
    TurnEnds {
        told: bool,
    },
    HarnessExits,
    Resumes,
    Rewinds,
    RewindsLive {
        carried_out: bool,
        cuts_the_log: bool,
    },
    Killed,
    Stops,
    StoppedExit,
    StopSaves,
    Starts,
    Settles,
    Done,
}

impl CutReply {
    fn is_up(&self) -> bool {
        self.server == Server::Up
    }

    fn writing(&self, consts: &Consts) -> bool {
        self.reply <= consts.replies
    }

    fn promise(&mut self, reply: u8) -> &mut Promise {
        &mut self.promises[usize::from(reply) - 1]
    }

    fn drop_pieces(&mut self) {
        self.pieces = [None; DELTAS];
    }

    fn save(&mut self) {
        let (reply, got, saved) = (self.reply, self.got, self.saved);
        if got != saved {
            self.pieces[usize::from(saved)] = Some(Piece { reply, end: got });
        }
        let held = &mut self.promise(reply).held;
        *held = got.max(*held);
    }

    fn next_reply(&mut self) {
        self.reply += 1;
        self.sent = 0;
        self.queued = 0;
        self.got = 0;
        self.saved = 0;
    }

    fn leave_reply(&mut self) {
        if self.sent > 0 {
            self.next_reply();
        }
    }

    fn no_turn(&mut self) {
        self.turn = false;
        self.gone = false;
        self.doomed = false;
        self.in_turn = false;
        self.unopened = false;
    }

    fn store(&mut self, deltas: u8) {
        let reply = self.reply;
        self.log.push(Stored { reply, deltas });
        self.drop_pieces();
        self.promise(reply).held = deltas;
    }

    fn begins(&mut self, asked: bool) {
        self.turn = true;
        self.gone = false;
        self.in_turn = asked;
        self.unopened = !asked && (self.unopened || self.kind == Kind::Claude);
        self.rewound &= !asked && self.kind != Kind::Claude;
    }

    fn ends(&mut self, consts: &Consts) {
        if !self.rewound {
            self.store(consts.deltas);
            self.in_turn = true;
            self.unopened = false;
        }
        if self.gone {
            self.promise(self.reply).let_go = true;
        } else {
            self.promise(self.reply).due = consts.deltas;
        }
        self.next_reply();
    }

    fn turn_ends(&mut self, told: bool) {
        self.turn = false;
        self.gone &= self.doomed;
        if told {
            self.rewound = false;
            self.in_turn = false;
            self.unopened = false;
            self.drop_pieces();
        }
        if self.sent > 0 {
            self.promise(self.reply).let_go = true;
            self.next_reply();
        }
    }

    fn harness_exits(&mut self) {
        if self.got > 0 {
            self.store(self.got);
        }
        if self.sent > 0 {
            let (sent, gone) = (self.sent, self.gone);
            let promise = self.promise(self.reply);
            if gone {
                promise.let_go = true;
            } else {
                promise.due = sent;
            }
        }
        self.leave_reply();
        self.harness = false;
        self.rewound = false;
        self.no_turn();
    }

    fn cut_the_log(&mut self) -> Option<()> {
        let last = self.log.last()?;
        self.log.remove(self.log.len() - 1);
        self.promise(last.reply).let_go = true;
        Some(())
    }

    fn owes_words(&self, carried_out: bool) -> bool {
        self.in_turn
            || self.got + self.queued > 0
            || !carried_out
            || match self.kind {
                Kind::Claude => self.unopened,
                Kind::Codex => self.turn,
                Kind::OpenCode => false,
            }
    }

    fn rewinds_live(&mut self, carried_out: bool, cuts_the_log: bool) -> Option<()> {
        self.rewound |= self.owes_words(carried_out);
        if cuts_the_log {
            self.cut_the_log()?;
        }
        if self.sent > 0 {
            self.promise(self.reply).let_go = true;
        }
        self.drop_pieces();
        self.gone = self.turn || !carried_out;
        self.doomed = !carried_out;
        self.in_turn = false;
        self.unopened = false;
        self.got = 0;
        self.saved = 0;
        self.queued = 0;
        Some(())
    }

    fn killed(&mut self, consts: &Consts) {
        if self.server == Server::Stopping && self.writing(consts) {
            self.promise(self.reply).owed = 0;
        }
        self.server = Server::Down;
        self.deaths += 1;
        self.harness = false;
        self.rewound = false;
        self.no_turn();
        self.leave_reply();
    }

    fn stops(&mut self, consts: &Consts) {
        self.server = Server::Stopping;
        self.deaths += 1;
        self.harness = false;
        if self.writing(consts) {
            let had_been_sent = self.got + self.queued;
            self.promise(self.reply).owed = if self.gone { 0 } else { had_been_sent };
        }
    }

    fn stop_saves(&mut self, consts: &Consts) {
        if self.writing(consts) {
            self.save();
        }
        self.server = Server::Down;
        self.rewound = false;
        self.no_turn();
        self.leave_reply();
    }

    fn settles(&mut self) {
        self.server = Server::Up;
        let saved = || {
            (0..)
                .zip(self.pieces)
                .filter_map(|(start, piece)| Some((start, piece?)))
        };
        let reply = saved().map(|(_, piece)| piece.reply).min();
        let deltas = saved().map(|(start, piece)| piece.end - start).sum::<u8>();
        if let Some(reply) = reply {
            self.log.push(Stored { reply, deltas });
        }
        self.drop_pieces();
    }

    fn can_happen(&self, consts: &Consts, action: Action) -> bool {
        let up = self.is_up();
        let writing = self.writing(consts);
        let stopping = self.server == Server::Stopping;
        let read_all = self.queued == 0;
        match action {
            Action::Begins { .. } => up && self.harness && !self.turn && !self.doomed && writing,
            Action::Delta => {
                up && self.harness && self.turn && writing && self.sent < consts.deltas
            }
            Action::ActorReads => (up || stopping) && !read_all,
            Action::SaveDue => up && writing && self.got > self.saved,
            Action::Ends => {
                up && self.harness && self.turn && writing && self.sent == consts.deltas && read_all
            }
            Action::TurnEnds { told } => {
                let untold = self.kind == Kind::Claude && self.gone;
                up && self.harness && self.turn && read_all && (told || untold)
            }
            Action::HarnessExits => up && self.harness && read_all,
            Action::Resumes => up && !self.harness,
            Action::Rewinds => up && !self.harness && !self.log.is_empty(),
            Action::RewindsLive {
                carried_out,
                cuts_the_log,
            } => {
                let something_to_cut = if cuts_the_log {
                    !self.log.is_empty()
                } else {
                    self.turn
                };
                up && self.harness
                    && !self.doomed
                    && something_to_cut
                    && !(carried_out && self.kind == Kind::OpenCode)
            }
            Action::Killed => self.server != Server::Down && self.deaths < consts.max_deaths,
            Action::Stops => up && self.deaths < consts.max_deaths,
            Action::StoppedExit => stopping && writing && self.got > self.saved && read_all,
            Action::StopSaves => stopping && read_all,
            Action::Starts => self.server == Server::Down,
            Action::Settles => self.server == Server::Starting,
            Action::Done => up && self.deaths == consts.max_deaths && !writing,
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Begins { asked } => self.begins(asked),
            Action::Delta => {
                self.sent += 1;
                self.queued += 1;
            }
            Action::ActorReads => {
                self.got += u8::from(!self.rewound);
                self.queued -= 1;
            }
            Action::SaveDue | Action::StoppedExit => {
                self.save();
                self.saved = self.got;
            }
            Action::Ends => self.ends(consts),
            Action::TurnEnds { told } => self.turn_ends(told),
            Action::HarnessExits => self.harness_exits(),
            Action::Resumes => {
                self.harness = true;
                self.unopened = self.kind != Kind::Claude;
            }
            Action::Rewinds => {
                self.cut_the_log()?;
                self.drop_pieces();
            }
            Action::RewindsLive {
                carried_out,
                cuts_the_log,
            } => self.rewinds_live(carried_out, cuts_the_log)?,
            Action::Killed => self.killed(consts),
            Action::Stops => self.stops(consts),
            Action::StopSaves => self.stop_saves(consts),
            Action::Starts => self.server = Server::Starting,
            Action::Settles => self.settles(),
            Action::Done => {}
        }
        Some(())
    }

    fn stored(&self, reply: u8) -> impl Iterator<Item = u8> {
        let of_reply = move |stored: &&Stored| stored.reply == reply;
        self.log.iter().filter(of_reply).map(|stored| stored.deltas)
    }

    fn all_promises(&self, holds: impl Fn(u8, &Promise) -> bool) -> bool {
        (1..)
            .zip(&self.promises)
            .all(|(reply, promise)| holds(reply, promise))
    }

    fn is_over(&self, reply: u8, promise: &Promise) -> bool {
        self.is_up() && reply < self.reply && !promise.let_go
    }
}

impl Model for CutReply {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                (1..=c.replies + 1).contains(&s.reply)
                    && s.sent <= c.deltas
                    && s.got + s.queued <= s.sent
                    && s.saved <= s.got
                    && s.deaths <= c.max_deaths
                    && s.promises.iter().all(|promise| promise.due <= c.deltas)
            },
        },
        Rule {
            name: "ReplyOnce",
            means: "A reply is in the log once at most, whole or cut.",
            holds: |s, _| s.all_promises(|reply, _| s.stored(reply).count() <= 1),
        },
        Rule {
            name: "SavedIsKept",
            means: "What the database held of a reply is in the log once the server is back.",
            holds: |s, _| {
                s.all_promises(|reply, promise| {
                    let kept = || s.stored(reply).any(|deltas| deltas == promise.held);
                    !s.is_over(reply, promise) || promise.held == 0 || kept()
                })
            },
        },
        Rule {
            name: "StopLosesNothing",
            means: "A clean stop loses nothing the server had been sent.",
            holds: |s, _| {
                s.all_promises(|reply, promise| {
                    let kept = || s.stored(reply).any(|deltas| deltas >= promise.owed);
                    !s.is_over(reply, promise) || promise.owed == 0 || kept()
                })
            },
        },
        Rule {
            name: "LetGoStays",
            means: "What a rewind removed, or a turn's end let go, never comes back.",
            holds: |s, _| {
                s.all_promises(|reply, promise| !promise.let_go || s.stored(reply).count() == 0)
            },
        },
        Rule {
            name: "LaterTurnsStay",
            means: "What a later turn says is shown: all of a reply that ended, or as far as it got.",
            holds: |s, _| {
                s.all_promises(|reply, promise| {
                    let kept = || s.stored(reply).any(|deltas| deltas == promise.due);
                    !s.is_over(reply, promise) || promise.due == 0 || kept()
                })
            },
        },
        Rule {
            name: "NoneLeftOver",
            means: "No piece outlives its reply: while the server runs, each belongs to the one being written.",
            holds: |s, _| {
                let current = |piece: &Piece| piece.reply == s.reply && piece.end <= s.got;
                !s.is_up() || s.pieces.iter().flatten().all(current)
            },
        },
        Rule {
            name: "PiecesJoin",
            means: "The pieces are the reply's start, with nothing missing and nothing twice.",
            holds: |s, _| {
                let joins = |start: u8, piece: &Piece| {
                    start == 0
                        || s.pieces
                            .iter()
                            .flatten()
                            .any(|before| before.reply == piece.reply && before.end == start)
                };
                (0..)
                    .zip(&s.pieces)
                    .all(|(start, piece)| piece.is_none_or(|piece| joins(start, &piece)))
            },
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(
            usize::from(consts.replies) <= REPLIES && usize::from(consts.deltas) <= DELTAS,
            "each reply and each delta needs a place of its own"
        );
        [Kind::Claude, Kind::Codex, Kind::OpenCode]
            .map(|kind| Self {
                server: Server::Up,
                kind,
                harness: true,
                turn: false,
                gone: false,
                doomed: false,
                in_turn: false,
                unopened: kind != Kind::Claude,
                reply: 1,
                sent: 0,
                queued: 0,
                got: 0,
                rewound: false,
                saved: 0,
                pieces: [None; DELTAS],
                log: Seq::default(),
                deaths: 0,
                promises: [Promise::default(); REPLIES],
            })
            .into()
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        out.extend([
            Action::Delta,
            Action::ActorReads,
            Action::SaveDue,
            Action::Ends,
            Action::HarnessExits,
            Action::Resumes,
            Action::Rewinds,
            Action::Killed,
            Action::Stops,
            Action::StoppedExit,
            Action::StopSaves,
            Action::Starts,
            Action::Settles,
            Action::Done,
        ]);
        for yes in [false, true] {
            out.push(Action::Begins { asked: yes });
            out.push(Action::TurnEnds { told: yes });
            out.extend([false, true].map(|cuts_the_log| Action::RewindsLive {
                carried_out: yes,
                cuts_the_log,
            }));
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        if !self.can_happen(consts, *action) {
            return None;
        }
        let mut next = *self;
        next.take(consts, *action)?;
        (next != *self || matches!(action, Action::Done)).then_some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Begins { asked: true } => "a turn begins, by a message",
            Action::Begins { asked: false } => "a turn begins by itself",
            Action::Delta => "the agent writes more of its reply",
            Action::ActorReads => "the server takes it in",
            Action::SaveDue => "the server saves what is new of the reply",
            Action::Ends => "the reply ends and is stored",
            Action::TurnEnds { told: true } => "the turn ends",
            Action::TurnEnds { told: false } => "the turn ends, and the agent says nothing of it",
            Action::HarnessExits => "the agent's process exits, and what it wrote is stored",
            Action::Resumes => "the session is resumed",
            Action::Rewinds => "you rewind the chat",
            Action::RewindsLive {
                carried_out: true, ..
            } => "you rewind the chat while the agent's process runs",
            Action::RewindsLive {
                carried_out: false, ..
            } => "you rewind the chat, and the agent's process refuses",
            Action::Killed => "the server is killed",
            Action::Stops => "the server is asked to stop",
            Action::StoppedExit => "the server hears the agent's exit and saves",
            Action::StopSaves => "the server saves every unfinished reply and stops",
            Action::Starts => "the server starts",
            Action::Settles => "the server stores what was saved as the reply",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let server = match self.server {
            Server::Up => "the server runs",
            Server::Stopping => "the server is stopping",
            Server::Down => "the server is down",
            Server::Starting => "the server is starting",
        };
        let text = if self.got > 0 {
            "a reply is being written"
        } else if self.pieces.iter().any(Option::is_some) {
            "part of a reply is saved"
        } else {
            "no reply is unfinished"
        };
        format!("{server}, {text}")
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![Box::new(Config::<CutReply> {
        name: "CutReply",
        consts: Consts {
            replies: 3,
            deltas: 3,
            max_deaths: 3,
        },
        rules: &[
            "TypeOK",
            "ReplyOnce",
            "SavedIsKept",
            "StopLosesNothing",
            "LetGoStays",
            "LaterTurnsStay",
            "NoneLeftOver",
            "PiecesJoin",
        ],
    })]
}
