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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Folder {
    Skills,
    BehindLink,
}

#[derive(Debug, Clone)]
pub struct Tracked {
    rel: String,
    link: PathBuf,
    folder: String,
    side: SkillTarget,
    within: Folder,
    mode: u32,
    flag: Option<Flag>,
    blob: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum Committed {
    None,
    Paths(Index),
    Unreadable,
}

impl Committed {
    pub fn holds(&self, link: &Path, state: LinkState) -> bool {
        match (self, state) {
            (Self::Paths(index), LinkState::Absent) => {
                index.is_cut_off(link) || index.at(link).is_some()
            }
            (Self::Paths(index), LinkState::TextFile) => {
                index.is_cut_off(link)
                    || index.at(link).is_some_and(|entries| {
                        entries
                            .iter()
                            .any(|e| e.within == Folder::Skills || e.is_kept())
                    })
            }
            (Self::Unreadable, LinkState::TextFile) => true,
            _ => false,
        }
    }

    pub fn hint(&self, layout: &Layout, links: impl IntoIterator<Item = PathBuf>) -> String {
        let mut hints: Vec<String> = Vec::new();
        for hint in links
            .into_iter()
            .flat_map(|link| self.reasons(layout, &link))
        {
            if !hints.contains(&hint) {
                hints.push(hint);
            }
        }
        hints.join(" ")
    }

    fn reasons(&self, layout: &Layout, link: &Path) -> Vec<String> {
        match self {
            Self::None => Vec::new(),
            Self::Unreadable => vec![UNREADABLE_INDEX.to_string()],
            Self::Paths(index) => index
                .at(link)
                .map(|entries| entry_reasons(layout, entries))
                .into_iter()
                .flatten()
                .chain(index.cut_off.get(&index.spelled(link)).cloned())
                .collect(),
        }
    }
}

fn entry_reasons(layout: &Layout, entries: &[Tracked]) -> Vec<String> {
    let first = &entries[0];
    let refusing: Vec<String> = entries
        .iter()
        .filter(|e| e.refuses(layout))
        .map(|e| e.hint(layout))
        .collect();
    if !refusing.is_empty() {
        return refusing;
    }
    vec![match entries.iter().find(|e| e.blob != first.blob) {
        Some(other) => format!(
            "The index paths {} and {} name the same file with different targets, so the app leaves it.",
            first.rel, other.rel
        ),
        None => first.hint(layout),
    }]
}

pub const UNREADABLE_INDEX: &str = "git2 can't read this checkout's index (a split or sparse \
     index), so the app leaves its committed links as they are.";

impl Tracked {
    fn is_kept(&self) -> bool {
        self.flag.is_some() || self.mode != LINK_MODE
    }

