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

// WHY: each swap is recorded in the worktree's git dir before it writes beside the link, and the sweep
// acts only on recorded swaps, so no file of the person's can be taken for a leftover.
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

fn beside(link: &Path, kind: &str, id: uuid::Uuid) -> PathBuf {
    let name = link.file_name().unwrap_or_default().to_string_lossy();
    link.with_file_name(format!(".{name}.{kind}-{id}"))
}

fn parse_record(text: &str) -> Option<(SkillTarget, &str)> {
    let (side, folder) = text.split_once(' ')?;
    let side = SkillTarget::parse(side)?;
    crate::skills::is_valid_skill_name(folder).then_some((side, folder))
}

// WHY: a set-aside stub goes back only while its swap's temp link is still there and the link path is
// empty, the one state in which the symlink never moved in; otherwise the path is the person's doing.
pub fn sweep(checkout: &Path) {
    let Ok(repo) = git2::Repository::open(checkout) else {
        return;
    };
    let Ok(records) = std::fs::read_dir(swaps_dir(&repo)) else {
        return;
    };
    let layout = Layout::project(checkout);
    for record in records.flatten() {
        let path = record.path();
        let swap = std::fs::read_to_string(&path).ok().and_then(|text| {
            let (side, folder) = parse_record(text.trim())?;
            let id = uuid::Uuid::parse_str(record.file_name().to_str()?).ok()?;
            Some((layout.link_path(side, folder), id))
        });
        if let Some((link, id)) = swap {
            let (tmp, old) = (beside(&link, "tmp", id), beside(&link, "old", id));
            let is = |p: &Path, f: fn(&std::fs::Metadata) -> bool| {
                std::fs::symlink_metadata(p).is_ok_and(|m| f(&m))
            };
            let tmp_link = is(&tmp, |m| m.file_type().is_symlink());
            if is(&old, std::fs::Metadata::is_file) {
                let _ = if tmp_link && std::fs::symlink_metadata(&link).is_err() {
                    std::fs::rename(&old, &link)
                } else {
                    std::fs::remove_file(&old)
                };
            }
            if tmp_link {
                let _ = remove_symlink(&tmp);
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

fn remove_symlink(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

// WHY: the bytes are checked again just before the rename, which leaves a window of a few
// microseconds in which an edit to the stub can still be replaced.
fn symlink_over(stub: &Stub) -> std::io::Result<bool> {
    let id = uuid::Uuid::new_v4();
    let record = stub.swaps.join(id.to_string());
    std::fs::create_dir_all(&stub.swaps)?;
    std::fs::write(&record, format!("{} {}", stub.side.as_str(), stub.folder))?;
    let (tmp, old) = (beside(&stub.link, "tmp", id), beside(&stub.link, "old", id));
    let swapped = (|| {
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
    })();
    if std::fs::symlink_metadata(&old).is_err() {
        let _ = std::fs::remove_file(&record);
    }
    swapped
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
