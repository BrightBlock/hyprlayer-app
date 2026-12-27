use std::path::{Path, PathBuf};

use hyprlayer_models::{SkillScope, SkillTarget, Stage};

use crate::skills::SkillHome;

use super::lock::{LockEntry, SkillLock};
use super::{
    SkillConflict, SkillConflictReason, SkillLockState, committed_hash_without, content_hash,
    content_hash_without, matches_whatever_eol,
};

pub const MAX_LINK_TEXT: u64 = 1024;
pub const LINK_JOURNAL: &str = "hyprlayer-links";
const STORE_JOURNAL: &str = ".hyprlayer-swaps";

/// Where one scope keeps its real copies, links and lock (ADR-0010).
#[derive(Debug, Clone)]
pub struct Layout {
    pub scope: SkillScope,
    pub store: PathBuf,
    pub lock: PathBuf,
    /// Dropped with the store when both are empty (`.agents/hyprlayer` for a project).
    pub store_parent: Option<PathBuf>,
    claude_skills: PathBuf,
    agents_skills: PathBuf,
}

pub(super) trait AtPath<T> {
    fn at(self, path: &Path) -> std::io::Result<T>;
}

impl<T> AtPath<T> for std::io::Result<T> {
    fn at(self, path: &Path) -> std::io::Result<T> {
        self.map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", path.display())))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkMade {
    Symlink,
    Junction,
    Copy,
}

pub fn global_lock_path(global_store: &Path) -> PathBuf {
    global_store.with_file_name("skills.lock")
}

pub fn project_store(checkout: &Path) -> PathBuf {
    checkout.join(".agents/hyprlayer/skills")
}

pub fn reserved(name: &str) -> bool {
    use Stage::*;
    [
        Research, Plan, Implement, Validate, Commit, Ship, Revise, General,
    ]
    .into_iter()
    .filter_map(Stage::command)
    .any(|command| command.trim_start_matches('/') == name)
}

/// A link is ours when it points into this scope's store, is a copy the lock or our marker
/// vouches for, or is a text file standing in for a committed link (a Windows checkout).
pub fn owned(link: &Path, store: &Path, folder: &str, lock: &SkillLock) -> bool {
    !matches!(
        link_state(link, store, folder, lock),
        LinkState::Absent | LinkState::Foreign
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    Absent,
    /// An owned symlink or copy that resolves.
    Healthy,
    /// An owned symlink whose target is gone.
    Dangling,
    /// An owned text file standing in for a link.
    TextFile,
    /// A copy that carries our marker but not the lock's content (a crash before the lock moved).
    Stale,
    Foreign,
}

/// Written into every copy-fallback link, holding the hash of the rest of the copy, before the
/// copy is renamed into place: a copy is ours even when the lock never caught up with it.
pub const COPY_MARKER: &str = ".hyprlayer-copy";

pub fn mark_copy(dir: &Path) -> std::io::Result<()> {
    let hash = content_hash_without(dir, Some(COPY_MARKER))?;
    std::fs::write(dir.join(COPY_MARKER), hash)
}

pub fn link_state(link: &Path, store: &Path, folder: &str, lock: &SkillLock) -> LinkState {
    let Ok(meta) = std::fs::symlink_metadata(link) else {
        return LinkState::Absent;
    };
    if meta.file_type().is_symlink() {
        return match (
            crate::agents::link_targets_store(link, store),
            link.exists(),
        ) {
            (false, _) => LinkState::Foreign,
            (true, true) => LinkState::Healthy,
            (true, false) => LinkState::Dangling,
        };
    }
    if meta.is_dir() {
        let Ok(hash) = content_hash_without(link, Some(COPY_MARKER)) else {
            return LinkState::Foreign;
        };
        let marked = std::fs::read_to_string(link.join(COPY_MARKER)).is_ok_and(|m| m == hash);
        let healthy = lock.skills.get(folder).is_some_and(|entry| {
            entry.hash == hash
                || committed_hash_without(link, Some(COPY_MARKER)).as_ref() == Some(&entry.hash)
                || (marked && copies_store(&hash, &store.join(folder), &entry.hash))
        });
        return match (healthy, marked) {
            (true, _) => LinkState::Healthy,
            (false, true) => LinkState::Stale,
            (false, false) => LinkState::Foreign,
        };
    }
    if text_link_dir(link, store, folder).is_some() {
        return LinkState::TextFile;
    }
    LinkState::Foreign
}

// WHY: a copy of a store checked out with CRLF holds CRLF too, and git may not track the copy.
fn copies_store(copy_hash: &str, store_dir: &Path, locked: &str) -> bool {
    content_hash(store_dir).is_ok_and(|hash| hash == copy_hash)
        && matches_whatever_eol(store_dir, locked)
}

pub fn text_link_dir(link: &Path, store: &Path, folder: &str) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(link).ok()?;
    let dir = store.join(folder);
    (meta.is_file() && meta.len() <= MAX_LINK_TEXT && text_link_points_at(link, &dir))
        .then_some(dir)
}

fn text_link_points_at(link: &Path, store_dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(link) else {
        return false;
    };
    let target = Path::new(text.trim());
    let resolved = if target.is_absolute() {
        target.to_path_buf()
    } else {
        link.parent().unwrap_or(Path::new("")).join(target)
    };
    lexical(&resolved) == lexical(store_dir)
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

impl Layout {
    pub fn global(global_store: &Path, home: &SkillHome) -> Option<Self> {
        Some(Self {
            scope: SkillScope::Global,
            store: global_store.to_path_buf(),
            lock: global_lock_path(global_store),
            store_parent: None,
            claude_skills: home.claude.as_ref()?.join("skills"),
            agents_skills: home.home.as_ref()?.join(".agents/skills"),
        })
    }

    pub fn project(checkout: &Path) -> Self {
        Self {
            scope: SkillScope::Project,
            store: project_store(checkout),
            lock: checkout.join(".agents/hyprlayer/skills.lock"),
            store_parent: Some(checkout.join(".agents/hyprlayer")),
            claude_skills: checkout.join(".claude/skills"),
            agents_skills: checkout.join(".agents/skills"),
        }
    }

    pub fn checkout(&self) -> Option<&Path> {
        self.claude_skills
            .parent()
            .and_then(Path::parent)
            .filter(|_| self.scope == SkillScope::Project)
    }

    pub fn committed(&self) -> super::repair::Committed {
        self.checkout()
            .map_or(super::repair::Committed::None, super::repair::committed)
    }

    pub fn store_dir(&self, folder: &str) -> PathBuf {
        self.store.join(folder)
    }

    pub fn link_dir(&self, target: SkillTarget) -> &Path {
        match target {
            SkillTarget::Claude => &self.claude_skills,
            SkillTarget::Agents => &self.agents_skills,
        }
    }

    // WHY: where two link dirs are one folder, the link is made in the higher-ranked one, the path a
    // committed link is tracked at: a wholly plain path, then a real dir behind a link, then a symlink.
    fn link_dir_rank(&self, target: SkillTarget) -> (bool, bool) {
        let dir = self.link_dir(target);
        (
            self.checkout()
                .is_some_and(|checkout| super::repair::plain(checkout, dir)),
            std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()),
        )
    }

    pub fn link_path(&self, target: SkillTarget, folder: &str) -> PathBuf {
        self.link_dir(target).join(folder)
    }

    /// Project links are relative so a committed link survives a clone; global ones are absolute.
    pub fn link_target(&self, target: SkillTarget, folder: &str) -> PathBuf {
        match (self.scope, target) {
            (SkillScope::Global, _) => self.store_dir(folder),
            (SkillScope::Project, SkillTarget::Claude) => {
                Path::new("../../.agents/hyprlayer/skills").join(folder)
            }
            (SkillScope::Project, SkillTarget::Agents) => {
                Path::new("../hyprlayer/skills").join(folder)
            }
        }
    }

    /// The link paths to create for `targets`. Two targets that share one physical parent
    /// (`~/.agents/skills` symlinked to the Claude root) get one link carrying both.
    pub fn link_paths(
        &self,
        targets: &[SkillTarget],
        folder: &str,
    ) -> std::io::Result<Vec<(Vec<SkillTarget>, PathBuf)>> {
        let mut out: Vec<(Vec<SkillTarget>, PathBuf, PathBuf)> = Vec::new();
        for &target in targets {
            let parent = self.link_dir(target);
            std::fs::create_dir_all(parent).at(parent)?;
            let physical = std::fs::canonicalize(parent).at(parent)?;
            match out.iter_mut().find(|(_, _, seen)| *seen == physical) {
                Some((carried, link, _)) => {
                    carried.push(target);
                    if self.link_dir_rank(target) > self.link_dir_rank(carried[0]) {
                        carried.rotate_right(1);
                        *link = self.link_path(target, folder);
                    }
                }
                None => out.push((vec![target], self.link_path(target, folder), physical)),
            }
        }
        Ok(out.into_iter().map(|(t, link, _)| (t, link)).collect())
    }

    // WHY: a project's swaps are recorded only in its git dir, outside the working tree a repo could
    // fill with a symlink; a checkout git2 can't open keeps no journal, as nothing there is swept.
    pub fn swaps_dir(&self) -> Option<PathBuf> {
        match self.checkout() {
            Some(checkout) => git2::Repository::open(checkout)
                .ok()
                .map(|repo| repo.path().join(LINK_JOURNAL)),
            None => Some(self.store.join(STORE_JOURNAL)),
        }
    }

    pub fn sweep_swaps(&self) {
        if let Some(journal) = self.swaps_dir() {
            let link_dirs =
                [SkillTarget::Claude, SkillTarget::Agents].map(|t| self.link_dir(t).to_path_buf());
            super::swaps::sweep(
                &journal,
                |side, folder| self.link_path(side, folder),
                &link_dirs,
            );
        }
    }

    pub fn store_matches(&self, folder: &str, entry: &LockEntry) -> bool {
        matches_whatever_eol(&self.store_dir(folder), &entry.hash)
    }

    pub fn sweep_store(&self) {
        let lock_tmp = format!(
            "{}.tmp-",
            self.lock
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("skills.lock")
        );
        let sweeps: [(&Path, &[&str]); 2] = [
            (&self.store, &[".tmp-", ".old-"]),
            (self.lock.parent().unwrap_or(&self.store), &[&lock_tmp]),
        ];
        for (dir, prefixes) in sweeps {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if prefixes.iter().any(|p| name.starts_with(p)) {
                    remove_any(&entry.path());
                }
            }
        }
    }

