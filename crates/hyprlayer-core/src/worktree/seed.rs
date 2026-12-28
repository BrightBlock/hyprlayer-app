use std::collections::HashSet;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedReport {
    pub copied: Vec<String>,
    pub missing: Vec<String>,
    pub errors: Vec<SeedError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedError {
    pub entry: String,
    pub message: String,
}

const MAX_VISITED: usize = 50_000;

fn is_glob(p: &str) -> bool {
    p.contains(['*', '?', '[', '{'])
}

fn safe_rel(rel: &str) -> Option<&Path> {
    let p = Path::new(rel);
    crate::gitops::is_confined(p).then_some(p)
}

fn normalize_rel(rel: &Path) -> PathBuf {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

fn nfc(name: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(name)
        .into_owned()
}

fn nfc_key(rel: &Path) -> Vec<String> {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(nfc(&name.to_string_lossy())),
            _ => None,
        })
        .collect()
}

fn folded_key(rel: &Path) -> Vec<String> {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(nfc(&name.to_string_lossy().to_lowercase())),
            _ => None,
        })
        .collect()
}

fn folds_case(worktree: &Path) -> bool {
    std::fs::symlink_metadata(worktree.join(".GIT")).is_ok()
}

struct TrackedSet {
    exact: HashSet<PathBuf>,
    nfc: HashSet<Vec<String>>,
    folded: Option<HashSet<Vec<String>>>,
}

impl TrackedSet {
    fn new(worktree: &Path, tracked: &HashSet<PathBuf>) -> Self {
        let exact: HashSet<PathBuf> = tracked.iter().map(|p| normalize_rel(p)).collect();
        let nfc = exact.iter().map(|p| nfc_key(p)).collect();
        let folded = folds_case(worktree)
            .then(|| exact.iter().map(|p| folded_key(p)).collect::<HashSet<_>>());
        Self { exact, nfc, folded }
    }

    fn contains_or_ancestor(&self, rel: &Path) -> bool {
        rel.ancestors()
            .filter(|path| !path.as_os_str().is_empty())
            .any(|path| {
                self.exact.contains(path)
                    || self.nfc.contains(&nfc_key(path))
                    || self
                        .folded
                        .as_ref()
                        .is_some_and(|folded| folded.contains(&folded_key(path)))
            })
    }
}

struct Seen {
    folds: bool,
    exact: HashSet<PathBuf>,
    folded: HashSet<Vec<String>>,
}

impl Seen {
    fn new(folds: bool) -> Self {
        Self {
            folds,
            exact: HashSet::new(),
            folded: HashSet::new(),
        }
    }

    fn record(&mut self, rel: &Path) -> bool {
        if self.folds {
            self.folded.insert(folded_key(rel))
        } else {
            self.exact.insert(rel.to_path_buf())
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Existing {
    Refuse,
    OverwritePlain,
}

struct Into<'a> {
    worktree: &'a Path,
    tracked: TrackedSet,
    existing: Existing,
    seen: Seen,
}

impl<'a> Into<'a> {
    fn new(worktree: &'a Path, tracked: &HashSet<PathBuf>, existing: Existing) -> Self {
        let tracked = TrackedSet::new(worktree, tracked);
        let seen = Seen::new(tracked.folded.is_some());
        Self {
            worktree,
            tracked,
            existing,
            seen,
        }
    }

    fn copy(&mut self, src: &Path, rel: &Path) -> std::io::Result<bool> {
        let rel = normalize_rel(rel);
        if rel.as_os_str().is_empty() || !crate::gitops::is_confined(&rel) {
            return Err(std::io::Error::other("unsafe or absolute path"));
        }
        if !self.seen.record(&rel) {
            return Ok(false);
        }
        if self.tracked.contains_or_ancestor(&rel) {
            return Err(std::io::Error::other("file is tracked by git"));
        }
        let mut src_file = File::open(src)?;
        let src_meta = src_file.metadata()?;
        if !src_meta.is_file() {
            return Err(std::io::Error::other("source is not a regular file"));
        }
        let (mut dst_file, _guard) =
            confined::open_for_write(self.worktree, &rel, self.existing, &self.tracked)?;
        std::io::copy(&mut src_file, &mut dst_file)?;
        dst_file.set_permissions(src_meta.permissions())?;
        Ok(true)
    }
}

pub(super) fn open_real_dir(path: &Path) -> std::io::Result<File> {
    confined::open_real_dir(path)
}

pub(super) fn is_tracked(worktree: &Path, rel: &Path) -> std::io::Result<bool> {
    let tracked = read_tracked(worktree)?;
    let set = TrackedSet::new(worktree, &tracked);
    Ok(set.contains_or_ancestor(&normalize_rel(rel)))
}

fn read_tracked(worktree: &Path) -> std::io::Result<HashSet<PathBuf>> {
    match git2_tracked(worktree) {
        Ok(paths) => Ok(paths),
        Err(git2_err) => git_cli_tracked(worktree)
            .map_err(|cli_err| std::io::Error::other(format!("{git2_err}; {cli_err}"))),
    }
}

fn git2_tracked(worktree: &Path) -> std::result::Result<HashSet<PathBuf>, git2::Error> {
    let repo = git2::Repository::open(worktree)?;
    let index = repo.index()?;
    let paths = index
        .iter()
        .filter_map(|entry| index_entry_path(&entry.path))
        .collect();
    Ok(paths)
}

#[cfg(unix)]
fn index_entry_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn index_entry_path(bytes: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn git_cli_tracked(worktree: &Path) -> std::io::Result<HashSet<PathBuf>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["ls-files", "-z"])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter_map(index_entry_path)
        .collect())
}

