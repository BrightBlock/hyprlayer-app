use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use hyprlayer_models::SkillTarget;

use super::layout::{Layout, LinkState, MAX_LINK_TEXT};
use super::swaps::{self, Kind};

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
struct Raw {
    rel: String,
    mode: u32,
    flag: Option<Flag>,
    blob: Option<Vec<u8>>,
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
}

#[derive(Debug, Clone)]
pub enum Committed {
    Paths(BTreeMap<PathBuf, Tracked>),
    Unreadable,
}

impl Committed {
    pub fn none() -> Self {
        Self::Paths(BTreeMap::new())
    }

    pub fn holds(&self, link: &Path, state: LinkState) -> bool {
        match self {
            Self::Paths(paths) => {
                matches!(state, LinkState::Absent | LinkState::TextFile) && paths.contains_key(link)
            }
            Self::Unreadable => state == LinkState::TextFile,
        }
    }

    pub fn hint(&self, layout: &Layout, link: &Path) -> String {
        match self {
            Self::Unreadable => UNREADABLE_INDEX.to_string(),
            Self::Paths(paths) => paths.get(link).map_or_else(
                || format!("git tracks {}, so the app leaves it.", link.display()),
                |tracked| tracked.hint(layout),
            ),
        }
    }
}

pub const UNREADABLE_INDEX: &str = "git2 can't read this checkout's index (a split or sparse \
     index), so the app leaves its committed links as they are.";

impl Tracked {
    fn refusable(&self) -> bool {
        self.flag.is_some() || self.mode != LINK_MODE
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
            Ok(_) => {
                format!("A symlink on the way to {rel} or its skill keeps the app from linking it.")
            }
        }
    }
}

struct Index {
    journal: PathBuf,
    entries: Vec<Tracked>,
    refused: HashSet<String>,
}

pub fn committed(checkout: &Path) -> Committed {
    let layout = Layout::project(checkout);
    match index(checkout, &layout) {
        Ok(Some(index)) => Committed::Paths(index.entries.into_iter().fold(
            BTreeMap::new(),
            |mut paths, e| {
                if paths
                    .get(&e.link)
                    .is_none_or(|kept: &Tracked| !kept.refusable())
                {
                    paths.insert(e.link.clone(), e);
                }
                paths
            },
        )),
        Ok(None) => Committed::none(),
        Err(()) => Committed::Unreadable,
    }
}

// WHY: only a file git itself wrote for an untouched committed link is replaced: its bytes equal the blob's,
// the blob is the exact target the app writes, the entry carries none of the user's index bits, and no
// symlink sits between the checkout and the link or its store dir.
pub fn find(checkout: &Path) -> Vec<Stub> {
    let layout = Layout::project(checkout);
    if !has_stubs(&layout) {
        return Vec::new();
    }
    let Ok(Some(index)) = index(checkout, &layout) else {
        return Vec::new();
    };
    index
        .entries
        .into_iter()
        .filter(|e| !e.refusable() && !index.refused.contains(&e.rel.to_ascii_lowercase()))
        .filter_map(|e| {
            let target = e.target(&layout)?;
            let store_dir = layout.store_dir(&e.folder);
            (crate::skills::is_valid_skill_name(&e.folder)
                && e.blob.as_deref() == Some(target.as_bytes())
                && is_stub(&e.link, &target)
                && e.link.parent().is_some_and(|p| plain(checkout, p))
                && plain(checkout, &store_dir))
            .then(|| Stub {
                folder: e.folder,
                rel: e.rel,
                side: e.side,
                link: e.link,
                target,
                journal: index.journal.clone(),
            })
        })
        .collect()
}

