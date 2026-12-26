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
                .map(|entries| entry_reasons(layout, index.folds, entries))
                .into_iter()
                .flatten()
                .chain(index.cut_off.get(&index.spelled(link)).cloned())
                .collect(),
        }
    }
}

fn entry_reasons(layout: &Layout, folds: bool, entries: &[Tracked]) -> Vec<String> {
    let first = &entries[0];
    let refusing: Vec<String> = entries
        .iter()
        .filter(|e| e.refuses(layout, folds))
        .map(|e| e.hint(layout, folds))
        .collect();
    if !refusing.is_empty() {
        return refusing;
    }
    vec![match entries.iter().find(|e| e.blob != first.blob) {
        Some(other) => format!(
            "The index paths {} and {} name the same file with different targets, so the app leaves it.",
            first.rel, other.rel
        ),
        None => first.hint(layout, folds),
    }]
}

pub const UNREADABLE_INDEX: &str = "git2 can't read this checkout's index (a split or sparse \
     index), so the app leaves its committed links as they are.";

impl Tracked {
    fn is_kept(&self) -> bool {
        self.flag.is_some() || self.mode != LINK_MODE
    }

    // WHY: on a volume that folds case, `.claude/skills/Foo` and `.claude/skills/foo` are one
    // path, so a link spelled `Foo` whose blob is the exact target for `foo` is the app's link.
    fn matched_target(&self, layout: &Layout, folds: bool) -> Option<(String, String)> {
        let blob = std::str::from_utf8(self.blob.as_deref()?).ok()?;
        let base = layout
            .link_target(self.side, "")
            .to_str()?
            .replace('\\', "/");
        let prefix = format!("{}/", base.trim_end_matches('/'));
        let target_folder = blob.strip_prefix(&prefix)?;
        let matches = target_folder == self.folder
            || (folds
                && crate::skills::is_valid_skill_name(target_folder)
                && self.folder.eq_ignore_ascii_case(target_folder));
        matches.then(|| (target_folder.to_string(), blob.to_string()))
    }

    fn refuses(&self, layout: &Layout, folds: bool) -> bool {
        self.is_kept()
            || (self.within == Folder::Skills && self.matched_target(layout, folds).is_none())
    }

    fn target(&self, layout: &Layout) -> Option<String> {
        layout
            .link_target(self.side, &self.folder)
            .to_str()
            .map(|s| s.replace('\\', "/"))
    }

    fn hint(&self, layout: &Layout, folds: bool) -> String {
        let rel = &self.rel;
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
        if self.within == Folder::Skills && self.matched_target(layout, folds).is_none() {
            let target = self.target(layout).unwrap_or_default();
            return format!(
                "The link committed at {rel} doesn't hold exactly `{target}`, the target the app \
                 writes, so the app leaves it. Committing that link again fixes it."
            );
        }
        let (folder, target) = self
            .matched_target(layout, folds)
            .unwrap_or_else(|| (self.folder.clone(), self.target(layout).unwrap_or_default()));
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
                    .is_some_and(|checkout| !plain(checkout, &layout.store_dir(&folder))) =>
            {
                format!(
                    "The path to the skill {rel} links has a missing or non-directory component, so the app leaves it."
                )
            }
            Ok(_) => format!("The app left the committed file at {rel}."),
        }
    }
}

#[cfg(unix)]
type FileId = (u64, u64);

#[cfg(windows)]
type FileId = (u32, u64);

#[derive(Debug, Clone)]
pub struct Index {
    journal: PathBuf,
    folds: bool,
    groups: Vec<Vec<Tracked>>,
    by_id: BTreeMap<FileId, (usize, PathBuf)>,
    by_absent: BTreeMap<PathBuf, usize>,
    by_path: BTreeMap<PathBuf, usize>,
    cut_off: BTreeMap<PathBuf, String>,
}

impl Index {
    // WHY: an existing entry groups only by its volume file id so an absent spelling whose
    // Unicode lowercase happens to match (e.g. `K9` vs `k9` on NTFS) stays separate; recording
    // its path in `by_path` still lets a saved index match after deletion or inode replacement.
    fn insert(&mut self, path: &Path, tracked: Tracked) {
        let id = file_id(path, false);
        let absent = absent_key(path, self.folds);
        let group = match id {
            Some(id) => {
                let (group, _) = *self.by_id.entry(id).or_insert_with(|| {
                    let next = self.groups.len();
                    self.groups.push(Vec::new());
                    (next, path.to_path_buf())
                });
                self.by_path.insert(absent, group);
                if let Some(key) = canonical_file_key(path, self.folds) {
                    self.by_path.insert(key, group);
                }
                group
            }
            None => *self.by_absent.entry(absent).or_insert_with(|| {
                let next = self.groups.len();
                self.groups.push(Vec::new());
                next
            }),
        };
        self.groups[group].push(tracked);
    }

