use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

type Listing = HashMap<OsString, bool>;

// WHY: where names ignore case, every spelling of a path opens the same file; only its parent's listing says which is on disk.
#[derive(Default)]
pub(super) struct Spellings {
    dirs: HashMap<OsString, Dir>,
    respelled: HashMap<PathBuf, Option<OsString>>,
}

struct Dir {
    listing: Option<Listing>,
    current: Option<bool>,
}

impl Spellings {
    pub(super) fn on_disk(&mut self, root: &Path, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(root)
            .ok()?
            .components()
            .try_fold(root.to_path_buf(), |dir, component| match component {
                Component::Normal(name) => {
                    let name = self.spelled(&dir, name)?;
                    Some(dir.join(name))
                }
                _ => None,
            })
    }

    pub(super) fn is_current(&mut self, roots: &[&Path], path: &Path) -> bool {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        if let Some(known) = self.known(dir, name, path) {
            return known;
        }
        let current = roots.contains(&dir)
            || !roots.iter().any(|root| dir.starts_with(root))
            || self.is_current(roots, dir);
        self.listing(dir);
        if let Some(entry) = self.dirs.get_mut(dir.as_os_str()) {
            entry.current = Some(current);
        }
        self.known(dir, name, path).unwrap_or(false)
    }

    fn known(&self, dir: &Path, name: &OsStr, path: &Path) -> Option<bool> {
        let entry = self.dirs.get(dir.as_os_str())?;
        let listed = entry
            .listing
            .as_ref()
            .map(|listing| listing.get(name).copied());
        Some(
            entry.current?
                && match listed {
                    Some(Some(false)) => true,
                    Some(None) => false,
                    Some(Some(true)) | None => path.exists(),
                },
        )
    }

    fn listing(&mut self, dir: &Path) -> Option<&Listing> {
        if !self.dirs.contains_key(dir.as_os_str()) {
            let listing = std::fs::read_dir(dir).ok().map(|entries| {
                entries
                    .flatten()
                    .map(|e| (e.file_name(), e.file_type().is_ok_and(|t| t.is_symlink())))
                    .collect()
            });
            self.dirs.insert(
                dir.as_os_str().to_owned(),
                Dir {
                    listing,
                    current: None,
                },
            );
        }
        self.dirs.get(dir.as_os_str())?.listing.as_ref()
    }

    fn spelled(&mut self, dir: &Path, name: &OsStr) -> Option<OsString> {
        match self.listing(dir) {
            Some(listing) if listing.contains_key(name) => return Some(name.to_os_string()),
            Some(_) => {}
            None => {
                return std::fs::symlink_metadata(dir.join(name))
                    .ok()
                    .map(|_| name.to_os_string());
            }
        }
        let path = dir.join(name);
        if let Some(known) = self.respelled.get(&path) {
            return known.clone();
        }
        let spelled = same_entry(dir, name, self.listing(dir)?.keys());
        self.respelled.insert(path, spelled.clone());
        spelled
    }
}

// WHY: the volume decides which names match (APFS also ignores Unicode normalization), so match by identity; hard links tie.
fn same_entry<'a>(
    dir: &Path,
    name: &OsStr,
    listed: impl Iterator<Item = &'a OsString>,
) -> Option<OsString> {
    let wanted = identity(&dir.join(name))?;
    let mut same: Vec<&OsString> = listed
        .filter(|other| identity(&dir.join(other)).is_some_and(|id| id == wanted))
        .collect();
    same.sort();
    let folded = name.to_string_lossy().to_lowercase();
    same.iter()
        .find(|other| other.to_string_lossy().to_lowercase() == folded)
        .or(same.first())
        .map(|other| (*other).clone())
}

#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn identity(path: &Path) -> Option<same_file::Handle> {
    same_file::Handle::from_path(path).ok()
}
