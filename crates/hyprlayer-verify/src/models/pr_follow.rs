use crate::check::{Check, Config, Model, Rule};

#[derive(Clone, Copy, Debug)]
struct Design {
    link_is_one_write: bool,
    unlink_empties_cache: bool,
    row_guards_record: bool,
    row_decides_fresh: bool,
    first_look_never_queues: bool,
    merge_notes_open_first: bool,
    merge_reads_row_again: bool,
    recheck_reads_queue: bool,
    retry_is_one_write: bool,
    restore_looks_afresh: bool,
    off_keeps_queue_empty: bool,
    open_answer_unsettles: bool,
    stage_leaves_ref_unseen: bool,
}

const NOW: Design = Design {
    link_is_one_write: true,
    unlink_empties_cache: true,
    row_guards_record: true,
    row_decides_fresh: true,
    first_look_never_queues: true,
    merge_notes_open_first: true,
    merge_reads_row_again: true,
    recheck_reads_queue: true,
    retry_is_one_write: true,
    restore_looks_afresh: true,
    off_keeps_queue_empty: true,
    open_answer_unsettles: true,
    stage_leaves_ref_unseen: true,
};

const BEFORE: Design = Design {
    link_is_one_write: false,
    unlink_empties_cache: false,
    row_guards_record: false,
    row_decides_fresh: false,
    first_look_never_queues: false,
    merge_notes_open_first: false,
    merge_reads_row_again: false,
    recheck_reads_queue: false,
    retry_is_one_write: false,
    restore_looks_afresh: false,
    off_keeps_queue_empty: false,
    open_answer_unsettles: false,
    stage_leaves_ref_unseen: false,
};