    fn at(&self, link: &Path) -> Option<&Vec<Tracked>> {
        let key = absent_key(link, self.folds);
        let group = match file_id(link, false) {
            Some(id) => {
                let canonical = canonical_file_key(link, self.folds);
                self.by_id
                    .get(&id)
                    // WHY: a tracked file renamed over this link during Restore's fetch brings its own id.
                    .filter(|(_, path)| file_id(path, false) == Some(id))
                    .map(|(group, _)| group)
                    .or_else(|| self.by_path.get(&key))
                    .or_else(|| canonical.as_ref().and_then(|c| self.by_path.get(c)))
                    .or_else(|| self.by_absent.get(&key))
                    .or_else(|| canonical.as_ref().and_then(|c| self.by_absent.get(c)))
                    .copied()
            }
            None => self
                .by_path
                .get(&key)
                .or_else(|| self.by_absent.get(&key))
                .copied(),
        }?;
        self.groups.get(group)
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
    let folds = index.folds;
    index
        .groups
        .into_iter()
        .filter_map(|entries| {
            let e = entries.first()?;
            let (folder, target) = e.matched_target(&layout, folds)?;
            (crate::skills::is_valid_skill_name(&e.folder)
                && crate::skills::is_valid_skill_name(&folder)
                && entries.iter().all(|entry| {
                    entry.within == Folder::Skills
                        && !entry.refuses(&layout, folds)
                        && entry.blob == e.blob
                })
                && is_stub(&e.link, &target)
                && plain(checkout, &layout.store_dir(&folder)))
            .then(|| Stub {
                folder,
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
                            match (file_id(&path, false), file_id(&link, false)) {
                                (Some(a), Some(b)) => a == b,
                                (None, None) => {
                                    let folds = layout.checkout().is_some_and(folds_case);
                                    link.exists()
                                        && absent_key(&path, folds) == absent_key(&link, folds)
                                }
                                _ => false,
                            }
                        })
                })
            })
        })
    })
}

pub(super) fn plain(checkout: &Path, dir: &Path) -> bool {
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

// WHY: some network volumes report inode 0 for every entry, which would alias unrelated files.
#[cfg(unix)]
fn file_id(path: &Path, follow: bool) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = if follow {
        std::fs::metadata(path).ok()?
    } else {
        std::fs::symlink_metadata(path).ok()?
    };
    (meta.ino() != 0).then_some((meta.dev(), meta.ino()))
}

// WHY: some network volumes report file index 0 for every entry, which would alias unrelated files.
#[cfg(windows)]
fn file_id(path: &Path, follow: bool) -> Option<FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        GetFileInformationByHandle,
    };

    let flags = FILE_FLAG_BACKUP_SEMANTICS
        | if follow {
            0
        } else {
            FILE_FLAG_OPEN_REPARSE_POINT
        };
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(0x7)
        .custom_flags(flags)
        .open(path)
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle stays open for the call and `info` is a valid out pointer.
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    (read != 0 && index != 0).then_some((info.dwVolumeSerialNumber, index))
}

fn folded(real: &Path, rest: &Path, folds: bool) -> PathBuf {
    match folds {
        false => real.join(rest),
        true if cfg!(target_os = "linux") => lowercase(&real.join(rest)),
        true => PathBuf::from(real.to_string_lossy().to_ascii_lowercase()).join(lowercase(rest)),
    }
}

// WHY: Restore makes a deleted link dir again between two lookups, so the path key resolves from
// the nearest existing ancestor rather than depending on the link dir existing.
fn absent_key(path: &Path, folds: bool) -> PathBuf {
    let Some((real, rest)) = path
        .ancestors()
        .skip(1)
        .find_map(|at| Some((std::fs::canonicalize(at).ok()?, path.strip_prefix(at).ok()?)))
    else {
        return path.to_path_buf();
    };
    folded(&real, rest, folds)
}

fn canonical_file_key(path: &Path, folds: bool) -> Option<PathBuf> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let real = std::fs::canonicalize(path).ok()?;
    let (parent, name) = (real.parent()?, real.file_name()?);
    Some(folded(parent, Path::new(name), folds))
}

// WHY: a deleted link dir still names the folder a linked `.claude` leads to, where its committed links stay deleted.
fn real_link_dir(dir: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(dir)
        .or_else(|_| {
            let parent = dir.parent().unwrap_or(dir);
            std::fs::canonicalize(parent).map(|p| p.join(dir.file_name().unwrap_or_default()))
        })
        .ok()
}

struct FolderTarget {
    side: SkillTarget,
    within: Folder,
    path: String,
    plain: bool,
    dir_id: Option<FileId>,
    absent: PathBuf,
}

struct SkillFolders {
    folds: bool,
    targets: Vec<FolderTarget>,
}

const FOLDERS: [(SkillTarget, &str); 2] = [
    (SkillTarget::Claude, ".claude/skills"),
    (SkillTarget::Agents, ".agents/skills"),
];

