use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use hyprlayer_models::SkillTarget;

use super::layout::{Layout, LinkState, MAX_LINK_TEXT};
use super::swaps::{self, Swap};

const LINK_MODE: u32 = 0o120000;
const STAGE_MASK: u16 = 0x3000;
const ASSUME_UNCHANGED: u16 = 0x8000;
const TARGETS: [SkillTarget; 2] = [SkillTarget::Claude, SkillTarget::Agents];

pub const DEVELOPER_MODE_HINT: &str = "Windows refused to make a symlink, so this committed skill \
     stays a text file agents can't load. Turn on Developer Mode (Settings > System > For \
     developers), then run Restore.";

#[derive(Debug, Clone)]
pub struct Stub {
    pub folder: String,
    pub rel: String,
    pub side: SkillTarget,
    link: PathBuf,
    target: String,
    journal: PathBuf,
}

impl Stub {
    pub fn link_dir(&self) -> Option<&Path> {
        self.link.parent()
    }
}

#[derive(Debug, Default)]
pub struct Repaired {
    pub linked: Vec<Stub>,
    pub refused: Vec<Stub>,
    pub failed: Vec<(Stub, std::io::Error)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    SkipWorktree,
    AssumeUnchanged,
    Conflicted,
}

#[derive(Debug, Clone)]
pub struct Tracked {
    rel: String,
    link: PathBuf,
    folder: String,
    side: SkillTarget,
    mode: u32,
    flag: Option<Flag>,
    blob: Option<Vec<u8>>,
    plain_parent: bool,
}

#[derive(Debug, Clone)]
pub enum Committed {
    Paths(BTreeMap<PathBuf, Vec<Tracked>>),
    Unreadable,
}

impl Committed {
    pub fn none() -> Self {
        Self::Paths(BTreeMap::new())
    }

    pub fn holds(&self, link: &Path, state: LinkState) -> bool {
        match self {
            Self::Paths(paths) => {
                matches!(state, LinkState::Absent | LinkState::TextFile)
                    && paths.contains_key(&path_key(link))
            }
            Self::Unreadable => state == LinkState::TextFile,
        }
    }

    pub fn hint(&self, layout: &Layout, link: &Path) -> String {
        match self {
            Self::Unreadable => UNREADABLE_INDEX.to_string(),
            Self::Paths(paths) => paths.get(&path_key(link)).map_or_else(
                || format!("git tracks {}, so the app leaves it.", link.display()),
                |entries| {
                    let first = &entries[0];
                    if let Some(entry) = entries.iter().find(|e| e.refuses(layout)) {
                        entry.hint(layout)
                    } else if let Some(other) = entries.iter().find(|e| e.blob != first.blob) {
                        format!(
                            "The index paths {} and {} name the same file with different targets, so the app leaves it.",
                            first.rel, other.rel
                        )
                    } else {
                        first.hint(layout)
                    }
                },
            ),
        }
    }
}

pub const UNREADABLE_INDEX: &str = "git2 can't read this checkout's index (a split or sparse \
     index), so the app leaves its committed links as they are.";

impl Tracked {
    fn refuses(&self, layout: &Layout) -> bool {
        self.flag.is_some()
            || self.mode != LINK_MODE
            || !self.plain_parent
            || self
                .target(layout)
                .is_none_or(|t| self.blob.as_deref() != Some(t.as_bytes()))
    }

    fn target(&self, layout: &Layout) -> Option<String> {
        layout
            .link_target(self.side, &self.folder)
            .to_str()
            .map(|s| s.replace('\\', "/"))
    }

