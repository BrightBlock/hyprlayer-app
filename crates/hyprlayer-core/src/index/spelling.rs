use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(super) const NAMES_IGNORE_CASE: bool = cfg!(any(target_vendor = "apple", windows));

const MAX_LEARNED: usize = 65_536;

type Listing = HashMap<String, Vec<OsString>>;

// WHY: a volume lists a name in a form that depends only on the name it answers lookups with, so a learned pair stays
// true while the volume answers with that name.
#[derive(Debug, Default)]
pub(super) struct Listings(Mutex<HashMap<PathBuf, OsString>>);

impl Listings {
    fn get(&self, answered: &Path) -> Option<OsString> {
        self.lock().get(answered).cloned()
    }

    fn learn(&self, answered: PathBuf, listed: OsString) {
        let mut learned = self.lock();
        if learned.len() >= MAX_LEARNED {
            learned.clear();
        }
        learned.insert(answered, listed);
    }

    pub(super) fn forget(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, OsString>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// WHY: where names ignore case, every spelling of a path opens the same file; only the volume says which is on disk.
pub(super) struct Spellings<'a> {
    dirs: HashMap<PathBuf, bool>,
    listings: HashMap<PathBuf, Listing>,
    learned: &'a Listings,
    verify_single: bool,
}

impl<'a> Spellings<'a> {
    pub(super) fn new(learned: &'a Listings) -> Self {
        Self {
            dirs: HashMap::new(),
            listings: HashMap::new(),
            learned,
            verify_single: true,
        }
    }