fn copy_tree(repo: &Path, into: &mut Into<'_>, dir_rel: &Path, report: &mut SeedReport) {
    let src_dir = repo.join(dir_rel);
    let walker = walkdir::WalkDir::new(&src_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() > 0
                && e.file_type().is_dir()
                && let Some(name) = e.file_name().to_str()
                && (name == ".git" || name == ".hyprlayer")
            {
                return false;
            }
            true
        });

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                report.errors.push(SeedError {
                    entry: dir_rel.display().to_string(),
                    message: e.to_string(),
                });
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }

        let file_rel = match entry.path().strip_prefix(repo) {
            Ok(r) => r.to_path_buf(),
            Err(_) => continue,
        };
        match into.copy(entry.path(), &file_rel) {
            Ok(true) => report.copied.push(file_rel.display().to_string()),
            Ok(false) => {}
            Err(e) => report.errors.push(SeedError {
                entry: file_rel.display().to_string(),
                message: e.to_string(),
            }),
        }
    }
}

pub fn seed_worktree(repo: &Path, worktree: &Path, patterns: &[String]) -> SeedReport {
    if patterns.is_empty() {
        return SeedReport::default();
    }
    let tracked = match read_tracked(worktree) {
        Ok(tracked) => tracked,
        Err(e) => {
            return SeedReport {
                errors: vec![SeedError {
                    entry: String::new(),
                    message: format!("could not list tracked files: {e}"),
                }],
                ..SeedReport::default()
            };
        }
    };
    let into = Into::new(worktree, &tracked, Existing::Refuse);
    run(repo, Some(into), patterns)
}

pub fn seed_untracked(
    repo: &Path,
    worktree: &Path,
    patterns: &[String],
    tracked: &HashSet<PathBuf>,
) -> SeedReport {
    let into = Into::new(worktree, tracked, Existing::OverwritePlain);
    run(repo, Some(into), patterns)
}

pub fn check_worktree_patterns(repo: &Path, patterns: &[String]) -> SeedReport {
    run(repo, None, patterns)
}

