use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{BackendConfig, EffectiveConfig};
use crate::error::{CoreError, Result};
use crate::thoughts_repo;

use super::manager::unfollowed;
use super::notes_guard::{self, Git, Unprotected};

// WHY: the CLI's names too, so either side finishes a swap the other was stopped in.
const NEW_LINK: &str = ".hyprlayer-new-";
const OLD_LINK: &str = ".hyprlayer-old-";
const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

#[derive(Debug, Clone)]
pub struct Upkeep {
    pub git: Option<Git>,
    pub idle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkStatus {
    Ok,
    Unsupported,
    Broken,
}

fn expected_targets(effective: &EffectiveConfig, home: &Path) -> Option<Vec<(String, PathBuf)>> {
    let (repos_dir, global_dir) = match &effective.backend {
        BackendConfig::Git(g) => (g.repos_dir.as_str(), g.global_dir.as_str()),
        BackendConfig::Obsidian(o) => (o.repos_dir.as_str(), o.global_dir.as_str()),
        _ => return None,
    };
    let root = effective.backend.thoughts_root(home)?;
    let mapped = effective.mapped_name.as_deref()?;

    let repo_tree = root
        .join(if repos_dir.is_empty() {
            "repos"
        } else {
            repos_dir
        })
        .join(mapped);
    let global_tree = root.join(if global_dir.is_empty() {
        "global"
    } else {
        global_dir
    });

    let mut targets = Vec::with_capacity(3);
    if !effective.user.is_empty() {
        targets.push((effective.user.clone(), repo_tree.join(&effective.user)));
    }
    targets.push(("shared".to_string(), repo_tree.join("shared")));
    targets.push(("global".to_string(), global_tree));
    Some(targets)
}

pub fn refuse_missing_notes(effective: &EffectiveConfig, home: &Path) -> Result<()> {
    let BackendConfig::Git(_) = &effective.backend else {
        return Ok(());
    };
    let root = effective.backend.thoughts_root(home);
    let Some((root, targets)) = root.zip(expected_targets(effective, home)) else {
        return Ok(());
    };
    let folders: Vec<PathBuf> = targets.into_iter().map(|(_, target)| target).collect();
    thoughts_repo::refuse_missing(&root, &folders)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThoughtsLayout {
    Normal,
    OwnLink,
    Blocked(String),
}

pub fn inspect_thoughts(
    worktree: &Path,
    effective: &EffectiveConfig,
    home: &Path,
) -> Result<ThoughtsLayout> {
    if !effective.backend.kind().uses_filesystem() {
        return Ok(ThoughtsLayout::Normal);
    }
    let thoughts_dir = worktree.join(super::THOUGHTS_DIR);
    let Some(meta) = unfollowed(&thoughts_dir)? else {
        return Ok(ThoughtsLayout::Normal);
    };
    let is_link = meta.is_symlink() || is_junction(&thoughts_dir);
    if !is_link {
        return Ok(match meta.is_dir() {
            true => ThoughtsLayout::Normal,
            false => ThoughtsLayout::Blocked("thoughts is not a folder".into()),
        });
    }
    let tracked = super::seed::is_tracked(worktree, Path::new(super::THOUGHTS_DIR)).unwrap_or(true);
    if tracked {
        return Ok(ThoughtsLayout::Blocked("thoughts is tracked by git".into()));
    }
    let into_notes = effective
        .backend
        .thoughts_root(home)
        .and_then(|notes| {
            let target = std::fs::canonicalize(&thoughts_dir).ok()?;
            let root = std::fs::canonicalize(notes).ok()?;
            Some(target.starts_with(&root))
        })
        .unwrap_or(false);
    Ok(match into_notes {
        true => ThoughtsLayout::OwnLink,
        false => ThoughtsLayout::Blocked("thoughts links outside your notes folder".into()),
    })
}

pub fn same_thoughts_root(worktree: &Path, effective: &EffectiveConfig, home: &Path) -> bool {
    let Some(root) = effective.backend.thoughts_root(home) else {
        return false;
    };
    let thoughts_dir = worktree.join(super::THOUGHTS_DIR);
    match (
        std::fs::canonicalize(&root),
        std::fs::canonicalize(&thoughts_dir),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => root == thoughts_dir,
    }
}

pub fn has_foreign_thoughts_entries(worktree: &Path) -> bool {
    let thoughts_dir = worktree.join(super::THOUGHTS_DIR);
    let Ok(entries) = std::fs::read_dir(&thoughts_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(kind) = entry.file_type() else {
            return true;
        };
        let name = entry.file_name();
        if kind.is_file() && is_system_file(&name) {
            return false;
        }
        let path = entry.path();
        if kind.is_symlink() || is_junction(&path) {
            return false;
        }
        !(kind.is_dir()
            && (name == "searchable"
                || is_half_made_link(&path)
                || (name == ".git" && notes_guard::is_guard(&thoughts_dir))))
    })
}

fn is_system_file(name: &std::ffi::OsStr) -> bool {
    name == ".DS_Store"
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

fn is_half_made_link(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(NEW_LINK))
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
        && std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

fn ensure_real_thoughts_dir(thoughts_dir: &Path) -> Result<std::fs::File> {
    match std::fs::create_dir(thoughts_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    super::seed::open_real_dir(thoughts_dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::Other => CoreError::NotesInTheWay {
            path: thoughts_dir.to_path_buf(),
        },
        _ => e.into(),
    })
}

pub fn provision_thoughts(
    worktree: &Path,
    effective: &EffectiveConfig,
    home: &Path,
    upkeep: Upkeep,
) -> Result<LinkStatus> {
    let notes = effective.backend.thoughts_root(home);
    let Some(notes) = notes.filter(|_| effective.backend.kind().uses_filesystem()) else {
        return Ok(LinkStatus::Unsupported);
    };
    if effective.mapped_name.is_none() {
        return Err(CoreError::OutputParse {
            program: "provision_thoughts".into(),
            detail: "main repository is not mapped in the hyprlayer config".into(),
        });
    }
    if effective.user.is_empty() {
        return Err(CoreError::OutputParse {
            program: "provision_thoughts".into(),
            detail: "hyprlayer config has no user".into(),
        });
    }
    let Some(targets) = expected_targets(effective, home) else {
        return Ok(LinkStatus::Unsupported);
    };
    refuse_missing_notes(effective, home)?;
    if let BackendConfig::Git(git) = &effective.backend {
        thoughts_repo::refuse_foreign(&notes, &git.repos_dir, &git.global_dir, false)?;
    }

    let thoughts_dir = worktree.join(super::THOUGHTS_DIR);
    match inspect_thoughts(worktree, effective, home)? {
        ThoughtsLayout::OwnLink => return Ok(check_thoughts(worktree, effective, home)),
        ThoughtsLayout::Blocked(_) => return Err(CoreError::NotesInTheWay { path: thoughts_dir }),
        ThoughtsLayout::Normal => {}
    }
    let _held = ensure_real_thoughts_dir(&thoughts_dir)?;
    for (name, target) in &targets {
        std::fs::create_dir_all(target)?;
        let protect = || notes_guard::protect(worktree, &notes, upkeep.git.as_ref());
        link_dir(target, &thoughts_dir.join(name), protect, |link| {
            upkeep.idle && made_real(link, &notes)
        })?;
    }

    Ok(check_thoughts(worktree, effective, home))
}

pub fn look_after(
    worktree: &Path,
    effective: &EffectiveConfig,
    home: &Path,
    upkeep: Upkeep,
) -> Result<()> {
    settle_swaps(&worktree.join(super::THOUGHTS_DIR));
    let junctions = notes_guard::junctions(worktree);
    if junctions.is_empty() {
        return match wiped(worktree, effective, home) {
            true => provision_thoughts(worktree, effective, home, upkeep).map(drop),
            false => Ok(()),
        };
    }
    let notes = effective.backend.thoughts_root(home).unwrap_or_default();
    let protected = notes_guard::protect(worktree, &notes, upkeep.git.as_ref());
    let left = junctions
        .iter()
        .filter(|link| !(upkeep.idle && made_real(link, &notes)))
        .count();
    match left {
        0 => Ok(()),
        _ => Ok(protected?),
    }
}

pub fn read_history(worktree: &Path) {
    notes_guard::read_history(worktree);
}

// WHY: `git clean -ffdx` takes the links and the guard repo, but the exclude line only junctions get stays.
fn wiped(worktree: &Path, effective: &EffectiveConfig, home: &Path) -> bool {
    let thoughts_dir = worktree.join(super::THOUGHTS_DIR);
    let plain_or_absent = notes_guard::real_folder(&thoughts_dir).unwrap_or(false)
        || unfollowed(&thoughts_dir).is_ok_and(|m| m.is_none());
    let gone = |name: &String| unfollowed(&thoughts_dir.join(name)).is_ok_and(|m| m.is_none());
    worktree.is_dir()
        && plain_or_absent
        && !effective.user.is_empty()
        && expected_targets(effective, home)
            .is_some_and(|targets| targets.iter().all(|(name, _)| gone(name)))
        && notes_guard::excluded(worktree)
}

pub fn broken_thoughts_links(repo: &Path, effective: &EffectiveConfig, home: &Path) -> Vec<String> {
    let thoughts_dir = repo.join(super::THOUGHTS_DIR);
    match expected_targets(effective, home) {
        Some(targets) => targets
            .into_iter()
            .filter(|(name, target)| !links_to(&thoughts_dir.join(name), target))
            .map(|(name, _)| name)
            .collect(),
        None => {
            let mut expected = vec!["shared".to_string(), "global".to_string()];
            if !effective.user.is_empty() {
                expected.insert(0, effective.user.clone());
            }
            expected
                .into_iter()
                .filter(|name| !thoughts_dir.join(name).exists())
                .collect()
        }
    }
}

fn links_to(link: &Path, target: &Path) -> bool {
    match (std::fs::canonicalize(link), std::fs::canonicalize(target)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn check_thoughts(worktree: &Path, effective: &EffectiveConfig, home: &Path) -> LinkStatus {
    if !effective.backend.kind().uses_filesystem() {
        return LinkStatus::Unsupported;
    }
    if broken_thoughts_links(worktree, effective, home).is_empty() {
        LinkStatus::Ok
    } else {
        LinkStatus::Broken
    }
}

fn link_dir(
    target: &Path,
    link: &Path,
    protect: impl Fn() -> Result<(), Unprotected>,
    made_real: impl Fn(&Path) -> bool,
) -> Result<()> {
    settle_swap(link)?;
    if links_to(link, target) {
        if !is_junction(link) {
            return Ok(());
        }
        let protected = protect();
        return match made_real(link) {
            true => Ok(()),
            false => Ok(protected?),
        };
    }
    let empty = |link: &Path| std::fs::read_dir(link).is_ok_and(|mut d| d.next().is_none());
    if unfollowed(link)?.is_some_and(|there| !there.is_symlink() && !empty(link)) {
        return Err(CoreError::NotesInTheWay {
            path: link.to_path_buf(),
        });
    }
    let new = beside(link, NEW_LINK);
    match directory_link(target, &new) {
        Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) && cfg!(windows) => {
            if !on_local_drive(target) {
                return Err(Unprotected::NotLocal {
                    path: target.to_path_buf(),
                }
                .into());
            }
            protect()?;
            make_junction(target, &new)?;
        }
        made => made?,
    }
    swap_in(&new, link)
}

fn beside(link: &Path, prefix: &str) -> PathBuf {
    let mut name = std::ffi::OsString::from(prefix);
    name.push(link.file_name().unwrap_or_default());
    link.with_file_name(name)
}

fn made_real(junction: &Path, notes: &Path) -> bool {
    make_real(junction, notes).unwrap_or_else(|e| {
        tracing::warn!("{} stays a junction: {e}", junction.display());
        false
    })
}

fn make_real(junction: &Path, notes: &Path) -> Result<bool> {
    let new = beside(junction, NEW_LINK);
    let target = std::fs::read_link(junction)?;
    let full = |path: &Path| std::fs::canonicalize(path).ok();
    let inside = full(&target)
        .zip(full(notes))
        .is_some_and(|(target, notes)| target.starts_with(notes));
    if !inside || junction.ends_with(super::THOUGHTS_DIR) {
        return Ok(false);
    }
    match directory_link(dunce::simplified(&target), &new) {
        Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => return Ok(false),
        made => made?,
    }
    if !links_to(&new, junction) {
        unlink(&new)?;
        return Err(CoreError::InvalidPath {
            path: new.display().to_string(),
        });
    }
    swap_in(&new, junction).map(|()| true)
}

fn swap_in(new: &Path, link: &Path) -> Result<()> {
    let old = beside(link, OLD_LINK);
    let replacing = unfollowed(link)?.is_some();
    let swapped = match replacing {
        true => std::fs::rename(link, &old),
        false => Ok(()),
    }
    .and_then(|()| {
        std::fs::rename(new, link).inspect_err(|_| {
            if replacing && let Err(e) = std::fs::rename(&old, link) {
                tracing::error!("{} is left at {}: {e}", link.display(), old.display());
            }
        })
    });
    if let Err(e) = swapped {
        unlink(new)?;
        return Err(e.into());
    }
    if replacing && let Err(e) = unlink(&old) {
        tracing::warn!("{} is left behind: {e}", old.display());
    }
    Ok(())
}

fn settle_swaps(thoughts_dir: &Path) {
    if !notes_guard::real_folder(thoughts_dir).unwrap_or(false) {
        return;
    }
    let stopped: std::collections::BTreeSet<PathBuf> = std::fs::read_dir(thoughts_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let link = name
                .strip_prefix(NEW_LINK)
                .or_else(|| name.strip_prefix(OLD_LINK))?;
            Some(thoughts_dir.join(link))
        })
        .collect();
    for link in stopped {
        if let Err(e) = settle_swap(&link) {
            tracing::warn!("a stopped swap of {} is left: {e}", link.display());
        }
    }
}

fn settle_swap(link: &Path) -> Result<()> {
    let (new, old) = (beside(link, NEW_LINK), beside(link, OLD_LINK));
    if unfollowed(&old)?.is_some() {
        match unfollowed(link)? {
            None => std::fs::rename(&old, link)?,
            Some(_) => unlink(&old)?,
        }
    }
    match unfollowed(&new)? {
        Some(_) => unlink(&new),
        None => Ok(()),
    }
}

// WHY: `remove_dir` takes a junction, a folder link or an empty folder, and never what is behind or inside.
fn unlink(link: &Path) -> Result<()> {
    let is_link = std::fs::symlink_metadata(link)?.is_symlink();
    Ok(std::fs::remove_dir(link).or_else(|e| match is_link {
        true => std::fs::remove_file(link),
        false => Err(e),
    })?)
}

// WHY: a mapped network drive only shows as one once resolved or queried by drive type.
#[cfg(windows)]
pub(crate) fn on_local_drive(target: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_RAMDISK: u32 = 6;

    let resolved = target
        .ancestors()
        .find_map(|dir| std::fs::canonicalize(dir).ok());
    let path = resolved.as_deref().unwrap_or(target);
    match path.components().next() {
        Some(Component::Prefix(drive)) => match drive.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root: Vec<u16> = format!("{}:\\\0", char::from(letter))
                    .encode_utf16()
                    .collect();
                // SAFETY: `root` ends in a NUL and outlives the call.
                matches!(
                    unsafe { GetDriveTypeW(root.as_ptr()) },
                    DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
                )
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(not(windows))]
fn on_local_drive(_target: &Path) -> bool {
    true
}

#[cfg(unix)]
fn directory_link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn directory_link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

#[cfg(unix)]
pub fn is_junction(_path: &Path) -> bool {
    false
}

#[cfg(windows)]
pub fn is_junction(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FileAttributeTagInfo, GetFileInformationByHandleEx,
    };
    const MOUNT_POINT: u32 = 0xA000_0003;

    // WHY: `junction::exists` fails on a link another program holds open. Asking for no access never does.
    let link = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path);
    link.is_ok_and(|link| {
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: `info` is a local of the size passed, and `link` stays open for the call.
        let read = unsafe {
            GetFileInformationByHandleEx(
                link.as_raw_handle(),
                FileAttributeTagInfo,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
            )
        };
        read != 0 && info.ReparseTag == MOUNT_POINT
    })
}

#[cfg(unix)]
fn make_junction(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
fn make_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    // WHY: a failed `create` can leave the empty folder it starts from.
    junction::create(target, link).inspect_err(|_| {
        let _ = std::fs::remove_dir(link);
    })
}

#[cfg(windows)]
pub(super) fn symlink_or_junction(target: &Path, link: &Path) -> std::io::Result<()> {
    match directory_link(target, link) {
        Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => make_junction(target, link),
        made => made,
    }
}

#[cfg(unix)]
pub(crate) fn remove_existing_link(link: &Path, meta: &std::fs::Metadata) -> Result<()> {
    if meta.is_dir() {
        std::fs::remove_dir_all(link)?;
    } else {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn remove_existing_link(link: &Path, meta: &std::fs::Metadata) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    let attrs = meta.file_attributes();
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            std::fs::remove_dir(link)?;
        } else {
            std::fs::remove_file(link)?;
        }
    } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        std::fs::remove_dir_all(link)?;
    } else {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

pub fn add_worktree_mapping(
    config_path: &Path,
    worktree: &Path,
    mapped_name: &str,
    profile: Option<&str>,
) -> Result<()> {
    edit_mappings(config_path, |mappings| {
        let key = worktree.display().to_string();
        let value = match profile {
            Some(p) => serde_json::json!({ "repo": mapped_name, "profile": p }),
            None => serde_json::Value::String(mapped_name.to_string()),
        };
        mappings.insert(key, value);
    })
}

pub fn remove_worktree_mapping(config_path: &Path, worktree: &Path) -> Result<()> {
    edit_mappings(config_path, |mappings| {
        mappings.remove(&worktree.display().to_string());
    })
}

fn edit_mappings(
    config_path: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<()> {
    crate::config::edit_config(config_path, |root| {
        let mappings = root
            .get_mut("thoughts")
            .and_then(|t| t.get_mut("repoMappings"))
            .and_then(|v| v.as_object_mut())
            .ok_or_else(|| CoreError::OutputParse {
                program: "config edit".into(),
                detail: "config has no thoughts.repoMappings object".into(),
            })?;
        edit(mappings);
        Ok(())
    })
}
