use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hyprlayer_models::SkillTarget;

use super::layout::{Layout, LinkState};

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
    link: PathBuf,
    target: String,
}

#[derive(Debug, Default)]
pub struct Repaired {
    pub linked: Vec<String>,
    pub refused: Vec<Stub>,
}

#[derive(Debug, Clone)]
pub enum Committed {
    Paths(BTreeSet<PathBuf>),
    Unreadable,
}

impl Committed {
    pub fn none() -> Self {
        Self::Paths(BTreeSet::new())
    }

    pub fn holds(&self, link: &Path, state: LinkState) -> bool {
        match self {
            Self::Paths(paths) => {
                matches!(state, LinkState::Absent | LinkState::TextFile) && paths.contains(link)
            }
            Self::Unreadable => state == LinkState::TextFile,
        }
    }
}

pub fn committed(checkout: &Path) -> Committed {
    let layout = Layout::project(checkout);
    match link_entries(checkout, &layout) {
        Ok(Some((_, entries))) => Committed::Paths(
            entries
                .iter()
                .filter_map(|e| std::str::from_utf8(&e.path).ok())
                .map(|rel| checkout.join(rel))
                .collect(),
        ),
        Ok(None) => Committed::none(),
        Err(()) => Committed::Unreadable,
    }
}

// WHY: only a file git itself wrote for an untouched committed link is replaced: its bytes equal the blob's,
// the blob is the exact target the app writes, the entry carries none of the user's index bits, and no
// symlink sits between the checkout and the link or its store dir.
pub fn find(checkout: &Path) -> Vec<Stub> {
    let layout = Layout::project(checkout);
    let Ok(Some((repo, entries))) = link_entries(checkout, &layout) else {
        return Vec::new();
    };
    let Ok(real_checkout) = std::fs::canonicalize(checkout) else {
        return Vec::new();
    };
    let plain = |path: &Path| {
        path.strip_prefix(checkout).is_ok_and(|rel| {
            std::fs::canonicalize(path).is_ok_and(|real| real == real_checkout.join(rel))
        })
    };
    entries
        .into_iter()
        .filter(|e| e.mode == LINK_MODE && e.flags & (STAGE_MASK | ASSUME_UNCHANGED) == 0)
        .filter(|e| {
            !git2::IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended).is_skip_worktree()
        })
        .filter_map(|e| {
            let rel = String::from_utf8(e.path.clone()).ok()?;
            let link = checkout.join(&rel);
            let folder = link.file_name()?.to_str()?.to_string();
            let target = TARGETS.into_iter().find_map(|t| {
                (layout.link_path(t, &folder) == link)
                    .then(|| layout.link_target(t, &folder))
                    .and_then(|p| p.to_str().map(|s| s.replace('\\', "/")))
            })?;
            let blob = repo.find_blob(e.id).ok()?;
            let store_dir = layout.store_dir(&folder);
            (crate::skills::is_valid_skill_name(&folder)
                && blob.content() == target.as_bytes()
                && is_stub(&link, &target)
                && link.parent().is_some_and(plain)
                && plain(&store_dir)
                && store_dir.is_dir())
            .then_some(Stub {
                folder,
                rel,
                link,
                target,
            })
        })
        .collect()
}

fn link_entries(
    checkout: &Path,
    layout: &Layout,
) -> Result<Option<(git2::Repository, Vec<git2::IndexEntry>)>, ()> {
    let prefixes: Vec<String> = TARGETS
        .iter()
        .filter_map(|&t| {
            let rel = layout.link_path(t, "");
            let rel = rel
                .strip_prefix(checkout)
                .ok()?
                .to_str()?
                .replace('\\', "/");
            Some(format!("{}/", rel.trim_end_matches('/')))
        })
        .collect();
    if !TARGETS.iter().any(|&t| layout.link_path(t, "").is_dir()) {
        return Ok(None);
    }
    let Ok(repo) = git2::Repository::open(checkout) else {
        return Ok(None);
    };
    let index = repo.index().map_err(|e| {
        tracing::warn!(
            "can't read the git index of {}, so committed skill links there stay as they are: {e}",
            checkout.display()
        );
    })?;
    let entries = index
        .iter()
        .filter(|e| {
            std::str::from_utf8(&e.path)
                .is_ok_and(|rel| prefixes.iter().any(|p| rel.starts_with(p.as_str())))
        })
        .collect();
    Ok(Some((repo, entries)))
}