fn component_maybe_alias(p: &str, t: &str, folds: bool) -> bool {
    if p == t || (folds && p.eq_ignore_ascii_case(t)) {
        return true;
    }
    if cfg!(windows) && p.contains('~') && p.len() <= 12 {
        return true;
    }
    if p.is_ascii() && t.is_ascii() {
        return false;
    }
    if t.starts_with('.') && !p.starts_with('.') {
        return false;
    }
    if !folds && (cfg!(target_os = "linux") || t.is_ascii()) {
        return false;
    }
    true
}

fn maybe_alias(parent: &str, target: &str, folds: bool) -> bool {
    let mut p_parts = parent.split('/');
    let mut t_parts = target.split('/');
    loop {
        match (p_parts.next(), t_parts.next()) {
            (None, None) => return true,
            (Some(p), Some(t)) if component_maybe_alias(p, t, folds) => {}
            _ => return false,
        }
    }
}

impl SkillFolders {
    fn new(checkout: &Path, layout: &Layout, folds: bool) -> Self {
        let root = std::fs::canonicalize(checkout).ok();
        let mut targets: Vec<FolderTarget> = FOLDERS
            .into_iter()
            .map(|(side, folder)| {
                let dir = layout.link_dir(side);
                FolderTarget {
                    side,
                    within: Folder::Skills,
                    path: folder.to_string(),
                    plain: is_reachable(checkout, folder),
                    dir_id: file_id(dir, false),
                    absent: absent_key(dir, folds),
                }
            })
            .collect();
        for (side, _) in FOLDERS {
            let Some((real, rel)) = real_link_dir(layout.link_dir(side)).and_then(|real| {
                let rel = real
                    .strip_prefix(root.as_ref()?)
                    .ok()?
                    .to_str()?
                    .replace('\\', "/");
                Some((real, rel))
            }) else {
                continue;
            };
            if FOLDERS.iter().any(|(_, folder)| {
                rel == *folder
                    || (folds && rel.eq_ignore_ascii_case(folder))
                    || (folds && rel.to_lowercase() == *folder && is_reachable(checkout, folder))
            }) {
                continue;
            }
            targets.push(FolderTarget {
                side,
                within: Folder::BehindLink,
                plain: true,
                dir_id: file_id(&real, false),
                absent: absent_key(&checkout.join(&rel), folds),
                path: rel,
            });
        }
        Self { folds, targets }
    }

    fn find(&self, checkout: &Path, parent: &str) -> (Option<(SkillTarget, Folder, &str)>, bool) {
        if let Some(t) = self
            .targets
            .iter()
            .find(|t| parent == t.path || (self.folds && parent.eq_ignore_ascii_case(&t.path)))
        {
            return (Some((t.side, t.within, t.path.as_str())), false);
        }
        if !self
            .targets
            .iter()
            .any(|t| maybe_alias(parent, &t.path, self.folds))
        {
            return (None, false);
        }
        let spelled = checkout.join(parent);
        let spelled_id = file_id(&spelled, false);
        let found = self.targets.iter().find_map(|t| {
            if !maybe_alias(parent, &t.path, self.folds) {
                return None;
            }
            let same = match (spelled_id, t.dir_id) {
                (Some(a), Some(b)) => a == b,
                (None, None) => absent_key(&spelled, self.folds) == t.absent,
                _ => false,
            };
            // WHY: when `.claude` itself is a symlink to `shared`, lstat on both `.claude/skills`
            // and `SHARED~1/skills` follows `.claude` to the same dir; the reachable one is BehindLink.
            if !same || (t.within == Folder::Skills && !t.plain && is_reachable(checkout, parent)) {
                return None;
            }
            Some((t.side, t.within, t.path.as_str()))
        });
        (found, true)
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
    let mut parents: HashMap<String, Option<(SkillTarget, Folder, String, bool)>> = HashMap::new();
    let mut found = Index {
        journal: repo.path().join(super::layout::LINK_JOURNAL),
        folds,
        groups: Vec::new(),
        by_id: BTreeMap::new(),
        by_absent: BTreeMap::new(),
        by_path: BTreeMap::new(),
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
            Some(known) => known.as_ref(),
            None => {
                let (matched, probed) = folders.find(checkout, parent);
                let entry = matched.map(|(side, within, canonical_parent)| {
                    (
                        side,
                        within,
                        canonical_parent.to_string(),
                        is_reachable(checkout, parent),
                    )
                });
                if entry.is_some() || probed {
                    parents.insert(parent.to_string(), entry);
                    parents.get(parent).and_then(Option::as_ref)
                } else {
                    None
                }
            }
        };
        let Some((side, within, canonical_parent, reachable)) = known else {
            continue;
        };
        let (side, within, reachable) = (*side, *within, *reachable);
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
        found.insert(
            &checkout.join(canonical_parent).join(folder),
            Tracked {
                rel: rel.to_string(),
                link,
                folder: folder.to_string(),
                side,
                within,
                mode: e.mode,
                flag,
                blob,
            },
        );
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
        stubs.iter().map(|stub| {
            let name = stub
                .link
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&stub.folder);
            (stub.side, name, stub.link.as_path())
        }),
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
pub(crate) fn refused(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}
