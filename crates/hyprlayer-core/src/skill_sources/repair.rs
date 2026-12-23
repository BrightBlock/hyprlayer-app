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
    swaps: PathBuf,
    side: SkillTarget,
}

#[derive(Debug, Default)]
pub struct Repaired {
    pub linked: Vec<String>,
    pub refused: Vec<Stub>,
    pub failed: Vec<(String, std::io::Error)>,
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
    let swaps = swaps_dir(&repo);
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
            let (side, target) = TARGETS.into_iter().find_map(|t| {
                (layout.link_path(t, &folder) == link)
                    .then(|| layout.link_target(t, &folder))
                    .and_then(|p| p.to_str().map(|s| (t, s.replace('\\', "/"))))
            })?;
            let blob = repo.find_blob(e.id).ok()?;
            let store_dir = layout.store_dir(&folder);
            (crate::skills::is_valid_skill_name(&folder)
                && blob.content() == target.as_bytes()
                && is_stub(&link, &target)
                && link.parent().is_some_and(|p| plain(checkout, p))
                && plain(checkout, &store_dir))
            .then(|| Stub {
                folder,
                rel,
                link,
                target,
                swaps: swaps.clone(),
                side,
            })
        })
        .collect()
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

// WHY: the swap's temp link and set-aside stub live in the worktree's own git dir, where no file of the
// person's can carry their names, and which is normally on the worktree's filesystem so rename works.
fn swaps_dir(repo: &git2::Repository) -> PathBuf {
    repo.path().join("hyprlayer-links")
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

pub fn link_stubs(stubs: Vec<Stub>) -> Repaired {
    stubs
        .into_iter()
        .fold(Repaired::default(), |mut done, stub| {
            match symlink_over(&stub) {
                Ok(true) => done.linked.push(stub.rel),
                Ok(false) => {}
                Err(e) if refused(&e) => done.refused.push(stub),
                Err(e) => done.failed.push((stub.rel, e)),
            }
            done
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tmp,
    Old,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::Tmp => "tmp",
            Kind::Old => "old",
        }
    }
}

fn swap_name(side: SkillTarget, folder: &str, id: uuid::Uuid, kind: Kind) -> String {
    format!("{}.{folder}.{id}.{}", side.as_str(), kind.tag())
}

fn parse_swap(name: &str) -> Option<(SkillTarget, &str, uuid::Uuid, Kind)> {
    let (rest, kind) = [Kind::Tmp, Kind::Old]
        .into_iter()
        .find_map(|k| Some((name.strip_suffix(&format!(".{}", k.tag()))?, k)))?;
    let (rest, id) = rest.rsplit_once('.')?;
    let (side, folder) = rest.split_once('.')?;
    let side = SkillTarget::parse(side)?;
    let id = uuid::Uuid::parse_str(id).ok()?;
    crate::skills::is_valid_skill_name(folder).then_some((side, folder, id, kind))
}

// WHY: a set-aside stub goes back only while its swap's temp link is still there and the link path is
// empty, the one state in which the symlink never moved in; otherwise the path is the person's doing.
pub fn sweep(checkout: &Path) {
    let Ok(repo) = git2::Repository::open(checkout) else {
        return;
    };
    let swaps = swaps_dir(&repo);
    let Ok(entries) = std::fs::read_dir(&swaps) else {
        return;
    };
    let layout = Layout::project(checkout);
    let found: Vec<(String, (SkillTarget, String, uuid::Uuid, Kind))> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            let (side, folder, id, kind) = parse_swap(&name)?;
            let parsed = (side, folder.to_string(), id, kind);
            Some((name, parsed))
        })
        .collect();
    let has_tmp = |id: uuid::Uuid| {
        found
            .iter()
            .any(|(_, (_, _, i, k))| *i == id && *k == Kind::Tmp)
    };
    for (name, (side, folder, id, _)) in found.iter().filter(|(_, (.., k))| *k == Kind::Old) {
        let link = layout.link_path(*side, folder);
        let _ = if has_tmp(*id) && std::fs::symlink_metadata(&link).is_err() {
            std::fs::rename(swaps.join(name), &link)
        } else {
            std::fs::remove_file(swaps.join(name))
        };
    }
    for (name, _) in found.iter().filter(|(_, (.., k))| *k == Kind::Tmp) {
        let _ = remove_symlink(&swaps.join(name));
    }
}

fn remove_symlink(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

// WHY: the bytes are checked again just before the rename, which leaves a window of a few
// microseconds in which an edit to the stub can still be replaced.
fn symlink_over(stub: &Stub) -> std::io::Result<bool> {
    let id = uuid::Uuid::new_v4();
    let at = |kind| {
        stub.swaps
            .join(swap_name(stub.side, &stub.folder, id, kind))
    };
    let (tmp, old) = (at(Kind::Tmp), at(Kind::Old));
    std::fs::create_dir_all(&stub.swaps)?;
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
    swap_in(&tmp, &stub.link, &old).map(|()| true)
}

#[cfg(unix)]
fn swap_in(tmp: &Path, link: &Path, _old: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp, link).inspect_err(|_| {
        let _ = remove_symlink(tmp);
    })
}

// WHY: a directory link can't be renamed over a file on Windows. The temp link stays until the stub is
// back, since the sweep puts a stub back only beside its temp link.
#[cfg(windows)]
fn swap_in(tmp: &Path, link: &Path, old: &Path) -> std::io::Result<()> {
    if let Err(e) = std::fs::rename(link, old) {
        let _ = remove_symlink(tmp);
        return Err(e);
    }
    match std::fs::rename(tmp, link) {
        Ok(()) => {
            let _ = std::fs::remove_file(old);
            Ok(())
        }
        Err(e) => {
            if std::fs::rename(old, link).is_ok() {
                let _ = remove_symlink(tmp);
            }
            Err(e)
        }
    }
}

// WHY: os error 1314 is a symlink refused for want of Developer Mode or an elevated token.
fn refused(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}