    fn refuses(&self, layout: &Layout) -> bool {
        self.is_kept()
            || self.within == Folder::Skills
                && self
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
        if self.within == Folder::Skills && self.blob.as_deref() != Some(target.as_bytes()) {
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
                if layout
                    .checkout()
                    .is_some_and(|checkout| !plain(checkout, &layout.store_dir(&self.folder))) =>
            {
                format!(
                    "The path to the skill {rel} links has a missing or non-directory component, so the app leaves it."
                )
            }
            Ok(_) => format!("The app left the committed file at {rel}."),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Index {
    journal: PathBuf,
    folds: bool,
    paths: BTreeMap<PathBuf, Vec<Tracked>>,
    cut_off: BTreeMap<PathBuf, String>,
}

impl Index {
    fn at(&self, link: &Path) -> Option<&Vec<Tracked>> {
        self.paths.get(&path_key(link, self.folds))
    }

    fn spelled(&self, link: &Path) -> PathBuf {
        if self.folds {
            lowercase(link)
        } else {
            link.to_path_buf()
        }
    }

    fn is_cut_off(&self, link: &Path) -> bool {
        self.cut_off.contains_key(&self.spelled(link))
    }
}

pub fn committed(checkout: &Path) -> Committed {
    match index(checkout, &Layout::project(checkout)) {
        Ok(Some(index)) => Committed::Paths(index),
        Ok(None) => Committed::None,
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
                && entries.iter().all(|entry| {
                    entry.within == Folder::Skills
                        && !entry.refuses(&layout)
                        && entry.blob == e.blob
                })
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
                        && (e.file_name() == folder || {
                            let link = layout.link_path(side, folder);
                            let folds = layout.checkout().is_some_and(folds_case);
                            link.exists() && path_key(&path, folds) == path_key(&link, folds)
                        })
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

fn is_reachable(checkout: &Path, parent: &str) -> bool {
    Path::new(parent)
        .components()
        .scan(checkout.to_path_buf(), |at, c| {
            at.push(c);
            Some(at.clone())
        })
        .map_while(|at| std::fs::symlink_metadata(at).ok())
        .all(|m| m.is_dir())
}

fn folds_case(checkout: &Path) -> bool {
    std::fs::symlink_metadata(checkout.join(".GIT")).is_ok()
}

fn lowercase(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

// WHY: Restore makes a deleted link dir again between two lookups, so a key can't depend on the dir
// existing. Only Linux's realpath keeps the caller's spelling of a name on a volume that folds case.
fn path_key(path: &Path, folds: bool) -> PathBuf {
    let is_file = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    let Some((real, rest)) = path
        .ancestors()
        .skip(usize::from(!is_file))
        .find_map(|at| Some((std::fs::canonicalize(at).ok()?, path.strip_prefix(at).ok()?)))
    else {
        return path.to_path_buf();
    };
    match folds {
        false => real.join(rest),
        true if cfg!(target_os = "linux") => lowercase(&real.join(rest)),
        true => PathBuf::from(real.to_string_lossy().to_ascii_lowercase()).join(lowercase(rest)),
    }
}

struct SkillFolders {
    folds: bool,
    behind: Vec<(SkillTarget, String)>,
    keys: [PathBuf; 2],
}

const FOLDERS: [(SkillTarget, &str); 2] = [
    (SkillTarget::Claude, ".claude/skills"),
    (SkillTarget::Agents, ".agents/skills"),
];

impl SkillFolders {
    fn new(checkout: &Path, layout: &Layout, folds: bool) -> Self {
        let root = std::fs::canonicalize(checkout).ok();
        let behind = FOLDERS
            .into_iter()
            .filter_map(|(side, _)| {
                let real = std::fs::canonicalize(layout.link_dir(side)).ok()?;
                let rel = real.strip_prefix(root.as_ref()?).ok()?;
                Some((side, rel.to_str()?.replace('\\', "/")))
            })
            .collect();
        Self {
            folds,
            behind,
            keys: TARGETS.map(|side| path_key(layout.link_dir(side), folds)),
        }
    }

    fn is(&self, parent: &str, folder: &str) -> bool {
        parent == folder
            || self.folds
                && (parent.eq_ignore_ascii_case(folder)
                    || !parent.is_ascii() && parent.to_lowercase() == folder.to_lowercase())
    }

    fn find(&self, checkout: &Path, parent: &str) -> Option<(SkillTarget, Folder)> {
        let own = FOLDERS
            .into_iter()
            .find(|(_, folder)| self.is(parent, folder))
            .map(|(side, _)| (side, Folder::Skills));
        own.or_else(|| {
            self.behind
                .iter()
                .find(|(_, folder)| self.is(parent, folder))
                .map(|(side, _)| (*side, Folder::BehindLink))
        })
        .or_else(|| {
            let spelled = (!parent.is_ascii()).then(|| checkout.join(parent))?;
            let key = path_key(&spelled, self.folds);
            TARGETS
                .into_iter()
                .zip(&self.keys)
                .find_map(|(side, k)| (*k == key).then_some((side, Folder::BehindLink)))
        })
    }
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
    let folds = folds_case(checkout);
    let folders = SkillFolders::new(checkout, layout, folds);
    let mut parents: HashMap<String, Option<(SkillTarget, Folder, bool)>> = HashMap::new();
    let mut found = Index {
        journal: repo.path().join(super::layout::LINK_JOURNAL),
        folds,
        paths: BTreeMap::new(),
        cut_off: BTreeMap::new(),
    };
    for e in git_index.iter() {
        let Ok(rel) = std::str::from_utf8(&e.path) else {
            continue;
        };
        let Some((parent, folder)) = rel.rsplit_once('/') else {
            continue;
        };
        let known = match parents.get(parent) {
            Some(known) => *known,
            None => {
                let known = folders
                    .find(checkout, parent)
                    .map(|(side, within)| (side, within, is_reachable(checkout, parent)));
                if known.is_some() || !parent.is_ascii() {
                    parents.insert(parent.to_string(), known);
                }
                known
            }
        };
        let Some((side, within, reachable)) = known else {
            continue;
        };
        let link = layout.link_path(side, folder);
        if !reachable {
            if within == Folder::Skills {
                found.cut_off.insert(
                    found.spelled(&link),
                    format!(
                        "git tracks {rel}, but {parent} isn't a plain folder in this checkout, so the app leaves that entry."
                    ),
                );
            }
            continue;
        }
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
        found
            .paths
            .entry(path_key(&checkout.join(rel), folds))
            .or_default()
            .push(Tracked {
                rel: rel.to_string(),
                link,
                folder: folder.to_string(),
                side,
                within,
                mode: e.mode,
                flag,
                blob,
            });
    }
    Ok(Some(found))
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