fn is_stub(link: &Path, target: &str) -> bool {
    std::fs::symlink_metadata(link).is_ok_and(|m| m.is_file())
        && std::fs::read(link).is_ok_and(|bytes| bytes == target.as_bytes())
}

pub fn link_stubs(stubs: Vec<Stub>) -> std::io::Result<Repaired> {
    stubs
        .into_iter()
        .try_fold(Repaired::default(), |mut done, stub| {
            match symlink_over(&stub) {
                Ok(true) => done.linked.push(stub.rel),
                Ok(false) => {}
                Err(e) if refused(&e) => done.refused.push(stub),
                Err(e) => return Err(e),
            }
            Ok(done)
        })
}

fn beside(link: &Path, kind: &str) -> PathBuf {
    let name = link.file_name().unwrap_or_default().to_string_lossy();
    link.with_file_name(format!(".{name}.{kind}-{}", uuid::Uuid::new_v4()))
}

pub fn sweep(checkout: &Path) {
    let layout = Layout::project(checkout);
    for parent in TARGETS.map(|t| layout.link_path(t, "")) {
        sweep_dir(&parent, None);
    }
}

// WHY: a stub at .<f>.old-<uuid> goes back only while its swap's tmp symlink is still beside it, the one
// state in which the symlink never moved in; otherwise the link path's emptiness is the person's doing.
pub fn sweep_dir(parent: &Path, only: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let leftovers: Vec<(String, Kind, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (folder, kind) = leftover(&name)?;
            let ours = match kind {
                Kind::Tmp => entry.file_type().ok()?.is_symlink(),
                Kind::Old => entry.file_type().ok()?.is_file(),
            };
            (ours && only.is_none_or(|f| f == folder))
                .then(|| (folder.to_string(), kind, entry.path()))
        })
        .collect();
    let in_flight = |folder: &str| {
        std::fs::symlink_metadata(parent.join(folder)).is_err()
            && leftovers
                .iter()
                .any(|(f, kind, _)| f == folder && *kind == Kind::Tmp)
    };
    for (folder, _, path) in leftovers.iter().filter(|(_, kind, _)| *kind == Kind::Old) {
        let _ = if in_flight(folder) {
            std::fs::rename(path, parent.join(folder))
        } else {
            std::fs::remove_file(path)
        };
    }
    for (_, _, path) in leftovers.iter().filter(|(_, kind, _)| *kind == Kind::Tmp) {
        let _ = remove_symlink(path);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tmp,
    Old,
}

fn leftover(name: &str) -> Option<(&str, Kind)> {
    let rest = name.strip_prefix('.')?;
    [("tmp", Kind::Tmp), ("old", Kind::Old)]
        .into_iter()
        .find_map(|(tag, kind)| {
            let (folder, id) = rest.rsplit_once(&format!(".{tag}-"))?;
            (crate::skills::is_valid_skill_name(folder) && uuid::Uuid::parse_str(id).is_ok())
                .then_some((folder, kind))
        })
}

fn remove_symlink(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

// WHY: the bytes are checked again just before the rename, which leaves a window of a few
// microseconds in which an edit to the stub can still be replaced.
fn symlink_over(stub: &Stub) -> std::io::Result<bool> {
    let tmp = beside(&stub.link, "tmp");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&stub.target, &tmp)?;
    // WHY: Windows can't follow a `/` in a relative target.
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(
        Path::new(&stub.target).components().collect::<PathBuf>(),
        &tmp,
    )?;
    if !is_stub(&stub.link, &stub.target) {
        let _ = remove_symlink(&tmp);
        return Ok(false);
    }
    swap_in(&tmp, &stub.link)
        .inspect_err(|_| {
            let _ = remove_symlink(&tmp);
        })
        .map(|()| true)
}

#[cfg(unix)]
fn swap_in(tmp: &Path, link: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp, link)
}

// WHY: a directory link can't be renamed over a file on Windows.
#[cfg(windows)]
fn swap_in(tmp: &Path, link: &Path) -> std::io::Result<()> {
    let old = beside(link, "old");
    std::fs::rename(link, &old)?;
    std::fs::rename(tmp, link)
        .inspect_err(|_| {
            let _ = std::fs::rename(&old, link);
        })
        .map(|()| {
            let _ = std::fs::remove_file(&old);
        })
}

// WHY: os error 1314 is a symlink refused for want of Developer Mode or an elevated token.
fn refused(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}