#[derive(Debug)]
pub struct Consts {
    design: Design,
    links: u8,
    unlinks: u8,
    toggles: u8,
    hand_archives: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Pr {
    Own,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum OnGitHub {
    NotOpened,
    Open,
    Merged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Name {
    First,
    Renamed,
    Switched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Ref {
    Number(Pr),
    Branch(Name),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Seen {
    pr: Pr,
    merged: bool,
}

type Answer = Option<Seen>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Queued {
    by: Ref,
    pr: Pr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Row {
    link: Option<Pr>,
    on: Name,
    observed_ref: Option<Ref>,
    observed: Answer,
    queued: Option<Queued>,
    archived: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Entry {
    Empty,
    Forgotten,
    Of(Ref, Answer),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Lookup {
    asked: u8,
    by: Ref,
    was: Answer,
    answer: Answer,
    queue: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Watcher {
    Idle,
    Reading(u8),
    Asking(Lookup),
    Storing(Lookup),
    Deciding(Lookup),
    Recording(Lookup),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Linker {
    Idle,
    Asked(Seen),
    Saved(Seen, u8),
    Cached(Seen),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Merger {
    Idle,
    Noting(Lookup),
    Merging(Lookup),
    Reading(Lookup),
    Asking(Lookup),
    Storing(Lookup),
    Deciding(Lookup),
    Recording(Lookup),
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Archiver {
    Idle,
    Script { queued: Queued, was_linked: bool },
    SavingRetry(Queued),
    Moving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrFollow {
    github: [OnGitHub; 2],
    merged_while_on: [bool; 2],
    on: bool,
    watcher_saw_on: bool,
    row: Row,
    entry: Entry,
    stamp: u8,
    watcher: Watcher,
    settled: Option<Ref>,
    linker: Linker,
    merger: Merger,
    archiver: Archiver,
    links: u8,
    unlinks: u8,
    toggles: u8,
    failed: bool,
    by_hand: bool,
    merged_at_start: bool,
    seen_open: bool,
    merging_own: bool,
    branch_moved: bool,
    archived_another_pr: bool,
    archived_merged_at_start: bool,
    archived_merged_link: bool,
    recorded_another_pr: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    PrOpens,
    PrMerges(Pr),
    TickBegins,
    TickReads,
    TickAsks,
    TickStores,
    TickDecides,
    TickRecords,
    SettingNoticed,
    LinkAsks(Pr),
    LinkSaves,
    LinkCaches,
    LinkRecords,
    Unlink,
    MergeStarts,
    MergeNotes,
    MergeDone,
    MergeReads,
    MergeAsks,
    MergeStores,
    MergeDecides,
    MergeRecords,
    Rename,
    Switch,
    Stage,
    Toggle,
    ArchiveStarts,
    ArchiveRechecks,
    ArchiveFails,
    RetrySaved,
    ArchiveEnds,
    ArchiveByHand,
    Restore,
}

impl Row {
    fn follows(&self) -> Ref {
        self.link.map_or(Ref::Branch(self.on), Ref::Number)
    }

    fn checkout_fits(&self, linked: bool, queued: Queued) -> bool {
        linked || queued.by == Ref::Branch(self.on)
    }
}

fn merged(answer: Answer) -> bool {
    answer.is_some_and(|seen| seen.merged)
}

impl PrFollow {
    fn head_of(&self, by: Ref) -> Option<Pr> {
        match by {
            Ref::Number(pr) => Some(pr),
            Ref::Branch(Name::Switched) => Some(Pr::Other),
            Ref::Branch(name) => (name == Name::First || self.row.on != Name::First)
                .then_some(Pr::Own)
                .filter(|_| !(name == Name::First && self.row.on == Name::Renamed)),
        }
    }

    fn answer(&self, by: Ref) -> Answer {
        let pr = self.head_of(by)?;
        match self.github[pr as usize] {
            OnGitHub::NotOpened => None,
            OnGitHub::Open => Some(Seen { pr, merged: false }),
            OnGitHub::Merged => Some(Seen { pr, merged: true }),
        }
    }

    fn stamps(&mut self) -> Vec<&mut u8> {
        let watcher = match &mut self.watcher {
            Watcher::Reading(asked) => Some(asked),
            Watcher::Asking(look) | Watcher::Storing(look) => Some(&mut look.asked),
            _ => None,
        };
        let merger = match &mut self.merger {
            Merger::Reading(look) | Merger::Asking(look) | Merger::Storing(look) => {
                Some(&mut look.asked)
            }
            _ => None,
        };
        let linker = match &mut self.linker {
            Linker::Saved(_, asked) => Some(asked),
            _ => None,
        };
        [Some(&mut self.stamp), watcher, merger, linker]
            .into_iter()
            .flatten()
            .collect()
    }

    fn rank_stamps(&mut self) {
        let mut order: Vec<u8> = self.stamps().iter().map(|stamp| **stamp).collect();
        order.sort_unstable();
        order.dedup();
        for stamp in self.stamps() {
            *stamp = order.iter().position(|at| at == stamp).unwrap_or(0) as u8;
        }
    }

    fn now(&mut self) -> u8 {
        self.stamps().iter().map(|stamp| **stamp).max().unwrap_or(0) + 1
    }

    fn watcher_looks_for(&self) -> Option<Ref> {
        match self.watcher {
            Watcher::Asking(look) | Watcher::Storing(look) => Some(look.by),
            _ => None,
        }
    }

    fn merger_looks_for(&self) -> Option<Ref> {
        match self.merger {
            Merger::Merging(look)
            | Merger::Reading(look)
            | Merger::Asking(look)
            | Merger::Storing(look) => Some(look.by),
            _ => None,
        }
    }

    fn store(&mut self, by: Ref, answer: Answer, asked: u8) -> bool {
        if asked < self.stamp {
            return false;
        }
        self.entry = Entry::Of(by, answer);
        self.stamp = asked;
        let follows = self.row.follows();
        let others = [self.watcher_looks_for(), self.merger_looks_for()];
        let settled = by == follows && others.into_iter().flatten().all(|by| by == follows);
        self.branch_moved &= !settled;
        true
    }

    fn record(&mut self, design: Design, look: Lookup) -> bool {
        let still_cached = match self.entry {
            Entry::Empty => true,
            Entry::Forgotten => false,
            Entry::Of(by, answer) => by == look.by && answer == look.answer,
        };
        let follows = self.row.follows() == look.by;
        if !still_cached || (design.row_guards_record && !follows) {
            return false;
        }
        self.recorded_another_pr |= !follows;
        self.seen_open |= follows && !merged(look.answer);
        let row = &mut self.row;
        let same_ref = row.observed_ref == Some(look.by);
        let known = match design.row_decides_fresh {
            true => same_ref && row.observed == look.answer,
            false => look.was == look.answer,
        };
        let first_look = design.first_look_never_queues && !same_ref;
        let queued = look.answer.filter(|_| look.queue && !known && !first_look);
        let moved = row.observed_ref.is_some() && !same_ref;
        if moved || look.answer.is_some_and(|seen| !seen.merged) {
            row.queued = None;
        }
        if let Some(seen) = queued {
            row.queued = Some(Queued {
                by: look.by,
                pr: seen.pr,
            });
        }
        row.observed_ref = Some(look.by);
        row.observed = look.answer;
        true
    }

    fn look(&self, asked: u8) -> Lookup {
        let by = self.row.follows();
        Lookup {
            asked,
            by,
            was: self
                .row
                .observed
                .filter(|_| self.row.observed_ref == Some(by)),
            answer: None,
            queue: false,
        }
    }

    fn queues(&self, look: Lookup) -> bool {
        self.on
            && look
                .answer
                .is_some_and(|seen| seen.merged && self.merged_while_on[seen.pr as usize])
    }

    fn starts_to_follow(&mut self, known: Answer) {
        self.merged_at_start = merged(known);
        self.seen_open = false;
        self.merging_own = false;
    }

    fn clear_queue_if(&mut self, queued: Queued) {
        if self.row.queued == Some(queued) {
            self.row.queued = None;
        }
    }

    fn save_link(&mut self, design: Design, seen: Seen) {
        let asked = self.now();
        let by = Ref::Number(seen.pr);
        self.row.link = Some(seen.pr);
        self.row.queued = None;
        self.row.observed_ref = design.link_is_one_write.then_some(by);
        self.row.observed = design.link_is_one_write.then_some(seen);
        self.starts_to_follow(Some(seen));
        self.seen_open = !seen.merged;
        self.branch_moved = false;
        self.linker = if design.link_is_one_write {
            self.entry = Entry::Of(by, Some(seen));
            self.stamp = asked;
            Linker::Idle
        } else {
            Linker::Saved(seen, asked)
        };
    }

    fn unlink(&mut self, design: Design) {
        self.row.link = None;
        self.row.queued = None;
        self.row.observed_ref = None;
        self.row.observed = None;
        self.unlinks += 1;
        if design.unlink_empties_cache {
            self.stamp = self.now();
            self.entry = Entry::Forgotten;
        }
        self.starts_to_follow(self.answer(self.row.follows()));
    }

    fn recheck(&mut self, design: Design, queued: Queued, was_linked: bool) {
        let linked = match design.recheck_reads_queue {
            true => self.row.link.is_some(),
            false => was_linked,
        };
        let still_queued = !design.recheck_reads_queue || self.row.queued == Some(queued);
        if self.on && still_queued && self.row.checkout_fits(linked, queued) {
            let follows = self.head_of(self.row.follows());
            self.archived_another_pr |= follows != Some(queued.pr);
            self.archived_merged_at_start |= self.merged_at_start;
            self.archived_merged_link |= self.merged_at_start && self.row.link.is_some();
            self.archiver = Archiver::Moving;
        } else {
            self.archiver = Archiver::Idle;
            self.clear_queue_if(queued);
        }
    }

    fn archive(&mut self) {
        self.row.archived = true;
        self.row.queued = None;
        self.archiver = Archiver::Idle;
    }

    fn setting_to_notice(&self, design: Design) -> bool {
        self.watcher_saw_on != self.on
            || (design.off_keeps_queue_empty && !self.on && self.row.queued.is_some())
    }

    fn forget_snapshots(&mut self) {
        match &mut self.watcher {
            Watcher::Asking(look)
            | Watcher::Storing(look)
            | Watcher::Deciding(look)
            | Watcher::Recording(look) => look.was = None,
            Watcher::Idle | Watcher::Reading(_) => {}
        }
        match &mut self.merger {
            Merger::Noting(look)
            | Merger::Merging(look)
            | Merger::Reading(look)
            | Merger::Asking(look)
            | Merger::Storing(look)
            | Merger::Deciding(look)
            | Merger::Recording(look) => look.was = None,
            Merger::Idle | Merger::Done => {}
        }
    }

    fn is_quiet(&self) -> bool {
        self.watcher == Watcher::Idle
            && self.linker == Linker::Idle
            && matches!(self.merger, Merger::Idle | Merger::Done)
            && self.archiver == Archiver::Idle
            && !self.row.archived
    }

    fn is_settled(&self, design: Design) -> bool {
        let follows = self.row.follows();
        let cache_disagrees = design.open_answer_unsettles
            && matches!(self.entry, Entry::Of(by, answer) if by == follows && !merged(answer));
        self.settled == Some(follows) && !cache_disagrees
    }

    fn merge_was_lost(&self, design: Design) -> bool {
        let by = self.row.follows();
        let owed = self.answer(by).is_some_and(|seen| {
            seen.merged && self.merged_while_on[seen.pr as usize] && self.on && self.seen_open
        });
        let recorded = self.row.observed_ref == Some(by) && merged(self.row.observed);
        owed && self.row.queued.is_none() && (recorded || self.is_settled(design))
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        let design = consts.design;
        match (action, self.watcher, self.merger, self.linker) {
            (Action::PrOpens, ..) => self.github[Pr::Own as usize] = OnGitHub::Open,
            (Action::PrMerges(pr), ..) => {
                self.github[pr as usize] = OnGitHub::Merged;
                self.merged_while_on[pr as usize] = self.on;
            }
            (Action::TickBegins, ..) => self.watcher = Watcher::Reading(self.now()),
            (Action::TickReads, Watcher::Reading(asked), ..) => {
                if self.row.archived {
                    self.settled = None;
                    self.entry = Entry::Empty;
                    self.stamp = 0;
                }
                let due = !self.row.archived && !self.is_settled(design);
                self.watcher = if due {
                    Watcher::Asking(self.look(asked))
                } else {
                    Watcher::Idle
                };
            }
            (Action::TickAsks, Watcher::Asking(look), ..) => {
                let answer = self.answer(look.by);
                self.watcher = Watcher::Storing(Lookup { answer, ..look });
            }
            (Action::TickStores, Watcher::Storing(look), ..) => {
                self.watcher = if self.store(look.by, look.answer, look.asked) {
                    Watcher::Deciding(Lookup { asked: 0, ..look })
                } else {
                    self.settled = None;
                    Watcher::Idle
                };
            }
            (Action::TickDecides, Watcher::Deciding(look), ..) => {
                let queue = self.queues(look);
                self.watcher = Watcher::Recording(Lookup { queue, ..look });
            }
            (Action::TickRecords, Watcher::Recording(look), ..) => {
                let kept = self.record(design, look);
                self.settled = (kept && merged(look.answer)).then_some(look.by);
                self.watcher = Watcher::Idle;
            }
            (Action::SettingNoticed, ..) => {
                if !self.on {
                    self.row.queued = None;
                }
                self.watcher_saw_on = self.on;
            }
            (Action::LinkAsks(pr), ..) => {
                self.links += 1;
                self.linker = Linker::Asked(self.answer(Ref::Number(pr))?);
            }
            (Action::LinkSaves, _, _, Linker::Asked(seen)) => self.save_link(design, seen),
            (Action::LinkCaches, _, _, Linker::Saved(seen, asked)) => {
                self.store(Ref::Number(seen.pr), Some(seen), asked);
                self.linker = Linker::Cached(seen);
            }
            (Action::LinkRecords, _, _, Linker::Cached(seen)) => {
                let look = Lookup {
                    asked: 0,
                    by: Ref::Number(seen.pr),
                    was: None,
                    answer: Some(seen),
                    queue: false,
                };
                self.record(design, look);
                self.linker = Linker::Idle;
            }
            (Action::Unlink, ..) => self.unlink(design),
            (Action::MergeStarts, ..) => {
                let asked = self.now();
                let look = self.look(asked);
                let answer = self.answer(look.by);
                if answer.is_none_or(|seen| seen.merged) {
                    return None;
                }
                self.store(look.by, answer, asked);
                self.merging_own = true;
                let look = Lookup {
                    asked: 0,
                    answer,
                    ..look
                };
                self.merger = match design.merge_notes_open_first {
                    true => Merger::Noting(look),
                    false => Merger::Merging(look),
                };
            }
            (Action::MergeNotes, _, Merger::Noting(look), _) => {
                if self.row.observed_ref != Some(look.by) {
                    self.record(design, look);
                }
                self.merger = Merger::Merging(look);
            }
            (Action::MergeDone, _, Merger::Merging(look), _) => {
                let pr = look.answer?.pr;
                if self.github[pr as usize] == OnGitHub::Open {
                    self.github[pr as usize] = OnGitHub::Merged;
                    self.merged_while_on[pr as usize] = self.on;
                    self.seen_open |= self.merging_own;
                }
                self.merging_own = false;
                let asked = self.now();
                let look = Lookup {
                    asked,
                    answer: None,
                    ..look
                };
                self.merger = match design.merge_reads_row_again {
                    true => Merger::Reading(look),
                    false => Merger::Asking(look),
                };
            }
            (Action::MergeReads, _, Merger::Reading(look), _) => {
                self.merger = if self.row.follows() == look.by && !self.row.archived {
                    Merger::Asking(look)
                } else {
                    self.settled = None;
                    Merger::Done
                };
            }
            (Action::MergeAsks, _, Merger::Asking(look), _) => {
                let answer = self.answer(look.by);
                self.merger = Merger::Storing(Lookup { answer, ..look });
            }
            (Action::MergeStores, _, Merger::Storing(look), _) => {
                let stored = self.store(look.by, look.answer, look.asked);
                let answer = match self.entry {
                    Entry::Of(by, newer) if !stored && by == look.by => newer,
                    _ => look.answer,
                };
                self.merger = Merger::Deciding(Lookup {
                    asked: 0,
                    answer,
                    ..look
                });
            }
            (Action::MergeDecides, _, Merger::Deciding(look), _) => {
                let queue = self.queues(look);
                self.merger = if merged(look.answer) {
                    Merger::Recording(Lookup { queue, ..look })
                } else {
                    Merger::Done
                };
            }
            (Action::MergeRecords, _, Merger::Recording(look), _) => {
                self.record(design, look);
                self.merger = Merger::Done;
            }
            (Action::Rename, ..) => {
                self.row.on = Name::Renamed;
                self.row.observed_ref = self.row.observed_ref.map(|_| Ref::Branch(Name::Renamed));
                self.branch_moved = true;
            }
            (Action::Switch, ..) => {
                self.row.on = Name::Switched;
                if self.row.link.is_none() {
                    self.branch_moved = true;
                    self.starts_to_follow(self.answer(self.row.follows()));
                }
            }
            (Action::Stage, ..) => {
                let follows = self.row.follows();
                if self.row.observed_ref.is_some_and(|seen| seen != follows) {
                    self.row.observed_ref = (!design.stage_leaves_ref_unseen).then_some(follows);
                    self.row.observed = None;
                    if design.stage_leaves_ref_unseen {
                        self.row.queued = None;
                    }
                }
            }
            (Action::Toggle, ..) => {
                self.toggles += 1;
                self.on = !self.on;
                if self.on {
                    self.merged_while_on = [false; 2];
                }
            }
            (Action::ArchiveStarts, ..) => {
                let queued = self.row.queued?;
                let was_linked = self.row.link.is_some();
                if self.row.checkout_fits(was_linked, queued) {
                    self.archiver = Archiver::Script { queued, was_linked };
                } else {
                    self.row.queued = None;
                }
            }
            (Action::ArchiveRechecks, ..) => match self.archiver {
                Archiver::Script { queued, was_linked } => {
                    self.recheck(design, queued, was_linked);
                }
                _ => return None,
            },
            (Action::ArchiveFails, ..) => match self.archiver {
                Archiver::Script { queued, .. } => {
                    self.failed = true;
                    let saves = !design.retry_is_one_write && self.row.queued == Some(queued);
                    self.archiver = match saves {
                        true => Archiver::SavingRetry(queued),
                        false => Archiver::Idle,
                    };
                }
                _ => return None,
            },
            (Action::RetrySaved, ..) => match self.archiver {
                Archiver::SavingRetry(queued) => {
                    self.row.queued = Some(queued);
                    self.archiver = Archiver::Idle;
                }
                _ => return None,
            },
            (Action::ArchiveEnds, ..) => self.archive(),
            (Action::ArchiveByHand, ..) => {
                self.by_hand = true;
                self.archive();
            }
            (Action::Restore, ..) => {
                self.row.archived = false;
                self.row.queued = None;
                if design.restore_looks_afresh {
                    if !merged(self.row.observed) {
                        self.row.observed_ref = None;
                    }
                    self.stamp = self.now();
                    self.entry = Entry::Forgotten;
                }
                self.starts_to_follow(self.answer(self.row.follows()));
            }
            _ => return None,
        }
        self.rank_stamps();
        Some(())
    }
}

impl Model for PrFollow {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "An archived workstream that nobody is restoring has no run under way.",
            holds: |s, _| !s.row.archived || s.archiver == Archiver::Idle,
        },
        Rule {
            name: "ArchivesOwnPr",
            means: "A workstream is archived only for the pull request it follows when the archive decides to go ahead.",
            holds: |s, _| !s.archived_another_pr,
        },
        Rule {
            name: "MergedBeforeStays",
            means: "A pull request that had already merged when the workstream started to follow it never archives the workstream.",
            holds: |s, _| !s.archived_merged_at_start,
        },
        Rule {
            name: "MergedLinkStays",
            means: "Linking a pull request that had already merged never archives the workstream.",
            holds: |s, _| !s.archived_merged_link,
        },
        Rule {
            name: "MergeNotLost",
            means: "When a pull request the app saw open merges while the setting is on, the workstream is queued for its archive.",
            holds: |s, c| !s.is_quiet() || !s.merge_was_lost(c.design),
        },
        Rule {
            name: "RowRecordsOwnPr",
            means: "The row never takes the answer for a pull request it doesn't follow.",
            holds: |s, _| !s.recorded_another_pr,
        },
        Rule {
            name: "CacheFollowsRow",
            means: "With no lookup under way, the cached answer is for what the row follows, unless the branch just changed.",
            holds: |s, _| {
                !s.is_quiet()
                    || s.branch_moved
                    || !matches!(s.entry, Entry::Of(by, _) if by != s.row.follows())
            },
        },
        Rule {
            name: "OffEmptiesQueue",
            means: "Once the watcher has noticed the setting is off, no archive waits to run when it is turned on again.",
            holds: |s, c| {
                !s.is_quiet() || s.on || s.setting_to_notice(c.design) || s.row.queued.is_none()
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let own = [OnGitHub::NotOpened, OnGitHub::Open, OnGitHub::Merged];
        let other = [OnGitHub::Open, OnGitHub::Merged];
        own.into_iter()
            .flat_map(|own| other.map(|other| [own, other]))
            .map(|github| Self {
                github,
                merged_while_on: github.map(|pr| pr == OnGitHub::Merged),
                on: true,
                watcher_saw_on: true,
                row: Row {
                    link: None,
                    on: Name::First,
                    observed_ref: None,
                    observed: None,
                    queued: None,
                    archived: false,
                },
                entry: Entry::Empty,
                stamp: 0,
                watcher: Watcher::Idle,
                settled: None,
                linker: Linker::Idle,
                merger: Merger::Idle,
                archiver: Archiver::Idle,
                links: 0,
                unlinks: 0,
                toggles: 0,
                failed: false,
                by_hand: false,
                merged_at_start: github[Pr::Own as usize] == OnGitHub::Merged,
                seen_open: false,
                merging_own: false,
                branch_moved: false,
                archived_another_pr: false,
                archived_merged_at_start: false,
                archived_merged_link: false,
                recorded_another_pr: false,
            })
            .collect()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        let own = self.github[Pr::Own as usize];
        if own == OnGitHub::NotOpened && self.row.on != Name::Switched {
            out.push(Action::PrOpens);
        }
        let open = |pr: &Pr| self.github[*pr as usize] == OnGitHub::Open;
        out.extend(
            [Pr::Own, Pr::Other]
                .into_iter()
                .filter(open)
                .map(Action::PrMerges),
        );
        out.push(match self.watcher {
            Watcher::Idle => Action::TickBegins,
            Watcher::Reading(_) => Action::TickReads,
            Watcher::Asking(_) => Action::TickAsks,
            Watcher::Storing(_) => Action::TickStores,
            Watcher::Deciding(_) => Action::TickDecides,
            Watcher::Recording(_) => Action::TickRecords,
        });
        if self.watcher == Watcher::Idle && self.setting_to_notice(consts.design) {
            out.push(Action::SettingNoticed);
        }
        if self.toggles < consts.toggles {
            out.push(Action::Toggle);
        }
        match self.merger {
            Merger::Idle if !self.row.archived => out.push(Action::MergeStarts),
            Merger::Idle | Merger::Done => {}
            Merger::Noting(_) => out.push(Action::MergeNotes),
            Merger::Merging(_) => out.push(Action::MergeDone),
            Merger::Reading(_) => out.push(Action::MergeReads),
            Merger::Asking(_) => out.push(Action::MergeAsks),
            Merger::Storing(_) => out.push(Action::MergeStores),
            Merger::Deciding(_) => out.push(Action::MergeDecides),
            Merger::Recording(_) => out.push(Action::MergeRecords),
        }
        match self.archiver {
            Archiver::Idle if self.on && self.row.queued.is_some() && !self.row.archived => {
                out.push(Action::ArchiveStarts);
            }
            Archiver::Idle => {}
            Archiver::Script { .. } => {
                out.push(Action::ArchiveRechecks);
                if !self.failed {
                    out.push(Action::ArchiveFails);
                }
            }
            Archiver::SavingRetry(_) => out.push(Action::RetrySaved),
            Archiver::Moving => out.push(Action::ArchiveEnds),
        }
        match self.linker {
            Linker::Idle => {}
            Linker::Asked(_) => out.push(Action::LinkSaves),
            Linker::Saved(..) => out.push(Action::LinkCaches),
            Linker::Cached(_) => out.push(Action::LinkRecords),
        }
        if self.row.archived {
            if self.linker == Linker::Idle {
                out.push(Action::Restore);
            }
            return;
        }
        if self.linker == Linker::Idle {
            if self.links < consts.links {
                out.extend([Pr::Own, Pr::Other].map(Action::LinkAsks));
            }
            if self.unlinks < consts.unlinks && self.row.link.is_some() {
                out.push(Action::Unlink);
            }
            if consts.hand_archives && !self.by_hand && self.archiver == Archiver::Idle {
                out.push(Action::ArchiveByHand);
            }
        }
        if own == OnGitHub::NotOpened && self.row.on == Name::First && self.row.link.is_none() {
            out.push(Action::Rename);
        }
        if self.row.on != Name::Switched {
            out.push(Action::Switch);
        }
        if self
            .row
            .observed_ref
            .is_some_and(|seen| seen != self.row.follows())
        {
            out.push(Action::Stage);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, consts: &Consts) -> Self {
        let mut live = *self;
        if consts.design.row_decides_fresh {
            live.forget_snapshots();
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::PrOpens => "the branch's pull request is opened on GitHub",
            Action::PrMerges(Pr::Own) => "the branch's pull request merges on GitHub",
            Action::PrMerges(Pr::Other) => "the other pull request merges on GitHub",
            Action::TickBegins => "the watcher starts a tick and notes the time",
            Action::TickReads => "the watcher reads the workstream's row",
            Action::TickAsks => "GitHub answers the watcher",
            Action::TickStores => "the watcher puts the answer in the cache",
            Action::TickDecides => {
                "the watcher reads the setting and decides whether this is a merge to archive for"
            }
            Action::TickRecords => "the watcher writes the row",
            Action::SettingNoticed => "the watcher notices the setting",
            Action::LinkAsks(Pr::Own) => {
                "you link the branch's own pull request, and GitHub answers"
            }
            Action::LinkAsks(Pr::Other) => "you link the other pull request, and GitHub answers",
            Action::LinkSaves => "the link is saved",
            Action::LinkCaches => "the linked pull request goes in the cache",
            Action::LinkRecords => "the linked pull request's state is written on the row",
            Action::Unlink => "you unlink the pull request",
            Action::MergeStarts => "you press Merge in the app",
            Action::MergeNotes => "the app writes the open pull request on the row",
            Action::MergeDone => "GitHub merges it for the app",
            Action::MergeReads => "the app reads the row again",
            Action::MergeAsks => "GitHub answers the app's lookup after the merge",
            Action::MergeStores => "the app puts that answer in the cache",
            Action::MergeDecides => "the app reads the setting and decides whether to archive",
            Action::MergeRecords => "the app writes the merge on the row",
            Action::Rename => "you rename the branch in the app",
            Action::Switch => "the worktree switches to the other pull request's branch",
            Action::Stage => "you pick a stage on the workstream",
            Action::Toggle => "you flip Archive on merge",
            Action::ArchiveStarts => "the queued archive starts its script",
            Action::ArchiveRechecks => "the archive checks again after its script",
            Action::ArchiveFails => "the archive fails",
            Action::RetrySaved => "the failed archive is queued again",
            Action::ArchiveEnds => "the workstream is archived",
            Action::ArchiveByHand => "you archive the workstream",
            Action::Restore => "you restore the workstream",
        }
        .into()
    }

    fn scene(&self) -> String {
        format!(
            "follows {:?}, row says {:?}, cache says {:?}, {}{}setting {}",
            self.row.follows(),
            self.row.observed,
            self.entry,
            self.row.queued.map_or(String::new(), |queued| format!(
                "archive queued for {:?}, ",
                queued.by
            )),
            if self.row.archived { "archived, " } else { "" },
            if self.on { "on" } else { "off" },
        )
    }
}

const RULES: &[&str] = &[
    "TypeOK",
    "ArchivesOwnPr",
    "MergedBeforeStays",
    "MergedLinkStays",
    "MergeNotLost",
    "RowRecordsOwnPr",
    "CacheFollowsRow",
    "OffEmptiesQueue",
];

pub fn checks() -> Vec<Box<dyn Check>> {
    let without = [
        (
            "link_in_steps",
            Design {
                link_is_one_write: false,
                ..NOW
            },
        ),
        (
            "unlink_keeps_cache",
            Design {
                unlink_empties_cache: false,
                ..NOW
            },
        ),
        (
            "row_not_asked",
            Design {
                row_guards_record: false,
                ..NOW
            },
        ),
        (
            "tick_decides_fresh",
            Design {
                row_decides_fresh: false,
                ..NOW
            },
        ),
        (
            "first_look_queues",
            Design {
                first_look_never_queues: false,
                ..NOW
            },
        ),
        (
            "merge_notes_nothing",
            Design {
                merge_notes_open_first: false,
                ..NOW
            },
        ),
        (
            "merge_keeps_old_row",
            Design {
                merge_reads_row_again: false,
                ..NOW
            },
        ),
        (
            "recheck_skips_queue",
            Design {
                recheck_reads_queue: false,
                ..NOW
            },
        ),
        (
            "retry_in_steps",
            Design {
                retry_is_one_write: false,
                ..NOW
            },
        ),
        (
            "restore_keeps_record",
            Design {
                restore_looks_afresh: false,
                ..NOW
            },
        ),
        (
            "off_keeps_queue",
            Design {
                off_keeps_queue_empty: false,
                ..NOW
            },
        ),
        (
            "stage_marks_ref_seen",
            Design {
                stage_leaves_ref_unseen: false,
                ..NOW
            },
        ),
    ];
    let config = |name, design, links, toggles, hand_archives| -> Box<dyn Check> {
        Box::new(Config::<PrFollow> {
            name,
            consts: Consts {
                design,
                links,
                unlinks: 1,
                toggles,
                hand_archives,
            },
            rules: RULES,
        })
    };
    [
        config("now", NOW, 2, 0, false),
        config("now_toggled", NOW, 1, 2, true),
        config("before", BEFORE, 1, 0, false),
        config(
            "settled_ignores_open",
            Design {
                open_answer_unsettles: false,
                ..NOW
            },
            2,
            0,
            false,
        ),
    ]
    .into_iter()
    .chain(without.map(|(name, design)| config(name, design, 1, 1, true)))
    .collect()
}
