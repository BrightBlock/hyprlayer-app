use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

pub(super) const NAMES_IGNORE_CASE: bool = cfg!(any(target_vendor = "apple", windows));

type Folded = HashMap<String, Option<OsString>>;

// WHY: where names ignore case, every spelling of a path opens the same file; only the volume says which is on disk.
#[derive(Default)]
pub(super) struct Spellings {
    dirs: HashMap<PathBuf, bool>,
    listings: HashMap<PathBuf, Folded>,
}

impl Spellings {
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
        let listing = self
            .listings
            .entry(dir.to_path_buf())
            .or_insert_with(|| folded_listing(dir));
        Some(listing.get(&fold(&name)).cloned().flatten().unwrap_or(name))
    }
}

pub(super) fn fold(name: &OsStr) -> String {
    let lower = name.to_string_lossy().to_lowercase();
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(&lower)
        .into_owned()
}

fn folded_listing(dir: &Path) -> Folded {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name())
        .fold(Folded::new(), |mut listing, name| {
            listing
                .entry(fold(&name))
                .and_modify(|only| *only = None)
                .or_insert(Some(name));
            listing
        })
}

fn as_given(path: &Path) -> Option<OsString> {
    std::fs::symlink_metadata(path)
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
    request.commonattr = libc::ATTR_CMN_NAME;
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
    let bytes: Vec<u8> = reply.iter().flat_map(|word| word.to_ne_bytes()).collect();
    // WHY: the reply is a length word, then an attrreference_t whose offset counts from the reference itself.
    let name = (!failed)
        .then(|| {
            let start = 4 + usize::try_from(reply[1] as i32).ok()?;
            let len = usize::try_from(reply[2]).ok()?.checked_sub(1)?;
            bytes.get(start..start + len).map(<[u8]>::to_vec)
        })
        .flatten()
        .map(OsString::from_vec);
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

#[cfg(windows)]
fn volume_name(path: &Path) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, WIN32_FIND_DATAW,
    };
    let given: Vec<u16> = path.as_os_str().encode_wide().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    // WHY: FindFirstFileExW reads `*?<>"` as a pattern.
    if given
        .strip_prefix(verbatim.as_slice())
        .unwrap_or(&given)
        .iter()
        .any(|c| matches!(c, 0x22 | 0x2A | 0x3C | 0x3E | 0x3F))
    {
        return as_given(path);
    }
    let Some(wide) = lookup_form(&given, &verbatim) else {
        return as_given(path);
    };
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

// WHY: past MAX_PATH the API needs a `\\?\` prefix, which also stops it turning `/` into `\`.
#[cfg(windows)]
fn lookup_form(given: &[u16], verbatim: &[u16]) -> Option<Vec<u16>> {
    let backslash = u16::from(b'\\');
    let is_separator = |c: u16| c == backslash || c == u16::from(b'/');
    let drive_path = given.get(1) == Some(&u16::from(b':'))
        && given.get(2).is_some_and(|&c| is_separator(c))
        && given
            .first()
            .is_some_and(|&c| u8::try_from(c).is_ok_and(|c| c.is_ascii_alphabetic()));
    let wide: Vec<u16> = if given.len() < 260 || given.starts_with(verbatim) {
        given.to_vec()
    } else if drive_path {
        verbatim
            .iter()
            .copied()
            .chain(
                given
                    .iter()
                    .map(|&c| if is_separator(c) { backslash } else { c }),
            )
            .collect()
    } else {
        return None;
    };
    Some(wide.into_iter().chain([0]).collect())
}

#[cfg(not(any(target_vendor = "apple", windows)))]
fn volume_name(path: &Path) -> Option<OsString> {
    as_given(path)
}
