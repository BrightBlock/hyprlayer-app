use std::path::{Path, PathBuf};

use hyprlayer_models::SkillTarget;

use super::layout::Layout;

const LINK_MODE: u32 = 0o120000;
const STAGE_MASK: u16 = 0x3000;
const ASSUME_UNCHANGED: u16 = 0x8000;

pub const DEVELOPER_MODE_HINT: &str = "Windows refused to make a symlink, so this committed skill \
     stays a text file agents can't load. Turn on Developer Mode (Settings > System > For \
     developers), then run Restore.";

#[derive(Debug, Clone)]
pub struct Stub {
    pub folder: String,
    link: PathBuf,
    target: String,
}

#[derive(Debug, Default)]
pub struct Repaired {
    pub made: usize,
    pub refused: Vec<Stub>,
}

// WHY: only a file git itself wrote for an untouched committed link is replaced: its bytes equal the blob's,
// the blob is the exact target the app writes, and the entry carries none of the user's index bits.
pub fn find(checkout: &Path) -> Vec<Stub> {
    let layout = Layout::project(checkout);
    let targets = [SkillTarget::Claude, SkillTarget::Agents];
    if !targets.iter().any(|&t| layout.link_path(t, "").is_dir()) {
        return Vec::new();
    }
    let Ok(repo) = git2::Repository::open(checkout) else {
        return Vec::new();
    };
    let Ok(index) = repo.index() else {
        return Vec::new();
    };
    let Ok(real_store) = std::fs::canonicalize(&layout.store) else {
        return Vec::new();
    };
    index
        .iter()
        .filter(|e| e.mode == LINK_MODE && e.flags & (STAGE_MASK | ASSUME_UNCHANGED) == 0)
        .filter(|e| {
            !git2::IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended).is_skip_worktree()
        })
        .filter_map(|e| {
            let rel = String::from_utf8(e.path.clone()).ok()?;
            let link = checkout.join(&rel);
            let folder = link.file_name()?.to_str()?.to_string();
            let target = targets.into_iter().find_map(|t| {
                (layout.link_path(t, &folder) == link)
                    .then(|| layout.link_target(t, &folder))
                    .and_then(|p| p.to_str().map(|s| s.replace('\\', "/")))
            })?;
            let blob = repo.find_blob(e.id).ok()?;
            let stub = std::fs::symlink_metadata(&link).is_ok_and(|m| m.is_file())
                && std::fs::read(&link).is_ok_and(|bytes| bytes == blob.content());
            let inside = std::fs::canonicalize(layout.store_dir(&folder))
                .is_ok_and(|real| real.starts_with(&real_store) && real.is_dir());
            (crate::skills::is_valid_skill_name(&folder)
                && blob.content() == target.as_bytes()
                && stub
                && inside)
                .then_some(Stub {
                    folder,
                    link,
                    target,
                })
        })
        .collect()
}

pub fn link_stubs(stubs: Vec<Stub>) -> std::io::Result<Repaired> {
    stubs
        .into_iter()
        .try_fold(Repaired::default(), |mut done, stub| {
            match symlink_over(&stub) {
                Ok(()) => done.made += 1,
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

fn symlink_over(stub: &Stub) -> std::io::Result<()> {
    let tmp = beside(&stub.link, "tmp");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&stub.target, &tmp)?;
        std::fs::rename(&tmp, &stub.link).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
    // WHY: Windows can't follow a `/` in a relative target, and a directory link can't be renamed over a file.
    #[cfg(windows)]
    {
        let target: PathBuf = Path::new(&stub.target).components().collect();
        std::os::windows::fs::symlink_dir(target, &tmp)?;
        let old = beside(&stub.link, "old");
        let swapped = std::fs::rename(&stub.link, &old).and_then(|()| {
            std::fs::rename(&tmp, &stub.link).inspect_err(|_| {
                let _ = std::fs::rename(&old, &stub.link);
            })
        });
        match swapped {
            Ok(()) => {
                let _ = std::fs::remove_file(&old);
                Ok(())
            }
            Err(e) => {
                let _ = std::fs::remove_dir(&tmp);
                Err(e)
            }
        }
    }
}

// WHY: os error 1314 is a symlink refused for want of Developer Mode or an elevated token.
fn refused(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(1314)
}