    /// Local, no network: what a restore would have to repair.
    pub fn lock_state(&self, folder: &str, entry: &LockEntry, lock: &SkillLock) -> SkillLockState {
        if !self.store_matches(folder, entry) {
            return SkillLockState::Missing;
        }
        let broken = lock_targets(entry).into_iter().any(|target| {
            let link = self.link_path(target, folder);
            match link_state(&link, &self.store, folder, lock) {
                LinkState::Absent
                | LinkState::Dangling
                | LinkState::TextFile
                | LinkState::Stale => true,
                LinkState::Foreign => self.lost_through_junction(target, folder, lock),
                LinkState::Healthy => false,
            }
        });
        if broken {
            SkillLockState::Broken
        } else {
            SkillLockState::Ok
        }
    }

    // WHY: Windows resolves a relative link against the path it was opened by, so the app's link in
    // `.agents\skills` leads nowhere when opened through a `.claude\skills` junction to that folder.
    fn lost_through_junction(&self, target: SkillTarget, folder: &str, lock: &SkillLock) -> bool {
        let state = |link: &Path| link_state(link, &self.store, folder, lock);
        state(&self.link_path(target, folder)) == LinkState::Foreign
            && std::fs::canonicalize(self.link_dir(target))
                .is_ok_and(|real| state(&real.join(folder)) == LinkState::Healthy)
    }