    fn hint(&self, layout: &Layout) -> String {
        let rel = &self.rel;
        let target = self.target(layout).unwrap_or_default();
        match self.flag {
            Some(Flag::SkipWorktree) => {
                return format!(
                    "The index marks {rel} skip-worktree, so the app leaves it. \
                     `git update-index --no-skip-worktree -- {rel}`, then `git checkout -- {rel}`, \
                     which drops any change to it, puts back the committed link."
                );
            }
            Some(Flag::AssumeUnchanged) => {
                return format!(
                    "The index marks {rel} assume-unchanged, so the app leaves it. \
                     `git update-index --no-assume-unchanged -- {rel}`, then `git checkout -- {rel}`, \
                     which drops any change to it, puts back the committed link."
                );
            }
            Some(Flag::Conflicted) => {
                return format!("{rel} has a merge conflict, so the app leaves it.");
            }
            None => {}
        }
        if self.mode != LINK_MODE {
            return format!("git tracks {rel} as a file, not a link, so the app leaves it.");
        }
        if self.blob.as_deref() != Some(target.as_bytes()) {
            return format!(
                "The link committed at {rel} doesn't hold exactly `{target}`, the target the app \
                 writes, so the app leaves it. Committing that link again fixes it."
            );
        }
        match std::fs::symlink_metadata(&self.link) {
            Err(_) => format!(
                "{rel} is deleted in this checkout, so the app leaves it. `git checkout -- {rel}` \
                 puts back the committed link."
            ),
            Ok(_) if !is_stub(&self.link, &target) => format!(
                "{rel} is changed in this checkout, so the app leaves it. `git checkout -- {rel}` \
                 drops the change and puts back the committed link."
            ),
            Ok(_)
                if !self.plain_parent
                    || layout.checkout().is_some_and(|checkout| {
                        !plain(checkout, &layout.store_dir(&self.folder))
                    }) =>
            {
                format!(
                    "The path to {rel} or its skill has a missing or non-directory component, so the app leaves it."
                )
            }
            Ok(_) => format!("The app left the committed file at {rel}."),
        }
    }
}

struct Index {
    journal: PathBuf,
    paths: BTreeMap<PathBuf, Vec<Tracked>>,
}

pub fn committed(checkout: &Path) -> Committed {
    match index(checkout, &Layout::project(checkout)) {
        Ok(Some(index)) => Committed::Paths(index.paths),
        Ok(None) => Committed::none(),
        Err(()) => Committed::Unreadable,
    }
}

// WHY: only an untouched committed link with the app's exact target is replaced.
pub fn find(checkout: &Path) -> Vec<Stub> {
    let layout = Layout::project(checkout);
    if !has_stubs(&layout) {
        return Vec::new();
    }
    let Ok(Some(index)) = index(checkout, &layout) else {
        return Vec::new();
    };
    index
        .paths
        .into_values()
        .filter_map(|entries| {
            let e = &entries[0];
            let target = e.target(&layout)?;
            (crate::skills::is_valid_skill_name(&e.folder)
                && entries
                    .iter()
                    .all(|entry| !entry.refuses(&layout) && entry.blob == e.blob)
                && is_stub(&e.link, &target)
                && plain(checkout, &layout.store_dir(&e.folder)))
            .then(|| Stub {
                folder: e.folder.clone(),
                rel: e.rel.clone(),
                side: e.side,
                link: e.link.clone(),
                target,
                journal: index.journal.clone(),
            })
        })
        .collect()
}

// WHY: a launch skips the index unless a file has the exact text of an app link at that path.
fn has_stubs(layout: &Layout) -> bool {
    TARGETS.iter().any(|&side| {
        let base = layout.link_target(side, "");
        let Some(base) = base.to_str().map(|s| s.replace('\\', "/")) else {
            return false;
        };
        let prefix = format!("{}/", base.trim_end_matches('/'));
        std::fs::read_dir(layout.link_dir(side)).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                if !e.file_type().is_ok_and(|ft| ft.is_file())
                    || !e.metadata().is_ok_and(|m| m.len() <= MAX_LINK_TEXT)
                {
                    return false;
                }
                let path = e.path();
                let Ok(text) = std::fs::read_to_string(&path) else {
                    return false;
                };
                text.strip_prefix(&prefix).is_some_and(|folder| {
                    crate::skills::is_valid_skill_name(folder)
                        && (e.file_name() == folder
                            || real_path(&path).is_some_and(|key| {
                                real_path(&layout.link_path(side, folder)) == Some(key)
                            }))
                })
            })
        })
    })
}