fn run(repo: &Path, mut dst: Option<Into<'_>>, patterns: &[String]) -> SeedReport {
    let mut report = SeedReport::default();
    if patterns.is_empty() {
        return report;
    }

    let (literals, glob_pats): (Vec<&str>, Vec<&str>) = patterns
        .iter()
        .map(String::as_str)
        .partition(|p| !is_glob(p));

    for lit in &literals {
        match safe_rel(lit) {
            None => report.errors.push(SeedError {
                entry: lit.to_string(),
                message: "unsafe or absolute path".into(),
            }),
            Some(rel) => {
                let src = repo.join(rel);
                match src.symlink_metadata() {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        report.missing.push(lit.to_string());
                    }
                    Err(e) => report.errors.push(SeedError {
                        entry: lit.to_string(),
                        message: e.to_string(),
                    }),
                    Ok(meta) if meta.is_dir() => match dst.as_mut() {
                        Some(into) => copy_tree(repo, into, rel, &mut report),
                        None => report.copied.push(lit.to_string()),
                    },
                    Ok(_) => match dst.as_mut() {
                        Some(into) => match into.copy(&src, rel) {
                            Ok(true) => report.copied.push(lit.to_string()),
                            Ok(false) => {}
                            Err(e) => report.errors.push(SeedError {
                                entry: lit.to_string(),
                                message: e.to_string(),
                            }),
                        },
                        None => report.copied.push(lit.to_string()),
                    },
                }
            }
        }
    }

    if glob_pats.is_empty() {
        return report;
    }

    struct GlobEntry {
        pattern: String,
        matcher: globset::GlobMatcher,
        hit: bool,
    }

    let mut matchers: Vec<GlobEntry> = Vec::new();
    for pat in &glob_pats {
        match globset::Glob::new(pat) {
            Ok(g) => matchers.push(GlobEntry {
                pattern: pat.to_string(),
                matcher: g.compile_matcher(),
                hit: false,
            }),
            Err(e) => report.errors.push(SeedError {
                entry: pat.to_string(),
                message: e.to_string(),
            }),
        }
    }

    let walker = walkdir::WalkDir::new(repo)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() > 0
                && e.file_type().is_dir()
                && let Some(name) = e.file_name().to_str()
                && (name == ".git" || name == ".hyprlayer")
            {
                return false;
            }
            true
        });

    for (idx, entry) in walker.enumerate() {
        if idx >= MAX_VISITED {
            tracing::warn!("worktree seed: glob walk truncated at {MAX_VISITED} entries");
            break;
        }
        if dst.is_none() && matchers.iter().all(|ge| ge.hit) {
            break;
        }

        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        if !entry.file_type().is_file() {
            continue;
        }

        let file_rel: PathBuf = match entry.path().strip_prefix(repo) {
            Ok(r) => r.to_path_buf(),
            Err(_) => continue,
        };

        let mut already_copied = false;
        for ge in matchers.iter_mut() {
            if ge.matcher.is_match(&file_rel) {
                ge.hit = true;
                if let Some(into) = dst.as_mut()
                    && !already_copied
                {
                    let rel_str = file_rel.display().to_string();
                    match into.copy(entry.path(), &file_rel) {
                        Ok(copied) => {
                            report.copied.extend(copied.then_some(rel_str));
                            already_copied = true;
                        }
                        Err(e) => {
                            report.errors.push(SeedError {
                                entry: rel_str,
                                message: e.to_string(),
                            });
                            already_copied = true;
                        }
                    }
                }
            }
        }
    }

    for ge in &matchers {
        if !ge.hit {
            report.missing.push(ge.pattern.clone());
        }
    }

    report
}