    // WHY: a sweep asks about every doc and learns nothing, so one compose-alike match is taken without asking the volume.
    pub(super) fn sweeping(learned: &'a Listings) -> Self {
        Self {
            verify_single: false,
            ..Self::new(learned)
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
        let dir = path.parent()?;
        match volume_name(path)? {
            // WHY: an FSKit volume (exFAT, FAT) lists a non-ASCII name in another Unicode form than lookups return, and
            // a scan takes its ids from listings; APFS and HFS+ list what lookups return.
            Answer::Named(name)
                if name.to_str().is_some_and(str::is_ascii) || lists_as_looked_up(dir) =>
            {
                Some(name)
            }
            Answer::Named(name) => Some(self.listed(dir, &name).unwrap_or(name)),
            Answer::Unnamed => self.listed_as(path),
        }
    }

    fn listed(&mut self, dir: &Path, name: &OsStr) -> Option<OsString> {
        let answered = dir.join(name);
        if let Some(known) = self.learned.get(&answered) {
            return Some(known);
        }
        if !self.verify_single
            && let [only] = self.alike(dir, name).as_slice()
        {
            return Some(only.clone());
        }
        // WHY: a listing read earlier in a batch can predate a rename, so a miss reads the folder again.
        let found = self.answering(dir, name).or_else(|| {
            self.listings.remove(dir);
            self.answering(dir, name)
        });
        match found {
            Some(found) => {
                self.learned.learn(answered, found.clone());
                Some(found)
            }
            None => match self.twins(dir, name).as_slice() {
                [only] => Some(only.clone()),
                _ => None,
            },
        }
    }

    // WHY: distinct names can compose alike (U+F900 and U+8C48), so only the volume's answer names the listed one.
    fn answering(&mut self, dir: &Path, name: &OsStr) -> Option<OsString> {
        self.alike(dir, name)
            .into_iter()
            .find(|twin| looked_up(&dir.join(twin)).as_deref() == Some(name))
    }

    fn alike(&mut self, dir: &Path, name: &OsStr) -> Vec<OsString> {
        let composed = nfc(&name.to_string_lossy());
        self.twins(dir, name)
            .into_iter()
            .filter(|twin| nfc(&twin.to_string_lossy()) == composed)
            .collect()
    }

    fn twins(&mut self, dir: &Path, name: &OsStr) -> Vec<OsString> {
        self.listing(dir)
            .get(&fold(name))
            .cloned()
            .unwrap_or_default()
    }

    fn listed_as(&mut self, path: &Path) -> Option<OsString> {
        let given = path.file_name()?;
        let twins = self
            .listing(path.parent()?)
            .get(&fold(given))
            .cloned()
            .unwrap_or_default();
        twins
            .iter()
            .find(|twin| *twin == given)
            .or(match twins.as_slice() {
                [only] => Some(only),
                _ => None,
            })
            .cloned()
            .or_else(|| as_given(path))
    }

    fn listing(&mut self, dir: &Path) -> &Listing {
        self.listings
            .entry(dir.to_path_buf())
            .or_insert_with(|| read_listing(dir))
    }
}

// WHY: only APFS needs `Unnamed`, for a symlink whose lookup answers with another link's name.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
enum Answer {
    Named(OsString),
    Unnamed,
}

pub(super) fn fold(name: &OsStr) -> String {
    nfc(&name.to_string_lossy().to_lowercase())
}

fn nfc(name: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(name)
        .into_owned()
}

fn read_listing(dir: &Path) -> Listing {
    std::fs::read_dir(lookup_form(dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name())
        .fold(Listing::new(), |mut listing, name| {
            listing.entry(fold(&name)).or_default().push(name);
            listing
        })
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
fn volume_name(path: &Path) -> Option<Answer> {
    use std::os::unix::fs::MetadataExt;
    let given = path.file_name()?;
    let Some((name, kind)) = attr_name(path) else {
        return as_given(path).map(Answer::Named);
    };
    // WHY: APFS answers a symlink's lookup with the name of its first hard link, wherever that is.
    if kind == VLNK && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.nlink() > 1) {
        return Some(Answer::Unnamed);
    }
    let identity = |path: &Path| {
        std::fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    };
    // WHY: a mount point answers with its volume's name, not the name its parent lists.
    match name {
        name if name == given => Some(Answer::Named(name)),
        name if path.parent().is_some_and(|dir| {
            identity(&dir.join(&name)).is_some_and(|id| identity(path) == Some(id))
        }) =>
        {
            Some(Answer::Named(name))
        }
        _ => as_given(path).map(Answer::Named),
    }
}

#[cfg(target_vendor = "apple")]
fn looked_up(path: &Path) -> Option<OsString> {
    attr_name(path).map(|(name, _)| name)
}

#[cfg(target_vendor = "apple")]
fn attr_name(path: &Path) -> Option<(OsString, u32)> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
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
        return None;
    }
    let bytes: Vec<u8> = reply.iter().flat_map(|word| word.to_ne_bytes()).collect();
    // WHY: the reply is a length word, an attrreference_t whose offset counts from the reference itself, then the type.
    let offset = usize::try_from(reply[1] as i32).ok()?;
    let len = usize::try_from(reply[2]).ok()?.checked_sub(1)?;
    let name = bytes.get(4 + offset..4 + offset + len)?;
    Some((OsString::from_vec(name.to_vec()), reply[3]))
}

// WHY: `enum vtype` in <sys/vnode.h>, which libc does not export.
#[cfg(target_vendor = "apple")]
const VLNK: u32 = 5;

#[cfg(windows)]
fn volume_name(path: &Path) -> Option<Answer> {
    looked_up(path)
        .or_else(|| as_given(path))
        .map(Answer::Named)
}

#[cfg(windows)]
fn looked_up(path: &Path) -> Option<OsString> {
    let form = lookup_form(path);
    // WHY: a plain path to a name with a trailing space opens the name without it, as main resolved it; a dotted name
    // is a folder, which only its own form names.
    let plain_too = form != path && !ends_in_dot(path);
    found_name(&form).or_else(|| plain_too.then(|| found_name(path)).flatten())
}

#[cfg(windows)]
fn ends_in_dot(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with('.'))
}