fn plain(checkout: &Path, dir: &Path) -> bool {
    dir.strip_prefix(checkout).is_ok_and(|rel| {
        rel.components()
            .scan(checkout.to_path_buf(), |at, c| {
                at.push(c);
                Some(at.clone())
            })
            .all(|at| std::fs::symlink_metadata(at).is_ok_and(|m| m.is_dir()))
    })
}

fn real_path(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok().map(as_listed)
}

#[cfg(not(target_os = "linux"))]
fn as_listed(real: PathBuf) -> PathBuf {
    real
}

// WHY: on a Linux volume that folds case, realpath keeps the caller's spelling of each name.
#[cfg(target_os = "linux")]
fn as_listed(real: PathBuf) -> PathBuf {
    real.components()
        .fold(PathBuf::new(), |at, part| match part.as_os_str().to_str() {
            Some(name) => {
                let name = listed_name(&at, name).unwrap_or_else(|| name.into());
                at.join(name)
            }
            None => at.join(part),
        })
}

#[cfg(target_os = "linux")]
fn listed_name(dir: &Path, name: &str) -> Option<std::ffi::OsString> {
    use std::os::unix::fs::MetadataExt;
    let id = |m: std::fs::Metadata| (m.dev(), m.ino());
    let at = |name: &str| std::fs::symlink_metadata(dir.join(name)).ok().map(id);
    let (upper, lower) = (name.to_ascii_uppercase(), name.to_ascii_lowercase());
    let other = if upper == name { lower } else { upper };
    let found = at(name)?;
    if other == name || at(&other) != Some(found) {
        return None;
    }
    let names: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.metadata().is_ok_and(|m| id(m) == found))
        .map(|e| e.file_name())
        .collect();
    names
        .iter()
        .find(|listed| *listed == name)
        .or(names.first())
        .cloned()
}

// WHY: Restore makes a deleted link dir again between two lookups, so a key can't depend on the dir existing.
fn path_key(path: &Path) -> PathBuf {
    let is_file = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    path.ancestors()
        .skip(usize::from(!is_file))
        .find_map(|at| Some(real_path(at)?.join(path.strip_prefix(at).ok()?)))
        .unwrap_or_else(|| path.to_path_buf())
}

fn index(checkout: &Path, layout: &Layout) -> Result<Option<Index>, ()> {
    let Ok(repo) = git2::Repository::open(checkout) else {
        return Ok(None);
    };
    let git_index = repo.index().map_err(|e| {
        tracing::warn!(
            "can't read the git index of {}, so committed skill links there stay as they are: {e}",
            checkout.display()
        );
    })?;
    let dirs = TARGETS.map(|side| real_path(layout.link_dir(side)));
    let mut parents = HashMap::new();
    let mut paths: BTreeMap<PathBuf, Vec<Tracked>> = BTreeMap::new();
    for e in git_index.iter() {
        let Ok(rel) = std::str::from_utf8(&e.path) else {
            continue;
        };
        let Some((parent, folder)) = rel.rsplit_once('/') else {
            continue;
        };
        let side = match parent {
            ".claude/skills" => SkillTarget::Claude,
            ".agents/skills" => SkillTarget::Agents,
            _ => {
                if parent.is_ascii()
                    && !parent.eq_ignore_ascii_case(".claude/skills")
                    && !parent.eq_ignore_ascii_case(".agents/skills")
                {
                    continue;
                }
                let Some(side) = *parents.entry(parent.to_string()).or_insert_with(|| {
                    let real = real_path(&checkout.join(parent))?;
                    TARGETS
                        .into_iter()
                        .zip(&dirs)
                        .find_map(|(side, dir)| (dir.as_ref() == Some(&real)).then_some(side))
                }) else {
                    continue;
                };
                side
            }
        };
        let flag = if e.flags & STAGE_MASK != 0 {
            Some(Flag::Conflicted)
        } else if git2::IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended)
            .is_skip_worktree()
        {
            Some(Flag::SkipWorktree)
        } else if e.flags & ASSUME_UNCHANGED != 0 {
            Some(Flag::AssumeUnchanged)
        } else {
            None
        };
        let blob = (e.mode == LINK_MODE)
            .then(|| repo.find_blob(e.id).ok())
            .flatten()
            .filter(|b| b.size() as u64 <= MAX_LINK_TEXT)
            .map(|b| b.content().to_vec());
        let link = layout.link_path(side, folder);
        let spelled = checkout.join(parent);
        let plain_parent = plain(checkout, &spelled) && plain(checkout, layout.link_dir(side));
        paths.entry(path_key(&link)).or_default().push(Tracked {
            rel: rel.to_string(),
            link,
            folder: folder.to_string(),
            side,
            mode: e.mode,
            flag,
            blob,
            plain_parent,
        });
    }
    Ok(Some(Index {
        journal: repo.path().join(super::layout::LINK_JOURNAL),
        paths,
    }))
}

