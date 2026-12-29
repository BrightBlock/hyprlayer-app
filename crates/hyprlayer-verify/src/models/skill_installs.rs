use std::ops::{Index, IndexMut};

use crate::check::{Check, Config, Model, Rule};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    Unix,
    Windows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepsBy {
    Record,
    Name,
}

#[derive(Debug)]
pub struct Consts {
    platform: Platform,
    sweeps_by: SweepsBy,
    max_crashes: u8,
    max_faults: u8,
    max_damage: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Claude,
    Agents,
}

const TARGETS: [Target; 2] = [Target::Claude, Target::Agents];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Each<T>([T; TARGETS.len()]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Version {
    A,
    B,
}

const VERSIONS: [Version; 2] = [Version::A, Version::B];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Link {
    #[default]
    None,
    Foreign,
    Text,
    EditedText,
    Symlink,
    Copy(Version),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum LinkState {
    #[default]
    Absent,
    Foreign,
    Text,
    Healthy,
    Dangling,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pc {
    Idle,
    InstallClear,
    InstallStore,
    InstallLink,
    InstallLock,
    ReplaceSweep,
    ReplaceAside,
    ReplaceStore,
    ReplaceLink,
    ReplaceMake,
    ReplaceRefreshAside,
    ReplaceRefreshIn,
    ReplaceLock,
    ReplaceClean,
    RemoveLinks,
    RemoveStore,
    RemoveLock,
    RestoreAside,
    RestoreAdopt,
    RestoreClean,
    RestoreRelink,
    RepairSweep,
    RepairPublish,
    RepairTmp,
    RepairAside,
    RepairIn,
    RepairDrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Ending {
    Installed,
    Replaced,
    Removed,
    Restored,
    Failed,
    Launched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SkillInstalls {
    store: Option<Version>,
    links: Each<Link>,
    lock: Option<Version>,
    store_junk: u8,
    link_junk: u8,
    pc: Pc,
    version: Version,
    turn: Target,
    made: Each<bool>,
    states: Each<LinkState>,
    old_store: Option<Version>,
    swapped: Each<Option<Link>>,
    tmp_link: bool,
    to_remove: Each<bool>,
    foreign: Each<bool>,
    crashes: u8,
    faults: u8,
    damage: u8,
    just_ended: Option<Ending>,
    committed: Each<bool>,
    aside: Each<bool>,
    purged: Each<bool>,
    edited: Each<bool>,
    repair_ends: Option<Ending>,
    stuck: bool,
    owed: bool,
    lookalike: bool,
    journal: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Sweep {
    Clean,
    HeldBeforePutBack,
    HeldAfterPutBack,
    Unrecorded,
}

const SWEEPS: [Sweep; 4] = [
    Sweep::Clean,
    Sweep::HeldBeforePutBack,
    Sweep::HeldAfterPutBack,
    Sweep::Unrecorded,
];

#[derive(Clone, Copy, Debug)]
pub enum Making {
    Symlink,
    Copy,
}

#[derive(Clone, Copy, Debug)]
pub enum Damage {
    DeleteStore,
    DeleteLink(Target),
    PutOwnEntry(Target),
    EditStub(Target),
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    InstallStart(Version, Sweep),
    InstallClear,
    InstallStore,
    InstallLink(Making),
    InstallLock,
    InstallUndo,
    ReplaceStart(Version),
    ReplaceSweep(Sweep),
    ReplaceAside,
    ReplaceStore,
    ReplaceLink,
    ReplaceMake(Making),
    ReplaceRefreshAside,
    ReplaceRefreshIn,
    ReplaceLock,
    ReplaceClean,
    ReplaceUndo,
    RemoveStart(Sweep),
    RemoveLink(Target),
    RemoveLinksDone,
    RemoveStore,
    RemoveLock,
    RemoveFails,
    RestoreStart(Sweep),
    RestoreAside,
    RestoreAdopt,
    RestoreClean,
    RestoreRelink(Making),
    RestoreFails,
    RepairStart(Sweep),
    RepairSweep(Sweep),
    RepairPublish,
    RepairUnrecorded,
    RepairTmp,
    RepairRefused,
    RepairAside,
    RepairIn,
    RepairDrop,
    RepairFails,
    LaunchSkipped,
    Crash,
    Damage(Damage),
}

impl<T> Index<Target> for Each<T> {
    type Output = T;

    fn index(&self, target: Target) -> &T {
        &self.0[target as usize]
    }
}

impl<T> IndexMut<Target> for Each<T> {
    fn index_mut(&mut self, target: Target) -> &mut T {
        &mut self.0[target as usize]
    }
}

impl<T> Each<T> {
    fn from(value: impl Fn(Target) -> T) -> Self {
        Self(TARGETS.map(value))
    }
}

impl Each<bool> {
    fn any(self) -> bool {
        self.0.contains(&true)
    }
}

impl Each<Option<Link>> {
    fn count(self) -> u8 {
        self.0.iter().map(|swap| u8::from(swap.is_some())).sum()
    }
}

impl Consts {
    fn makings(&self) -> &'static [Making] {
        match self.platform {
            Platform::Unix => &[Making::Symlink],
            Platform::Windows => &[Making::Symlink, Making::Copy],
        }
    }
}

impl LinkState {
    fn is_owned(self) -> bool {
        !matches!(self, Self::Absent | Self::Foreign)
    }
}

impl Pc {
    fn repairs(self) -> bool {
        matches!(
            self,
            Self::RepairSweep
                | Self::RepairPublish
                | Self::RepairTmp
                | Self::RepairAside
                | Self::RepairIn
                | Self::RepairDrop
        )
    }

    fn replaces_links(self) -> bool {
        matches!(
            self,
            Self::ReplaceLink
                | Self::ReplaceMake
                | Self::ReplaceRefreshAside
                | Self::ReplaceRefreshIn
        )
    }

    fn reads_version(self) -> bool {
        self.replaces_links()
            || matches!(
                self,
                Self::InstallClear
                    | Self::InstallStore
                    | Self::InstallLink
                    | Self::InstallLock
                    | Self::ReplaceSweep
                    | Self::ReplaceAside
                    | Self::ReplaceStore
                    | Self::ReplaceLock
            )
    }

    fn works_on_one_link(self) -> bool {
        self.repairs()
            || self.replaces_links()
            || matches!(self, Self::InstallLink | Self::RestoreRelink)
    }

    fn reads_made(self) -> bool {
        self.replaces_links()
            || matches!(
                self,
                Self::InstallLink | Self::InstallLock | Self::ReplaceLock
            )
    }

    fn reads_states(self) -> bool {
        self.replaces_links() || matches!(self, Self::ReplaceAside | Self::ReplaceStore)
    }

    fn reads_old_store(self) -> bool {
        self.replaces_links()
            || matches!(
                self,
                Self::ReplaceStore | Self::ReplaceLock | Self::ReplaceClean | Self::RestoreAdopt
            )
    }

    fn reads_swapped(self) -> bool {
        self.replaces_links() || matches!(self, Self::ReplaceLock | Self::ReplaceClean)
    }
}

impl SkillInstalls {
    fn state(&self, target: Target) -> LinkState {
        match self.links[target] {
            Link::None => LinkState::Absent,
            Link::Foreign => LinkState::Foreign,
            Link::Text | Link::EditedText => LinkState::Text,
            Link::Symlink if self.store.is_some() => LinkState::Healthy,
            Link::Symlink => LinkState::Dangling,
            Link::Copy(version) if self.lock == Some(version) => LinkState::Healthy,
            Link::Copy(_) => LinkState::Stale,
        }
    }

    fn made_link(&self, making: Making) -> Link {
        match making {
            Making::Symlink => Link::Symlink,
            Making::Copy => self.copy_of_store(),
        }
    }

    fn copy_of_store(&self) -> Link {
        Link::Copy(self.store.expect("a copy needs a store to copy"))
    }

    fn put_stubs_back(&mut self) {
        for target in TARGETS {
            if self.aside[target] && self.links[target] == Link::None {
                self.links[target] = Link::Text;
                self.purged[target] = false;
            }
        }
        self.aside = Each::default();
    }

    fn sweep(&mut self, consts: &Consts, sweep: Sweep, junk: u8) -> Option<()> {
        let may_be_held = self.aside.any() && self.faults < consts.max_faults;
        match (sweep, self.journal) {
            (Sweep::Clean, true) => {
                self.put_stubs_back();
                self.clear_beside_links(consts.sweeps_by);
                self.stuck = false;
            }
            (Sweep::HeldBeforePutBack, true) if may_be_held => self.stop_sweep(junk),
            (Sweep::HeldAfterPutBack, true) if may_be_held => {
                self.put_stubs_back();
                self.stop_sweep(junk);
            }
            (Sweep::Unrecorded, false) => {
                self.link_junk = junk;
                self.stuck = false;
            }
            _ => return None,
        }
        Some(())
    }

    fn clear_beside_links(&mut self, sweeps_by: SweepsBy) {
        self.link_junk = 0;
        self.lookalike &= sweeps_by == SweepsBy::Record;
    }

    fn stop_sweep(&mut self, junk: u8) {
        self.link_junk = junk;
        self.stuck = true;
        self.faults += 1;
    }

    fn fail_a_step(&mut self, consts: &Consts) -> Option<()> {
        (self.faults < consts.max_faults).then(|| self.faults += 1)
    }

    fn begin(&mut self) {
        self.just_ended = None;
        self.store_junk = 0;
        self.made = Each::default();
        self.swapped = Each::default();
        self.tmp_link = false;
        self.turn = Target::Claude;
    }

    fn end_with_repair(&mut self, ending: Ending) {
        self.pc = Pc::RepairSweep;
        self.turn = Target::Claude;
        self.repair_ends = Some(ending);
    }

    fn repair_sweep(&mut self, consts: &Consts, sweep: Sweep) -> Option<()> {
        self.sweep(consts, sweep, self.link_junk)?;
        self.owed = false;
        self.pc = Pc::RepairPublish;
        Some(())
    }

    fn install_start(&mut self, consts: &Consts, version: Version, sweep: Sweep) -> Option<()> {
        self.sweep(consts, sweep, self.link_junk)?;
        self.begin();
        self.version = version;
        let taken = self.links != Each::default() || self.lock.is_some();
        if taken {
            self.end_with_repair(Ending::Failed);
        } else {
            self.pc = Pc::InstallClear;
        }
        Some(())
    }

    fn install_link(&mut self, making: Making) -> Option<()> {
        let target = self.turn;
        if self.links[target] != Link::None {
            return None;
        }
        self.links[target] = self.made_link(making);
        self.made[target] = true;
        self.purged[target] = false;
        match target {
            Target::Claude => self.turn = Target::Agents,
            Target::Agents => self.pc = Pc::InstallLock,
        }
        Some(())
    }

    fn install_undo(&mut self, consts: &Consts) -> Option<()> {
        self.fail_a_step(consts)?;
        for target in TARGETS {
            if self.made[target] {
                self.links[target] = Link::None;
                self.purged[target] |= self.committed[target];
            }
        }
        if self.pc == Pc::InstallStore {
            self.store_junk -= 1;
        } else {
            self.store = None;
        }
        self.end_with_repair(Ending::Failed);
        Some(())
    }

    fn next_replaced_link(&mut self) {
        match self.turn {
            Target::Claude => {
                self.turn = Target::Agents;
                self.pc = Pc::ReplaceLink;
            }
            Target::Agents => self.pc = Pc::ReplaceLock,
        }
    }

    fn set_link_aside(&mut self) {
        let target = self.turn;
        assert!(
            self.swapped[target].is_none(),
            "an update sets each link aside once"
        );
        self.swapped[target] = Some(self.links[target]);
        self.links[target] = Link::None;
        self.link_junk += 1;
    }

    fn replace_link(&mut self) {
        let target = self.turn;
        let tracked = self.committed[target];
        match (self.states[target], self.links[target]) {
            (LinkState::Healthy | LinkState::Stale, link)
                if !matches!(link, Link::Symlink | Link::None) =>
            {
                self.link_junk += 1;
                self.tmp_link = true;
                self.pc = Pc::ReplaceRefreshAside;
            }
            (LinkState::Text, _) if !tracked => {
                self.set_link_aside();
                self.pc = Pc::ReplaceMake;
            }
            (LinkState::Absent, Link::None) if !tracked => self.pc = Pc::ReplaceMake,
            _ => self.next_replaced_link(),
        }
    }

    fn replace_undo(&mut self, consts: &Consts) -> Option<()> {
        self.fail_a_step(consts)?;
        self.links = Each::from(|target| match self.swapped[target] {
            _ if self.made[target] => Link::None,
            Some(link) => link,
            None => self.links[target],
        });
        self.link_junk -= self.swapped.count() + u8::from(self.tmp_link);
        self.store_junk -=
            u8::from(self.old_store.is_some()) + u8::from(self.pc == Pc::ReplaceStore);
        self.store = self.old_store;
        self.tmp_link = false;
        self.end_with_repair(Ending::Failed);
        Some(())
    }

    fn remove_start(&mut self, consts: &Consts, sweep: Sweep) -> Option<()> {
        self.sweep(consts, sweep, self.link_junk)?;
        self.begin();
        self.to_remove = Each::from(|target| self.state(target).is_owned());
        let absent = !self.to_remove.any() && self.lock.is_none() && self.store.is_none();
        if absent {
            self.end_with_repair(Ending::Failed);
        } else {
            self.pc = Pc::RemoveLinks;
        }
        Some(())
    }

    fn remove_link(&mut self, target: Target) -> Option<()> {
        if !self.to_remove[target] {
            return None;
        }
        self.links[target] = Link::None;
        self.to_remove[target] = false;
        self.purged[target] |= self.committed[target];
        self.edited[target] = false;
        Some(())
    }

    fn restore_start(&mut self, consts: &Consts, sweep: Sweep) -> Option<()> {
        self.sweep(consts, sweep, self.link_junk)?;
        self.begin();
        self.old_store = None;
        if self.lock.is_none() {
            self.end_with_repair(Ending::Failed);
            return Some(());
        }
        self.pc = match self.store {
            store if store == self.lock => Pc::RestoreRelink,
            None => Pc::RestoreAdopt,
            Some(_) => Pc::RestoreAside,
        };
        Some(())
    }

    fn is_left_by_restore(&self, target: Target) -> bool {
        match self.state(target) {
            LinkState::Healthy | LinkState::Foreign => true,
            LinkState::Absent | LinkState::Text => self.committed[target],
            LinkState::Dangling | LinkState::Stale => false,
        }
    }

    fn restore_relink(&mut self, making: Making) {
        let target = self.turn;
        if !self.is_left_by_restore(target) {
            self.links[target] = self.made_link(making);
        }
        match target {
            Target::Claude => self.turn = Target::Agents,
            Target::Agents => self.end_with_repair(Ending::Restored),
        }
    }

    fn restore_fails(&mut self, consts: &Consts) -> Option<()> {
        self.fail_a_step(consts)?;
        if self.pc == Pc::RestoreAdopt && self.old_store.is_some() {
            self.store = self.old_store;
            self.store_junk -= 1;
        }
        self.end_with_repair(Ending::Failed);
        Some(())
    }

    fn has_stubs(&self) -> bool {
        self.store.is_some() && self.links.0.contains(&Link::Text)
    }

    fn next_repaired_link(&mut self) {
        match self.turn {
            Target::Claude => {
                self.turn = Target::Agents;
                self.pc = Pc::RepairTmp;
            }
            Target::Agents => {
                self.pc = Pc::Idle;
                self.just_ended = self.repair_ends;
            }
        }
    }

    fn repair_tmp(&mut self, consts: &Consts) {
        if self.links[self.turn] != Link::Text || self.store.is_none() {
            self.next_repaired_link();
            return;
        }
        self.link_junk += 1;
        self.pc = match consts.platform {
            Platform::Unix => Pc::RepairIn,
            Platform::Windows => Pc::RepairAside,
        };
    }

    fn repair_refused(&mut self, consts: &Consts) -> Option<()> {
        let is_stub = self.links[self.turn] == Link::Text && self.store.is_some();
        (consts.platform == Platform::Windows && is_stub).then(|| self.next_repaired_link())
    }

    fn repair_in(&mut self, consts: &Consts) {
        self.links[self.turn] = Link::Symlink;
        match consts.platform {
            Platform::Unix => {
                self.link_junk -= 1;
                self.next_repaired_link();
            }
            Platform::Windows => {
                self.aside[self.turn] = false;
                self.pc = Pc::RepairDrop;
            }
        }
    }

    fn repair_fails(&mut self, consts: &Consts) -> Option<()> {
        self.fail_a_step(consts)?;
        if self.pc == Pc::RepairIn && consts.platform == Platform::Windows {
            self.links[self.turn] = Link::Text;
            self.aside[self.turn] = false;
        }
        if self.pc != Pc::RepairTmp {
            self.link_junk -= 1;
        }
        self.repair_ends = None;
        match self.turn {
            Target::Claude => {
                self.turn = Target::Agents;
                self.pc = Pc::RepairTmp;
            }
            Target::Agents => self.pc = Pc::Idle,
        }
        Some(())
    }

    fn crash(&mut self, consts: &Consts) -> Option<()> {
        if self.crashes >= consts.max_crashes {
            return None;
        }
        self.crashes += 1;
        self.pc = Pc::Idle;
        self.tmp_link = false;
        self.owed = false;
        for target in TARGETS {
            self.purged[target] |=
                self.committed[target] && !self.aside[target] && self.links[target] == Link::None;
        }
        Some(())
    }

    fn suffer(&mut self, consts: &Consts, damage: Damage) -> Option<()> {
        if self.damage >= consts.max_damage {
            return None;
        }
        self.damage += 1;
        self.just_ended = None;
        match damage {
            Damage::DeleteStore => {
                self.store.take()?;
            }
            Damage::DeleteLink(target) => {
                let link = std::mem::take(&mut self.links[target]);
                if link == Link::None {
                    return None;
                }
                self.foreign[target] = false;
                self.purged[target] |= self.committed[target] && link != Link::Foreign;
                self.edited[target] = false;
            }
            Damage::PutOwnEntry(target) => {
                if self.links[target] != Link::None {
                    return None;
                }
                self.links[target] = Link::Foreign;
                self.foreign[target] = true;
                self.purged[target] |= self.committed[target];
            }
            Damage::EditStub(target) => {
                if !self.committed[target] || self.links[target] != Link::Text {
                    return None;
                }
                self.links[target] = Link::EditedText;
                self.edited[target] = true;
            }
        }
        Some(())
    }

    fn take(&mut self, consts: &Consts, action: Action) -> Option<()> {
        match action {
            Action::InstallStart(version, sweep) => self.install_start(consts, version, sweep)?,
            Action::InstallClear => {
                self.store = None;
                self.store_junk += 1;
                self.made = Each::default();
                self.turn = Target::Claude;
                self.pc = Pc::InstallStore;
            }
            Action::InstallStore => {
                self.store = Some(self.version);
                self.store_junk -= 1;
                self.pc = Pc::InstallLink;
            }
            Action::InstallLink(making) => self.install_link(making)?,
            Action::InstallLock => {
                self.lock = Some(self.version);
                self.end_with_repair(Ending::Installed);
            }
            Action::InstallUndo => self.install_undo(consts)?,
            Action::ReplaceStart(version) => {
                self.begin();
                self.version = version;
                self.pc = Pc::ReplaceSweep;
            }
            Action::ReplaceSweep(sweep) => {
                self.sweep(consts, sweep, self.link_junk)?;
                if self.lock.is_none() {
                    self.end_with_repair(Ending::Failed);
                    return Some(());
                }
                self.states = Each::from(|target| self.state(target));
                self.pc = Pc::ReplaceAside;
            }
            Action::ReplaceAside => {
                self.old_store = self.store.take();
                self.store_junk += u8::from(self.old_store.is_some()) + 1;
                self.pc = Pc::ReplaceStore;
            }
            Action::ReplaceStore => {
                self.store = Some(self.version);
                self.store_junk -= 1;
                self.made = Each::default();
                self.swapped = Each::default();
                self.turn = Target::Claude;
                self.pc = Pc::ReplaceLink;
            }
            Action::ReplaceLink => self.replace_link(),
            Action::ReplaceMake(making) => {
                let target = self.turn;
                self.links[target] = self.made_link(making);
                self.made[target] |= self.states[target] == LinkState::Absent;
                self.next_replaced_link();
            }
            Action::ReplaceRefreshAside => {
                self.set_link_aside();
                self.pc = Pc::ReplaceRefreshIn;
            }
            Action::ReplaceRefreshIn => {
                self.links[self.turn] = self.copy_of_store();
                self.link_junk -= 1;
                self.tmp_link = false;
                self.next_replaced_link();
            }
            Action::ReplaceLock => {
                self.lock = Some(self.version);
                self.pc = Pc::ReplaceClean;
            }
            Action::ReplaceClean => {
                self.link_junk -= self.swapped.count();
                self.store_junk -= u8::from(self.old_store.is_some());
                self.end_with_repair(Ending::Replaced);
            }
            Action::ReplaceUndo => self.replace_undo(consts)?,
            Action::RemoveStart(sweep) => self.remove_start(consts, sweep)?,
            Action::RemoveLink(target) => self.remove_link(target)?,
            Action::RemoveLinksDone => {
                if self.to_remove.any() {
                    return None;
                }
                self.pc = Pc::RemoveStore;
            }
            Action::RemoveStore => {
                self.store = None;
                self.pc = Pc::RemoveLock;
            }
            Action::RemoveLock => {
                self.lock = None;
                self.end_with_repair(Ending::Removed);
            }
            Action::RemoveFails => {
                self.fail_a_step(consts)?;
                self.end_with_repair(Ending::Failed);
            }
            Action::RestoreStart(sweep) => self.restore_start(consts, sweep)?,
            Action::RestoreAside => {
                self.old_store = self.store.take();
                self.store_junk += 1;
                self.pc = Pc::RestoreAdopt;
            }
            Action::RestoreAdopt => {
                self.store = self.lock;
                self.pc = if self.old_store.is_some() {
                    Pc::RestoreClean
                } else {
                    Pc::RestoreRelink
                };
            }
            Action::RestoreClean => {
                self.store_junk -= 1;
                self.pc = Pc::RestoreRelink;
            }
            Action::RestoreRelink(making) => self.restore_relink(making),
            Action::RestoreFails => self.restore_fails(consts)?,
            Action::RepairStart(sweep) => {
                self.just_ended = None;
                self.end_with_repair(Ending::Launched);
                self.repair_sweep(consts, sweep)?;
            }
            Action::RepairSweep(sweep) => self.repair_sweep(consts, sweep)?,
            Action::RepairPublish => {
                if !self.journal && self.has_stubs() {
                    return None;
                }
                self.pc = Pc::RepairTmp;
            }
            Action::RepairUnrecorded => {
                if self.journal || !self.has_stubs() {
                    return None;
                }
                self.repair_ends = None;
                self.pc = Pc::Idle;
            }
            Action::RepairTmp => self.repair_tmp(consts),
            Action::RepairRefused => self.repair_refused(consts)?,
            Action::RepairAside => {
                self.links[self.turn] = Link::None;
                self.aside[self.turn] = true;
                self.pc = Pc::RepairIn;
            }
            Action::RepairIn => self.repair_in(consts),
            Action::RepairDrop => {
                self.link_junk -= 1;
                self.next_repaired_link();
            }
            Action::RepairFails => self.repair_fails(consts)?,
            Action::LaunchSkipped => {
                if self.owed {
                    return None;
                }
                self.owed = true;
            }
            Action::Crash => self.crash(consts)?,
            Action::Damage(damage) => self.suffer(consts, damage)?,
        }
        Some(())
    }

    fn reads_stuck(&self) -> bool {
        match self.pc {
            Pc::Idle => self.just_ended.is_some(),
            Pc::RepairSweep => false,
            pc => pc.repairs() && self.repair_ends.is_some(),
        }
    }

    fn resolves_or_is_foreign(&self, target: Target) -> bool {
        match self.links[target] {
            Link::Symlink | Link::Foreign => true,
            Link::Copy(version) => self.lock == Some(version),
            Link::None | Link::Text | Link::EditedText => false,
        }
    }

    fn store_matches_lock(&self) -> bool {
        self.lock.is_some() && self.store == self.lock
    }

    fn is_consistent(&self) -> bool {
        self.store_matches_lock()
            && TARGETS
                .into_iter()
                .all(|target| self.resolves_or_is_foreign(target))
    }

    fn committed_link_is_settled(&self, consts: &Consts, target: Target) -> bool {
        match self.links[target] {
            Link::EditedText => true,
            Link::Text => consts.platform == Platform::Windows,
            Link::None => self.purged[target] || (self.stuck && self.aside[target]),
            Link::Foreign | Link::Symlink | Link::Copy(_) => self.resolves_or_is_foreign(target),
        }
    }

    fn is_settled(&self, consts: &Consts) -> bool {
        self.store_matches_lock()
            && TARGETS.into_iter().all(|target| {
                if self.committed[target] {
                    self.committed_link_is_settled(consts, target)
                } else {
                    self.resolves_or_is_foreign(target)
                }
            })
    }

    fn is_clean(&self) -> bool {
        self.lock.is_none()
            && self.store.is_none()
            && self
                .links
                .0
                .iter()
                .all(|link| matches!(link, Link::None | Link::Foreign))
    }

    fn leftovers_are_swept(&self) -> bool {
        let beside_links = (self.link_junk == 0 || self.stuck || !self.journal)
            && (!self.aside.any() || self.stuck);
        match self.just_ended {
            None => true,
            Some(Ending::Launched) => beside_links,
            Some(_) => beside_links && self.store_junk == 0,
        }
    }

    fn repair_left_a_stub(&self, consts: &Consts) -> bool {
        self.just_ended.is_some() && consts.platform == Platform::Unix && self.has_stubs()
    }
}

fn undo(pc: Pc) -> Option<Action> {
    match pc {
        Pc::InstallStore | Pc::InstallLink | Pc::InstallLock => Some(Action::InstallUndo),
        Pc::ReplaceStore
        | Pc::ReplaceLink
        | Pc::ReplaceMake
        | Pc::ReplaceRefreshAside
        | Pc::ReplaceRefreshIn
        | Pc::ReplaceLock => Some(Action::ReplaceUndo),
        Pc::RemoveLinks | Pc::RemoveStore | Pc::RemoveLock => Some(Action::RemoveFails),
        Pc::RestoreAside | Pc::RestoreAdopt | Pc::RestoreRelink => Some(Action::RestoreFails),
        Pc::RepairTmp | Pc::RepairAside | Pc::RepairIn => Some(Action::RepairFails),
        _ => None,
    }
}

fn idle_actions(out: &mut Vec<Action>) {
    for version in VERSIONS {
        out.extend(SWEEPS.map(|sweep| Action::InstallStart(version, sweep)));
        out.push(Action::ReplaceStart(version));
    }
    out.extend(SWEEPS.map(Action::RemoveStart));
    out.extend(SWEEPS.map(Action::RestoreStart));
    out.extend(SWEEPS.map(Action::RepairStart));
    out.push(Action::Damage(Damage::DeleteStore));
    for target in TARGETS {
        out.extend(
            [
                Damage::DeleteLink(target),
                Damage::PutOwnEntry(target),
                Damage::EditStub(target),
            ]
            .map(Action::Damage),
        );
    }
}

fn step_actions(pc: Pc, consts: &Consts, out: &mut Vec<Action>) {
    let makings = || consts.makings().iter().copied();
    match pc {
        Pc::Idle => idle_actions(out),
        Pc::InstallClear => out.push(Action::InstallClear),
        Pc::InstallStore => out.push(Action::InstallStore),
        Pc::InstallLink => out.extend(makings().map(Action::InstallLink)),
        Pc::InstallLock => out.push(Action::InstallLock),
        Pc::ReplaceSweep => out.extend(SWEEPS.map(Action::ReplaceSweep)),
        Pc::ReplaceAside => out.push(Action::ReplaceAside),
        Pc::ReplaceStore => out.push(Action::ReplaceStore),
        Pc::ReplaceLink => out.push(Action::ReplaceLink),
        Pc::ReplaceMake => out.extend(makings().map(Action::ReplaceMake)),
        Pc::ReplaceRefreshAside => out.push(Action::ReplaceRefreshAside),
        Pc::ReplaceRefreshIn => out.push(Action::ReplaceRefreshIn),
        Pc::ReplaceLock => out.push(Action::ReplaceLock),
        Pc::ReplaceClean => out.push(Action::ReplaceClean),
        Pc::RemoveLinks => {
            out.extend(TARGETS.map(Action::RemoveLink));
            out.push(Action::RemoveLinksDone);
        }
        Pc::RemoveStore => out.push(Action::RemoveStore),
        Pc::RemoveLock => out.push(Action::RemoveLock),
        Pc::RestoreAside => out.push(Action::RestoreAside),
        Pc::RestoreAdopt => out.push(Action::RestoreAdopt),
        Pc::RestoreClean => out.push(Action::RestoreClean),
        Pc::RestoreRelink => out.extend(makings().map(Action::RestoreRelink)),
        Pc::RepairSweep => out.extend(SWEEPS.map(Action::RepairSweep)),
        Pc::RepairPublish => out.extend([Action::RepairPublish, Action::RepairUnrecorded]),
        Pc::RepairTmp => out.extend([Action::RepairTmp, Action::RepairRefused]),
        Pc::RepairAside => out.push(Action::RepairAside),
        Pc::RepairIn => out.push(Action::RepairIn),
        Pc::RepairDrop => out.push(Action::RepairDrop),
    }
}

impl Model for SkillInstalls {
    type Consts = Consts;
    type Action = Action;

    const DROPS_DEAD_VALUES: bool = true;

    const RULES: &'static [Rule<Self>] = &[
        Rule {
            name: "TypeOK",
            means: "The variables stay in their domains.",
            holds: |s, c| {
                s.crashes <= c.max_crashes && s.faults <= c.max_faults && s.damage <= c.max_damage
            },
        },
        Rule {
            name: "ForeignUntouched",
            means: "An entry someone else put at a link path is never deleted or replaced.",
            holds: |s, _| {
                TARGETS
                    .into_iter()
                    .all(|target| !s.foreign[target] || s.links[target] == Link::Foreign)
            },
        },
        Rule {
            name: "AppEntriesOwned",
            means: "Between operations, every entry the app made at a link path is one it still owns, so it can remove, update and restore it.",
            holds: |s, _| {
                s.pc != Pc::Idle
                    || TARGETS.into_iter().all(|target| {
                        s.foreign[target]
                            || s.links[target] == Link::None
                            || s.state(target).is_owned()
                    })
            },
        },
        Rule {
            name: "FinishedOpsConsistent",
            means: "A finished install, update or restore leaves the store matching the lock and every link resolving to it.",
            holds: |s, c| match s.just_ended {
                Some(Ending::Installed) => s.is_consistent(),
                Some(Ending::Replaced | Ending::Restored) => s.is_settled(c),
                None | Some(Ending::Removed | Ending::Failed | Ending::Launched) => true,
            },
        },
        Rule {
            name: "RemoveLeavesNothing",
            means: "A finished remove leaves no store, no lock entry and only other people's entries at the link paths.",
            holds: |s, _| s.just_ended != Some(Ending::Removed) || s.is_clean(),
        },
        Rule {
            name: "LeftoversSwept",
            means: "An operation, finished or failed, and a launch's repair leave nothing behind from earlier crashes, unless a held file stopped the sweep or the journal couldn't record the swaps.",
            holds: |s, _| s.leftovers_are_swept(),
        },
        Rule {
            name: "StubKept",
            means: "Between operations, a committed link path is empty only because the person or Remove deleted it, or while a set-aside stub waits for the next sweep.",
            holds: |s, _| {
                s.pc != Pc::Idle
                    || TARGETS.into_iter().all(|target| {
                        !s.committed[target]
                            || s.links[target] != Link::None
                            || s.purged[target]
                            || s.aside[target]
                    })
            },
        },
        Rule {
            name: "EditsKept",
            means: "A committed stub the person edited is never replaced or moved by the app.",
            holds: |s, _| {
                TARGETS
                    .into_iter()
                    .all(|target| !s.edited[target] || s.links[target] == Link::EditedText)
            },
        },
        Rule {
            name: "DeletionsKept",
            means: "A committed link the person or Remove deleted, or the person replaced with their own entry, is made again only by the person's own install.",
            holds: |s, _| {
                TARGETS.into_iter().all(|target| {
                    !s.purged[target] || matches!(s.links[target], Link::None | Link::Foreign)
                })
            },
        },
        Rule {
            name: "LookalikesKept",
            means: "A file of the person's beside the links, named like a swap's leftover, is never removed.",
            holds: |s, _| s.lookalike,
        },
        Rule {
            name: "LaunchesRepaired",
            means: "A launch that skipped its repair while an operation held the mutex is covered by the repair that operation runs when it ends, also when it fails, and that repair leaves no stub it could link.",
            holds: |s, c| (s.pc != Pc::Idle || !s.owed) && !s.repair_left_a_stub(c),
        },
        Rule {
            name: "RepairRecorded",
            means: "A repair touches no stub until its manifest has been published.",
            holds: |s, _| {
                !matches!(s.pc, Pc::RepairAside | Pc::RepairIn | Pc::RepairDrop) || s.journal
            },
        },
    ];

    fn init(_: &Consts) -> Vec<Self> {
        let entries = [Link::None, Link::Foreign, Link::Text];
        let mut starts = Vec::new();
        for links in entries
            .iter()
            .flat_map(|claude| entries.map(|agents| Each([*claude, agents])))
        {
            let committed = Each::from(|target| links[target] == Link::Text);
            let contents: &[Option<Version>] = if committed.any() {
                &[None, Some(Version::A)]
            } else {
                &[None]
            };
            for &store in contents {
                for &lock in contents {
                    starts.extend([false, true].map(|journal| Self {
                        store,
                        links,
                        lock,
                        store_junk: 0,
                        link_junk: 0,
                        pc: Pc::Idle,
                        version: Version::A,
                        turn: Target::Claude,
                        made: Each::default(),
                        states: Each::default(),
                        old_store: None,
                        swapped: Each::default(),
                        tmp_link: false,
                        to_remove: Each::default(),
                        foreign: Each::from(|target| links[target] == Link::Foreign),
                        crashes: 0,
                        faults: 0,
                        damage: 0,
                        just_ended: None,
                        committed,
                        aside: Each::default(),
                        purged: Each::default(),
                        edited: Each::default(),
                        repair_ends: None,
                        stuck: false,
                        owed: false,
                        lookalike: true,
                        journal,
                    }));
                }
            }
        }
        starts
    }

    fn actions(&self, consts: &Consts, out: &mut Vec<Action>) {
        step_actions(self.pc, consts, out);
        out.extend(undo(self.pc));
        if self.pc != Pc::Idle {
            out.push(Action::Crash);
            if !self.pc.repairs() {
                out.push(Action::LaunchSkipped);
            }
        }
    }

    fn next(&self, consts: &Consts, action: &Action) -> Option<Self> {
        let mut next = *self;
        next.take(consts, *action)?;
        Some(next)
    }

    fn without_dead_values(&self, _: &Consts) -> Self {
        let pc = self.pc;
        let mut live = *self;
        if !pc.reads_version() {
            live.version = Version::A;
        }
        if !pc.works_on_one_link() {
            live.turn = Target::Claude;
        }
        if !pc.reads_made() {
            live.made = Each::default();
        }
        if !pc.reads_states() {
            live.states = Each::default();
        }
        if !pc.reads_old_store() {
            live.old_store = None;
        }
        if !pc.reads_swapped() {
            live.swapped = Each::default();
        }
        if pc != Pc::RemoveLinks {
            live.to_remove = Each::default();
        }
        if !pc.repairs() {
            live.repair_ends = None;
        }
        if !self.reads_stuck() {
            live.stuck = false;
        }
        live
    }

    fn say(action: &Action) -> String {
        match action {
            Action::InstallStart(..) => "you install, sweeping leftovers first",
            Action::InstallClear => "the install clears the store and copies",
            Action::InstallStore => "the store is moved in",
            Action::InstallLink(_) => "a link is made",
            Action::InstallLock => "the lock is written, then the repair runs",
            Action::InstallUndo => "a step fails and the install is undone",
            Action::ReplaceStart(_) => "you update, sweeping store leftovers first",
            Action::ReplaceSweep(_) => "the update sweeps link leftovers",
            Action::ReplaceAside => "the old store is set aside",
            Action::ReplaceStore => "the new store is moved in",
            Action::ReplaceLink => "a link is looked at",
            Action::ReplaceMake(_) => "a link is made",
            Action::ReplaceRefreshAside => "a copied link is set aside",
            Action::ReplaceRefreshIn => "a fresh copy is moved in",
            Action::ReplaceLock => "the lock is written",
            Action::ReplaceClean => "the old store and set-asides are removed",
            Action::ReplaceUndo => "a step fails and the update is undone",
            Action::RemoveStart(_) => "you remove, sweeping leftovers first",
            Action::RemoveLink(_) => "an owned link is removed",
            Action::RemoveLinksDone => "no owned link is left",
            Action::RemoveStore => "the store is removed",
            Action::RemoveLock => "the lock entry is removed, then the repair runs",
            Action::RemoveFails => "a step of the remove fails",
            Action::RestoreStart(_) => "you restore, sweeping leftovers first",
            Action::RestoreAside => "the stale store is set aside",
            Action::RestoreAdopt => "the store is fetched back at the locked commit",
            Action::RestoreClean => "the set-aside store is removed",
            Action::RestoreRelink(_) => "a link is repaired",
            Action::RestoreFails => "a step of the restore fails",
            Action::RepairStart(_) => {
                "an agent launches, and its repair sweeps link leftovers first"
            }
            Action::RepairSweep(_) => {
                "the operation is over, and the repair that ends it sweeps link leftovers"
            }
            Action::RepairPublish => {
                "the repair publishes the manifest before making any temporary links"
            }
            Action::RepairUnrecorded => "the repair can't publish its manifest, so the stubs stay",
            Action::RepairTmp => "the repair looks at a link, and makes a symlink beside a stub",
            Action::RepairRefused => "Windows refuses the symlink, so the stub stays",
            Action::RepairAside => "the repair sets the stub aside",
            Action::RepairIn => "the symlink is moved in where the stub was",
            Action::RepairDrop => "the set-aside stub is removed",
            Action::RepairFails => "a step of the repair fails, and the stub stays",
            Action::LaunchSkipped => {
                "an agent launches while the operation holds the lock, skipping its repair"
            }
            Action::Crash => "the server is killed",
            Action::Damage(Damage::DeleteStore) => "someone else deletes the store",
            Action::Damage(Damage::DeleteLink(_)) => "someone else deletes a link",
            Action::Damage(Damage::PutOwnEntry(_)) => {
                "someone else puts their own entry at a link path"
            }
            Action::Damage(Damage::EditStub(_)) => "the person edits a committed stub",
        }
        .into()
    }

    fn scene(&self) -> String {
        let installed = match (self.lock, self.store) {
            (None, None) if self.is_clean() => "Not installed",
            (None, _) => "Half installed, no lock",
            (Some(_), _) if self.store_matches_lock() => "Installed",
            (Some(_), _) => "Installed, store differs from lock",
        };
        let junk = if self.store_junk + self.link_junk > 0 {
            ", leftovers"
        } else {
            ""
        };
        let busy = if self.pc == Pc::Idle {
            ""
        } else {
            " (operation running)"
        };
        format!("{installed}{junk}{busy}")
    }
}

fn check(
    name: &'static str,
    platform: Platform,
    sweeps_by: SweepsBy,
    rules: &'static [&'static str],
) -> Box<dyn Check> {
    Box::new(Config::<SkillInstalls> {
        name,
        consts: Consts {
            platform,
            sweeps_by,
            max_crashes: 1,
            max_faults: 2,
            max_damage: 2,
        },
        rules,
    })
}

pub fn checks() -> Vec<Box<dyn Check>> {
    let all = &[
        "TypeOK",
        "ForeignUntouched",
        "AppEntriesOwned",
        "FinishedOpsConsistent",
        "RemoveLeavesNothing",
        "LeftoversSwept",
        "StubKept",
        "EditsKept",
        "DeletionsKept",
        "LookalikesKept",
        "LaunchesRepaired",
        "RepairRecorded",
    ];
    vec![
        check("unix", Platform::Unix, SweepsBy::Record, all),
        check("windows", Platform::Windows, SweepsBy::Record, all),
        check(
            "by_name",
            Platform::Unix,
            SweepsBy::Name,
            &["LookalikesKept"],
        ),
    ]
}
