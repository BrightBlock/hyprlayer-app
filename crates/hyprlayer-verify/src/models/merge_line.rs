use std::fmt;
use std::ops::{Index, IndexMut};

use crate::check::{Check, Config, LeadsTo, Model, Rule};
use crate::kit::{Seq, Set};

const MAX_PRS: usize = 4;
const VERSIONS: u8 = 3;
const TARGET_PUSHES: u8 = 2;
const NO_BASE: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    Current,
    SkipsLastLook,
    PinsNoHead,
    LeavesOldBase,
    ForgetsOldRequest,
    TakesOkForAnyGroup,
    MissesAJoin,
    AllowsAnyOrder,
    LocksNothing,
    TrustsTheMerge,
    BlamesTheLast,
    SavesBlind,
    VoidsOnlyTheNamed,
    MergesStrangers,
    SkipsLastRun,
    UnblocksOnlyOnPush,
    ReadsMethodLate,
    BeginsBlind,
    KeepsGroupOnNewMethod,
    RunsTheFilesCheck,
    KeepsOldCheck,
    ApprovesUnshownCheck,
    LeadApprovesCheck,
    LeavesTestStuck,
    TrustsReplacedCheck,
    ReadsCheckApart,
    TrustsRemoteName,
    IgnoresRedChecks,
    GoesOnDuringRerun,
    HoldsForGood,
    SendsRedOut,
    StopsAtTheHeld,
    ForgetsRedWhileOut,
    KeepsOutWhileRed,
    KeepsOldMinute,
    ForgetsHoldInCrash,
    TrustsChecksOnceTested,
}

#[derive(Clone, Copy, Debug)]
enum Stacking {
    Flat,
    Pair,
    Chain,
}

