use crate::check::{Check, Config, Model, Rule};
use crate::kit::{Seq, Set};

const ROWS: usize = 5;
const FRAMES: usize = 2;
const HELD: usize = 2 * ROWS;
const PAGE: usize = 2;

#[derive(Debug)]
pub struct Consts {
    rows: u8,
    queue: usize,
    page_limit: u8,
    max_lags: u8,
    max_reopens: u8,
    max_cuts: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Author {
    #[default]
    ThisDesktop,
    Unattributed,
    OtherDevice,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    #[default]
    Item,
    OpensTurn,
    ClosesTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Frame {
    Item(u8),
    Lagged { queued: u8 },
}

impl Default for Frame {
    fn default() -> Self {
        Self::Item(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Page {
    rows: Seq<u8, PAGE>,
    remaining: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionSync {
    stored: u8,
    authors: [Author; ROWS],
    kinds: [Kind; ROWS],
    attachment: Seq<Frame, FRAMES>,
    queued: u8,
    detached: bool,
    wire: Seq<u8, ROWS>,
    applied: u8,
    folded: Set,
    held: Seq<u8, HELD>,
    page: Option<Page>,
    lags: u8,
    skipped: bool,
    harness: bool,
    actor: bool,
    viewing: bool,
    reopens: u8,
    lost: bool,
    in_turn: bool,
    shows_working: bool,
    open: bool,
    cut: bool,
    cuts: u8,
    heard: u8,
    behind: bool,
    pull_owed: bool,
    follow_owed: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Store { author: Author, kind: Kind },
    Forward,
    Receive,
    PullRead,
    PullApply,
    End,
    Resume,
    Close,
    Retire,
    Lose,
    Reopen,
    Cut,
    Reconnect,
    Revise,
    Follow,
    Done,
}

impl Kind {
    fn working_after(self, working: bool) -> bool {
        match self {
            Self::Item => working,
            Self::OpensTurn => true,
            Self::ClosesTurn => false,
        }
    }
}

impl SessionSync {
    fn author(&self, row: u8) -> Author {
        self.authors[usize::from(row)]
    }

    fn has_row_of_other_device(&self) -> bool {
        (0..self.stored).any(|row| self.author(row) == Author::OtherDevice)
    }

    fn is_stranded(&self) -> bool {
        self.open && !self.viewing && !self.cut
    }

    fn is_quiet(&self, consts: &Consts) -> bool {
        self.stored == consts.rows
            && self.attachment.is_empty()
            && self.wire.is_empty()
            && self.page.is_none()
            && !self.cut
            && (!self.is_stranded()
                || (self.heard == self.stored && !self.pull_owed && !self.follow_owed))
    }

    fn goes_on(&self, consts: &Consts) -> bool {
        let store = Action::Store {
            author: Author::ThisDesktop,
            kind: Kind::Item,
        };
        let own = [
            store,
            Action::Forward,
            Action::Receive,
            Action::PullApply,
            Action::Reconnect,
            Action::Revise,
            Action::Follow,
            Action::Resume,
        ];
        let pulls_by_itself = self.pull_owed && self.next(consts, &Action::PullRead).is_some();
        pulls_by_itself || own.iter().any(|action| self.next(consts, action).is_some())
    }

    fn unheard(&self) -> impl Iterator<Item = u8> {
        self.heard.max(self.applied)..self.stored
    }

    fn fold(&mut self, rows: &[u8]) {
        for &row in rows {
            self.skipped |= row > self.applied;
            self.applied = row + 1;
            self.folded.insert(row);
            self.shows_working = self.kinds[usize::from(row)].working_after(self.shows_working);
        }
    }

    fn read_whole_log(&mut self) {
        self.folded = self.folded.or((self.applied..self.stored).collect());
        self.applied = self.stored;
        self.heard = self.stored;
        self.held.clear();
    }

    fn attach_at_end(&mut self) {
        self.viewing = true;
        self.actor = true;
        self.attachment.clear();
        self.detached = false;
        self.queued = self.stored;
        self.shows_working = self.in_turn;
        self.behind = false;
        self.pull_owed = false;
        self.follow_owed = false;
    }

    fn catch_up_and_attach(&mut self) {
        self.read_whole_log();
        self.attach_at_end();
        self.wire.clear();
    }

    fn drop_stream(&mut self) {
        self.viewing = false;
        self.attachment.clear();
        self.detached = true;
        self.wire.clear();
        self.page = None;
    }

    fn store(&mut self, consts: &Consts, author: Author, kind: Kind) -> Option<()> {
        let row = self.stored;
        self.authors[usize::from(row)] = author;
        self.kinds[usize::from(row)] = kind;
        self.in_turn = kind.working_after(self.in_turn);
        self.stored += 1;
        if self.detached {
            return Some(());
        }
        if self.attachment.len() < consts.queue {
            self.attachment.push(Frame::Item(row));
            self.queued = self.stored;
            return Some(());
        }
        (self.lags < consts.max_lags).then(|| {
            self.attachment.push(Frame::Lagged {
                queued: self.queued,
            });
            self.detached = true;
            self.lags += 1;
        })
    }

    fn forward(&mut self) -> Option<()> {
        match self.attachment.pop()? {
            Frame::Item(row) => self.wire.push(row),
            Frame::Lagged { queued } => {
                self.wire.extend(queued..self.stored);
                self.attachment.clear();
                self.detached = false;
                self.queued = self.stored.max(queued);
            }
        }
        Some(())
    }

    fn receive(&mut self) -> Option<()> {
        let row = self.wire.pop()?;
        if row < self.applied {
            return Some(());
        }
        match (self.held.is_empty(), self.author(row)) {
            (false, Author::ThisDesktop) => {
                let held = std::mem::take(&mut self.held);
                self.fold(held.as_slice());
                self.fold(&[row]);
            }
            (false, _) | (true, Author::OtherDevice) => self.held.push(row),
            (true, Author::ThisDesktop | Author::Unattributed) => self.fold(&[row]),
        }
        Some(())
    }

    fn read_page(&mut self, consts: &Consts) -> Option<()> {
        let owes = !self.held.is_empty() || self.applied < self.stored;
        (self.open && !self.cut && self.page.is_none() && owes).then(|| {
            let end = self.stored.min(self.applied + consts.page_limit);
            self.page = Some(Page {
                rows: (self.applied..end).collect(),
                remaining: self.stored - end,
            });
        })
    }

    fn apply_page(&mut self) -> Option<()> {
        let mut rows = self.page.take()?.rows;
        let applied = self.applied;
        rows.retain(|row| *row >= applied);
        self.fold(rows.as_slice());
        let applied = self.applied;
        self.held.retain(|row| *row >= applied);
        let short = applied < self.heard;
        self.behind &= short;
        self.pull_owed &= short;
        Some(())
    }

    fn reopen(&mut self) {
        self.open = true;
        self.reopens += 1;
        self.viewing = true;
        self.actor = true;
        self.wire = (self.applied..self.stored).collect();
        self.attachment.clear();
        self.detached = false;
        self.queued = self.stored;
        self.shows_working = self.in_turn;
    }

    fn reconnect(&mut self) {
        self.cut = false;
        if self.harness {
            self.catch_up_and_attach();
        } else {
            self.read_whole_log();
            self.shows_working = false;
        }
    }

    fn revise(&mut self) {
        let others = |row| self.author(row) == Author::OtherDevice;
        let (from_others, from_us) = (
            self.unheard().any(others),
            self.unheard().any(|row| !others(row)),
        );
        self.behind |= from_others;
        self.pull_owed |= from_us;
        self.follow_owed |= self.in_turn;
        self.heard = self.stored;
    }

    fn forget_read_rows(&mut self, consts: &Consts) {
        let never_reopens = self.reopens == consts.max_reopens;
        let closed_for_good = !self.open && never_reopens;
        if closed_for_good {
            self.applied = 0;
            self.folded = Set::EMPTY;
        }
        if closed_for_good || (self.cut && never_reopens) {
            self.held.clear();
        }
        let read = if closed_for_good {
            self.stored
        } else {
            self.applied
        };
        let author = if self.behind && self.has_row_of_other_device() {
            Author::OtherDevice
        } else {
            Author::ThisDesktop
        };
        self.authors[..usize::from(read)].fill(author);
        self.kinds[..usize::from(read)].fill(Kind::Item);
        if let Some(page) = &mut self.page {
            page.rows.retain(|row| *row >= read);
            page.remaining = 0;
        }
    }

    fn forget_stream(&mut self, consts: &Consts) {
        if self.detached {
            self.queued = 0;
        }
        if !self.is_stranded() {
            self.heard = 0;
        }
        if !self.open || self.cut {
            self.shows_working = false;
        }
        if self.stored == consts.rows {
            self.lags = 0;
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let more = self.stored < consts.rows;
        let when = |guard: bool| guard.then_some(());
        match action {
            Action::Store { author, kind } => {
                when(more && self.harness && self.actor)?;
                self.store(consts, author, kind)?;
            }
            Action::Forward => self.forward()?,
            Action::Receive => self.receive()?,
            Action::PullRead => self.read_page(consts)?,
            Action::PullApply => self.apply_page()?,
            Action::End => {
                when(self.harness && !self.in_turn)?;
                self.harness = false;
            }
            Action::Resume => {
                when(!self.harness && more)?;
                self.harness = true;
                self.actor = true;
            }
            Action::Close => {
                when(self.open)?;
                self.open = false;
                self.cut = false;
                self.drop_stream();
                self.behind = false;
                self.pull_owed = false;
                self.follow_owed = false;
            }
            Action::Retire => {
                when(self.actor && !self.viewing && !self.harness)?;
                self.actor = false;
            }
            Action::Lose => {
                when(self.harness && !self.actor && more && !self.lost)?;
                self.lost = true;
            }
            Action::Reopen => {
                when(!self.open && self.reopens < consts.max_reopens)?;
                self.reopen();
            }
            Action::Cut => {
                let able = self.open && self.viewing && !self.in_turn;
                when(able && self.cuts < consts.max_cuts)?;
                self.cut = true;
                self.cuts += 1;
                self.harness = false;
                self.actor = false;
                self.drop_stream();
            }
            Action::Reconnect => {
                when(self.open && self.cut && self.page.is_none())?;
                self.reconnect();
            }
            Action::Revise => {
                when(self.is_stranded() && self.heard < self.stored)?;
                self.revise();
            }
            Action::Follow => {
                when(self.is_stranded() && self.follow_owed && self.page.is_none())?;
                if self.harness {
                    self.catch_up_and_attach();
                } else {
                    self.follow_owed = false;
                }
            }
            Action::Done => when(self.is_quiet(consts))?,
        }
        Some(())
    }
}

impl Model for SessionSync {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                [s.stored, s.applied, s.heard]
                    .into_iter()
                    .all(|rows| rows <= c.rows)
                    && s.folded.within((0..c.rows).collect())
                    && s.cuts <= c.max_cuts
                    && (!s.viewing || s.open)
            },
        },
        Rule {
            name: "NoSkippedSeq",
            means: "The desktop never folds in a row with an earlier one missing.",
            holds: |s, _| !s.skipped,
        },
        Rule {
            name: "ClientsConverge",
            means: "Once the log stops and every frame and pull has landed, an open tab holds every stored row, or still shows that another device's rows wait.",
            holds: |s, c| {
                !(s.is_quiet(c) && s.open)
                    || s.folded.len() == usize::from(c.rows)
                    || !s.held.is_empty()
                    || s.behind
            },
        },
        Rule {
            name: "ReopenShowsTurn",
            means: "Once everything has landed, an open tab with nothing held shows a turn working exactly when the actor has one open, also after a reopen that replayed no row.",
            holds: |s, c| {
                !(s.is_quiet(c) && s.open && s.held.is_empty() && !s.behind)
                    || s.shows_working == s.in_turn
            },
        },
        Rule {
            name: "FollowsTurn",
            means: "Once everything has landed, an open tab whose session runs a turn is attached to it, however the session came back.",
            holds: |s, c| !(s.is_quiet(c) && s.open && s.in_turn) || s.viewing,
        },
        Rule {
            name: "NoPhantomDevice",
            means: "The strip about news from another device shows only when another device stored a row.",
            holds: |s, _| !s.behind || s.has_row_of_other_device(),
        },
        Rule {
            name: "NoLostEvent",
            means: "No event a live harness emits is lost to a retired actor.",
            holds: |s, _| !s.lost,
        },
        Rule {
            name: "GoesOn",
            means: "Until everything has landed, the server or the app can take a step of its own, or the ended session can resume.",
            holds: |s, c| s.is_quiet(c) || s.goes_on(c),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(usize::from(consts.rows) <= ROWS, "the log has {ROWS} rows");
        vec![Self {
            stored: 0,
            authors: Default::default(),
            kinds: Default::default(),
            attachment: Seq::default(),
            queued: 0,
            detached: false,
            wire: Seq::default(),
            applied: 0,
            folded: Set::EMPTY,
            held: Seq::default(),
            page: None,
            lags: 0,
            skipped: false,
            harness: true,
            actor: true,
            viewing: true,
            reopens: 0,
            lost: false,
            in_turn: false,
            shows_working: false,
            open: true,
            cut: false,
            cuts: 0,
            heard: 0,
            behind: false,
            pull_owed: false,
            follow_owed: false,
        }]
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        let authors: &[Author] = if self.is_stranded() {
            &[
                Author::ThisDesktop,
                Author::Unattributed,
                Author::OtherDevice,
            ]
        } else {
            &[Author::ThisDesktop, Author::OtherDevice]
        };
        out.extend(authors.iter().flat_map(|&author| {
            [Kind::OpensTurn, Kind::ClosesTurn, Kind::Item]
                .map(|kind| Action::Store { author, kind })
        }));
        out.extend([
            Action::Forward,
            Action::Receive,
            Action::PullRead,
            Action::PullApply,
            Action::End,
            Action::Resume,
            Action::Close,
            Action::Retire,
            Action::Lose,
            Action::Reopen,
            Action::Cut,
            Action::Reconnect,
            Action::Revise,
            Action::Follow,
            Action::Done,
        ]);
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        live.forget_read_rows(consts);
        live.forget_stream(consts);
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Store { .. } => "the session stores an event",
            Action::Forward => "the server streams the next frame",
            Action::Receive => "the app receives a frame",
            Action::PullRead => "you pull, and the server reads a page",
            Action::PullApply => "the page lands",
            Action::End => "the harness exits",
            Action::Resume => "the session resumes",
            Action::Close => "you close the session's tab",
            Action::Retire => "the idle actor retires",
            Action::Lose => "the relay sends to a retired actor",
            Action::Reopen => "you open the session again",
            Action::Cut => "the server restarts, and the tab stays open",
            Action::Reconnect => {
                "the app reconnects and checks whether the server runs the session"
            }
            Action::Revise => "the detached tab hears the session's new rows",
            Action::Follow => "the detached tab checks the session again and attaches",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let lag = if self.detached {
            ", its stream lagged"
        } else {
            ""
        };
        format!(
            "{} rows not shown, {} held{lag}",
            self.stored - self.applied,
            self.held.len()
        )
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "NoSkippedSeq",
    "ClientsConverge",
    "ReopenShowsTurn",
    "FollowsTurn",
    "NoPhantomDevice",
    "NoLostEvent",
    "GoesOn",
];

fn config(name: &'static str, max_reopens: u8, max_cuts: u8) -> Box<dyn Check> {
    Box::new(Config::<SessionSync> {
        name,
        consts: Consts {
            rows: 5,
            queue: 1,
            page_limit: 2,
            max_lags: 2,
            max_reopens,
            max_cuts,
        },
        rules: RULES,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config("SessionSync", 1, 0),
        config("SessionSync-restart", 0, 1),
    ]
}
