use std::path::{Path, PathBuf};

use std::sync::Once;

use crate::env::RuntimeEnvironment;

use super::layout::{self, remove_link};

const LINK_PARENTS: [&str; 2] = [".claude/skills", ".agents/skills"];
const LINK_MODE: u32 = 0o120000;
const MAX_BLOB: usize = 1024;
const LINK_VAR: &str = "HYPRLAYER_SKILLS_LINK";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Text,
    Stale,
    Absent,
}

#[derive(Debug, Clone)]
pub struct Stub {
    pub rel: String,
    pub flagged: bool,
    link: PathBuf,
    target: String,
    store_dir: PathBuf,
    found: Found,
}

pub fn find(checkout: &Path) -> Vec<Stub> {
    if !LINK_PARENTS.iter().any(|p| checkout.join(p).is_dir()) {
        return Vec::new();
    }
    let Ok(repo) = git2::Repository::open(checkout) else {
        return Vec::new();
    };
    let sparse = repo
        .config()
        .and_then(|c| c.get_bool("core.sparseCheckout"))
        .unwrap_or(false);
    let store = layout::project_store(checkout);
    let Ok(real_store) = std::fs::canonicalize(&store) else {
        return Vec::new();
    };
    committed_links(&repo)
        .into_iter()
        .filter_map(|link| {
            let path = checkout.join(&link.rel);
            let folder = path.file_name()?.to_str()?.to_string();
            let store_dir = store.join(&folder);
            let inside = std::fs::canonicalize(&store_dir)
                .is_ok_and(|real| real.starts_with(&real_store) && real.is_dir());
            if !inside || !layout::names_dir(&path, &link.target, &store_dir) {
                return None;
            }
            let found = match std::fs::symlink_metadata(&path) {
                Err(_) => (link.flagged && !sparse).then_some(Found::Absent),
                Ok(meta) if meta.file_type().is_symlink() => {
                    (link.flagged && !reaches(&path, &store_dir)).then_some(Found::Stale)
                }
                Ok(_) => layout::text_link_dir(&path, &store, &folder).map(|_| Found::Text),
            }?;
            Some(Stub {
                rel: link.rel,
                flagged: link.flagged,
                link: path,
                target: link.target,
                store_dir,
                found,
            })
        })
        .collect()
}

pub fn flagged(checkout: &Path, folder: &str) -> Vec<String> {
    let names: Vec<String> = LINK_PARENTS
        .iter()
        .map(|p| format!("{p}/{folder}"))
        .collect();
    git2::Repository::open(checkout)
        .map(|repo| {
            committed_links(&repo)
                .into_iter()
                .filter(|l| l.flagged && names.contains(&l.rel))
                .map(|l| l.rel)
                .collect()
        })
        .unwrap_or_default()
}

// WHY: a symlink holding the blob's own target is what git expects, so `git status` and later merges see no change.
pub fn symlink_stubs(stubs: Vec<Stub>, symlinks: bool) -> std::io::Result<(usize, Vec<Stub>)> {
    stubs
        .into_iter()
        .try_fold((0, Vec::new()), |(made, mut left), stub| {
            match (symlinks && stub.found == Found::Text)
                .then(|| symlink_over(&stub))
                .transpose()
            {
                Ok(Some(())) => return Ok((made + 1, left)),
                Ok(None) => {}
                Err(e) if refused(&e) => {}
                Err(e) => return Err(e),
            }
            left.push(stub);
            Ok((made, left))
        })
}

// WHY: git reads a junction as a directory, so the caller sets each skip-worktree bit first; a crash part way
// then leaves a clean checkout that `find` still reports.
pub fn junction_stubs(checkout: &Path, stubs: &[Stub]) -> std::io::Result<usize> {
    exclude(checkout, stubs.iter().map(|s| s.rel.as_str()), true)?;
    stubs.iter().try_fold(0, |made, stub| {
        if stub.found != Found::Absent {
            remove_link(&stub.link).map_err(std::io::Error::other)?;
        }
        junction(&stub.link, &stub.store_dir)?;
        Ok(made + 1)
    })
}

