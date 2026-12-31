use crate::check::{Check, Config, Model, Rule};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Design {
    RechecksWithTryLock,
    ChecksOnlyBeforeScript,
    BlocksOnOpLock,
    RechecksWithoutOpLock,
    DropsPendingBeforeArchive,
}

#[derive(Debug)]
pub struct Consts {
    design: Design,
    allow_dirty: bool,
    allow_shutdown: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Archiver {
    Idle,
    ScriptRunning,
    Rechecking,
    WaitingOp,
    Stopping,
    Moving,
    Archived,
    Deferred,
    Ineligible,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum OpOwner {
    None,
    Sender,
    Archiver,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Sender {
    Idle,
    HoldingOp,
    WaitingWorkstream,
    Sent,
    Answered,
    RefusedArchived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AutoRecheck {
    archiver: Archiver,
    workstream_lock: bool,
    op_lock: OpOwner,
    sender: Sender,
    harness_live: bool,
    session_busy: bool,
    worktree_dirty: bool,
    pending: bool,
    archived: bool,
    work_cut_off: bool,
    dirty_archived: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    StartAuto,
    ScriptDone,
    RecheckAndLock,
    EndHarness,
    CommitArchive,
    SenderBegin,
    SenderSendLive,
    SenderNeedsLaunch,
    SenderFinishLaunch,
    TurnDone,
    DirtyEdit,
    ShutdownMidScript,
}

impl AutoRecheck {
    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::StartAuto => {
                if self.archiver != Archiver::Idle || !self.pending || self.workstream_lock {
                    return None;
                }
                if self.session_busy || self.worktree_dirty {
                    return None;
                }
                self.workstream_lock = true;
                self.archiver = Archiver::ScriptRunning;
                if consts.design == Design::DropsPendingBeforeArchive {
                    self.pending = false;
                }
            }
            Action::ScriptDone => {
                if self.archiver != Archiver::ScriptRunning {
                    return None;
                }
                self.archiver = match consts.design {
                    Design::ChecksOnlyBeforeScript => Archiver::Stopping,
                    _ => Archiver::Rechecking,
                };
            }
            Action::RecheckAndLock => {
                if !matches!(self.archiver, Archiver::Rechecking | Archiver::WaitingOp) {
                    return None;
                }
                match consts.design {
                    Design::ChecksOnlyBeforeScript => return None,
                    Design::RechecksWithoutOpLock => {
                        if self.session_busy {
                            self.workstream_lock = false;
                            self.archiver = Archiver::Deferred;
                        } else if self.worktree_dirty {
                            self.workstream_lock = false;
                            self.pending = false;
                            self.archiver = Archiver::Ineligible;
                        } else {
                            self.archiver = Archiver::Stopping;
                        }
                    }
                    Design::BlocksOnOpLock => match self.op_lock {
                        OpOwner::Sender => {
                            if self.archiver == Archiver::WaitingOp {
                                return None;
                            }
                            self.archiver = Archiver::WaitingOp;
                        }
                        OpOwner::None => {
                            self.op_lock = OpOwner::Archiver;
                            self.finish_recheck();
                        }
                        OpOwner::Archiver => return None,
                    },
                    Design::RechecksWithTryLock | Design::DropsPendingBeforeArchive => {
                        if self.op_lock != OpOwner::None {
                            self.workstream_lock = false;
                            self.archiver = Archiver::Deferred;
                        } else {
                            self.op_lock = OpOwner::Archiver;
                            self.finish_recheck();
                        }
                    }
                }
            }
            Action::EndHarness => {
                if self.archiver != Archiver::Stopping {
                    return None;
                }
                if self.session_busy {
                    self.work_cut_off = true;
                }
                self.harness_live = false;
                if self.op_lock == OpOwner::Archiver {
                    self.op_lock = OpOwner::None;
                }
                self.archiver = Archiver::Moving;
            }
            Action::CommitArchive => {
                if self.archiver != Archiver::Moving {
                    return None;
                }
                if self.worktree_dirty {
                    self.dirty_archived = true;
                }
                self.archived = true;
                self.pending = false;
                self.workstream_lock = false;
                self.archiver = Archiver::Archived;
            }
            Action::SenderBegin => {
                if self.sender != Sender::Idle || self.op_lock != OpOwner::None {
                    return None;
                }
                self.op_lock = OpOwner::Sender;
                self.sender = Sender::HoldingOp;
            }
            Action::SenderSendLive => {
                if self.sender != Sender::HoldingOp || !self.harness_live {
                    return None;
                }
                self.session_busy = true;
                self.op_lock = OpOwner::None;
                self.sender = Sender::Sent;
            }
            Action::SenderNeedsLaunch => {
                if self.sender != Sender::HoldingOp || self.harness_live {
                    return None;
                }
                self.sender = Sender::WaitingWorkstream;
            }
            Action::SenderFinishLaunch => {
                if self.sender != Sender::WaitingWorkstream || self.workstream_lock {
                    return None;
                }
                if self.archived {
                    self.sender = Sender::RefusedArchived;
                } else {
                    self.harness_live = true;
                    self.session_busy = true;
                    self.sender = Sender::Sent;
                }
                self.op_lock = OpOwner::None;
            }
            Action::TurnDone => {
                if !self.session_busy || !self.harness_live || self.archived {
                    return None;
                }
                self.session_busy = false;
                self.sender = Sender::Answered;
            }
            Action::DirtyEdit => {
                if !consts.allow_dirty
                    || !matches!(
                        self.archiver,
                        Archiver::Idle | Archiver::ScriptRunning | Archiver::Rechecking
                    )
                    || self.worktree_dirty
                {
                    return None;
                }
                self.worktree_dirty = true;
            }
            Action::ShutdownMidScript => {
                if !consts.allow_shutdown || self.archiver != Archiver::ScriptRunning {
                    return None;
                }
                self.workstream_lock = false;
                self.archiver = Archiver::Stopped;
            }
        }
        Some(())
    }

    fn finish_recheck(&mut self) {
        if self.session_busy {
            self.op_lock = OpOwner::None;
            self.workstream_lock = false;
            self.archiver = Archiver::Deferred;
        } else if self.worktree_dirty {
            self.op_lock = OpOwner::None;
            self.workstream_lock = false;
            self.pending = false;
            self.archiver = Archiver::Ineligible;
        } else {
            self.archiver = Archiver::Stopping;
        }
    }
}

impl Model for AutoRecheck {
    type Consts = Consts;
    type Action = Action;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "Locks and archive state stay consistent.",
            holds: |s, _| !(s.archived && s.pending),
        },
        Rule {
            name: "NoWorkCutOff",
            means: "Automatic archive never stops a harness while a session has active work.",
            holds: |s, _| !s.work_cut_off,
        },
        Rule {
            name: "NoDirtyArchive",
            means: "Automatic archive never archives a dirty or unmerged worktree.",
            holds: |s, _| !s.dirty_archived,
        },
        Rule {
            name: "NoDeadlock",
            means: "Archiver and session sender never wait on each other's locks.",
            holds: |s, _| {
                !(s.archiver == Archiver::WaitingOp && s.sender == Sender::WaitingWorkstream)
            },
        },
        Rule {
            name: "IntentSurvives",
            means: "A deferred or shutdown-interrupted auto-archive keeps its pending row.",
            holds: |s, _| {
                !matches!(s.archiver, Archiver::Deferred | Archiver::Stopped) || s.pending
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        [true, false]
            .into_iter()
            .map(|harness_live| Self {
                archiver: Archiver::Idle,
                workstream_lock: false,
                op_lock: OpOwner::None,
                sender: Sender::Idle,
                harness_live,
                session_busy: false,
                worktree_dirty: false,
                pending: true,
                archived: false,
                work_cut_off: false,
                dirty_archived: false,
            })
            .collect()
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        match self.archiver {
            Archiver::Idle => out.push(Action::StartAuto),
            Archiver::ScriptRunning => {
                out.push(Action::ScriptDone);
                if consts.allow_shutdown {
                    out.push(Action::ShutdownMidScript);
                }
            }
            Archiver::Rechecking | Archiver::WaitingOp => out.push(Action::RecheckAndLock),
            Archiver::Stopping => out.push(Action::EndHarness),
            Archiver::Moving => out.push(Action::CommitArchive),
            Archiver::Archived | Archiver::Deferred | Archiver::Ineligible | Archiver::Stopped => {}
        }
        match self.sender {
            Sender::Idle => out.push(Action::SenderBegin),
            Sender::HoldingOp => {
                if self.harness_live {
                    out.push(Action::SenderSendLive);
                } else {
                    out.push(Action::SenderNeedsLaunch);
                }
            }
            Sender::WaitingWorkstream => out.push(Action::SenderFinishLaunch),
            Sender::Sent | Sender::Answered | Sender::RefusedArchived => {}
        }
        if self.session_busy && self.harness_live && !self.archived {
            out.push(Action::TurnDone);
        }
        if consts.allow_dirty
            && matches!(
                self.archiver,
                Archiver::Idle | Archiver::ScriptRunning | Archiver::Rechecking
            )
            && !self.worktree_dirty
        {
            out.push(Action::DirtyEdit);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn say(action: &Action) -> String {
        match action {
            Action::StartAuto => {
                "auto-archive pre-checks idle & clean, takes workstream lock, starts archive script"
                    .into()
            }
            Action::ScriptDone => "archive script finishes".into(),
            Action::RecheckAndLock => {
                "auto-archive acquires op lock and rechecks busy & clean".into()
            }
            Action::EndHarness => {
                "auto-archive ends the session harness and releases op lock".into()
            }
            Action::CommitArchive => "auto-archive moves worktree and commits archived row".into(),
            Action::SenderBegin => "a message send takes the session op lock".into(),
            Action::SenderSendLive => "the send delivers to the live harness".into(),
            Action::SenderNeedsLaunch => {
                "the send finds no live harness and waits for the workstream lock to launch".into()
            }
            Action::SenderFinishLaunch => {
                "the launch takes the workstream lock and sees active or archived".into()
            }
            Action::TurnDone => "the session finishes its turn".into(),
            Action::DirtyEdit => "an uncommitted edit lands in the worktree".into(),
            Action::ShutdownMidScript => {
                "the server shuts down while the archive script runs".into()
            }
        }
    }

    fn scene(&self) -> String {
        format!(
            "archiver={:?} sender={:?} ws_lock={} op_lock={:?} live={} busy={} dirty={} pending={} archived={}",
            self.archiver,
            self.sender,
            self.workstream_lock,
            self.op_lock,
            self.harness_live,
            self.session_busy,
            self.worktree_dirty,
            self.pending,
            self.archived
        )
    }
}

fn check(
    name: &'static str,
    design: Design,
    allow_dirty: bool,
    allow_shutdown: bool,
    rules: &'static [&'static str],
) -> Box<dyn Check> {
    Box::new(Config::<AutoRecheck> {
        name,
        consts: Consts {
            design,
            allow_dirty,
            allow_shutdown,
        },
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let all = &[
        "TypeOK",
        "NoWorkCutOff",
        "NoDirtyArchive",
        "NoDeadlock",
        "IntentSurvives",
    ];
    vec![
        check("auto_recheck", Design::RechecksWithTryLock, true, true, all),
        check(
            "auto_no_recheck",
            Design::ChecksOnlyBeforeScript,
            true,
            false,
            all,
        ),
        check(
            "auto_blocking_lock",
            Design::BlocksOnOpLock,
            false,
            false,
            all,
        ),
        check(
            "auto_no_op_lock",
            Design::RechecksWithoutOpLock,
            false,
            false,
            all,
        ),
        check(
            "auto_loses_intent",
            Design::DropsPendingBeforeArchive,
            false,
            true,
            all,
        ),
    ]
}