    pub fn junction_hint(
        &self,
        folder: &str,
        entry: &LockEntry,
        lock: &SkillLock,
    ) -> Option<String> {
        lock_targets(entry)
            .into_iter()
            .find(|&target| self.lost_through_junction(target, folder, lock))
            .map(|target| {
                let dir = self.link_dir(target);
                let rel = self.checkout().and_then(|c| dir.strip_prefix(c).ok());
                format!(
                    "{} is reached through a junction, and Windows can't follow the app's link from \
                     there, so the skill doesn't load. Replace the junction with a symlink or a \
                     plain folder, then run Restore.",
                    rel.unwrap_or(dir).display()
                )
            })
    }

    /// Re-creates every lock-target link that isn't owned and healthy; a foreign entry stays.
    pub fn relink(
        &self,
        folder: &str,
        entry: &LockEntry,
        lock: &SkillLock,
        committed: &super::repair::Committed,
    ) -> std::io::Result<bool> {
        let mut changed = false;
        for (carried, link) in self.link_paths(&lock_targets(entry), folder)? {
            match link_state(&link, &self.store, folder, lock) {
                LinkState::Healthy | LinkState::Foreign => continue,
                state if committed.holds(&link, state) => continue,
                LinkState::Absent => {}
                LinkState::Dangling | LinkState::TextFile | LinkState::Stale => {
                    remove_link(&link).map_err(std::io::Error::other)?;
                }
            }
            self.link_skill(carried[0], folder).at(&link)?;
            changed = true;
        }
        Ok(changed)
    }