pub fn forget(checkout: &Path, rels: &[String]) -> std::io::Result<()> {
    exclude(checkout, rels.iter().map(String::as_str), false)
}

struct CommittedLink {
    rel: String,
    target: String,
    flagged: bool,
}

fn committed_links(repo: &git2::Repository) -> Vec<CommittedLink> {
    let Ok(index) = repo.index() else {
        return Vec::new();
    };
    index
        .iter()
        .filter(|e| e.mode == LINK_MODE && e.flags & 0x3000 == 0)
        .filter_map(|e| {
            let rel = String::from_utf8(e.path.clone()).ok()?;
            let (parent, folder) = rel.rsplit_once('/')?;
            if !LINK_PARENTS.contains(&parent) || !crate::skills::is_valid_skill_name(folder) {
                return None;
            }
            let blob = repo.find_blob(e.id).ok()?;
            let target = std::str::from_utf8(blob.content())
                .ok()
                .filter(|_| blob.size() <= MAX_BLOB)?
                .trim()
                .to_string();
            let flagged = git2::IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended)
                .is_skip_worktree();
            Some(CommittedLink {
                rel,
                target,
                flagged,
            })
        })
        .collect()
}

fn reaches(link: &Path, store_dir: &Path) -> bool {
    match (
        std::fs::canonicalize(link),
        std::fs::canonicalize(store_dir),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn symlink_over(stub: &Stub) -> std::io::Result<()> {
    let name = stub.link.file_name().unwrap_or_default().to_string_lossy();
    let tmp = stub
        .link
        .with_file_name(format!(".{name}.tmp-{}", uuid::Uuid::new_v4()));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&stub.target, &tmp)?;
    // WHY: Windows can't follow a `/` in a relative target, and a directory link can't be renamed over a file.
    #[cfg(windows)]
    {
        let target: PathBuf = Path::new(&stub.target).components().collect();
        std::os::windows::fs::symlink_dir(target, &tmp)?;
        remove_link(&stub.link).map_err(std::io::Error::other)?;
    }
    std::fs::rename(&tmp, &stub.link).inspect_err(|_| {
        let _ = remove_link(&tmp);
    })
}

// WHY: os error 1314 is a symlink refused for want of Developer Mode or an elevated token.
fn refused(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}

fn junction(link: &Path, store_dir: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        junction::create(store_dir, link)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(store_dir, link)
    }
}

pub fn symlinks_allowed(env: &RuntimeEnvironment) -> bool {
    static WARNED: Once = Once::new();
    let forced = env
        .var(LINK_VAR)
        .and_then(|v| v.to_str())
        .is_some_and(|v| v == "junction");
    if forced {
        WARNED.call_once(|| {
            tracing::warn!("{LINK_VAR}=junction; skill links are repaired as junctions")
        });
    }
    !forced
}

// WHY: git reads a junction as a directory and lists the skill's files through it as untracked;
// skip-worktree hides only the index entry, so each one also gets a dir-only exclude line.
fn exclude<'a>(
    checkout: &Path,
    rels: impl Iterator<Item = &'a str>,
    add: bool,
) -> std::io::Result<()> {
    if !cfg!(windows) {
        return Ok(());
    }
    let Ok(repo) = git2::Repository::open(checkout) else {
        return Ok(());
    };
    let git_dir = repo.path();
    let common = std::fs::read_to_string(git_dir.join("commondir"))
        .map_or_else(|_| git_dir.to_path_buf(), |rel| git_dir.join(rel.trim()));
    let file = common.join("info/exclude");
    let lines: Vec<String> = rels.map(|rel| format!("/{rel}/")).collect();
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    let kept: Vec<&str> = current
        .lines()
        .filter(|l| add || !lines.iter().any(|ours| ours == l))
        .collect();
    let missing: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|ours| add && !kept.contains(ours))
        .collect();
    if missing.is_empty() && kept.len() == current.lines().count() {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body: String = kept
        .iter()
        .chain(&missing)
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&file, body)
}