#[cfg(unix)]
mod confined {
    use std::ffi::{CString, OsStr};
    use std::fs::File;
    use std::io::{self, ErrorKind};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path};

    use super::{Existing, TrackedSet};

    pub(super) struct Guard;

    pub(super) fn open_real_dir(path: &Path) -> io::Result<File> {
        open_dir_fd(path).map(File::from)
    }

    pub(super) fn open_for_write(
        worktree: &Path,
        rel: &Path,
        existing: Existing,
        _tracked: &TrackedSet,
    ) -> io::Result<(File, Guard)> {
        let mut dir = open_dir_fd(worktree)?;
        let components: Vec<&OsStr> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        let (file_name, parents) = components
            .split_last()
            .ok_or_else(|| io::Error::other("empty destination path"))?;
        for parent in parents {
            dir = open_or_create_dir(&dir, parent)?;
        }
        let file = open_leaf(&dir, file_name, existing)?;
        Ok((file, Guard))
    }

    fn to_cstring(s: &OsStr) -> io::Result<CString> {
        CString::new(s.as_bytes()).map_err(|_| io::Error::other("path contains a NUL byte"))
    }

    fn open_dir_fd(path: &Path) -> io::Result<OwnedFd> {
        let c_path = to_cstring(path.as_os_str())?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `c_path` is a NUL-terminated C string that outlives the call.
        let fd = unsafe { libc::open(c_path.as_ptr(), flags) };
        if fd < 0 {
            return Err(map_root_error(path, io::Error::last_os_error()));
        }
        // SAFETY: `open` returned a valid owned file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn open_dir_at(parent: &OwnedFd, name: &CString) -> io::Result<OwnedFd> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent` is an open directory fd and `name` is a NUL-terminated C string.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a valid owned file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn open_or_create_dir(parent: &OwnedFd, name: &OsStr) -> io::Result<OwnedFd> {
        let c_name = to_cstring(name)?;
        match open_dir_at(parent, &c_name) {
            Ok(fd) => Ok(fd),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // SAFETY: `parent` is an open directory fd and `c_name` is a NUL-terminated C string.
                let made = unsafe { libc::mkdirat(parent.as_raw_fd(), c_name.as_ptr(), 0o777) };
                if made < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() != ErrorKind::AlreadyExists {
                        return Err(err);
                    }
                }
                open_dir_at(parent, &c_name).map_err(|err| map_dir_error(parent, &c_name, err))
            }
            Err(e) => Err(map_dir_error(parent, &c_name, e)),
        }
    }

    fn open_exclusive(parent: &OwnedFd, name: &CString) -> io::Result<File> {
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent` is an open directory fd, `name` is NUL-terminated, and the variadic
        // mode argument is promoted to `libc::c_uint` when `O_CREAT` is set.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags,
                0o666 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a valid owned file descriptor.
        Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn lstat_at(parent: &OwnedFd, name: &CString) -> Option<libc::stat> {
        let mut stat = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `parent` is an open fd, `name` is NUL-terminated, and `stat` is a valid out pointer.
        let rc = unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        // SAFETY: `fstatat` initialized `stat` when `rc == 0`.
        (rc == 0).then(|| unsafe { stat.assume_init() })
    }

    fn open_leaf(parent: &OwnedFd, name: &OsStr, existing: Existing) -> io::Result<File> {
        let c_name = to_cstring(name)?;
        match open_exclusive(parent, &c_name) {
            Ok(file) => Ok(file),
            Err(e)
                if e.kind() == ErrorKind::AlreadyExists && existing == Existing::OverwritePlain =>
            {
                let Some(stat) = lstat_at(parent, &c_name) else {
                    return open_exclusive(parent, &c_name)
                        .map_err(|err| map_leaf_error(parent, &c_name, err));
                };
                match stat.st_mode & libc::S_IFMT {
                    libc::S_IFLNK => Err(io::Error::other("destination is a link")),
                    libc::S_IFREG => {
                        // SAFETY: `parent` is an open directory fd and `c_name` is NUL-terminated.
                        let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), c_name.as_ptr(), 0) };
                        if rc < 0 {
                            let err = io::Error::last_os_error();
                            if err.kind() != ErrorKind::NotFound {
                                return Err(err);
                            }
                        }
                        open_exclusive(parent, &c_name)
                            .map_err(|err| map_leaf_error(parent, &c_name, err))
                    }
                    _ => Err(io::Error::other("destination already exists")),
                }
            }
            Err(e) => Err(map_leaf_error(parent, &c_name, e)),
        }
    }

    fn is_link_at(parent: &OwnedFd, name: &CString) -> bool {
        lstat_at(parent, name).is_some_and(|stat| (stat.st_mode & libc::S_IFMT) == libc::S_IFLNK)
    }

    fn map_root_error(path: &Path, err: io::Error) -> io::Error {
        if err.raw_os_error() == Some(libc::ELOOP)
            || std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())
        {
            io::Error::other("destination path goes through a link")
        } else if err.raw_os_error() == Some(libc::ENOTDIR) {
            io::Error::other("destination parent is not a folder")
        } else {
            err
        }
    }

    fn map_dir_error(parent: &OwnedFd, name: &CString, err: io::Error) -> io::Error {
        if err.raw_os_error() == Some(libc::ELOOP) || is_link_at(parent, name) {
            io::Error::other("destination path goes through a link")
        } else if err.raw_os_error() == Some(libc::ENOTDIR) {
            io::Error::other("destination parent is not a folder")
        } else {
            err
        }
    }

    fn map_leaf_error(parent: &OwnedFd, name: &CString, err: io::Error) -> io::Error {
        if err.raw_os_error() == Some(libc::ELOOP) || is_link_at(parent, name) {
            io::Error::other("destination is a link")
        } else if err.kind() == ErrorKind::AlreadyExists {
            io::Error::other("destination already exists")
        } else {
            err
        }
    }
}

#[cfg(windows)]
mod confined {
    use std::ffi::{OsStr, OsString};
    use std::fs::{File, OpenOptions};
    use std::io::{self, ErrorKind};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, PathBuf};

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileAttributeTagInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
        VOLUME_NAME_DOS,
    };

    use super::{Existing, TrackedSet, normalize_rel};

    const NAME_SURROGATE_BIT: u32 = 0x2000_0000;

    pub(super) struct Guard {
        _held_dirs: Vec<File>,
    }

    pub(super) fn open_real_dir(path: &Path) -> io::Result<File> {
        let exact = exact_root(path)?;
        open_dir_handle(&exact)
    }

    pub(super) fn open_for_write(
        worktree: &Path,
        rel: &Path,
        existing: Existing,
        tracked: &TrackedSet,
    ) -> io::Result<(File, Guard)> {
        let root = exact_root(worktree)?;
        let mut held_dirs = Vec::new();
        held_dirs.push(open_dir_handle(&root)?);

        let components: Vec<&OsStr> = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .collect();
        let (file_name, parents) = components
            .split_last()
            .ok_or_else(|| io::Error::other("empty destination path"))?;

        let mut cur = root;
        for parent in parents {
            cur.push(parent);
            held_dirs.push(open_or_create_dir(&cur)?);
        }

        cur.push(file_name);
        let file = open_leaf(&cur, existing, &held_dirs[0], tracked)?;
        Ok((
            file,
            Guard {
                _held_dirs: held_dirs,
            },
        ))
    }

    fn exact_root(path: &Path) -> io::Result<PathBuf> {
        match path.parent().zip(path.file_name()) {
            Some((parent, name)) => Ok(std::fs::canonicalize(parent)?.join(name)),
            None => Ok(path.to_path_buf()),
        }
    }

    fn is_reparse_link(file: &File) -> io::Result<bool> {
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return Ok(false);
        }
        let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: `info` is a local of the size passed, and `file` stays open for the call.
        let read = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
            )
        };
        // WHY: fail closed if the reparse tag cannot be read; name-surrogate tags are symlinks and junctions.
        Ok(read == 0 || info.ReparseTag & NAME_SURROGATE_BIT != 0)
    }

    fn open_dir_handle(path: &Path) -> io::Result<File> {
        // WHY: omitting FILE_SHARE_DELETE stops another process swapping the folder for a link while held.
        let dir = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        if is_reparse_link(&dir)? {
            return Err(io::Error::other("destination path goes through a link"));
        }
        if !dir.metadata()?.is_dir() {
            return Err(io::Error::other("destination parent is not a folder"));
        }
        Ok(dir)
    }

    fn open_or_create_dir(path: &Path) -> io::Result<File> {
        match open_dir_handle(path) {
            Ok(dir) => Ok(dir),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                match std::fs::create_dir(path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
                open_dir_handle(path)
            }
            Err(e) => Err(e),
        }
    }

    fn is_link_path(path: &Path) -> bool {
        let opened = OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path);
        opened.is_ok_and(|f| is_reparse_link(&f).unwrap_or(true))
    }

    fn open_exclusive(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    fn map_leaf_error(path: &Path, err: io::Error) -> io::Error {
        if is_link_path(path) {
            io::Error::other("destination is a link")
        } else if err.kind() == ErrorKind::AlreadyExists {
            io::Error::other("destination already exists")
        } else {
            err
        }
    }

    fn final_path(file: &File) -> io::Result<PathBuf> {
        let mut buf = vec![0u16; 260];
        loop {
            // SAFETY: `file` stays open and `buf` has capacity `buf.len()` wide chars.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            };
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let len = len as usize;
            if len < buf.len() {
                return Ok(PathBuf::from(OsString::from_wide(&buf[..len])));
            }
            buf.resize(len, 0);
        }
    }

    fn verify_removable(
        existing_file: &File,
        root_dir: &File,
        tracked: &TrackedSet,
    ) -> io::Result<()> {
        let root_final = final_path(root_dir)
            .map_err(|e| io::Error::other(format!("could not resolve worktree path: {e}")))?;
        let file_final = final_path(existing_file)
            .map_err(|e| io::Error::other(format!("could not resolve destination path: {e}")))?;
        let Ok(real_rel) = file_final.strip_prefix(&root_final) else {
            return Err(io::Error::other("destination resolves outside worktree"));
        };
        let real_rel = normalize_rel(real_rel);
        if real_rel.as_os_str().is_empty() || tracked.contains_or_ancestor(&real_rel) {
            return Err(io::Error::other("file is tracked by git"));
        }
        Ok(())
    }

    fn open_leaf(
        path: &Path,
        existing: Existing,
        root_dir: &File,
        tracked: &TrackedSet,
    ) -> io::Result<File> {
        match open_exclusive(path) {
            Ok(file) => Ok(file),
            Err(e)
                if e.kind() == ErrorKind::AlreadyExists && existing == Existing::OverwritePlain =>
            {
                let existing_file = OpenOptions::new()
                    .access_mode(0)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                    .open(path);
                let existing_file = match existing_file {
                    Ok(file) => file,
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        return open_exclusive(path).map_err(|err| map_leaf_error(path, err));
                    }
                    Err(err) => return Err(err),
                };
                if is_reparse_link(&existing_file)? {
                    return Err(io::Error::other("destination is a link"));
                }
                if !existing_file.metadata()?.is_file() {
                    return Err(io::Error::other("destination already exists"));
                }
                verify_removable(&existing_file, root_dir, tracked)?;
                drop(existing_file);
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
                open_exclusive(path).map_err(|err| map_leaf_error(path, err))
            }
            Err(e) => Err(map_leaf_error(path, e)),
        }
    }
}
