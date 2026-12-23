use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub(super) const NAMES_IGNORE_CASE: bool = cfg!(any(target_vendor = "apple", windows));

const MAX_CACHED_LISTINGS: usize = 256;

type Listed = HashMap<String, OsString>;

#[derive(Debug, Default)]
pub(super) struct Listings(Mutex<HashMap<PathBuf, Arc<Listed>>>);

impl Listings {
    // WHY: a listed spelling depends only on the name, so a cached one whose composed form is the lookup's is
    // current; any other answer reads the folder again.
    fn spelling(&self, dir: &Path, name: &OsStr) -> Option<OsString> {
        let key = nfc(&name.to_string_lossy());
        let cached = self
            .lock()
            .get(dir)
            .and_then(|listed| listed.get(&key).cloned());
        cached.or_else(|| {
            let names = list(dir);
            let listed: Listed = names
                .iter()
                .filter(|name| !name.to_str().is_some_and(str::is_ascii))
                .map(|name| (nfc(&name.to_string_lossy()), name.clone()))
                .collect();
            let found = listed
                .get(&key)
                .cloned()
                .or_else(|| only_fold_match(&names, name));
            let mut cache = self.lock();
            let full = cache.len() >= MAX_CACHED_LISTINGS && !cache.contains_key(dir);
            if let Some(evicted) = cache.keys().next().cloned().filter(|_| full) {
                cache.remove(&evicted);
            }
            cache.insert(dir.to_path_buf(), Arc::new(listed));
            found
        })
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, Arc<Listed>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// WHY: where names ignore case, every spelling of a path opens the same file; only the volume says which is on disk.
pub(super) struct Spellings<'a> {
    dirs: HashMap<PathBuf, bool>,
    listings: &'a Listings,
}

impl<'a> Spellings<'a> {
    pub(super) fn new(listings: &'a Listings) -> Self {
        Self {
            dirs: HashMap::new(),
            listings,
        }
    }

    pub(super) fn on_disk(&mut self, root: &Path, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(root)
            .ok()?
            .components()
            .try_fold(root.to_path_buf(), |dir, component| match component {
                Component::Normal(name) => {
                    let name = self.entry_name(&dir.join(name))?;
                    Some(dir.join(name))
                }
                _ => None,
            })
    }

    pub(super) fn is_current(&mut self, roots: &[&Path], path: &Path) -> bool {
        if !NAMES_IGNORE_CASE {
            return path.exists();
        }
        path.parent()
            .is_some_and(|dir| self.dir_is_current(roots, dir))
            && self.spelled_as_given(path)
            && path.exists()
    }

    fn dir_is_current(&mut self, roots: &[&Path], dir: &Path) -> bool {
        if roots.contains(&dir) || !roots.iter().any(|root| dir.starts_with(root)) {
            return true;
        }
        if let Some(&current) = self.dirs.get(dir) {
            return current;
        }
        let current = dir
            .parent()
            .is_some_and(|parent| self.dir_is_current(roots, parent))
            && self.spelled_as_given(dir);
        self.dirs.insert(dir.to_path_buf(), current);
        current
    }

    fn spelled_as_given(&mut self, path: &Path) -> bool {
        path.file_name()
            .is_some_and(|name| self.entry_name(path).as_deref() == Some(name))
    }

    fn entry_name(&mut self, path: &Path) -> Option<OsString> {
        let name = volume_name(path)?;
        let dir = path.parent()?;
        // WHY: an FSKit volume (exFAT, FAT) lists a non-ASCII name in another Unicode form than lookups return, and
        // a scan takes its ids from listings; APFS and HFS+ list what lookups return.
        if name.to_str().is_some_and(str::is_ascii) || lists_as_looked_up(dir) {
            return Some(name);
        }
        Some(self.listings.spelling(dir, &name).unwrap_or(name))
    }
}

pub(super) fn fold(name: &OsStr) -> String {
    nfc(&name.to_string_lossy().to_lowercase())
}

fn nfc(name: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(name)
        .into_owned()
}

fn list(dir: &Path) -> Vec<OsString> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name())
        .collect()
}

fn only_fold_match(names: &[OsString], name: &OsStr) -> Option<OsString> {
    let key = fold(name);
    let mut matches = names.iter().filter(|listed| fold(listed) == key);
    matches.next().filter(|_| matches.next().is_none()).cloned()
}

fn as_given(path: &Path) -> Option<OsString> {
    std::fs::symlink_metadata(lookup_form(path))
        .ok()
        .and(path.file_name())
        .map(OsStr::to_os_string)
}

