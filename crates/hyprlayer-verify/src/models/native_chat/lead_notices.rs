use crate::check::{Check, Config, Model, Rule};
use crate::kit::Set;

const LEADS: [Lead; 2] = [Lead::Old, Lead::New];
const NOTICES: usize = 3;

#[derive(Debug)]
pub struct Consts {
    tries: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Lead {
    Old,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Switch {
    Idle,
    Launching,
    Done,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Harness {
    registered: bool,
    resend_due: bool,
    tries: u8,
    refused_every_try: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Notice {
    arrived: bool,
    held_for: Option<Lead>,
    resent: bool,
    recovering: bool,
    handed: [bool; 2],
    unread_copies: [u8; 2],
    taken: u8,
    given: bool,
    gave_up: bool,
    stale: bool,
    dropped_stale: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeadNotices {
    current: Lead,
    switch: Switch,
    reloading: Option<Lead>,
    harnesses: [Harness; 2],
    notices: [Notice; NOTICES],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Takes,
    Refuses,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Keep {
        notice: u8,
    },
    RecoverLate {
        notice: u8,
    },
    RecoverLateSends {
        notice: u8,
        reply: Reply,
    },
    Relaunch,
    Resend {
        lead: Lead,
        refused: Set,
    },
    DeliverEnds {
        lead: Lead,
    },
    DeliverRevives {
        lead: Lead,
    },
    DeliverCannotRevive {
        lead: Lead,
    },
    DeliverSends {
        lead: Lead,
        notice: u8,
        reply: Reply,
    },
    TakeIn {
        lead: Lead,
        notice: u8,
    },
    Die {
        lead: Lead,
    },
    Restart,
    SwitchStart,
    SwitchUp,
    SwitchFail,
    ReloadKill,
    ReloadUp,
    ReloadFails,
    Resolve {
        notice: u8,
    },
    DropStale {
        notice: u8,
    },
    Done,
}

impl Notice {
    fn is_unsent_by(&self, lead: Lead) -> bool {
        self.held_for == Some(lead) && !self.resent && !self.handed[lead as usize]
    }

    fn is_open_for(&self, lead: Lead) -> bool {
        self.held_for == Some(lead) && !self.handed[lead as usize]
    }

    fn hand(&mut self, lead: Lead) {
        self.handed[lead as usize] = true;
        let copies = &mut self.unread_copies[lead as usize];
        *copies = (*copies + 1).min(2);
        self.given = true;
    }

    fn release(&mut self) {
        self.held_for = None;
        self.resent = false;
    }

    fn lose_harness(&mut self, lead: Lead) {
        self.handed[lead as usize] = false;
        self.unread_copies[lead as usize] = 0;
    }

    fn is_unread_anywhere(&self) -> bool {
        self.unread_copies != [0; 2]
    }

    fn is_settled(&self) -> bool {
        self.arrived && self.held_for.is_none() && !self.recovering && !self.is_unread_anywhere()
    }

    fn accounted_for(&self, current: Lead) -> bool {
        self.taken > 0 || self.held_for == Some(current) || self.gave_up
    }

    fn is_dropped_wrongly(&self) -> bool {
        (self.dropped_stale && !self.stale) || (self.gave_up && !self.given)
    }

    fn ends_well(&self) -> bool {
        self.taken <= 1
            && !self.is_dropped_wrongly()
            && (self.taken > 0 || self.gave_up || self.dropped_stale)
    }

    fn without_dead_values(mut self) -> Self {
        if self.is_settled() && self.ends_well() {
            return Self {
                arrived: true,
                taken: 1,
                ..Self::default()
            };
        }
        if self.held_for.is_none() {
            self.handed = [false; 2];
        }
        self
    }
}

impl LeadNotices {
    fn harness(&self, lead: Lead) -> &Harness {
        &self.harnesses[lead as usize]
    }

    fn harness_mut(&mut self, lead: Lead) -> &mut Harness {
        &mut self.harnesses[lead as usize]
    }

    fn notice(&mut self, notice: u8) -> &mut Notice {
        &mut self.notices[usize::from(notice)]
    }

    fn which(&self, is: impl Fn(&Notice) -> bool) -> Set {
        (0..)
            .zip(&self.notices)
            .filter(|(_, notice)| is(notice))
            .map(|(id, _)| id)
            .collect()
    }

    fn any(&self, is: impl Fn(&Notice) -> bool) -> bool {
        self.notices.iter().any(is)
    }

    fn holds_anything(&self, lead: Lead) -> bool {
        self.any(|notice| notice.held_for == Some(lead))
    }

    fn is_quiet(&self) -> bool {
        self.switch != Switch::Launching
            && self.reloading.is_none()
            && !self.any(|notice| notice.recovering || notice.is_unread_anywhere())
            && self
                .harnesses
                .iter()
                .all(|harness| !harness.resend_due && harness.tries == 0)
    }

    fn late_send(&self, notice: &Notice) -> Option<Lead> {
        notice
            .held_for
            .filter(|lead| notice.is_unsent_by(*lead) && self.harness(*lead).registered)
    }

    fn register(&mut self, lead: Lead) {
        let harness = self.harness_mut(lead);
        harness.registered = true;
        harness.resend_due = true;
        harness.refused_every_try = false;
    }

    fn end(&mut self, lead: Lead) {
        let harness = self.harness_mut(lead);
        harness.registered = false;
        harness.resend_due = false;
        harness.refused_every_try = false;
        for notice in &mut self.notices {
            notice.lose_harness(lead);
        }
    }

    fn try_to_deliver(&mut self, consts: &Consts, lead: Lead) {
        let harness = self.harness_mut(lead);
        harness.tries = consts.tries;
        harness.refused_every_try = false;
    }

    fn move_rows(&mut self, from: Lead, to: Lead) {
        for notice in &mut self.notices {
            if notice.held_for == Some(from) {
                notice.held_for = Some(to);
                notice.resent = false;
            }
        }
    }

    fn recover_late_sends(&mut self, consts: &Consts, id: u8, reply: Reply) -> Option<()> {
        let lead = self.late_send(&self.notices[usize::from(id)])?;
        self.notice(id).recovering = false;
        match reply {
            Reply::Takes => self.notice(id).hand(lead),
            Reply::Refuses => self.try_to_deliver(consts, lead),
        }
        Some(())
    }

    fn resend(&mut self, consts: &Consts, lead: Lead, refused: Set) {
        self.harness_mut(lead).resend_due = false;
        for (id, notice) in (0..).zip(&mut self.notices) {
            if notice.held_for == Some(lead) && notice.resent {
                notice.gave_up = true;
                notice.release();
            } else if notice.is_unsent_by(lead) && !refused.has(id) {
                notice.resent = true;
                notice.hand(lead);
            }
        }
        if !refused.is_empty() {
            self.try_to_deliver(consts, lead);
        }
    }

    fn deliver(&mut self, lead: Lead, notice: u8, reply: Reply) {
        match reply {
            Reply::Takes => self.notice(notice).hand(lead),
            Reply::Refuses => {
                let harness = self.harness_mut(lead);
                harness.tries -= 1;
                harness.refused_every_try = harness.tries == 0;
            }
        }
    }

    fn restart(&mut self) {
        for lead in LEADS {
            self.end(lead);
            self.harness_mut(lead).tries = 0;
        }
        for notice in &mut self.notices {
            notice.recovering = false;
        }
        if self.switch == Switch::Launching {
            self.switch = Switch::Done;
        }
        self.reloading = None;
    }

    fn switch_up(&mut self, consts: &Consts) {
        self.switch = Switch::Done;
        self.end(Lead::Old);
        self.harness_mut(Lead::New).registered = true;
        if self.holds_anything(Lead::New) {
            self.try_to_deliver(consts, Lead::New);
        }
    }

    fn switch_fail(&mut self, consts: &Consts) {
        self.switch = Switch::Done;
        self.current = Lead::Old;
        self.move_rows(Lead::New, Lead::Old);
        if self.holds_anything(Lead::Old) {
            self.try_to_deliver(consts, Lead::Old);
        }
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::Keep { notice } => {
                let current = self.current;
                let kept = self.notice(notice);
                kept.arrived = true;
                kept.held_for = Some(current);
                kept.recovering = true;
            }
            Action::RecoverLate { notice } => self.notice(notice).recovering = false,
            Action::RecoverLateSends { notice, reply } => {
                self.recover_late_sends(consts, notice, reply)?;
            }
            Action::Relaunch => self.register(self.current),
            Action::Resend { lead, refused } => self.resend(consts, lead, refused),
            Action::DeliverEnds { lead } => self.harness_mut(lead).tries = 0,
            Action::DeliverRevives { lead } => self.register(lead),
            Action::DeliverCannotRevive { lead } => self.harness_mut(lead).tries -= 1,
            Action::DeliverSends {
                lead,
                notice,
                reply,
            } => self.deliver(lead, notice, reply),
            Action::TakeIn { lead, notice } => {
                let read = self.notice(notice);
                read.unread_copies[lead as usize] -= 1;
                read.taken = (read.taken + 1).min(2);
                read.release();
            }
            Action::Die { lead } => self.end(lead),
            Action::Restart => self.restart(),
            Action::SwitchStart => {
                self.switch = Switch::Launching;
                self.current = Lead::New;
                self.move_rows(Lead::Old, Lead::New);
            }
            Action::SwitchUp => self.switch_up(consts),
            Action::SwitchFail => self.switch_fail(consts),
            Action::ReloadKill => {
                self.reloading = Some(self.current);
                self.end(self.current);
            }
            Action::ReloadUp => {
                let lead = self.reloading.take()?;
                self.register(lead);
            }
            Action::ReloadFails => self.reloading = None,
            Action::Resolve { notice } => self.notice(notice).stale = true,
            Action::DropStale { notice } => {
                self.notice(notice).release();
                self.notice(notice).dropped_stale = true;
            }
            Action::Done => {}
        }
        Some(())
    }

    fn notice_actions(&self, id: u8, out: &mut Vec<Action>) {
        let notice = &self.notices[usize::from(id)];
        if !notice.arrived && self.switch != Switch::Launching {
            out.push(Action::Keep { notice: id });
        }
        if notice.recovering {
            match self.late_send(notice) {
                Some(_) => out.extend(
                    [Reply::Takes, Reply::Refuses]
                        .map(|reply| Action::RecoverLateSends { notice: id, reply }),
                ),
                None => out.push(Action::RecoverLate { notice: id }),
            }
        }
        if notice.held_for.is_some() {
            out.push(match notice.stale {
                true => Action::DropStale { notice: id },
                false => Action::Resolve { notice: id },
            });
        }
    }

    fn harness_actions(&self, lead: Lead, out: &mut Vec<Action>) {
        let harness = self.harness(lead);
        if harness.resend_due {
            let refusals = self.which(|notice| notice.is_unsent_by(lead)).subsets();
            out.extend(refusals.map(|refused| Action::Resend { lead, refused }));
        }
        let unread = self.which(|notice| notice.unread_copies[lead as usize] > 0);
        out.extend(unread.iter().map(|notice| Action::TakeIn { lead, notice }));
        if harness.registered {
            out.push(Action::Die { lead });
        }
    }

    fn delivery_actions(&self, lead: Lead, out: &mut Vec<Action>) {
        if self.harness(lead).tries == 0 || self.switch == Switch::Launching {
            return;
        }
        let open = self.which(|notice| notice.is_open_for(lead));
        if lead == self.current && !self.harness(lead).registered {
            out.extend([
                Action::DeliverRevives { lead },
                Action::DeliverCannotRevive { lead },
            ]);
        } else if lead != self.current || open.is_empty() {
            out.push(Action::DeliverEnds { lead });
        } else {
            out.extend(open.iter().flat_map(|notice| {
                [Reply::Takes, Reply::Refuses].map(|reply| Action::DeliverSends {
                    lead,
                    notice,
                    reply,
                })
            }));
        }
    }

    fn lead_lock_actions(&self, out: &mut Vec<Action>) {
        for lead in LEADS {
            self.delivery_actions(lead, out);
        }
        match self.switch {
            Switch::Idle => out.push(Action::SwitchStart),
            Switch::Launching => out.extend([Action::SwitchUp, Action::SwitchFail]),
            Switch::Done => {}
        }
        let current = self.harness(self.current);
        let has_unread = self.any(|notice| notice.unread_copies[self.current as usize] > 0);
        if self.switch != Switch::Launching {
            if !current.registered {
                out.push(Action::Relaunch);
            } else if !current.resend_due && !has_unread {
                out.push(Action::ReloadKill);
            }
        }
        if self.is_quiet() {
            out.push(Action::Done);
        }
    }
}

impl Model for LeadNotices {
    type Consts = Consts;
    type Action = Action;

    const MUST_NOT_DEADLOCK: bool = true;
    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.harnesses.iter().all(|harness| {
                    (harness.registered || !harness.resend_due) && harness.tries <= c.tries
                }) && LEADS.iter().all(|lead| {
                    s.harness(*lead).registered
                        || !s.any(|notice| {
                            notice.handed[*lead as usize]
                                || notice.unread_copies[*lead as usize] > 0
                        })
                })
            },
        },
        Rule {
            name: "NoLostNotice",
            means: "A notice is taken in, still held for whoever is Lead now, dropped after its resend, or dropped stale.",
            holds: |s, _| {
                !s.any(|notice| {
                    notice.arrived && !notice.accounted_for(s.current) && !notice.dropped_stale
                })
            },
        },
        Rule {
            name: "DroppedOnlyAfterSend",
            means: "Only a notice a harness was given and went without reading is given up.",
            holds: |s, _| !s.any(|notice| notice.gave_up && !notice.given),
        },
        Rule {
            name: "NoDoubleDelivery",
            means: "No notice is taken in twice.",
            holds: |s, _| !s.any(|notice| notice.taken > 1),
        },
        Rule {
            name: "NothingStranded",
            means: "Once everything has settled, a live Lead is left holding nothing it was not given, unless every try was refused.",
            holds: |s, _| {
                let current = s.harness(s.current);
                !(s.is_quiet() && current.registered && !current.refused_every_try)
                    || !s.any(|notice| notice.is_open_for(s.current))
            },
        },
        Rule {
            name: "NothingStuck",
            means: "What is under way always goes on without a crash or a server restart.",
            holds: |s, c| {
                let mut possible = Vec::new();
                s.actions(c, &mut possible);
                possible.iter().any(|action| {
                    !matches!(
                        action,
                        Action::Restart | Action::Die { .. } | Action::ReloadKill
                    )
                })
            },
        },
        Rule {
            name: "DroppedOnlyWhenStale",
            means: "Only a notice whose child is no longer asking, or whose session prompt closed, is released unsent.",
            holds: |s, _| !s.any(|notice| notice.dropped_stale && !notice.stale),
        },
        Rule {
            name: "LiveNeverDropped",
            means: "A notice is never dropped unread while its child still asks or its session prompt is open.",
            holds: |s, _| {
                !s.any(|notice| notice.arrived && !notice.stale && !notice.accounted_for(s.current))
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        [false, true]
            .map(|registered| Self {
                current: Lead::Old,
                switch: Switch::Idle,
                reloading: None,
                harnesses: [
                    Harness {
                        registered,
                        ..Harness::default()
                    },
                    Harness::default(),
                ],
                notices: [Notice::default(); NOTICES],
            })
            .into()
    }

    fn actions(&self, _: &Consts, out: &mut Vec<Action>) {
        for notice in 0..NOTICES as u8 {
            self.notice_actions(notice, out);
        }
        for lead in LEADS {
            self.harness_actions(lead, out);
        }
        out.push(Action::Restart);
        if self.reloading.is_some() {
            out.extend([Action::ReloadUp, Action::ReloadFails]);
        } else {
            self.lead_lock_actions(out);
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        (next != *self || !matches!(action, Action::Restart)).then_some(next)
    }

    fn without_dead_values(&self, _: &Consts) -> Self {
        let mut live = *self;
        live.notices = live.notices.map(Notice::without_dead_values);
        live.notices.sort_unstable();
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::Keep { .. } => "a child's report is kept for the Lead",
            Action::RecoverLate { .. } => "no Lead came back meanwhile for it to be sent to",
            Action::RecoverLateSends { .. } => "it is sent to a Lead that came back meanwhile",
            Action::Relaunch => "the Lead is relaunched",
            Action::Resend { .. } => "the relaunch sends what is held",
            Action::DeliverEnds { .. } => "a delivery try finds nothing left to do",
            Action::DeliverRevives { .. } => "a delivery try relaunches the Lead",
            Action::DeliverCannotRevive { .. } => "a delivery try cannot relaunch the Lead",
            Action::DeliverSends { .. } => "a delivery try runs",
            Action::TakeIn { .. } => "the Lead reads a report",
            Action::Die { .. } => "the Lead's harness dies",
            Action::Restart => "the server restarts",
            Action::SwitchStart => "the Lead switches engines",
            Action::SwitchUp => "the successor is up",
            Action::SwitchFail => "the successor fails to launch",
            Action::ReloadKill => "the Lead is stopped to start with its new settings",
            Action::ReloadUp => "the Lead is up with its new settings",
            Action::ReloadFails => "the Lead fails to start with its new settings",
            Action::Resolve { .. } => "the child stops asking",
            Action::DropStale { .. } => "a report nobody needs any more is dropped",
            Action::Done => "everything settles",
        }
        .into()
    }

    fn scene(&self) -> String {
        let lead = match self.current {
            Lead::Old => "old",
            Lead::New => "new",
        };
        let state = if self.harness(self.current).registered {
            "running"
        } else {
            "exited"
        };
        let switching = if self.switch == Switch::Launching {
            ", its successor launching"
        } else {
            ""
        };
        let given_up = match self.which(|notice| notice.gave_up).len() {
            0 => String::new(),
            count => format!(", {count} given up"),
        };
        format!(
            "the {lead} Lead {state}{switching}, {} reports sent, {} read{given_up}",
            self.which(|notice| notice.arrived).len(),
            self.which(|notice| notice.taken > 0).len()
        )
    }
}

pub fn checks() -> Vec<Box<dyn Check>> {
    vec![Box::new(Config::<LeadNotices> {
        name: "LeadNotices",
        consts: Consts { tries: 3 },
        rules: &[
            "TypeOK",
            "NoLostNotice",
            "DroppedOnlyAfterSend",
            "NoDoubleDelivery",
            "NothingStranded",
            "NothingStuck",
            "DroppedOnlyWhenStale",
            "LiveNeverDropped",
        ],
    })]
}