// WHY: a launch reads the index only when a link dir holds a file with the exact text of a link the
// app would write, so a checkout without stubs costs a directory listing.
fn has_stubs(layout: &Layout) -> bool {
    TARGETS.iter().any(|&t| {
        std::fs::read_dir(layout.link_dir(t)).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.file_type().is_ok_and(|ft| ft.is_file())
                    && e.metadata().is_ok_and(|m| m.len() <= MAX_LINK_TEXT)
                    && e.file_name().to_str().is_some_and(|folder| {
                        layout
                            .link_target(t, folder)
                            .to_str()
                            .is_some_and(|target| is_stub(&e.path(), &target.replace('\\', "/")))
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

fn prefixes(checkout: &Path, layout: &Layout) -> Vec<(SkillTarget, String)> {
    TARGETS
        .iter()
        .filter_map(|&t| {
            let rel = layout.link_dir(t);
            let rel = rel
                .strip_prefix(checkout)
                .ok()?
                .to_str()?
                .replace('\\', "/");
            Some((t, format!("{}/", rel.trim_end_matches('/'))))
        })
        .collect()
}

fn under(rel: &str, prefix: &str) -> bool {
    rel.len() > prefix.len()
        && rel.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn read_raw(
    checkout: &Path,
    repo: &git2::Repository,
    prefixes: &[(SkillTarget, String)],
) -> Result<Vec<Raw>, ()> {
    let index = repo.index().map_err(|e| {
        tracing::warn!(
            "can't read the git index of {}, so committed skill links there stay as they are: {e}",
            checkout.display()
        );
    })?;
    Ok(index
        .iter()
        .filter_map(|e| {
            let rel = String::from_utf8(e.path.clone()).ok()?;
            let (_, prefix) = prefixes.iter().find(|(_, p)| under(&rel, p))?;
            (!rel[prefix.len()..].contains('/')).then_some(())?;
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
                .map(|b| b.content().to_vec());
            Some(Raw {
                rel,
                mode: e.mode,
                flag,
                blob,
            })
        })
        .collect())
}

// WHY: on a case-insensitive volume `.claude/Skills/<f>` in the index is the file at `.claude/skills/<f>`;
// a spelling counts only where both name one directory and no symlink is on the way to it.
fn same_dir(checkout: &Path, spelled: &Path, dir: &Path) -> bool {
    plain(checkout, spelled)
        && std::fs::canonicalize(spelled)
            .ok()
            .zip(std::fs::canonicalize(dir).ok())
            .is_some_and(|(a, b)| a == b)
}

fn index(checkout: &Path, layout: &Layout) -> Result<Option<Index>, ()> {
    if !TARGETS.iter().any(|&t| layout.link_dir(t).is_dir()) {
        return Ok(None);
    }
    let Ok(repo) = git2::Repository::open(checkout) else {
        return Ok(None);
    };
    let prefixes = prefixes(checkout, layout);
    let raw = read_raw(checkout, &repo, &prefixes)?;
    let target = |r: &Raw| {
        let (side, prefix) = prefixes.iter().find(|(_, p)| under(&r.rel, p))?;
        layout
            .link_target(*side, &r.rel[prefix.len()..])
            .to_str()
            .map(|t| t.replace('\\', "/"))
    };
    // WHY: on a case-insensitive volume every spelling of a link path in the index names one file, so
    // a link is made only where none of them is flagged, tracked as a file or holds another target.
    let refused = raw
        .iter()
        .filter(|r| {
            r.flag.is_some()
                || r.mode != LINK_MODE
                || target(r).is_none_or(|t| r.blob.as_deref() != Some(t.as_bytes()))
        })
        .map(|r| r.rel.to_ascii_lowercase())
        .collect();
    let entries = raw
        .iter()
        .filter_map(|r| {
            let (side, prefix) = prefixes.iter().find(|(_, p)| under(&r.rel, p))?;
            let folder = &r.rel[prefix.len()..];
            let spelled = &r.rel[..prefix.len() - 1];
            (spelled == prefix.trim_end_matches('/')
                || same_dir(checkout, &checkout.join(spelled), layout.link_dir(*side)))
            .then(|| Tracked {
                rel: r.rel.clone(),
                link: layout.link_path(*side, folder),
                folder: folder.to_string(),
                side: *side,
                mode: r.mode,
                flag: r.flag,
                blob: r.blob.clone(),
            })
        })
        .collect();
    Ok(Some(Index {
        journal: repo.path().join(super::layout::LINK_JOURNAL),
        entries,
        refused,
    }))
}

fn is_stub(link: &Path, target: &str) -> bool {
    std::fs::symlink_metadata(link).is_ok_and(|m| m.is_file())
        && std::fs::read(link).is_ok_and(|bytes| bytes == target.as_bytes())
}

pub fn link_stubs(stubs: Vec<Stub>) -> Repaired {
    stubs
        .into_iter()
        .fold(Repaired::default(), |mut done, stub| {
            match symlink_over(&stub) {
                Ok(true) => done.linked.push(stub),
                Ok(false) => {}
                Err(e) if refused(&e) => done.refused.push(stub),
                Err(e) => done.failed.push((stub, e)),
            }
            done
        })
}

// WHY: the bytes are checked again just before the rename, which leaves a window of a few
// microseconds in which an edit to the stub can still be replaced.
fn symlink_over(stub: &Stub) -> std::io::Result<bool> {
    let swap = swaps::begin(
        &stub.journal,
        Kind::Link,
        stub.side,
        &stub.folder,
        &stub.link,
    )?;
    let swapped = (|| {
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
    })();
    swap.settle();
    swapped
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