#[cfg(target_vendor = "apple")]
fn lists_as_looked_up(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: statfs is plain old data, for which all zeroes is valid.
    let mut volume: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_dir` is NUL-terminated and `volume` outlives the call.
    if unsafe { libc::statfs(c_dir.as_ptr(), &mut volume) } != 0 {
        return false;
    }
    // SAFETY: the kernel NUL-terminates f_fstypename.
    let kind = unsafe { std::ffi::CStr::from_ptr(volume.f_fstypename.as_ptr()) };
    matches!(kind.to_bytes(), b"apfs" | b"hfs")
}

#[cfg(not(target_vendor = "apple"))]
fn lists_as_looked_up(_dir: &Path) -> bool {
    true
}

#[cfg(target_vendor = "apple")]
fn volume_name(path: &Path) -> Option<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::MetadataExt;
    let given = path.file_name()?;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: attrlist is plain old data, for which all zeroes is valid.
    let mut request: libc::attrlist = unsafe { std::mem::zeroed() };
    request.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    request.commonattr = libc::ATTR_CMN_NAME | libc::ATTR_CMN_OBJTYPE;
    let mut reply = [0u32; 260];
    // SAFETY: both pointers name live buffers of the sizes passed; the kernel writes at most size_of_val(&reply).
    let failed = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&raw mut request).cast(),
            reply.as_mut_ptr().cast(),
            std::mem::size_of_val(&reply),
            libc::FSOPT_NOFOLLOW,
        )
    } != 0;
    if failed {
        return as_given(path);
    }
    // WHY: APFS answers a symlink's lookup with the name of its first hard link, wherever that is.
    if reply[3] == VLNK && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.nlink() > 1) {
        return listed_as(path);
    }
    let bytes: Vec<u8> = reply.iter().flat_map(|word| word.to_ne_bytes()).collect();
    // WHY: the reply is a length word, an attrreference_t whose offset counts from the reference itself, then the type.
    let name = usize::try_from(reply[1] as i32)
        .ok()
        .zip(
            usize::try_from(reply[2])
                .ok()
                .and_then(|len| len.checked_sub(1)),
        )
        .and_then(|(offset, len)| bytes.get(4 + offset..4 + offset + len))
        .map(|name| OsString::from_vec(name.to_vec()));
    let identity = |path: &Path| {
        std::fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    };
    // WHY: a mount point answers with its volume's name, not the name its parent lists.
    match name {
        Some(name) if name == given => Some(name),
        Some(name)
            if path.parent().is_some_and(|dir| {
                identity(&dir.join(&name)).is_some_and(|id| identity(path) == Some(id))
            }) =>
        {
            Some(name)
        }
        _ => as_given(path),
    }
}

// WHY: `enum vtype` in <sys/vnode.h>, which libc does not export.
#[cfg(target_vendor = "apple")]
const VLNK: u32 = 5;

#[cfg(target_vendor = "apple")]
fn listed_as(path: &Path) -> Option<OsString> {
    let given = path.file_name()?;
    let names = list(path.parent()?);
    names
        .iter()
        .find(|name| *name == given)
        .cloned()
        .or_else(|| only_fold_match(&names, given))
        .or_else(|| as_given(path))
}

#[cfg(windows)]
fn volume_name(path: &Path) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, WIN32_FIND_DATAW,
    };
    let wide: Vec<u16> = lookup_form(path)
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // WHY: FindFirstFileExW reads `*?<>"` as a pattern.
    if wide
        .strip_prefix(VERBATIM.encode_utf16().collect::<Vec<_>>().as_slice())
        .unwrap_or(&wide)
        .iter()
        .any(|c| matches!(c, 0x22 | 0x2A | 0x3C | 0x3E | 0x3F))
    {
        return as_given(path);
    }
    // SAFETY: WIN32_FIND_DATAW is plain old data, for which all zeroes is valid.
    let mut found: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `wide` is NUL-terminated and `found` outlives the call.
    let handle = unsafe {
        FindFirstFileExW(
            wide.as_ptr(),
            FindExInfoBasic,
            (&raw mut found).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return as_given(path);
    }
    // SAFETY: `handle` came from a successful FindFirstFileExW and is closed once.
    unsafe { FindClose(handle) };
    let len = found
        .cFileName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(found.cFileName.len());
    Some(OsString::from_wide(&found.cFileName[..len]))
}

#[cfg(windows)]
const VERBATIM: &str = r"\\?\";

// WHY: without a `\\?\` prefix Windows drops a trailing space or dot from a path's last name, and fails past
// MAX_PATH; the prefix also stops it turning `/` into `\` or resolving `..`.
#[cfg(windows)]
pub(super) fn lookup_form(path: &Path) -> std::borrow::Cow<'_, Path> {
    let Some(given) = path.to_str().filter(|given| !given.starts_with(VERBATIM)) else {
        return path.into();
    };
    let parts: Vec<&str> = given.split(['\\', '/']).collect();
    let relative = parts.iter().any(|part| matches!(*part, "." | ".."));
    let names = |from: usize| {
        parts[from..]
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\\")
    };
    let verbatim = match parts.as_slice() {
        _ if relative => None,
        [drive, _, ..] if drive.len() == 2 && drive.ends_with(':') => {
            Some(format!("{drive}\\{}", names(1)))
        }
        ["", "", server, _, ..] if !server.is_empty() => Some(format!("UNC\\{}", names(2))),
        _ => None,
    };
    verbatim.map_or(path.into(), |rest| {
        PathBuf::from(format!("{VERBATIM}{rest}")).into()
    })
}

#[cfg(not(windows))]
pub(super) fn lookup_form(path: &Path) -> std::borrow::Cow<'_, Path> {
    path.into()
}

#[cfg(not(any(target_vendor = "apple", windows)))]
fn volume_name(path: &Path) -> Option<OsString> {
    as_given(path)
}