#[derive(Clone, Copy, Debug)]
enum FlawKind {
    None,
    Bad,
    Pair,
    Conflict,
    Refused,
    NotReady,
    Squash,
    Target,
    Push,
    Remote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Mode {
    Bypass,
    Ask,
}

#[derive(Clone, Copy, Debug)]
pub struct Consts {
    design: Design,
    prs: u8,
    stacking: Stacking,
    flaws: &'static [FlawKind],
    modes: &'static [Mode],
    max_group: usize,
    max_acts: u8,
    max_outside: u8,
    max_pushes: u8,
    max_crashes: u8,
    max_lost: u8,
    race_push: bool,
    methods: bool,
    max_edits: u8,
    max_troubles: u8,
    strangers: bool,
    max_checks: u8,
    race_checks: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Flaw {
    None,
    Bad(u8),
    Pair(u8, u8),
    Conflict(u8, u8),
    Refused(u8),
    NotReady(u8),
    Squash(u8),
    Target,
    Push,
    Remote,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Method {
    #[default]
    Usual,
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Command {
    #[default]
    None,
    First,
    Second,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Entry {
    pr: u8,
    version: u8,
    method: Method,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Merged(Entry),
    Pushed(u8),
    Elsewhere,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Changes(u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct PerPr<T>([T; MAX_PRS]);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Pull {
    #[default]
    Open,
    Merged,
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Place {
    #[default]
    Never,
    Waiting,
    Fixing,
    Out,
    Blocked,
    Held,
    Gone,
    Done,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Checks {
    #[default]
    Passed,
    Red,
    Running,
    Missing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Awaits {
    #[default]
    Nothing,
    Checks,
    FirstCheck(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Phase {
    #[default]
    None,
    Test,
    Ready,
}

type Line = Seq<u8, MAX_PRS>;
type Group = Seq<Entry, MAX_PRS>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Plan {
    phase: Phase,
    group: Group,
    ran_up_to: Set,
    onto: Changes,
    command: Command,
    ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Merge {
    entry: Entry,
    command: Command,
    want: Changes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Token {
    changes: Changes,
    tree: Changes,
    command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CheckCommand {
    file: Command,
    approved: Command,
    shown: Option<Command>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Owed {
    Nothing,
    Now,
    Later,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pc {
    Off,
    Top,
    Begin,
    Test,
    Target,
    Save,
    Ask,
    Settle,
    Leaving,
}

#[derive(Clone, Copy, Debug)]
enum Breach {
    Untested,
    AfterUntested,
    Repeated,
    WithoutOk,
    Early,
    NotTheFront,
    OtherMethod,
    UnseenCommand,
    OtherCheck,
    Unfair,
    TakenOut,
    Red,
    TooSoon,
    LostItsPlace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MergeLine {
    target: Changes,
    pulls: PerPr<Pull>,
    head: PerPr<u8>,
    on_target: PerPr<bool>,
    land_tree: PerPr<Changes>,
    flight: Changes,
    line: Line,
    place: PerPr<Place>,
    out_head: PerPr<u8>,
    plan: Plan,
    intent: Option<Merge>,
    stopped: bool,
    owed: Owed,
    method: PerPr<Method>,
    check: CheckCommand,
    made: Plan,
    drivers: u8,
    pc: Pc,
    passed_to: i8,
    failed_at: i8,
    next_merge: Option<Merge>,
    refused: bool,
    kick: bool,
    mode: Mode,
    seen: Token,
    removed: bool,
    flaw: Flaw,
    acts: u8,
    outside: u8,
    pushes: u8,
    crashes: u8,
    lost: u8,
    edits: u8,
    troubles: u8,
    agreed: Set,
    good: Seq<Changes, 16>,
    ran: Seq<Changes, 16>,
    strange: Changes,
    okd: Seq<Token, 6>,
    left: Set,
    unchecked: Set,
    surprise: bool,
    breaches: Set,
    checks: PerPr<Checks>,
    awaits: PerPr<Awaits>,
    minute_over: Set,
    seen_red: Set,
    turned: u8,
}

#[derive(Clone, Copy, Debug)]
pub enum RunnerStep {
    TopGone,
    TopNotReady,
    TopChecks,
    TopStale,
    TopCombine,
    Begin,
    CheckChanged,
    CheckSettled,
    CheckShown,
    TopOldCheck,
    TopTarget,
    TargetChecked,
    TestStep,
    TestTrouble,
    Blame,
    TestCancelled,
    TopGo,
    Save,
    Ask,
    Settle,
    Leaving,
    Exit,
}

#[derive(Clone, Copy, Debug)]
pub enum Answer {
    Land,
    Refuse,
    Lose,
}

#[derive(Clone, Copy, Debug)]
pub enum Watch {
    Back,
    Gone,
    Checks,
    MinuteOver,
}

#[derive(Clone, Copy, Debug)]
pub enum WorldStep {
    SecondServer,
    Crash,
    PushTarget,
    MergeByHand(u8),
    Close(u8),
    PushHead { pr: u8, by_a_stranger: bool },
    ReasonGone,
    CheckFails(u8),
    ChecksRerun(u8),
    ChecksAppear(u8),
    ChecksEnd { pr: u8, red: bool },
    Join { pr: u8, at: usize },
    TakeOut(u8),
    Archive(u8),
    Move { pr: u8, at: usize },
    ChangeMode,
    ChangeMethod(u8),
    EditCheck(Command),
    SaveCheck(Command),
    StartAgain,
    LeadStarts,
    RemoveProject,
    See,
    Approve,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Start,
    Runner(RunnerStep),
    GitHub { answer: Answer, request: Entry },
    Watch { pr: u8, sees: Watch },
    World(WorldStep),
}

impl Stacking {
    fn base(self, pr: u8) -> u8 {
        match self {
            Self::Pair if pr == 2 => 1,
            Self::Flat | Self::Pair => NO_BASE,
            Self::Chain => pr - 1,
        }
    }

    fn is_above(self, pr: u8, below: u8) -> bool {
        match self.base(pr) {
            NO_BASE => false,
            base => base == below || self.base(base) == below,
        }
    }
}

impl Mode {
    fn other(self) -> Self {
        match self {
            Self::Bypass => Self::Ask,
            Self::Ask => Self::Bypass,
        }
    }
}

impl Method {
    const ALL: [Self; 2] = [Self::Usual, Self::Other];

    fn other(self) -> Self {
        match self {
            Self::Usual => Self::Other,
            Self::Other => Self::Usual,
        }
    }
}

impl Command {
    const ALL: [Self; 3] = [Self::None, Self::First, Self::Second];
}

impl Place {
    fn is_in_line(self) -> bool {
        matches!(self, Self::Waiting | Self::Fixing)
    }

    fn is_out(self) -> bool {
        matches!(self, Self::Out | Self::Blocked | Self::Held)
    }

    fn is_kept(self) -> bool {
        self.is_in_line() || self.is_out()
    }
}

impl Entry {
    fn is_first_version_of(self, pr: u8) -> bool {
        self.pr == pr && self.version == 1
    }
}

impl Change {
    const FIRST_PUSH: u8 = MAX_PRS as u8 * VERSIONS * 2;
    const ELSEWHERE: u8 = Self::FIRST_PUSH + TARGET_PUSHES;

    fn bit(self) -> u8 {
        match self {
            Self::Merged(entry) => {
                (entry.pr - 1) * VERSIONS * 2 + (entry.version - 1) * 2 + entry.method as u8
            }
            Self::Pushed(push) => Self::FIRST_PUSH + push - 1,
            Self::Elsewhere => Self::ELSEWHERE,
        }
    }

    fn at(bit: u8) -> Self {
        match bit {
            Self::ELSEWHERE => Self::Elsewhere,
            Self::FIRST_PUSH.. => Self::Pushed(bit - Self::FIRST_PUSH + 1),
            _ => Self::Merged(Entry {
                pr: bit / (VERSIONS * 2) + 1,
                version: bit / 2 % VERSIONS + 1,
                method: Method::ALL[usize::from(bit % 2)],
            }),
        }
    }
}

impl Changes {
    const NONE: Self = Self(0);

    fn elsewhere() -> Self {
        Self::NONE.with(Change::Elsewhere)
    }

    fn with(self, change: Change) -> Self {
        Self(self.0 | 1 << change.bit())
    }

    fn without(self, change: Change) -> Self {
        Self(self.0 & !(1 << change.bit()))
    }

    fn has(self, change: Change) -> bool {
        self.0 >> change.bit() & 1 == 1
    }

    fn has_first_version_of(self, pr: u8) -> bool {
        self.entries().any(|entry| entry.is_first_version_of(pr))
    }

    fn minus(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    fn is_within(self, other: Self) -> bool {
        self.minus(other) == Self::NONE
    }

    fn iter(self) -> impl Iterator<Item = Change> {
        (0..=Change::ELSEWHERE)
            .filter(move |bit| self.0 >> bit & 1 == 1)
            .map(Change::at)
    }

    fn entries(self) -> impl Iterator<Item = Entry> {
        self.iter().filter_map(|change| match change {
            Change::Merged(entry) => Some(entry),
            Change::Pushed(_) | Change::Elsewhere => None,
        })
    }
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{} v{} {:?}", self.pr, self.version, self.method)
    }
}

impl fmt::Debug for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Merged(entry) => entry.fmt(f),
            Self::Pushed(push) => write!(f, "push {push}"),
            Self::Elsewhere => f.write_str("elsewhere"),
        }
    }
}

impl fmt::Debug for Changes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl<T> PerPr<T> {
    fn new(of: impl Fn(u8) -> T) -> Self {
        Self(std::array::from_fn(|at| of(at as u8 + 1)))
    }
}

impl<T> Index<u8> for PerPr<T> {
    type Output = T;

    fn index(&self, pr: u8) -> &T {
        &self.0[usize::from(pr) - 1]
    }
}

impl<T> IndexMut<u8> for PerPr<T> {
    fn index_mut(&mut self, pr: u8) -> &mut T {
        &mut self.0[usize::from(pr) - 1]
    }
}

impl Plan {
    fn size(&self) -> usize {
        self.group.len()
    }

    fn has(&self, pr: u8) -> bool {
        self.group.iter().any(|entry| entry.pr == pr)
    }

    fn first(&self, count: usize) -> Self {
        let group = Seq::of(&self.group.as_slice()[..count]);
        self.only(group)
    }

    fn after_first(&self) -> Self {
        self.only(Seq::of(&self.group.as_slice()[1..]))
    }

    fn only(&self, group: Group) -> Self {
        let left: Set = group.iter().map(|entry| entry.pr).collect();
        Self {
            group,
            ran_up_to: self.ran_up_to.and(left),
            ..*self
        }
    }

    fn changes(&self, count: usize) -> Changes {
        self.with_first(Changes::NONE, count)
    }

    fn tree(&self, count: usize) -> Changes {
        self.with_first(self.onto, count)
    }

    fn with_first(&self, onto: Changes, count: usize) -> Changes {
        self.group.as_slice()[..count]
            .iter()
            .fold(onto, |tree, entry| tree.with(Change::Merged(*entry)))
    }

    fn token(&self) -> Token {
        Token {
            changes: self.changes(self.size()),
            tree: self.tree(self.size()),
            command: self.command,
        }
    }
}

impl CheckCommand {
    fn is_approved(&self) -> bool {
        self.file == self.approved
    }
}

impl Consts {
    fn prs(&self) -> impl Iterator<Item = u8> + use<> {
        1..=self.prs
    }

    fn is(&self, design: Design) -> bool {
        self.design == design
    }

    fn trusts_the_file(&self) -> bool {
        matches!(
            self.design,
            Design::RunsTheFilesCheck | Design::ApprovesUnshownCheck | Design::LeadApprovesCheck
        )
    }

    fn flaws(&self) -> Vec<Flaw> {
        let pairs = || {
            self.prs()
                .flat_map(|p| (p + 1..=self.prs).map(move |q| (p, q)))
        };
        self.flaws
            .iter()
            .flat_map(|kind| match kind {
                FlawKind::None => vec![Flaw::None],
                FlawKind::Bad => self.prs().map(Flaw::Bad).collect(),
                FlawKind::Pair => pairs().map(|(p, q)| Flaw::Pair(p, q)).collect(),
                FlawKind::Conflict => pairs().map(|(p, q)| Flaw::Conflict(p, q)).collect(),
                FlawKind::Refused => self.prs().map(Flaw::Refused).collect(),
                FlawKind::NotReady => self.prs().map(Flaw::NotReady).collect(),
                FlawKind::Squash => self
                    .prs()
                    .filter(|pr| self.stacking.base(*pr) != NO_BASE)
                    .map(Flaw::Squash)
                    .collect(),
                FlawKind::Target => vec![Flaw::Target],
                FlawKind::Push => vec![Flaw::Push],
                FlawKind::Remote => vec![Flaw::Remote],
            })
            .collect()
    }

    fn is_in_order(&self, line: &Line) -> bool {
        line.iter().enumerate().all(|(at, pr)| {
            !line.as_slice()[at..]
                .iter()
                .any(|later| self.stacking.is_above(*pr, *later))
        })
    }
}

fn when(allowed: bool) -> Option<()> {
    allowed.then_some(())
}

fn include<T: Copy + Default + Ord, const N: usize>(set: &mut Seq<T, N>, item: T) {
    if !set.has(&item) {
        set.push(item);
        set.as_mut_slice().sort_unstable();
    }
}

fn inserted(line: &Line, at: usize, pr: u8) -> Line {
    let (before, after) = line.as_slice().split_at(at);
    before.iter().chain(&[pr]).chain(after).copied().collect()
}

fn without(line: &Line, gone: Set) -> Line {
    line.iter().copied().filter(|pr| !gone.has(*pr)).collect()
}

impl MergeLine {
    fn passes(&self, tree: Changes) -> bool {
        match self.flaw {
            Flaw::Bad(pr) => !tree.has_first_version_of(pr),
            Flaw::Pair(p, q) => !(tree.has_first_version_of(p) && tree.has_first_version_of(q)),
            Flaw::Target => tree.has(Change::Pushed(1)),
            Flaw::Push => !tree.has(Change::Pushed(1)),
            _ => true,
        }
    }

    fn is_unsquashed(&self, consts: &Consts, tree: Changes, pr: u8, version: u8) -> bool {
        let is_below = |merged: Entry| consts.stacking.is_above(pr, merged.pr);
        self.flaw == Flaw::Squash(pr) && version == 1 && tree.entries().any(is_below)
    }

    fn conflicts(&self, consts: &Consts, tree: Changes, pr: u8, version: u8) -> bool {
        let clashes = match self.flaw {
            Flaw::Conflict(p, q) if version == 1 => {
                (pr == p && tree.has_first_version_of(q))
                    || (pr == q && tree.has_first_version_of(p))
            }
            _ => false,
        };
        clashes || self.is_unsquashed(consts, tree, pr, version)
    }

    fn fetched(&self) -> Changes {
        if self.flaw == Flaw::Remote {
            Changes::elsewhere()
        } else {
            self.target
        }
    }

    fn has_right_remote(&self, consts: &Consts) -> bool {
        self.fetched() == self.target || consts.is(Design::TrustsRemoteName)
    }

    fn has_a_strangers_push(&self) -> bool {
        self.plan
            .group
            .iter()
            .any(|entry| self.strange.has(Self::pushed_head(entry.pr, entry.version)))
    }

    fn pushed_head(pr: u8, version: u8) -> Change {
        Change::Merged(Entry {
            pr,
            version,
            method: Method::Usual,
        })
    }

    fn may_go(&self, consts: &Consts) -> bool {
        self.plan.ok
            || (self.mode == Mode::Bypass
                && (consts.is(Design::MergesStrangers) || !self.has_a_strangers_push()))
    }

    fn is_merging(&self, pr: u8) -> bool {
        self.intent.is_some_and(|merge| merge.entry.pr == pr)
    }

    fn stacked_on(&self, consts: &Consts, pr: u8) -> Set {
        consts
            .prs()
            .filter(|above| {
                self.place[*above].is_in_line()
                    && consts.stacking.is_above(*above, pr)
                    && !self.is_merging(*above)
            })
            .collect()
    }

    fn has_fine_base(&self, consts: &Consts, pr: u8) -> bool {
        match consts.stacking.base(pr) {
            NO_BASE => true,
            base => self.pulls[base] == Pull::Merged || self.place[base].is_in_line(),
        }
    }

    fn leave(&mut self, consts: &Consts, pr: u8, to: Place) {
        let above = self.stacked_on(consts, pr);
        self.line = without(&self.line, above.with(pr));
        for held in above.iter() {
            self.place[held] = if to == Place::Never {
                Place::Never
            } else {
                Place::Held
            };
        }
        self.place[pr] = to;
        self.out_head[pr] = match to {
            Place::Out | Place::Blocked => self.head[pr],
            _ => 0,
        };
    }

    fn void_group_of(&mut self, consts: &Consts, pr: u8) {
        let above = if consts.is(Design::VoidsOnlyTheNamed) {
            Set::EMPTY
        } else {
            self.stacked_on(consts, pr)
        };
        if above.with(pr).iter().any(|gone| self.plan.has(gone)) {
            self.plan = Plan::default();
        }
    }

    fn waits_for_one_below(&self, consts: &Consts, pr: u8) -> bool {
        consts.prs().any(|below| {
            consts.stacking.is_above(pr, below)
                && (self.place[below] == Place::Fixing
                    || (self.place[below] == Place::Waiting && self.is_held(below)))
        })
    }

    fn is_held(&self, pr: u8) -> bool {
        self.awaits[pr] != Awaits::Nothing
    }

    fn look_at_checks(&mut self, consts: &Consts, pr: u8) {
        let (checks, head) = (self.checks[pr], self.head[pr]);
        let over = self.minute_over.has(pr);
        let had_its_minute = over && self.awaits[pr] == Awaits::FirstCheck(head);
        match checks {
            Checks::Red => self.seen_red.insert(pr),
            Checks::Passed => self.seen_red.remove(pr),
            Checks::Missing if had_its_minute => self.seen_red.remove(pr),
            Checks::Running | Checks::Missing => {}
        }
        let sees_red = checks == Checks::Red
            && !consts.is(Design::IgnoresRedChecks)
            && !(consts.is(Design::ForgetsRedWhileOut) && self.place[pr].is_out());
        let next = match (checks, self.awaits[pr]) {
            (_, Awaits::Nothing) if !sees_red => Awaits::Nothing,
            (_, held) if held != Awaits::Nothing && consts.is(Design::HoldsForGood) => held,
            (Checks::Running, _) if consts.is(Design::GoesOnDuringRerun) => Awaits::Nothing,
            (Checks::Red | Checks::Running, _) => Awaits::Checks,
            (Checks::Passed, _) => Awaits::Nothing,
            (Checks::Missing, Awaits::FirstCheck(_)) if had_its_minute => Awaits::Nothing,
            (Checks::Missing, Awaits::FirstCheck(_))
                if over && consts.is(Design::KeepsOldMinute) =>
            {
                Awaits::Nothing
            }
            (Checks::Missing, _) => Awaits::FirstCheck(head),
        };
        if next != self.awaits[pr] {
            self.minute_over.remove(pr);
        }
        self.awaits[pr] = next;
    }

    fn with_checks_seen(&self, consts: &Consts) -> Self {
        let mut looked = *self;
        let is_read = |pr: &u8| self.place[*pr].is_in_line() && self.pulls[*pr] == Pull::Open;
        for pr in consts.prs().filter(is_read) {
            looked.look_at_checks(consts, pr);
        }
        looked
    }

    fn is_red_in_group(&self, consts: &Consts) -> bool {
        let is_red = |entry: &Entry| {
            self.pulls[entry.pr] == Pull::Open && self.checks[entry.pr] == Checks::Red
        };
        !consts.is(Design::IgnoresRedChecks) && self.plan.group.iter().any(is_red)
    }

    fn see_checks(&mut self, consts: &Consts) -> Option<()> {
        let looked = self.with_checks_seen(consts);
        when(looked != *self || self.is_red_in_group(consts))?;
        let (line, held) = (self.line, looked.awaits);
        *self = looked;
        if self.is_red_in_group(consts) {
            self.plan = Plan::default();
        }
        if consts.is(Design::SendsRedOut) {
            let newly_red: Vec<u8> = line
                .iter()
                .copied()
                .filter(|pr| held[*pr] == Awaits::Checks && self.checks[*pr] == Checks::Red)
                .collect();
            for pr in newly_red {
                self.leave(consts, pr, Place::Blocked);
            }
        }
        self.record(Breach::LostItsPlace, self.line != line);
        Some(())
    }

    fn has_read_checks(&self, consts: &Consts) -> bool {
        (consts.is(Design::TrustsChecksOnceTested) && self.plan.phase == Phase::Ready)
            || (self.with_checks_seen(consts) == *self && !self.is_red_in_group(consts))
    }

    fn not_ready(&self, consts: &Consts) -> Option<u8> {
        consts
            .prs()
            .find(|pr| self.place[*pr].is_in_line() && self.flaw == Flaw::NotReady(*pr))
    }

    fn send_not_ready_out(&mut self, consts: &Consts) -> Option<()> {
        let pr = self.not_ready(consts)?;
        self.void_group_of(consts, pr);
        self.leave(consts, pr, Place::Blocked);
        Some(())
    }

    fn ready(&self, consts: &Consts) -> Line {
        self.line
            .iter()
            .copied()
            .take_while(|pr| !consts.is(Design::StopsAtTheHeld) || !self.is_held(*pr))
            .filter(|pr| {
                self.place[*pr] == Place::Waiting
                    && !self.is_held(*pr)
                    && !self.waits_for_one_below(consts, *pr)
            })
            .collect()
    }

    fn first_free(&self) -> usize {
        let last_planned = |entry: &Entry| self.line.iter().position(|pr| *pr == entry.pr);
        self.plan
            .group
            .iter()
            .map(|entry| last_planned(entry).map_or(self.line.len(), |at| at + 1))
            .max()
            .unwrap_or(0)
    }

    fn record(&mut self, breach: Breach, happened: bool) {
        if happened {
            self.breaches.insert(breach as u8);
        }
    }

    fn kept(&self, breach: Breach) -> bool {
        !self.breaches.has(breach as u8)
    }

    fn command(&self, consts: &Consts) -> Command {
        if consts.is(Design::RunsTheFilesCheck) {
            self.check.file
        } else {
            self.check.approved
        }
    }

    fn has_fine_check(&self, consts: &Consts) -> bool {
        self.check.is_approved() || consts.is(Design::RunsTheFilesCheck)
    }

    fn is_current(&self, consts: &Consts, plan: &Plan) -> bool {
        plan.command == self.command(consts) || consts.is(Design::KeepsOldCheck)
    }

    fn counts(&self, consts: &Consts, plan: &Plan) -> bool {
        self.has_fine_check(consts) && self.is_current(consts, plan)
    }

    fn is_good(&self, tree: Changes, command: Command) -> bool {
        command == Command::None || self.passes(tree)
    }

    fn note_run(&mut self, tree: Changes, command: Command) {
        if command != Command::None {
            include(&mut self.ran, tree);
        }
    }

    fn note_start_of(&mut self, command: Command) {
        let unseen = command != Command::None && !self.agreed.has(command as u8);
        self.record(Breach::UnseenCommand, unseen);
    }

    fn is_other_check(&self, command: Command) -> bool {
        command != self.check.approved || !self.check.is_approved()
    }

    fn start(&mut self) -> Option<()> {
        when(self.kick && self.drivers == 0)?;
        self.drivers = 1;
        self.kick = false;
        self.pc = match self.intent {
            None => Pc::Top,
            Some(_) => Pc::Settle,
        };
        if self.plan.phase == Phase::Test {
            self.plan = Plan::default();
        }
        Some(())
    }

    fn gone(&self, consts: &Consts) -> Option<u8> {
        consts
            .prs()
            .find(|pr| self.place[*pr].is_in_line() && self.pulls[*pr] != Pull::Open)
    }

    fn is_working(&self, consts: &Consts) -> bool {
        self.gone(consts).is_none()
            && self.not_ready(consts).is_none()
            && self.has_read_checks(consts)
            && !self.stopped
            && self.has_right_remote(consts)
            && self.has_fine_check(consts)
    }

    fn see_gone(&mut self, consts: &Consts) -> Option<()> {
        let pr = self.gone(consts)?;
        self.void_group_of(consts, pr);
        if self.pulls[pr] == Pull::Merged {
            self.line = without(&self.line, Set::of(&[pr]));
            self.place[pr] = Place::Gone;
        } else {
            self.leave(consts, pr, Place::Gone);
        }
        Some(())
    }

    fn is_fresh(&self) -> bool {
        self.fetched() == self.plan.onto
            && self.plan.group.iter().all(|entry| {
                self.pulls[entry.pr] == Pull::Open && self.head[entry.pr] == entry.version
            })
    }

    fn see_stale(&mut self, consts: &Consts) -> Option<()> {
        when(
            self.gone(consts).is_none()
                && self.plan.phase == Phase::Ready
                && self.has_right_remote(consts)
                && !self.is_fresh()
                && !consts.is(Design::SkipsLastLook),
        )?;
        self.plan = Plan::default();
        Some(())
    }

    fn combine(&mut self, consts: &Consts) -> Option<()> {
        let ready = self.ready(consts);
        when(
            self.is_working(consts)
                && self.owed != Owed::Now
                && self.plan.phase == Phase::None
                && !ready.is_empty(),
        )?;
        self.made = Plan {
            phase: Phase::Test,
            group: ready
                .iter()
                .take(consts.max_group)
                .map(|pr| Entry {
                    pr: *pr,
                    version: self.head[*pr],
                    method: self.method[*pr],
                })
                .collect(),
            onto: self.fetched(),
            command: self.command(consts),
            ..Plan::default()
        };
        self.pc = Pc::Begin;
        Some(())
    }

    fn is_same_front(&self, consts: &Consts, made: &Plan, count: usize) -> bool {
        let ready = self.ready(consts);
        let same =
            |(pr, entry): (&u8, &Entry)| *pr == entry.pr && self.method[entry.pr] == entry.method;
        ready.len() >= count && ready.iter().zip(made.group.iter()).take(count).all(same)
    }

    fn still_stands(&self, consts: &Consts, made: &Plan, count: usize) -> bool {
        if !matches!(consts.design, Design::BeginsBlind | Design::ReadsMethodLate) {
            return self.is_same_front(consts, made, count);
        }
        let mine = made.first(count);
        self.ready(consts)
            .iter()
            .filter(|pr| mine.has(**pr))
            .eq(mine.group.iter().map(|entry| &entry.pr))
    }

    fn begin(&mut self, consts: &Consts) {
        let made = std::mem::take(&mut self.made);
        self.pc = Pc::Top;
        let clash = made.group.iter().enumerate().find(|(below, entry)| {
            self.conflicts(consts, made.tree(*below), entry.pr, entry.version)
        });
        let Some((below, entry)) = clash else {
            return self.begin_test(consts, &made, made.size());
        };
        let unsquashed = self.is_unsquashed(consts, made.tree(below), entry.pr, entry.version);
        if unsquashed && self.pulls[consts.stacking.base(entry.pr)] != Pull::Merged {
            return self.begin_test(consts, &made, below);
        }
        match (self.still_stands(consts, &made, below + 1), unsquashed) {
            (false, _) => {}
            (true, false) => {
                self.record(Breach::Unfair, matches!(self.flaw, Flaw::Squash(_)));
                self.leave(consts, entry.pr, Place::Out);
            }
            (true, true) => {
                self.place[entry.pr] = Place::Fixing;
                self.out_head[entry.pr] = entry.version;
            }
        }
    }

    fn begin_test(&mut self, consts: &Consts, made: &Plan, count: usize) {
        if !self.still_stands(consts, made, count) {
            return;
        }
        let same_front = self.is_same_front(consts, made, count);
        self.record(Breach::NotTheFront, !same_front);
        self.plan = made.first(count);
        self.pc = Pc::Test;
        self.passed_to = -1;
        self.failed_at = count as i8 + 1;
    }

    fn stop_on_changed_check(&mut self, consts: &Consts) -> Option<()> {
        when(!self.stopped && !self.has_fine_check(consts))?;
        when(
            self.plan.phase != Phase::None
                || self.owed != Owed::Nothing
                || !self.ready(consts).is_empty(),
        )?;
        self.stopped = true;
        self.plan = Plan::default();
        self.check.shown = Some(self.check.file);
        Some(())
    }

    fn settle_check(&mut self) -> Option<()> {
        when(self.stopped && self.check.shown.is_some() && self.check.is_approved())?;
        self.stopped = false;
        self.check.shown = None;
        Some(())
    }

    fn show_check(&mut self, consts: &Consts) -> Option<()> {
        let shown = self.check.shown?;
        when(self.stopped && !self.has_fine_check(consts) && shown != self.check.file)?;
        self.check.shown = Some(self.check.file);
        Some(())
    }

    fn drop_old_check(&mut self, consts: &Consts) -> Option<()> {
        when(
            self.plan.phase == Phase::Ready
                && self.has_fine_check(consts)
                && !self.is_current(consts, &self.plan),
        )?;
        self.plan = Plan::default();
        Some(())
    }

    fn check_target(&mut self, consts: &Consts) -> Option<()> {
        let due = match self.owed {
            Owed::Nothing => false,
            Owed::Now => true,
            Owed::Later => self.ready(consts).is_empty() && !consts.is(Design::SkipsLastRun),
        };
        when(due && self.is_working(consts) && self.plan.phase == Phase::None)?;
        self.made = Plan {
            onto: self.fetched(),
            command: self.command(consts),
            ..Plan::default()
        };
        if self.made.command != Command::None {
            self.owed = Owed::Now;
        }
        self.pc = Pc::Target;
        self.note_start_of(self.made.command);
        Some(())
    }

    fn count_target_check(&mut self, consts: &Consts) {
        let made = std::mem::take(&mut self.made);
        self.pc = Pc::Top;
        if !self.counts(consts, &made) && !consts.is(Design::TrustsReplacedCheck) {
            return;
        }
        if !self.is_good(made.onto, made.command) {
            self.stopped = true;
            return;
        }
        let other = self.owed != Owed::Nothing && self.is_other_check(made.command);
        self.record(Breach::OtherCheck, other);
        self.owed = Owed::Nothing;
        self.surprise = false;
        include(&mut self.good, made.onto);
        self.note_run(made.onto, made.command);
        if made.command == Command::None {
            let landed = consts.prs().filter(|pr| self.place[*pr] == Place::Done);
            self.unchecked = self.unchecked.or(landed.collect());
        }
    }

    fn probe(&self) -> i8 {
        let size = self.plan.size() as i8;
        match self.failed_at {
            all if all == size + 1 => size,
            1 => 0,
            failed => ((self.passed_to.max(0) + failed) / 2).max(1),
        }
    }

    fn has_found_it(&self, consts: &Consts) -> bool {
        if consts.is(Design::BlamesTheLast) {
            self.failed_at == self.plan.size() as i8
        } else {
            self.failed_at == self.passed_to + 1
        }
    }

    fn is_testing(&self, consts: &Consts) -> bool {
        self.plan.phase == Phase::Test && self.counts(consts, &self.plan)
    }

    fn test(&mut self, consts: &Consts) -> Option<()> {
        when(self.is_testing(consts) && !self.has_found_it(consts))?;
        let (plan, probe) = (self.plan, self.probe());
        let count = probe as usize;
        self.note_start_of(plan.command);
        if !self.is_good(plan.tree(count), plan.command) {
            self.failed_at = probe;
            return Some(());
        }
        (1..=count).for_each(|k| include(&mut self.good, plan.tree(k)));
        self.note_run(plan.tree(count), plan.command);
        if let Some(last) = count.checked_sub(1) {
            self.plan.ran_up_to.insert(plan.group.as_slice()[last].pr);
        }
        self.passed_to = probe;
        if count == plan.size() {
            self.plan.phase = Phase::Ready;
            self.pc = Pc::Top;
        }
        Some(())
    }

    fn blame(&mut self, consts: &Consts) -> Option<()> {
        when(self.is_testing(consts) && self.has_found_it(consts))?;
        self.pc = Pc::Top;
        let plan = std::mem::take(&mut self.plan);
        let Some(before) = (self.failed_at as usize).checked_sub(1) else {
            self.stopped = true;
            return Some(());
        };
        let fair = !self.passes(plan.tree(before + 1)) && self.passes(plan.tree(before));
        self.record(Breach::Unfair, !fair);
        self.leave(consts, plan.group.as_slice()[before].pr, Place::Out);
        if self.passed_to >= 1 {
            self.plan = Plan {
                phase: Phase::Ready,
                ..plan.first(self.passed_to as usize)
            };
        }
        Some(())
    }

    fn cancel_test(&mut self, consts: &Consts) -> Option<()> {
        when(!self.is_testing(consts))?;
        self.pc = Pc::Top;
        if self.plan.phase == Phase::Test {
            self.plan = Plan::default();
        }
        Some(())
    }

    fn end_test_in_trouble(&mut self, consts: &Consts) -> Option<()> {
        when(self.plan.phase == Phase::Test && self.troubles < consts.max_troubles)?;
        self.troubles += 1;
        self.pc = Pc::Top;
        if !consts.is(Design::LeavesTestStuck) {
            self.plan = Plan::default();
        }
        Some(())
    }

    fn look_a_last_time(&mut self, consts: &Consts) -> Option<()> {
        when(
            self.is_working(consts)
                && self.plan.phase == Phase::Ready
                && self.is_current(consts, &self.plan)
                && self.may_go(consts)
                && (self.is_fresh() || consts.is(Design::SkipsLastLook)),
        )?;
        let entry = self.plan.group.first()?;
        if !self.on_target[entry.pr]
            && self.pulls[consts.stacking.base(entry.pr)] == Pull::Merged
            && !consts.is(Design::LeavesOldBase)
        {
            self.on_target[entry.pr] = true;
            return Some(());
        }
        let method = if consts.is(Design::ReadsMethodLate) {
            self.method[entry.pr]
        } else {
            entry.method
        };
        self.next_merge = Some(Merge {
            entry: Entry { method, ..entry },
            command: self.plan.command,
            want: self.plan.tree(1),
        });
        self.pc = Pc::Save;
        Some(())
    }

    fn has_an_ok(&self) -> bool {
        let token = self.plan.token();
        self.okd.iter().any(|ok| {
            token.changes.is_within(ok.changes)
                && token.tree == ok.tree
                && token.command == ok.command
        })
    }

    fn save(&mut self, consts: &Consts) -> Option<()> {
        let merge = self.next_merge.take()?;
        let ready = self.plan.phase == Phase::Ready;
        let stands = ready
            && self.may_go(consts)
            && (self.counts(consts, &self.plan) || consts.is(Design::ReadsCheckApart));
        if !stands && !consts.is(Design::SavesBlind) {
            self.pc = Pc::Top;
            return Some(());
        }
        let needs_ok = self.mode != Mode::Bypass || self.has_a_strangers_push();
        self.record(Breach::WithoutOk, needs_ok && ready && !self.has_an_ok());
        self.record(Breach::OtherCheck, self.is_other_check(merge.command));
        let chosen = self.method[merge.entry.pr];
        self.record(Breach::OtherMethod, merge.entry.method != chosen);
        self.intent = Some(merge);
        self.pc = Pc::Ask;
        Some(())
    }

    fn ask(&mut self, consts: &Consts) -> Option<()> {
        let entry = self.intent?.entry;
        let base = consts.stacking.base(entry.pr);
        let repeated = self.flight.entries().any(|asked| asked.pr == entry.pr);
        self.record(Breach::Repeated, repeated);
        let early = base != NO_BASE && self.pulls[base] != Pull::Merged;
        self.record(Breach::Early, early);
        let is_its_head = self.head[entry.pr] == entry.version;
        let red = is_its_head && self.checks[entry.pr] == Checks::Red;
        self.record(Breach::Red, red);
        let too_soon = is_its_head && self.seen_red.has(entry.pr);
        self.record(Breach::TooSoon, too_soon);
        self.record(Breach::AfterUntested, self.surprise);
        self.record(Breach::TakenOut, self.left.has(entry.pr));
        self.flight = self.flight.with(Change::Merged(entry));
        self.pc = Pc::Settle;
        self.refused = false;
        Some(())
    }

    fn settle(&mut self, consts: &Consts) -> Option<()> {
        when(
            self.flight == Changes::NONE || (consts.is(Design::ForgetsOldRequest) && !self.refused),
        )?;
        let merge = self.intent.take()?;
        let refused = std::mem::take(&mut self.refused);
        let Entry { pr, version, .. } = merge.entry;
        self.pc = Pc::Top;
        if self.pulls[pr] == Pull::Merged {
            self.settle_merged(consts, merge);
        } else if refused
            && self.pulls[pr] == Pull::Open
            && self.head[pr] == version
            && self.place[pr] == Place::Waiting
        {
            self.leave(consts, pr, Place::Blocked);
            self.plan = Plan::default();
        }
        Some(())
    }

    fn settle_merged(&mut self, consts: &Consts, merge: Merge) {
        let pr = merge.entry.pr;
        let landed = self.land_tree[pr];
        self.line = without(&self.line, Set::of(&[pr]));
        self.place[pr] = Place::Done;
        let plan = std::mem::take(&mut self.plan);
        let expected = landed == merge.want || consts.is(Design::TrustsTheMerge);
        let is_front = plan.group.first().is_some_and(|entry| entry.pr == pr);
        self.owed = match (merge.command, expected) {
            (Command::None, _) => Owed::Nothing,
            (_, false) => Owed::Now,
            (_, true) if is_front && plan.ran_up_to.has(pr) => Owed::Nothing,
            (_, true) => Owed::Later,
        };
        if merge.command == Command::None {
            self.unchecked.insert(pr);
        }
        if expected && plan.phase == Phase::Ready && is_front && plan.size() > 1 {
            self.plan = Plan {
                onto: merge.want,
                ..plan.after_first()
            };
        }
    }

    fn start_leaving(&mut self, consts: &Consts) -> Option<()> {
        when(
            self.line.is_empty()
                && (self.owed == Owed::Nothing || self.stopped || consts.is(Design::SkipsLastRun)),
        )?;
        self.pc = Pc::Leaving;
        Some(())
    }

    fn exit(&mut self, consts: &Consts) {
        let joined = std::mem::take(&mut self.kick);
        if joined && !consts.is(Design::MissesAJoin) {
            self.pc = Pc::Top;
        } else {
            self.pc = Pc::Off;
            self.drivers = 0;
        }
    }

    fn run(&mut self, consts: &Consts, step: RunnerStep) -> Option<()> {
        match step {
            RunnerStep::TopGone => self.see_gone(consts),
            RunnerStep::TopNotReady => self.send_not_ready_out(consts),
            RunnerStep::TopChecks => self.see_checks(consts),
            RunnerStep::TopStale => self.see_stale(consts),
            RunnerStep::TopCombine => self.combine(consts),
            RunnerStep::Begin => {
                self.begin(consts);
                Some(())
            }
            RunnerStep::CheckChanged => self.stop_on_changed_check(consts),
            RunnerStep::CheckSettled => self.settle_check(),
            RunnerStep::CheckShown => self.show_check(consts),
            RunnerStep::TopOldCheck => self.drop_old_check(consts),
            RunnerStep::TopTarget => self.check_target(consts),
            RunnerStep::TargetChecked => {
                self.count_target_check(consts);
                Some(())
            }
            RunnerStep::TestStep => self.test(consts),
            RunnerStep::TestTrouble => self.end_test_in_trouble(consts),
            RunnerStep::Blame => self.blame(consts),
            RunnerStep::TestCancelled => self.cancel_test(consts),
            RunnerStep::TopGo => self.look_a_last_time(consts),
            RunnerStep::Save => self.save(consts),
            RunnerStep::Ask => self.ask(consts),
            RunnerStep::Settle => self.settle(consts),
            RunnerStep::Leaving => self.start_leaving(consts),
            RunnerStep::Exit => {
                self.exit(consts);
                Some(())
            }
        }
    }

    fn crash(&mut self, consts: &Consts) -> Option<()> {
        when(self.crashes < consts.max_crashes && self.drivers > 0)?;
        self.crashes += 1;
        self.drivers = 0;
        self.pc = Pc::Off;
        self.passed_to = -1;
        self.failed_at = 0;
        self.next_merge = None;
        self.refused = false;
        self.kick = true;
        self.made = Plan::default();
        if consts.is(Design::ForgetsHoldInCrash) {
            self.awaits = PerPr::default();
        }
        Some(())
    }

    fn has_moved(&self, pr: u8) -> bool {
        self.head[pr] != self.out_head[pr]
    }

    fn rejoins(&self, consts: &Consts, pr: u8) -> bool {
        self.pulls[pr] == Pull::Open
            && match self.place[pr] {
                Place::Out | Place::Fixing => self.has_moved(pr),
                Place::Blocked => match self.flaw {
                    Flaw::Refused(refused) if refused == pr => self.has_moved(pr),
                    Flaw::NotReady(not_ready) => not_ready != pr,
                    _ => true,
                },
                Place::Held => self.has_fine_base(consts, pr),
                Place::Never | Place::Waiting | Place::Gone | Place::Done => false,
            }
    }

    fn bring_back(&mut self, consts: &Consts, pr: u8) -> Option<()> {
        when(self.rejoins(consts, pr))?;
        when(
            !consts.is(Design::UnblocksOnlyOnPush)
                || self.place[pr] != Place::Blocked
                || self.has_moved(pr),
        )?;
        when(
            !consts.is(Design::KeepsOutWhileRed)
                || self.place[pr] != Place::Blocked
                || self.checks[pr] != Checks::Red,
        )?;
        self.look_at_checks(consts, pr);
        self.out_head[pr] = 0;
        if self.place[pr] == Place::Fixing {
            self.place[pr] = Place::Waiting;
        } else if self.has_fine_base(consts, pr) {
            self.line.push(pr);
            self.place[pr] = Place::Waiting;
            self.kick = true;
        } else {
            self.place[pr] = Place::Held;
        }
        Some(())
    }

    fn watch(&mut self, consts: &Consts, pr: u8, sees: Watch) -> Option<()> {
        match sees {
            Watch::Back => self.bring_back(consts, pr),
            Watch::Gone => {
                when(self.place[pr].is_out() && self.pulls[pr] != Pull::Open)?;
                self.place[pr] = Place::Gone;
                self.out_head[pr] = 0;
                Some(())
            }
            Watch::Checks => {
                when(self.place[pr].is_out() && self.pulls[pr] == Pull::Open)?;
                let before = *self;
                self.look_at_checks(consts, pr);
                when(*self != before)
            }
            Watch::MinuteOver => {
                when(
                    self.place[pr].is_kept()
                        && self.pulls[pr] == Pull::Open
                        && matches!(self.awaits[pr], Awaits::FirstCheck(_))
                        && !self.minute_over.has(pr),
                )?;
                self.minute_over.insert(pr);
                Some(())
            }
        }
    }

    fn can_land(&self, consts: &Consts, request: Entry) -> bool {
        let Entry { pr, version, .. } = request;
        self.pulls[pr] == Pull::Open
            && (self.head[pr] == version || consts.is(Design::PinsNoHead))
            && !matches!(self.flaw, Flaw::Refused(refused) | Flaw::NotReady(refused) if refused == pr)
            && !self.conflicts(consts, self.target, pr, self.head[pr])
    }

    fn land(&mut self, request: Entry) {
        let pr = request.pr;
        let landed = Change::Merged(Entry {
            version: self.head[pr],
            ..request
        });
        let tree = if self.on_target[pr] {
            self.target = self.target.with(landed);
            self.target
        } else {
            Changes::elsewhere()
        };
        let untested = !self.good.has(&tree);
        self.pulls[pr] = Pull::Merged;
        self.land_tree[pr] = tree;
        self.surprise |= untested;
        self.record(Breach::Untested, untested);
    }

    fn answer(&mut self, consts: &Consts, answer: Answer, request: Entry) -> Option<()> {
        self.flight = self.flight.without(Change::Merged(request));
        match (answer, self.can_land(consts, request)) {
            (Answer::Land, true) => self.land(request),
            (Answer::Refuse, false) => {
                self.refused |= self.pc == Pc::Settle && self.is_merging(request.pr);
            }
            (Answer::Lose, _) if self.lost < consts.max_lost => self.lost += 1,
            _ => return None,
        }
        Some(())
    }

    fn happens_outside(&mut self, consts: &Consts) -> Option<()> {
        when(self.outside < consts.max_outside)?;
        self.outside += 1;
        Some(())
    }

    fn moves_target(&mut self, consts: &Consts) -> Option<()> {
        when(consts.race_push || !self.is_past_the_last_look())?;
        self.happens_outside(consts)
    }

    fn is_past_the_last_look(&self) -> bool {
        self.flight != Changes::NONE || matches!(self.pc, Pc::Save | Pc::Ask)
    }

    fn turn_checks(&mut self, consts: &Consts, pr: u8, from: Checks, to: Checks) -> Option<()> {
        let at_last_moment = to == Checks::Red && self.is_past_the_last_look();
        when(
            self.pulls[pr] == Pull::Open
                && self.checks[pr] == from
                && (consts.race_checks || !at_last_moment),
        )?;
        self.checks[pr] = to;
        Some(())
    }

    fn turn_checks_again(
        &mut self,
        consts: &Consts,
        pr: u8,
        from: Checks,
        to: Checks,
    ) -> Option<()> {
        when(self.turned < consts.max_checks)?;
        self.turned += 1;
        self.turn_checks(consts, pr, from, to)
    }

    fn merge_by_hand(&mut self, consts: &Consts, pr: u8) -> Option<()> {
        self.moves_target(consts)?;
        let version = self.head[pr];
        when(
            self.pulls[pr] == Pull::Open
                && self.on_target[pr]
                && !self.conflicts(consts, self.target, pr, version),
        )?;
        self.target = self.target.with(Change::Merged(Entry {
            pr,
            version,
            method: Method::Usual,
        }));
        self.pulls[pr] = Pull::Merged;
        self.land_tree[pr] = self.target;
        Some(())
    }

    fn push_head(&mut self, consts: &Consts, pr: u8, by_a_stranger: bool) -> Option<()> {
        when(self.pushes < consts.max_pushes && self.pulls[pr] == Pull::Open)?;
        self.pushes += 1;
        self.head[pr] += 1;
        if consts.max_checks > 0 {
            self.checks[pr] = Checks::Missing;
        }
        if by_a_stranger {
            self.strange = self.strange.with(Self::pushed_head(pr, self.head[pr]));
        }
        Some(())
    }

    fn act(&mut self, consts: &Consts) -> Option<()> {
        when(self.acts < consts.max_acts)?;
        self.acts += 1;
        Some(())
    }

    fn join(&mut self, consts: &Consts, pr: u8, at: usize) -> Option<()> {
        when(
            self.place[pr] == Place::Never
                && self.pulls[pr] == Pull::Open
                && self.has_fine_base(consts, pr)
                && !self.removed
                && (at == self.line.len() || consts.max_acts > 0),
        )?;
        self.line = inserted(&self.line, at, pr);
        when(consts.is_in_order(&self.line))?;
        self.place[pr] = Place::Waiting;
        self.awaits[pr] = Awaits::Nothing;
        self.minute_over.remove(pr);
        self.seen_red.remove(pr);
        self.kick = true;
        self.left.remove(pr);
        Some(())
    }

    fn take_out(&mut self, consts: &Consts, pr: u8) -> Option<()> {
        self.act(consts)?;
        when(self.place[pr].is_kept() && !self.is_merging(pr))?;
        self.left = self.left.with(pr).or(self.stacked_on(consts, pr));
        self.void_group_of(consts, pr);
        self.leave(consts, pr, Place::Never);
        Some(())
    }

    fn archive(&mut self, consts: &Consts, pr: u8) -> Option<()> {
        self.act(consts)?;
        when(self.place[pr].is_kept())?;
        if !self.is_merging(pr) {
            self.void_group_of(consts, pr);
            self.leave(consts, pr, Place::Gone);
        }
        Some(())
    }

    fn move_to(&mut self, consts: &Consts, pr: u8, at: usize) -> Option<()> {
        self.act(consts)?;
        when(
            self.place[pr].is_in_line()
                && !self.plan.has(pr)
                && !self.is_merging(pr)
                && self.line.as_slice()[at] != pr,
        )?;
        self.line = inserted(&without(&self.line, Set::of(&[pr])), at, pr);
        when(consts.is_in_order(&self.line) || consts.is(Design::AllowsAnyOrder))
    }

    fn change_mode(&mut self, consts: &Consts) -> Option<()> {
        self.act(consts)?;
        self.mode = self.mode.other();
        when(consts.modes.contains(&self.mode))
    }

    fn change_method(&mut self, consts: &Consts, pr: u8) -> Option<()> {
        self.act(consts)?;
        when(consts.methods && self.place[pr].is_in_line() && !self.is_merging(pr))?;
        self.method[pr] = self.method[pr].other();
        if self.plan.has(pr) && !consts.is(Design::KeepsGroupOnNewMethod) {
            self.plan = Plan::default();
        }
        Some(())
    }

    fn edit_check(&mut self, consts: &Consts, command: Command) -> Option<()> {
        when(self.edits < consts.max_edits && command != self.check.file)?;
        self.edits += 1;
        self.check.file = command;
        Some(())
    }

    fn save_check(&mut self, consts: &Consts, command: Command) -> Option<()> {
        self.act(consts)?;
        when(consts.max_edits > 0 && command != self.check.approved)?;
        self.check.file = command;
        self.check.approved = command;
        self.agreed.insert(command as u8);
        Some(())
    }

    fn start_again(&mut self, consts: &Consts) -> Option<()> {
        self.act(consts)?;
        let approves_any = consts.is(Design::ApprovesUnshownCheck);
        let shown = self.check.shown.take();
        when(self.stopped && (approves_any || shown.is_none_or(|it| it == self.check.file)))?;
        if let Some(shown) = shown {
            self.agreed.insert(shown as u8);
            self.check.approved = if approves_any { self.check.file } else { shown };
        }
        self.stopped = false;
        self.surprise = false;
        self.kick = true;
        Some(())
    }

    fn lead_starts(&mut self, consts: &Consts) -> Option<()> {
        self.act(consts)?;
        let approves = consts.is(Design::LeadApprovesCheck);
        when(self.stopped && self.mode == Mode::Bypass && (self.check.is_approved() || approves))?;
        self.check.shown = None;
        if approves {
            self.check.approved = self.check.file;
        }
        self.stopped = false;
        self.kick = true;
        Some(())
    }

    fn remove_project(&mut self, consts: &Consts) -> Option<()> {
        self.act(consts)?;
        when(self.intent.is_none() && !self.removed)?;
        self.removed = true;
        self.line.clear();
        for pr in consts.prs() {
            self.place[pr] = Place::Gone;
            self.out_head[pr] = 0;
        }
        self.plan = Plan::default();
        self.stopped = false;
        self.owed = Owed::Nothing;
        Some(())
    }

    fn see(&mut self, consts: &Consts) -> Option<()> {
        let token = self.plan.token();
        when(self.plan.phase == Phase::Ready && !self.may_go(consts) && token != self.seen)?;
        self.seen = token;
        Some(())
    }

    fn approve(&mut self, consts: &Consts) -> Option<()> {
        when(
            self.seen != Token::default()
                && self.plan.phase == Phase::Ready
                && !self.plan.ok
                && (self.plan.token() == self.seen || consts.is(Design::TakesOkForAnyGroup)),
        )?;
        self.plan.ok = true;
        include(&mut self.okd, std::mem::take(&mut self.seen));
        Some(())
    }

    fn go_on(&mut self, consts: &Consts, step: WorldStep) -> Option<()> {
        match step {
            WorldStep::SecondServer => {
                when(consts.is(Design::LocksNothing) && self.drivers == 1)?;
                self.drivers = 2;
                Some(())
            }
            WorldStep::Crash => self.crash(consts),
            WorldStep::PushTarget => {
                self.moves_target(consts)?;
                self.target = self.target.with(Change::Pushed(self.outside));
                Some(())
            }
            WorldStep::MergeByHand(pr) => self.merge_by_hand(consts, pr),
            WorldStep::Close(pr) => {
                self.happens_outside(consts)?;
                when(self.pulls[pr] == Pull::Open)?;
                self.pulls[pr] = Pull::Closed;
                Some(())
            }
            WorldStep::PushHead { pr, by_a_stranger } => self.push_head(consts, pr, by_a_stranger),
            WorldStep::ReasonGone => {
                self.happens_outside(consts)?;
                when(matches!(
                    self.flaw,
                    Flaw::Refused(_) | Flaw::NotReady(_) | Flaw::Remote
                ))?;
                self.flaw = Flaw::None;
                Some(())
            }
            WorldStep::CheckFails(pr) => {
                self.turn_checks_again(consts, pr, Checks::Passed, Checks::Red)
            }
            WorldStep::ChecksRerun(pr) => {
                self.turn_checks_again(consts, pr, Checks::Red, Checks::Running)
            }
            WorldStep::ChecksAppear(pr) => {
                self.turn_checks(consts, pr, Checks::Missing, Checks::Running)
            }
            WorldStep::ChecksEnd { pr, red } => {
                let end = if red { Checks::Red } else { Checks::Passed };
                self.turn_checks(consts, pr, Checks::Running, end)
            }
            WorldStep::Join { pr, at } => self.join(consts, pr, at),
            WorldStep::TakeOut(pr) => self.take_out(consts, pr),
            WorldStep::Archive(pr) => self.archive(consts, pr),
            WorldStep::Move { pr, at } => self.move_to(consts, pr, at),
            WorldStep::ChangeMode => self.change_mode(consts),
            WorldStep::ChangeMethod(pr) => self.change_method(consts, pr),
            WorldStep::EditCheck(command) => self.edit_check(consts, command),
            WorldStep::SaveCheck(command) => self.save_check(consts, command),
            WorldStep::StartAgain => self.start_again(consts),
            WorldStep::LeadStarts => self.lead_starts(consts),
            WorldStep::RemoveProject => self.remove_project(consts),
            WorldStep::See => self.see(consts),
            WorldStep::Approve => self.approve(consts),
        }
    }

    fn runner_steps(&self) -> &'static [RunnerStep] {
        match self.pc {
            Pc::Off => &[],
            Pc::Top => &[
                RunnerStep::TopGone,
                RunnerStep::TopNotReady,
                RunnerStep::TopChecks,
                RunnerStep::TopStale,
                RunnerStep::TopCombine,
                RunnerStep::CheckChanged,
                RunnerStep::CheckSettled,
                RunnerStep::CheckShown,
                RunnerStep::TopOldCheck,
                RunnerStep::TopTarget,
                RunnerStep::TopGo,
                RunnerStep::Leaving,
            ],
            Pc::Begin => &[RunnerStep::Begin],
            Pc::Test => &[
                RunnerStep::TopChecks,
                RunnerStep::CheckChanged,
                RunnerStep::TestStep,
                RunnerStep::TestTrouble,
                RunnerStep::Blame,
                RunnerStep::TestCancelled,
            ],
            Pc::Target => &[RunnerStep::TargetChecked],
            Pc::Save => &[RunnerStep::Save],
            Pc::Ask => &[RunnerStep::Ask],
            Pc::Settle => &[RunnerStep::Settle],
            Pc::Leaving => &[RunnerStep::Exit],
        }
    }

    fn acts_on(&self, consts: &Consts, pr: u8, out: &mut Vec<WorldStep>) {
        if self.outside < consts.max_outside {
            out.extend([WorldStep::MergeByHand(pr), WorldStep::Close(pr)]);
        }
        if self.pushes < consts.max_pushes {
            let who: &[bool] = if consts.strangers {
                &[false, true]
            } else {
                &[false]
            };
            out.extend(
                who.iter()
                    .map(|&by_a_stranger| WorldStep::PushHead { pr, by_a_stranger }),
            );
        }
        if consts.max_checks > 0 {
            out.extend([
                WorldStep::CheckFails(pr),
                WorldStep::ChecksRerun(pr),
                WorldStep::ChecksAppear(pr),
                WorldStep::ChecksEnd { pr, red: false },
                WorldStep::ChecksEnd { pr, red: true },
            ]);
        }
        let free = self.first_free();
        if self.place[pr] == Place::Never {
            out.extend((free..=self.line.len()).map(|at| WorldStep::Join { pr, at }));
        }
        if self.acts < consts.max_acts && self.place[pr].is_kept() {
            out.extend([
                WorldStep::TakeOut(pr),
                WorldStep::Archive(pr),
                WorldStep::ChangeMethod(pr),
            ]);
            out.extend((free..self.line.len()).map(|at| WorldStep::Move { pr, at }));
        }
    }

    fn world_steps(&self, consts: &Consts) -> Vec<WorldStep> {
        let mut out = vec![
            WorldStep::SecondServer,
            WorldStep::Crash,
            WorldStep::See,
            WorldStep::Approve,
        ];
        if self.outside < consts.max_outside {
            out.extend([WorldStep::PushTarget, WorldStep::ReasonGone]);
        }
        if self.edits < consts.max_edits {
            out.extend(Command::ALL.map(WorldStep::EditCheck));
        }
        if self.acts < consts.max_acts {
            out.extend(Command::ALL.map(WorldStep::SaveCheck));
            out.extend([
                WorldStep::ChangeMode,
                WorldStep::StartAgain,
                WorldStep::LeadStarts,
                WorldStep::RemoveProject,
            ]);
        }
        consts
            .prs()
            .for_each(|pr| self.acts_on(consts, pr, &mut out));
        out
    }

    fn is_consistent(&self, consts: &Consts) -> bool {
        let in_line: Set = consts
            .prs()
            .filter(|pr| self.place[*pr].is_in_line())
            .collect();
        let line: Set = self.line.iter().copied().collect();
        let is_front = self.line.iter().filter(|pr| self.plan.has(**pr)).eq(self
            .plan
            .group
            .iter()
            .map(|entry| &entry.pr));
        line == in_line
            && self.line.len() == line.len()
            && (self.plan.phase == Phase::None || (!self.plan.group.is_empty() && is_front))
            && (self.pc == Pc::Off) == (self.drivers == 0)
    }

    fn tried_the_target(&self, consts: &Consts) -> bool {
        let made_it = |pr| {
            self.place[pr] == Place::Done
                && self.land_tree[pr] == self.target
                && !self.unchecked.has(pr)
        };
        let at_rest = self.pc == Pc::Off && !self.kick && !self.stopped;
        !(at_rest && consts.prs().any(made_it)) || self.ran.has(&self.target)
    }

    fn waits_for_somebody(&self, consts: &Consts, pr: u8) -> bool {
        let needs_ok = self.plan.phase == Phase::Ready
            && !self.may_go(consts)
            && self.is_fresh()
            && self.counts(consts, &self.plan);
        self.stopped
            || !self.has_right_remote(consts)
            || needs_ok
            || self.waits_for_one_below(consts, pr)
            || (self.pulls[pr] == Pull::Open
                && self.awaits[pr] == Awaits::Checks
                && matches!(self.checks[pr], Checks::Red | Checks::Running))
    }

    fn is_settled(&self, consts: &Consts) -> bool {
        let is_left_alone = |pr| {
            let place: Place = self.place[pr];
            let is_away = place.is_out() || place == Place::Fixing;
            (place != Place::Waiting || self.waits_for_somebody(consts, pr))
                && !self.rejoins(consts, pr)
                && !(is_away && self.pulls[pr] != Pull::Open)
        };
        self.intent.is_none()
            && self.flight == Changes::NONE
            && self.not_ready(consts).is_none()
            && self.with_checks_seen(consts) == *self
            && consts.prs().all(is_left_alone)
    }
}

const START: u16 = 0;
const RUNNER: u16 = 1;
const GITHUB: u16 = 2;

impl Model for MergeLine {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;

    const HAS_LEADS_TO: bool = true;
    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains, and a group is always the front of the line.",
            holds: Self::is_consistent,
        },
        Rule {
            name: "TestedAsMerged",
            means: "A merge the line asks for gives a tree that a passing test covered.",
            holds: |s, _| s.kept(Breach::Untested),
        },
        Rule {
            name: "StopsAfterUntested",
            means: "After a merge landed in another tree, the line asks for no more until the target has passed the check or the user starts it again.",
            holds: |s, _| s.kept(Breach::AfterUntested),
        },
        Rule {
            name: "MergedOnce",
            means: "The line never asks for a pull request while an earlier request for it can still land.",
            holds: |s, _| s.kept(Breach::Repeated),
        },
        Rule {
            name: "OkWhereNeeded",
            means: "Outside bypass, or with somebody else's commits in the group, a merge is part of a group the user said OK to, with those heads and that final tree.",
            holds: |s, _| s.kept(Breach::WithoutOk),
        },
        Rule {
            name: "BaseFirst",
            means: "A stacked pull request is asked for only after the one below it has merged.",
            holds: |s, _| s.kept(Breach::Early),
        },
        Rule {
            name: "OneRunner",
            means: "At most one runner drives a line.",
            holds: |s, _| s.drivers <= 1,
        },
        Rule {
            name: "RightOneOut",
            means: "An entry goes out as failing only if the ones before it pass without it and fail with it, and never for a clash the squash below it caused.",
            holds: |s, _| s.kept(Breach::Unfair),
        },
        Rule {
            name: "TakenOutStaysOut",
            means: "Once a take-out is accepted, the line doesn't merge that entry.",
            holds: |s, _| s.kept(Breach::TakenOut),
        },
        Rule {
            name: "TargetTried",
            means: "The line isn't left empty with a target it made and the check never ran on, unless the project had no check then.",
            holds: Self::tried_the_target,
        },
        Rule {
            name: "TestsTheFront",
            means: "The group tested is the front of the line at the moment it is saved, each with the method it has then.",
            holds: |s, _| s.kept(Breach::NotTheFront),
        },
        Rule {
            name: "MergesAsChosen",
            means: "A pull request merges by the method chosen for it.",
            holds: |s, _| s.kept(Breach::OtherMethod),
        },
        Rule {
            name: "OnlyApprovedRuns",
            means: "A check command runs only after the user approved it.",
            holds: |s, _| s.kept(Breach::UnseenCommand),
        },
        Rule {
            name: "CheckedAsApproved",
            means: "A merge is asked for, and a target's check is cleared, only on the command the user approves now, while the file still holds it.",
            holds: |s, _| s.kept(Breach::OtherCheck),
        },
        Rule {
            name: "RedNeverMerges",
            means: "The line never asks for a pull request while one of its own checks at GitHub fails.",
            holds: |s, _| s.kept(Breach::Red),
        },
        Rule {
            name: "WaitsForChecks",
            means: "Once the line has read a failing check, it asks for that pull request only after its checks have ended and none failed, or a commit had none for its first minute.",
            holds: |s, _| s.kept(Breach::TooSoon),
        },
        Rule {
            name: "HeldInPlace",
            means: "A failing check never moves a pull request in the line or takes it out.",
            holds: |s, _| s.kept(Breach::LostItsPlace),
        },
    ];

    fn init(consts: &Consts) -> Vec<Self> {
        assert!(
            usize::from(consts.prs) <= MAX_PRS
                && consts.max_pushes < VERSIONS
                && consts.max_outside <= TARGET_PUSHES,
            "a tree has no room for these changes"
        );
        let approved: &[Command] = if consts.max_edits > 0 {
            &[Command::None, Command::First]
        } else {
            &[Command::First]
        };
        let starts = consts.flaws().into_iter().flat_map(|flaw| {
            consts
                .modes
                .iter()
                .flat_map(move |mode| approved.iter().map(move |command| (flaw, *mode, *command)))
        });
        starts
            .map(|(flaw, mode, approved)| Self::before_anyone_joins(consts, flaw, mode, approved))
            .collect()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        if self.kick {
            out.push(Action::Start);
        }
        out.extend(self.runner_steps().iter().copied().map(Action::Runner));
        for request in self.flight.entries() {
            out.extend(
                [Answer::Land, Answer::Refuse, Answer::Lose]
                    .map(|answer| Action::GitHub { answer, request }),
            );
        }
        for pr in consts.prs() {
            out.extend(
                [Watch::Back, Watch::Gone, Watch::Checks, Watch::MinuteOver]
                    .map(|sees| Action::Watch { pr, sees }),
            );
        }
        out.extend(self.world_steps(consts).into_iter().map(Action::World));
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        match *action {
            Action::Start => next.start(),
            Action::Runner(step) => next.run(consts, step),
            Action::GitHub { answer, request } => next.answer(consts, answer, request),
            Action::Watch { pr, sees } => next.watch(consts, pr, sees),
            Action::World(step) => next.go_on(consts, step),
        }?;
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        if self.pc != Pc::Test {
            live.passed_to = -1;
            live.failed_at = 0;
        }
        for pr in consts.prs() {
            live.drop_dead_values_of(pr);
        }
        if !consts.trusts_the_file() {
            live.agreed = [self.check.approved, self.plan.command, self.made.command]
                .into_iter()
                .map(|command| command as u8)
                .filter(|command| self.agreed.has(*command))
                .collect();
        }
        live.good.retain(|tree| self.may_land_as(*tree));
        live.ran
            .retain(|tree| self.may_land_as(*tree) || *tree == self.target);
        live.okd.retain(|ok| self.may_ask_about(ok));
        if !consts.is(Design::TakesOkForAnyGroup) && !self.may_ask_about(&self.seen) {
            live.seen = Token::default();
        }
        live
    }

    fn leads_to(consts: &Consts) -> Vec<LeadsTo<Self>> {
        let goes_on = consts.prs().map(|pr| LeadsTo {
            name: "HeldGoesOn",
            means: "One held for its checks goes on once they have ended and none failed.",
            from: Box::new(move |s: &Self, _: &Consts| s.is_held_for_nothing(pr)),
            to: Box::new(move |s: &Self, _: &Consts| !s.is_held_for_nothing(pr)),
        });
        let never_stuck = LeadsTo {
            name: "NeverStuck",
            means: "Again and again the line reaches a point where nothing is left for the server to do.",
            from: Box::new(|_, _| true),
            to: Box::new(Self::is_settled),
        };
        std::iter::once(never_stuck).chain(goes_on).collect()
    }

    fn weakly_fair(&self, _: &Consts, action: &Action, next: &Self, out: &mut Vec<u16>) {
        if self == next {
            return;
        }
        match action {
            Action::Start => out.push(START),
            Action::Runner(_) => out.push(RUNNER),
            Action::GitHub { .. } => out.push(GITHUB),
            Action::Watch { pr, sees } => {
                let clock = match sees {
                    Watch::MinuteOver => MAX_PRS as u16,
                    Watch::Back | Watch::Gone | Watch::Checks => 0,
                };
                out.push(GITHUB + clock + u16::from(*pr));
            }
            Action::World(_) => {}
        }
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Start => "the server starts the line's runner".into(),
            Action::Runner(step) => say_runner(*step).into(),
            Action::GitHub { answer, request } => match answer {
                Answer::Land => format!("GitHub merges #{}", request.pr),
                Answer::Refuse => format!("GitHub refuses to merge #{}", request.pr),
                Answer::Lose => {
                    format!("the request to merge #{} never reaches GitHub", request.pr)
                }
            },
            Action::Watch { pr, sees } => match sees {
                Watch::Back => format!("#{pr} was fixed or let through and goes back in line"),
                Watch::Gone => format!("the server forgets #{pr}, which is no longer open"),
                Watch::Checks => format!("the server reads the checks of #{pr}, which is out"),
                Watch::MinuteOver => format!("a minute passes and #{pr} still waits for a check"),
            },
            Action::World(step) => say_world(*step),
        }
    }

    fn scene(&self) -> String {
        let names = |plan: &Plan| {
            let names: Vec<_> = plan
                .group
                .iter()
                .map(|entry| format!("#{}", entry.pr))
                .collect();
            names.join(", ")
        };
        let line: Vec<_> = self.line.iter().map(|pr| format!("#{pr}")).collect();
        match (self.stopped, self.intent, self.plan.phase) {
            (true, ..) => "The line is stopped until you or the Lead start it again".into(),
            (_, Some(merge), _) => format!("#{} is merging", merge.entry.pr),
            (_, _, Phase::Test) => format!("{} checking together", names(&self.plan)),
            (_, _, Phase::Ready) if self.plan.ok || self.mode == Mode::Bypass => {
                format!("{} passed and may merge", names(&self.plan))
            }
            (_, _, Phase::Ready) => format!("{} passed and need your OK", names(&self.plan)),
            _ if self.owed == Owed::Now => {
                "The target is checked before anything else merges".into()
            }
            _ if line.is_empty() => "Nobody is in line".into(),
            _ => format!("{} in line", line.join(", ")),
        }
    }
}

impl MergeLine {
    fn is_held_for_nothing(&self, pr: u8) -> bool {
        self.place[pr] == Place::Waiting
            && self.pulls[pr] == Pull::Open
            && self.is_held(pr)
            && self.checks[pr] == Checks::Passed
    }

    fn drop_dead_values_of(&mut self, pr: u8) {
        let place = self.place[pr];
        let watches_head = matches!(place, Place::Out | Place::Fixing | Place::Blocked);
        let is_picked = self.plan.has(pr)
            || self.made.has(pr)
            || self.is_merging(pr)
            || self.next_merge.is_some_and(|merge| merge.entry.pr == pr);
        if !watches_head {
            self.out_head[pr] = 0;
        }
        if self.pulls[pr] != Pull::Open {
            self.head[pr] = 1;
            self.checks[pr] = Checks::Passed;
        }
        if !place.is_kept() && !is_picked {
            self.awaits[pr] = Awaits::Nothing;
            self.minute_over.remove(pr);
            self.seen_red.remove(pr);
        }
        if is_picked {
            return;
        }
        if matches!(place, Place::Gone | Place::Done) {
            self.method[pr] = Method::Usual;
        }
        self.left.remove(pr);
        if self.land_tree[pr] != self.target {
            self.land_tree[pr] = Changes::NONE;
            self.unchecked.remove(pr);
            if place == Place::Done {
                self.place[pr] = Place::Gone;
            }
        }
    }

    fn may_land_as(&self, tree: Changes) -> bool {
        let may_still_land = |change| match change {
            Change::Merged(entry) => {
                self.pulls[entry.pr] == Pull::Open && entry.version == self.head[entry.pr]
            }
            Change::Pushed(_) | Change::Elsewhere => true,
        };
        tree.has(Change::Elsewhere)
            || (tree != self.target
                && self.target.is_within(tree)
                && tree.minus(self.target).iter().all(may_still_land))
    }

    fn may_ask_about(&self, ok: &Token) -> bool {
        let is_in = |plan: &Plan| (1..=plan.size()).any(|count| plan.tree(count) == ok.tree);
        self.may_land_as(ok.tree) || is_in(&self.plan) || is_in(&self.made)
    }

    fn before_anyone_joins(consts: &Consts, flaw: Flaw, mode: Mode, approved: Command) -> Self {
        let exists = |pr| pr <= consts.prs;
        Self {
            target: Changes::NONE,
            pulls: PerPr::default(),
            head: PerPr::new(|pr| u8::from(exists(pr))),
            on_target: PerPr::new(|pr| exists(pr) && consts.stacking.base(pr) == NO_BASE),
            land_tree: PerPr::default(),
            flight: Changes::NONE,
            line: Line::default(),
            place: PerPr::default(),
            out_head: PerPr::default(),
            plan: Plan::default(),
            intent: None,
            stopped: false,
            owed: Owed::Nothing,
            method: PerPr::default(),
            check: CheckCommand {
                file: Command::First,
                approved,
                shown: None,
            },
            made: Plan::default(),
            drivers: 0,
            pc: Pc::Off,
            passed_to: -1,
            failed_at: 0,
            next_merge: None,
            refused: false,
            kick: false,
            mode,
            seen: Token::default(),
            removed: false,
            flaw,
            acts: 0,
            outside: 0,
            pushes: 0,
            crashes: 0,
            lost: 0,
            edits: 0,
            troubles: 0,
            agreed: Set::of(&[approved as u8]),
            good: Seq::default(),
            ran: Seq::default(),
            strange: Changes::NONE,
            okd: Seq::default(),
            left: Set::EMPTY,
            unchecked: Set::EMPTY,
            surprise: false,
            breaches: Set::EMPTY,
            checks: PerPr::default(),
            awaits: PerPr::default(),
            minute_over: Set::EMPTY,
            seen_red: Set::EMPTY,
            turned: 0,
        }
    }
}

fn say_runner(step: RunnerStep) -> &'static str {
    match step {
        RunnerStep::TopGone => "the server sees a pull request was merged or closed at GitHub",
        RunnerStep::TopNotReady => "one that is a draft, behind or needs a review goes out",
        RunnerStep::TopChecks => "the server reads the pull requests' own checks at GitHub",
        RunnerStep::TopStale => "something in the group changed, so it is tested again",
        RunnerStep::TopCombine => "the server combines the front of the line",
        RunnerStep::Begin => "the server saves the group it combined, or who doesn't combine",
        RunnerStep::CheckChanged => "the check command changed, so the line stops and shows it",
        RunnerStep::CheckSettled => {
            "the check command is the approved one again, so the line goes on"
        }
        RunnerStep::CheckShown => "the line shows the check command that changed again",
        RunnerStep::TopOldCheck => "the group passed another check command, so it is tested again",
        RunnerStep::TopTarget => "the check runs on the target by itself",
        RunnerStep::TargetChecked => "the target's check ends",
        RunnerStep::TestStep => "the check runs on a combination",
        RunnerStep::TestTrouble => "a full disk or a lost connection ends the check",
        RunnerStep::Blame => "the entry that breaks the group goes out",
        RunnerStep::TestCancelled => "the check is stopped",
        RunnerStep::TopGo => "the server looks at the target and the pull request a last time",
        RunnerStep::Save => "the server saves which merge it is about to ask for",
        RunnerStep::Ask => "the server asks GitHub to merge",
        RunnerStep::Settle => "the server reads whether it merged, and into which tree",
        RunnerStep::Leaving => "the runner finds the line empty",
        RunnerStep::Exit => "the runner lets go of the line",
    }
}

fn say_world(step: WorldStep) -> String {
    match step {
        WorldStep::SecondServer => "a second server starts driving the same line".into(),
        WorldStep::Crash => "the server dies".into(),
        WorldStep::PushTarget => "somebody pushes to the target branch".into(),
        WorldStep::MergeByHand(pr) => format!("somebody merges #{pr} by hand"),
        WorldStep::Close(pr) => format!("somebody closes #{pr}"),
        WorldStep::PushHead { pr, by_a_stranger } => {
            let who = if by_a_stranger {
                "a stranger"
            } else {
                "an agent"
            };
            format!("{who} pushes to #{pr}")
        }
        WorldStep::ReasonGone => {
            "the reason GitHub refused a merge, or the wrong remote, goes away".into()
        }
        WorldStep::CheckFails(pr) => format!("a check of #{pr} fails at GitHub"),
        WorldStep::ChecksRerun(pr) => format!("the checks of #{pr} run again"),
        WorldStep::ChecksAppear(pr) => format!("GitHub starts the checks of #{pr}'s new commit"),
        WorldStep::ChecksEnd { pr, red: false } => format!("the checks of #{pr} pass"),
        WorldStep::ChecksEnd { pr, red: true } => {
            format!("the checks of #{pr} end, and one failed")
        }
        WorldStep::Join { pr, at } => format!("you put #{pr} in line at place {}", at + 1),
        WorldStep::TakeOut(pr) => format!("you take #{pr} out"),
        WorldStep::Archive(pr) => {
            format!("you archive #{pr}'s workstream or change its pull request")
        }
        WorldStep::Move { pr, at } => format!("you move #{pr} to place {}", at + 1),
        WorldStep::ChangeMode => "you change the Lead's permission mode".into(),
        WorldStep::ChangeMethod(pr) => format!("you change how #{pr} merges"),
        WorldStep::EditCheck(_) => "somebody changes the check command in the settings file".into(),
        WorldStep::SaveCheck(_) => "you save another check command in the settings".into(),
        WorldStep::StartAgain => "you start the line again".into(),
        WorldStep::LeadStarts => "the Lead starts the line again".into(),
        WorldStep::RemoveProject => "you remove the project".into(),
        WorldStep::See => "you read the group that is ready".into(),
        WorldStep::Approve => "you say OK to the group you read".into(),
    }
}

const CALM: Consts = Consts {
    design: Design::Current,
    prs: 2,
    stacking: Stacking::Flat,
    flaws: &[FlawKind::None],
    modes: &[Mode::Bypass],
    max_group: 3,
    max_acts: 0,
    max_outside: 0,
    max_pushes: 0,
    max_crashes: 0,
    max_lost: 0,
    race_push: false,
    methods: false,
    max_edits: 0,
    max_troubles: 0,
    strangers: false,
    max_checks: 0,
    race_checks: false,
};

const EVERY_RULE: &[&str] = &[
    "TypeOK",
    "TestedAsMerged",
    "StopsAfterUntested",
    "MergedOnce",
    "OkWhereNeeded",
    "BaseFirst",
    "OneRunner",
    "RightOneOut",
    "TakenOutStaysOut",
    "TargetTried",
    "TestsTheFront",
    "MergesAsChosen",
    "OnlyApprovedRuns",
    "CheckedAsApproved",
    "NeverStuck",
];

const EVERY_RULE_OF_CHECKS: &[&str] = &[
    "TypeOK",
    "TestedAsMerged",
    "StopsAfterUntested",
    "MergedOnce",
    "OkWhereNeeded",
    "BaseFirst",
    "OneRunner",
    "RightOneOut",
    "TakenOutStaysOut",
    "TargetTried",
    "TestsTheFront",
    "MergesAsChosen",
    "OnlyApprovedRuns",
    "CheckedAsApproved",
    "NeverStuck",
    "RedNeverMerges",
    "WaitsForChecks",
    "HeldInPlace",
    "HeldGoesOn",
];

const LIVE: &[&str] = &["TypeOK", "NeverStuck"];

fn config(name: &'static str, rules: &'static [&'static str], consts: Consts) -> Box<dyn Check> {
    Box::new(Config::<MergeLine> {
        name,
        consts,
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![
        config(
            "any_push-github",
            &["OkWhereNeeded"],
            Consts {
                design: Design::MergesStrangers,
                max_pushes: 1,
                strangers: true,
                ..CALM
            },
        ),
        config(
            "begin_blind-people",
            &["TestsTheFront"],
            Consts {
                design: Design::BeginsBlind,
                max_acts: 1,
                ..CALM
            },
        ),
        config(
            "blame_last-find",
            &["RightOneOut"],
            Consts {
                design: Design::BlamesTheLast,
                prs: 3,
                flaws: &[FlawKind::Bad],
                ..CALM
            },
        ),
        config(
            "blind_ok-github",
            &["OkWhereNeeded"],
            Consts {
                design: Design::TakesOkForAnyGroup,
                modes: &[Mode::Ask],
                max_pushes: 1,
                ..CALM
            },
        ),
        config(
            "check_apart-check",
            &["CheckedAsApproved"],
            Consts {
                design: Design::ReadsCheckApart,
                max_acts: 1,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "current-check",
            EVERY_RULE,
            Consts {
                modes: &[Mode::Bypass, Mode::Ask],
                max_group: 2,
                max_acts: 2,
                max_crashes: 1,
                max_edits: 2,
                ..CALM
            },
        ),
        config(
            "current-crash",
            EVERY_RULE,
            Consts {
                stacking: Stacking::Pair,
                flaws: &[FlawKind::None, FlawKind::Bad, FlawKind::Refused],
                max_outside: 1,
                max_pushes: 1,
                max_crashes: 2,
                max_lost: 1,
                ..CALM
            },
        ),
        config(
            "current-find",
            EVERY_RULE,
            Consts {
                prs: 4,
                flaws: &[
                    FlawKind::None,
                    FlawKind::Bad,
                    FlawKind::Pair,
                    FlawKind::Conflict,
                    FlawKind::Refused,
                    FlawKind::Target,
                ],
                max_group: 4,
                max_pushes: 1,
                ..CALM
            },
        ),
        config(
            "current-github",
            EVERY_RULE,
            Consts {
                prs: 3,
                flaws: &[FlawKind::None, FlawKind::Pair, FlawKind::Conflict],
                modes: &[Mode::Bypass, Mode::Ask],
                max_outside: 1,
                max_pushes: 1,
                strangers: true,
                ..CALM
            },
        ),
        config(
            "current-live_check",
            EVERY_RULE,
            Consts {
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 1,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "current-live_crash",
            EVERY_RULE,
            Consts {
                stacking: Stacking::Pair,
                flaws: &[FlawKind::None, FlawKind::Refused],
                max_pushes: 1,
                max_crashes: 1,
                max_lost: 1,
                ..CALM
            },
        ),
        config(
            "current-live_flaws",
            EVERY_RULE,
            Consts {
                flaws: &[
                    FlawKind::None,
                    FlawKind::Bad,
                    FlawKind::Pair,
                    FlawKind::Conflict,
                    FlawKind::Refused,
                    FlawKind::Target,
                ],
                modes: &[Mode::Bypass, Mode::Ask],
                max_pushes: 1,
                ..CALM
            },
        ),
        config(
            "current-live_people",
            EVERY_RULE,
            Consts {
                stacking: Stacking::Pair,
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 1,
                max_outside: 1,
                ..CALM
            },
        ),
        config(
            "current-live_race",
            EVERY_RULE,
            Consts {
                flaws: &[FlawKind::None, FlawKind::Push],
                max_acts: 1,
                max_outside: 1,
                max_crashes: 1,
                race_push: true,
                ..CALM
            },
        ),
        config(
            "current-live_remote",
            EVERY_RULE,
            Consts {
                flaws: &[FlawKind::Remote],
                modes: &[Mode::Bypass, Mode::Ask],
                max_outside: 1,
                ..CALM
            },
        ),
        config(
            "current-live_stack",
            EVERY_RULE,
            Consts {
                prs: 3,
                stacking: Stacking::Chain,
                flaws: &[FlawKind::Squash],
                max_pushes: 1,
                ..CALM
            },
        ),
        config(
            "current-live_trouble",
            EVERY_RULE,
            Consts {
                flaws: &[
                    FlawKind::None,
                    FlawKind::Bad,
                    FlawKind::Pair,
                    FlawKind::Conflict,
                    FlawKind::Refused,
                    FlawKind::Target,
                ],
                max_crashes: 1,
                max_troubles: 1,
                ..CALM
            },
        ),
        config(
            "current-live_unblock",
            EVERY_RULE,
            Consts {
                flaws: &[FlawKind::Refused],
                max_outside: 1,
                ..CALM
            },
        ),
        config(
            "current-method",
            EVERY_RULE,
            Consts {
                prs: 3,
                flaws: &[FlawKind::None, FlawKind::Bad],
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 2,
                methods: true,
                ..CALM
            },
        ),
        config(
            "current-people",
            EVERY_RULE,
            Consts {
                prs: 3,
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 2,
                ..CALM
            },
        ),
        config(
            "current-race",
            EVERY_RULE,
            Consts {
                flaws: &[FlawKind::None, FlawKind::Push],
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 1,
                max_outside: 1,
                max_crashes: 1,
                race_push: true,
                ..CALM
            },
        ),
        config(
            "current-red",
            EVERY_RULE_OF_CHECKS,
            Consts {
                prs: 3,
                modes: &[Mode::Bypass, Mode::Ask],
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "current-red_crash",
            EVERY_RULE_OF_CHECKS,
            Consts {
                stacking: Stacking::Pair,
                max_pushes: 1,
                max_crashes: 1,
                max_lost: 1,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "current-red_minute",
            EVERY_RULE_OF_CHECKS,
            Consts {
                max_pushes: 2,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "current-red_out",
            EVERY_RULE_OF_CHECKS,
            Consts {
                flaws: &[
                    FlawKind::NotReady,
                    FlawKind::Refused,
                    FlawKind::Bad,
                    FlawKind::Conflict,
                ],
                max_outside: 1,
                max_pushes: 1,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "current-red_people",
            EVERY_RULE_OF_CHECKS,
            Consts {
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 1,
                max_outside: 1,
                max_pushes: 1,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "current-red_race",
            EVERY_RULE_OF_CHECKS,
            Consts {
                race_checks: true,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "current-red_stack",
            EVERY_RULE_OF_CHECKS,
            Consts {
                prs: 3,
                stacking: Stacking::Chain,
                flaws: &[FlawKind::None, FlawKind::Squash],
                modes: &[Mode::Bypass, Mode::Ask],
                max_pushes: 1,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "current-red_stop",
            EVERY_RULE_OF_CHECKS,
            Consts {
                flaws: &[FlawKind::Target],
                max_acts: 1,
                max_outside: 1,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "current-remote",
            EVERY_RULE,
            Consts {
                flaws: &[FlawKind::Remote],
                modes: &[Mode::Bypass, Mode::Ask],
                max_acts: 1,
                max_outside: 2,
                max_crashes: 1,
                ..CALM
            },
        ),
        config(
            "current-stack",
            EVERY_RULE,
            Consts {
                prs: 3,
                stacking: Stacking::Chain,
                flaws: &[FlawKind::None, FlawKind::Bad, FlawKind::Squash],
                max_acts: 1,
                max_outside: 1,
                max_pushes: 1,
                ..CALM
            },
        ),
        config(
            "current-target",
            EVERY_RULE,
            Consts {
                flaws: &[FlawKind::None, FlawKind::Push],
                max_acts: 1,
                max_outside: 1,
                max_crashes: 1,
                race_push: true,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "free_order-people",
            &["BaseFirst"],
            Consts {
                design: Design::AllowsAnyOrder,
                stacking: Stacking::Pair,
                max_acts: 1,
                ..CALM
            },
        ),
        config(
            "keep_group-people",
            &["MergesAsChosen"],
            Consts {
                design: Design::KeepsGroupOnNewMethod,
                max_acts: 1,
                methods: true,
                ..CALM
            },
        ),
        config(
            "late_method-people",
            &["TestedAsMerged"],
            Consts {
                design: Design::ReadsMethodLate,
                max_acts: 1,
                methods: true,
                ..CALM
            },
        ),
        config(
            "lead_approves-check",
            &["OnlyApprovedRuns"],
            Consts {
                design: Design::LeadApprovesCheck,
                max_acts: 1,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "lost_wake-live",
            LIVE,
            Consts {
                design: Design::MissesAJoin,
                ..CALM
            },
        ),
        config(
            "no_last_run-people",
            &["TargetTried"],
            Consts {
                design: Design::SkipsLastRun,
                max_acts: 1,
                ..CALM
            },
        ),
        config(
            "no_lock-crash",
            &["OneRunner"],
            Consts {
                design: Design::LocksNothing,
                ..CALM
            },
        ),
        config(
            "no_look-github",
            &["TestedAsMerged"],
            Consts {
                design: Design::SkipsLastLook,
                max_outside: 1,
                ..CALM
            },
        ),
        config(
            "no_pin-github",
            &["TestedAsMerged"],
            Consts {
                design: Design::PinsNoHead,
                max_pushes: 1,
                ..CALM
            },
        ),
        config(
            "no_retarget-stack",
            &["TestedAsMerged"],
            Consts {
                design: Design::LeavesOldBase,
                stacking: Stacking::Pair,
                ..CALM
            },
        ),
        config(
            "no_settle-crash",
            &["MergedOnce"],
            Consts {
                design: Design::ForgetsOldRequest,
                max_crashes: 1,
                ..CALM
            },
        ),
        config(
            "no_unblock-live",
            LIVE,
            Consts {
                design: Design::UnblocksOnlyOnPush,
                flaws: &[FlawKind::Refused],
                max_outside: 1,
                ..CALM
            },
        ),
        config(
            "no_verify-race",
            &["StopsAfterUntested"],
            Consts {
                design: Design::TrustsTheMerge,
                max_outside: 1,
                race_push: true,
                ..CALM
            },
        ),
        config(
            "old_check-check",
            &["CheckedAsApproved"],
            Consts {
                design: Design::KeepsOldCheck,
                max_acts: 1,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "resume_any-check",
            &["OnlyApprovedRuns"],
            Consts {
                design: Design::ApprovesUnshownCheck,
                max_acts: 1,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "save_blind-people",
            &["TakenOutStaysOut"],
            Consts {
                design: Design::SavesBlind,
                max_acts: 1,
                ..CALM
            },
        ),
        config(
            "stale_target-check",
            &["CheckedAsApproved"],
            Consts {
                design: Design::TrustsReplacedCheck,
                max_acts: 1,
                max_outside: 1,
                race_push: true,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "stuck_test-live",
            LIVE,
            Consts {
                design: Design::LeavesTestStuck,
                max_troubles: 1,
                ..CALM
            },
        ),
        config(
            "trust_file-check",
            &["OnlyApprovedRuns"],
            Consts {
                design: Design::RunsTheFilesCheck,
                max_edits: 1,
                ..CALM
            },
        ),
        config(
            "trust_name-remote",
            &["TestedAsMerged"],
            Consts {
                design: Design::TrustsRemoteName,
                flaws: &[FlawKind::Remote],
                ..CALM
            },
        ),
        config(
            "void_named-stack",
            &["TypeOK", "TakenOutStaysOut"],
            Consts {
                design: Design::VoidsOnlyTheNamed,
                stacking: Stacking::Pair,
                flaws: &[FlawKind::Refused],
                max_acts: 1,
                max_outside: 1,
                ..CALM
            },
        ),
        config(
            "crash_forgets-red",
            &["WaitsForChecks"],
            Consts {
                design: Design::ForgetsHoldInCrash,
                max_crashes: 1,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "early_back-red",
            &["WaitsForChecks"],
            Consts {
                design: Design::GoesOnDuringRerun,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "forget_out-red",
            &["WaitsForChecks"],
            Consts {
                design: Design::ForgetsRedWhileOut,
                flaws: &[FlawKind::NotReady],
                max_outside: 1,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "keep_out-red",
            LIVE,
            Consts {
                design: Design::KeepsOutWhileRed,
                flaws: &[FlawKind::NotReady],
                max_outside: 1,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "old_minute-red",
            &["WaitsForChecks"],
            Consts {
                design: Design::KeepsOldMinute,
                max_pushes: 2,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "pass_red-red",
            &["RedNeverMerges"],
            Consts {
                design: Design::IgnoresRedChecks,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "red_out-red",
            &["HeldInPlace"],
            Consts {
                design: Design::SendsRedOut,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "stay_red-red",
            &["TypeOK", "NeverStuck", "HeldGoesOn"],
            Consts {
                design: Design::HoldsForGood,
                max_checks: 2,
                ..CALM
            },
        ),
        config(
            "stop_at_red-red",
            LIVE,
            Consts {
                design: Design::StopsAtTheHeld,
                max_checks: 1,
                ..CALM
            },
        ),
        config(
            "trust_tested-red",
            &["RedNeverMerges"],
            Consts {
                design: Design::TrustsChecksOnceTested,
                modes: &[Mode::Ask],
                max_checks: 1,
                ..CALM
            },
        ),
    ]
}