    pub fn kept_links(
        &self,
        folder: &str,
        entry: &LockEntry,
        lock: &SkillLock,
        committed: &super::repair::Committed,
    ) -> Vec<PathBuf> {
        lock_targets(entry)
            .into_iter()
            .map(|target| self.link_path(target, folder))
            .filter(|link| committed.holds(link, link_state(link, &self.store, folder, lock)))
            .collect()
    }

    /// Why `folder` can't be installed in this scope, if it can't.
    pub fn conflict(&self, folder: &str, lock: &SkillLock) -> Option<SkillConflictReason> {
        let links = [SkillTarget::Claude, SkillTarget::Agents].map(|t| self.link_path(t, folder));
        let present = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok();
        if lock.skills.contains_key(folder)
            || links.iter().any(|l| owned(l, &self.store, folder, lock))
        {
            return Some(SkillConflictReason::Installed);
        }
        links
            .iter()
            .any(present)
            .then_some(SkillConflictReason::Taken)
    }
}

/// The lock's targets, unknown ones dropped.
pub fn lock_targets(entry: &LockEntry) -> Vec<SkillTarget> {
    let mut targets: Vec<SkillTarget> = entry
        .targets
        .iter()
        .filter_map(|t| SkillTarget::parse(t))
        .collect();
    targets.sort();
    targets.dedup();
    targets
}

/// Reserved names conflict in both scopes; otherwise each scope reports its own.
pub fn conflicts(folder: &str, scopes: &[(&Layout, &SkillLock)]) -> Vec<SkillConflict> {
    if reserved(folder) {
        return [SkillScope::Project, SkillScope::Global]
            .into_iter()
            .map(|scope| SkillConflict {
                scope,
                reason: SkillConflictReason::Reserved,
            })
            .collect();
    }
    scopes
        .iter()
        .filter_map(|(layout, lock)| {
            layout.conflict(folder, lock).map(|reason| SkillConflict {
                scope: layout.scope,
                reason,
            })
        })
        .collect()
}

pub fn remove_any(path: &Path) {
    let _ = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
}

/// Removes a link, a junction or an owned copy; the caller has already proven it's ours.
pub fn remove_link(link: &Path) -> crate::error::Result<()> {
    let meta = std::fs::symlink_metadata(link).at(link)?;
    match crate::worktree::thoughts_links::remove_existing_link(link, &meta) {
        Err(crate::error::CoreError::Io(e)) => Ok(Err(e).at(link)?),
        removed => removed,
    }
}

impl Layout {
    // WHY: never deletes: an occupied path is the caller's refusal to make.
    pub fn link_skill(&self, side: SkillTarget, folder: &str) -> std::io::Result<LinkMade> {
        let (target, link) = (self.link_target(side, folder), self.link_path(side, folder));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)?;
            Ok(LinkMade::Symlink)
        }
        #[cfg(windows)]
        {
            // WHY: a `/` in a relative link target is written as-is, and Windows then can't follow it (os error 123).
            let target: PathBuf = target.components().collect();
            let absolute = if target.is_absolute() {
                target.clone()
            } else {
                link.parent().unwrap_or(Path::new("")).join(&target)
            };
            match std::os::windows::fs::symlink_dir(&target, &link) {
                Ok(()) => return Ok(LinkMade::Symlink),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(e),
                Err(e) if e.raw_os_error() == Some(1314) && self.scope == SkillScope::Global => {
                    if junction::create(&absolute, &link).is_ok() {
                        return Ok(LinkMade::Junction);
                    }
                }
                Err(_) => {}
            }
            self.copy_dir(side, folder, &absolute, &link)?;
            Ok(LinkMade::Copy)
        }
    }

    #[cfg(windows)]
    fn copy_dir(
        &self,
        side: SkillTarget,
        folder: &str,
        from: &Path,
        to: &Path,
    ) -> std::io::Result<()> {
        let swap = super::swaps::begin_or_unrecorded(
            self.swaps_dir().as_deref(),
            super::swaps::Kind::Copy,
            side,
            folder,
            to,
        );
        let copied = std::fs::create_dir(&swap.tmp)
            .and_then(|()| copy_tree(from, &swap.tmp))
            .and_then(|()| mark_copy(&swap.tmp))
            .and_then(|()| std::fs::rename(&swap.tmp, to));
        if copied.is_err() {
            let _ = std::fs::remove_dir_all(&swap.tmp);
        }
        swap.settle();
        copied
    }
}

pub fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from).at(from)? {
        let entry = entry.at(from)?;
        let dest = to.join(entry.file_name());
        if entry.file_type().at(&entry.path())?.is_dir() {
            std::fs::create_dir(&dest).at(&dest)?;
            copy_tree(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), &dest).at(&dest)?;
        }
    }
    Ok(())
}