fn is_stub(link: &Path, target: &str) -> bool {
    std::fs::symlink_metadata(link).is_ok_and(|m| m.is_file())
        && std::fs::read(link).is_ok_and(|bytes| bytes == target.as_bytes())
}

pub fn link_stubs(stubs: Vec<Stub>) -> Repaired {
    let Some(first) = stubs.first() else {
        return Repaired::default();
    };
    let batch = match swaps::begin_links(
        &first.journal,
        stubs
            .iter()
            .map(|stub| (stub.side, stub.folder.as_str(), stub.link.as_path())),
    ) {
        Ok(batch) => batch,
        Err(error) => {
            let failed = stubs
                .into_iter()
                .map(|stub| (stub, std::io::Error::new(error.kind(), error.to_string())))
                .collect();
            return Repaired {
                failed,
                ..Repaired::default()
            };
        }
    };
    let done =
        stubs
            .into_iter()
            .zip(batch.swaps())
            .fold(Repaired::default(), |mut done, (stub, swap)| {
                match symlink_over(&stub, swap) {
                    Ok(true) => done.linked.push(stub),
                    Ok(false) => {}
                    Err(e) if refused(&e) => done.refused.push(stub),
                    Err(e) => done.failed.push((stub, e)),
                }
                done
            });
    batch.settle();
    done
}

// WHY: the final byte check leaves a short window in which a concurrent edit can be replaced.
fn symlink_over(stub: &Stub, swap: &Swap) -> std::io::Result<bool> {
    #[cfg(unix)]
    std::os::unix::fs::symlink(&stub.target, &swap.tmp)?;
    // WHY: Windows can't follow a `/` in a relative target.
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(
        Path::new(&stub.target).components().collect::<PathBuf>(),
        &swap.tmp,
    )?;
    if !is_stub(&stub.link, &stub.target) {
        let _ = swaps::remove_symlink(&swap.tmp);
        return Ok(false);
    }
    swap_in(&swap.tmp, &stub.link, &swap.old).map(|()| true)
}

#[cfg(unix)]
fn swap_in(tmp: &Path, link: &Path, _old: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp, link).inspect_err(|_| {
        let _ = swaps::remove_symlink(tmp);
    })
}

// WHY: a directory link can't be renamed over a file on Windows. The temp link stays until the stub is
// back, since the sweep puts a stub back only beside its temp link.
#[cfg(windows)]
fn swap_in(tmp: &Path, link: &Path, old: &Path) -> std::io::Result<()> {
    if let Err(e) = std::fs::rename(link, old) {
        let _ = swaps::remove_symlink(tmp);
        return Err(e);
    }
    match std::fs::rename(tmp, link) {
        Ok(()) => {
            let _ = std::fs::remove_file(old);
            Ok(())
        }
        Err(e) => {
            if std::fs::rename(old, link).is_ok() {
                let _ = swaps::remove_symlink(tmp);
            }
            Err(e)
        }
    }
}

// WHY: os error 1314 is a symlink refused for want of Developer Mode or an elevated token.
fn refused(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}