#[cfg(windows)]
fn found_name(path: &Path) -> Option<OsString> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, WIN32_FIND_DATAW,
    };
    // WHY: FindFirstFileExW reads `*?<>"` as a pattern.
    let given = path.to_string_lossy();
    if unprefixed(&given).contains(['"', '*', '<', '>', '?']) {
        return None;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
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
        return None;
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
fn parts(given: &str) -> Vec<&str> {
    given.split(['\\', '/']).collect()
}

#[cfg(windows)]
fn unprefixed(given: &str) -> &str {
    match parts(given).as_slice() {
        ["", "", "?" | ".", ..] | ["", "??", ..] => given.get(4..).unwrap_or(""),
        _ => given,
    }
}

// WHY: Windows passes a `\\?\` or `\??\` path to the volume as it is, so only those read names unchanged.
#[cfg(windows)]
pub(super) fn is_verbatim(given: &str) -> bool {
    given.starts_with(r"\\?\") || given.starts_with(r"\??\")
}

#[cfg(not(windows))]
pub(super) fn is_verbatim(_given: &str) -> bool {
    false
}

// WHY: Windows drops trailing spaces and dots from a plain path's last name, though a folder's children open `tw2..`
// as written, and fails past MAX_PATH; only those paths take the `\\?\` form, as a folder.
#[cfg(windows)]
pub(super) fn lookup_form(path: &Path) -> std::borrow::Cow<'_, Path> {
    let needs_verbatim = path.to_str().is_some_and(|given| {
        let rewritten = parts(unprefixed(given))
            .last()
            .is_some_and(|last| last.ends_with([' ', '.']));
        rewritten || given.encode_utf16().count() >= 260
    });
    match needs_verbatim {
        true => walk_form(path),
        false => path.into(),
    }
}

// WHY: only a `\\?\` start keeps its children's trailing spaces; its own names are first normalised by Windows itself
// (GetFullPathNameW, as a folder) so they match what a plain path to them opens.
#[cfg(windows)]
pub(super) fn walk_form(path: &Path) -> std::borrow::Cow<'_, Path> {
    let Some(given) = path.to_str().filter(|given| !is_verbatim(given)) else {
        return path.into();
    };
    // WHY: a bare `X:` names the current folder on X:, which a separator after it would turn into the drive's root.
    let folder = match given.ends_with(':') {
        true => given.to_string(),
        false => format!("{given}\\"),
    };
    let verbatim = std::path::absolute(folder).ok().and_then(|full| {
        let full = full.to_str()?;
        let rest = if let Some(rest) = full
            .strip_prefix(r"\\?\")
            .or_else(|| full.strip_prefix(r"\\.\"))
        {
            let rest = rest.trim_end_matches('\\');
            (!rest.is_empty()).then(|| rest.to_string())?
        } else if let Some(unc) = full.strip_prefix(r"\\") {
            let unc = unc.trim_end_matches('\\');
            (!unc.is_empty()).then(|| format!(r"UNC\{unc}"))?
        } else {
            let rest = full.trim_end_matches('\\');
            (rest.as_bytes().get(1) == Some(&b':')).then(|| rest.to_string())?
        };
        Some(match rest.contains('\\') {
            true => format!(r"\\?\{rest}"),
            false => format!(r"\\?\{rest}\"),
        })
    });
    verbatim.map_or(path.into(), |verbatim| PathBuf::from(verbatim).into())
}

// WHY: a plain path to a folder whose name Windows rewrites (`dtwin.` opens `dtwin`) reads another folder.
#[cfg(windows)]
pub(super) fn plain_opens(name: &str) -> bool {
    let folder = format!(r"C:\{name}\");
    !name.ends_with('.')
        || std::path::absolute(&folder).is_ok_and(|full| full.as_os_str() == OsStr::new(&folder))
}

#[cfg(not(windows))]
pub(super) fn plain_opens(_name: &str) -> bool {
    true
}

#[cfg(not(windows))]
pub(super) fn walk_form(path: &Path) -> std::borrow::Cow<'_, Path> {
    path.into()
}

#[cfg(not(windows))]
pub(super) fn lookup_form(path: &Path) -> std::borrow::Cow<'_, Path> {
    path.into()
}

#[cfg(not(any(target_vendor = "apple", windows)))]
fn volume_name(path: &Path) -> Option<Answer> {
    as_given(path).map(Answer::Named)
}

#[cfg(not(any(target_vendor = "apple", windows)))]
fn looked_up(path: &Path) -> Option<OsString> {
    as_given(path)
}
