use std::collections::BTreeSet;
use std::fs::{File, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use hyprlayer_models::SkillTarget;
use uuid::Uuid;

use super::layout::remove_any;

const PUBLISH_ATTEMPTS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Link,
    Copy,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Link => "link",
            Kind::Copy => "copy",
        }
    }
}

#[derive(Debug)]
pub struct Swap {
    record: Option<Record>,
    kind: Kind,
    pub tmp: PathBuf,
    pub old: PathBuf,
}

// WHY: the lock tells another server's sweep that this one is alive; the OS drops it when the server dies.
#[derive(Debug)]
struct Record {
    path: PathBuf,
    _lock: File,
}

impl Record {
    fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(journal) = self.path.parent() {
            let _ = std::fs::remove_dir(journal);
        }
    }
}

fn beside(link: &Path, kind: &str, id: Uuid) -> PathBuf {
    let name = link.file_name().unwrap_or_default().to_string_lossy();
    link.with_file_name(format!(".{name}.{kind}-{id}"))
}

fn swap(record: Option<Record>, kind: Kind, link: &Path, id: Uuid) -> Swap {
    Swap {
        record,
        kind,
        tmp: beside(link, "tmp", id),
        old: beside(link, "old", id),
    }
}

fn is(path: &Path, f: fn(&std::fs::Metadata) -> bool) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| f(&m))
}

fn is_symlink(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

fn write_synced(mut file: File, text: &str) -> std::io::Result<File> {
    match file.try_lock() {
        Ok(()) | Err(TryLockError::Error(_)) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "swap record locked by a concurrent sweep",
            ));
        }
    }
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(file)
}

// WHY: another server's sweep can remove a `.part` or empty journal before the lock lands; retrying
// with a fresh id leaves every stub untouched and avoids failing the repair.
fn swept_before_publish(part: &Path, error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::NotFound
    ) || (cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33)))
        || std::fs::symlink_metadata(part).is_err()
}

// windows: a directory can't be opened as a file to flush it.
#[cfg(unix)]
fn sync_dir(dir: &Path) {
    let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
}

#[cfg(windows)]
fn sync_dir(_dir: &Path) {}

fn prepare_journal(journal: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(journal) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} isn't a plain directory", journal.display()),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match std::fs::create_dir(journal) {
            Ok(()) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::AlreadyExists
                    && is(journal, std::fs::Metadata::is_dir) => {}
            Err(e) => return Err(e),
        },
        Err(e) => return Err(e),
    }
    Ok(())
}

fn publish_retry<T>(
    journal: &Path,
    mut build: impl FnMut(Uuid) -> (PathBuf, PathBuf, String, T),
) -> std::io::Result<(Record, T)> {
    for attempt in 0..PUBLISH_ATTEMPTS {
        prepare_journal(journal)?;
        let id = Uuid::new_v4();
        let (path, part, text, extra) = build(id);
        let file = match File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&part)
        {
            Ok(file) => file,
            // WHY: macOS APFS returns EINVAL (and other OSes ENOENT) when sweep removes the empty
            // journal dir concurrently with O_CREAT.
            Err(e)
                if attempt + 1 < PUBLISH_ATTEMPTS
                    && (e.kind() == std::io::ErrorKind::NotFound
                        || !is(journal, std::fs::Metadata::is_dir)) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        let result = write_synced(file, &text).and_then(|lock| {
            std::fs::rename(&part, &path)?;
            Ok(Record { path, _lock: lock })
        });
        match result {
            Ok(record) => {
                sync_dir(journal);
                return Ok((record, extra));
            }
            Err(error) => {
                let retry = attempt + 1 < PUBLISH_ATTEMPTS && swept_before_publish(&part, &error);
                if error.kind() != std::io::ErrorKind::WouldBlock {
                    let _ = std::fs::remove_file(&part);
                }
                if !retry {
                    return Err(error);
                }
            }
        }
    }
    unreachable!()
}

// WHY: publish a whole record before anything lands beside the link.
pub fn begin(
    journal: &Path,
    kind: Kind,
    side: SkillTarget,
    folder: &str,
    link: &Path,
) -> std::io::Result<Swap> {
    let text = format!("{} {folder} {}\n", side.as_str(), kind.as_str());
    let (record, id) = publish_retry(journal, |id| {
        (
            journal.join(id.to_string()),
            journal.join(format!("{id}.part")),
            text.clone(),
            id,
        )
    })?;
    Ok(swap(Some(record), kind, link, id))
}

pub struct LinkBatch {
    record: Record,
    swaps: Vec<Swap>,
}

impl LinkBatch {
    pub fn swaps(&self) -> &[Swap] {
        &self.swaps
    }

    pub fn settle(self) {
        if !self.swaps.iter().any(Swap::left) {
            self.record.remove();
        }
    }
}

// WHY: a single durable intent covers the entire repair before any temporary link is made,
// sharing the manifest's id so even a damaged manifest recovers every link by its filename id.
pub fn begin_links<'a>(
    journal: &Path,
    links: impl IntoIterator<Item = (SkillTarget, &'a str, &'a Path)>,
) -> std::io::Result<LinkBatch> {
    let entries: Vec<(SkillTarget, &'a str, &'a Path)> = links.into_iter().collect();
    let (record, swaps) = publish_retry(journal, |id| {
        use std::fmt::Write as _;
        let mut text = String::new();
        let swaps = entries
            .iter()
            .map(|&(side, folder, link)| {
                writeln!(text, "{id} {} {folder} link", side.as_str()).expect("write to a string");
                swap(None, Kind::Link, link, id)
            })
            .collect();
        (
            journal.join(format!("{id}.links")),
            journal.join(format!("{id}.links.part")),
            text,
            swaps,
        )
    })?;
    if let Some(parent) = journal.parent() {
        sync_dir(parent);
    }
    Ok(LinkBatch { record, swaps })
}

// WHY: an update still runs where the journal can't be written; a crash then leaves its leftovers
// beside the link, where nothing removes them.
pub fn begin_or_unrecorded(
    journal: Option<&Path>,
    kind: Kind,
    side: SkillTarget,
    folder: &str,
    link: &Path,
) -> Swap {
    journal
        .ok_or_else(|| std::io::Error::other("no journal for this checkout"))
        .and_then(|j| begin(j, kind, side, folder, link))
        .unwrap_or_else(|e| {
            tracing::warn!(
                "can't record a swap beside {}, so a crash would leave it: {e}",
                link.display()
            );
            swap(None, kind, link, Uuid::new_v4())
        })
}

fn parse_words(line: &str) -> Option<(SkillTarget, &str, Kind)> {
    let mut words = line.split(' ');
    let side = SkillTarget::parse(words.next()?)?;
    let folder = words
        .next()
        .filter(|f| crate::skills::is_valid_skill_name(f))?;
    let kind = match words.next()? {
        "link" => Kind::Link,
        "copy" => Kind::Copy,
        _ => return None,
    };
    words.next().is_none().then_some((side, folder, kind))
}

fn parse(text: &str) -> Option<(SkillTarget, &str, Kind)> {
    parse_words(text.strip_suffix('\n')?)
}

pub fn remove_symlink(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

fn remove_exact(path: &Path) {
    match is(path, is_symlink) {
        true => {
            let _ = remove_symlink(path);
        }
        false => remove_any(path),
    }
}

impl Swap {
    fn tmp_left(&self) -> bool {
        match self.kind {
            Kind::Link => is(&self.tmp, is_symlink),
            Kind::Copy => is(&self.tmp, |_| true),
        }
    }

    fn old_left(&self) -> bool {
        match self.kind {
            Kind::Link => is(&self.old, std::fs::Metadata::is_file),
            Kind::Copy => is(&self.old, |_| true),
        }
    }

    fn left(&self) -> bool {
        self.tmp_left() || self.old_left()
    }

    pub fn settle(&self) {
        if let Some(record) = self.record.as_ref().filter(|_| !self.left()) {
            record.remove();
        }
    }

    // WHY: a set-aside stub goes back only while its swap's temp link is still there and the link path is
    // empty, the one state in which the symlink never moved in; the temp link stays until the stub is back,
    // so a failed put-back is tried again by the next sweep.
    fn clear(&self, link: &Path) {
        match self.kind {
            Kind::Link => {
                let tmp_link = self.tmp_left();
                if self.old_left() {
                    if tmp_link && std::fs::symlink_metadata(link).is_err() {
                        if std::fs::rename(&self.old, link).is_err() {
                            return;
                        }
                    } else {
                        let _ = std::fs::remove_file(&self.old);
                    }
                }
                if tmp_link {
                    let _ = remove_symlink(&self.tmp);
                }
            }
            Kind::Copy => {
                if self.old_left() {
                    remove_exact(&self.old);
                }
                if self.tmp_left() {
                    remove_exact(&self.tmp);
                }
            }
        }
    }
}

// WHY: a record that doesn't parse still names its id, and only a swap of that id leaves
// `.<folder>.tmp-<id>` or `.<folder>.old-<id>` beside a link; if an existing link dir can't be
// listed, recovery is incomplete and the record stays for the next sweep.
fn recover_paths(id: Uuid, link_dirs: &[PathBuf]) -> (BTreeSet<PathBuf>, bool) {
    let ends = [format!(".tmp-{id}"), format!(".old-{id}")];
    let mut paths = BTreeSet::new();
    let mut incomplete = false;
    for dir in link_dirs {
        match std::fs::read_dir(dir) {
            Ok(entries) => {
                for e in entries.flatten() {
                    let Some(name) = e.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    let Some(folder) = ends
                        .iter()
                        .find_map(|end| name.strip_suffix(end.as_str()))
                        .and_then(|stem| stem.strip_prefix('.'))
                    else {
                        continue;
                    };
                    if crate::skills::is_valid_skill_name(folder) {
                        paths.insert(dir.join(folder));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) if std::fs::metadata(dir).is_ok_and(|m| !m.is_dir()) => {}
            Err(_) => incomplete = true,
        }
    }
    (paths, incomplete)
}

fn recover(id: Uuid, link_dirs: &[PathBuf]) -> (Vec<(Swap, PathBuf)>, bool) {
    let (paths, incomplete) = recover_paths(id, link_dirs);
    let swaps = paths
        .into_iter()
        .map(|link| {
            let probe = swap(None, Kind::Link, &link, id);
            let stub_swap = !is(&probe.tmp, std::fs::Metadata::is_dir)
                && !is(&probe.old, std::fs::Metadata::is_dir)
                && (is(&probe.old, std::fs::Metadata::is_file) || is(&probe.tmp, is_symlink));
            let kind = if stub_swap { Kind::Link } else { Kind::Copy };
            (swap(None, kind, &link, id), link)
        })
        .collect();
    (swaps, incomplete)
}

fn recover_links(id: Uuid, link_dirs: &[PathBuf]) -> (Vec<(Swap, PathBuf)>, bool) {
    let (paths, incomplete) = recover_paths(id, link_dirs);
    let swaps = paths
        .into_iter()
        .map(|link| (swap(None, Kind::Link, &link, id), link))
        .collect();
    (swaps, incomplete)
}

fn parse_link_line(
    line: &str,
    link_path: &impl Fn(SkillTarget, &str) -> PathBuf,
) -> Result<(Swap, PathBuf), Option<Uuid>> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let parts = trimmed.split_once(' ');
    let raw_id = parts.map_or(trimmed, |(first, _)| first);
    let Ok(line_id) = Uuid::parse_str(raw_id) else {
        return Err(None);
    };
    let parsed = parts
        .and_then(|(_, rest)| parse_words(rest))
        .and_then(|(side, folder, kind)| (kind == Kind::Link).then_some((side, folder)));
    match parsed {
        Some((side, folder)) => {
            let link = link_path(side, folder);
            Ok((swap(None, Kind::Link, &link, line_id), link))
        }
        None => Err(Some(line_id)),
    }
}

fn clear_links(
    record: &Path,
    id: Uuid,
    text: &str,
    link_path: &impl Fn(SkillTarget, &str) -> PathBuf,
    link_dirs: &[PathBuf],
) {
    let mut swaps = Vec::new();
    let mut recover_ids = BTreeSet::new();
    let mut damaged = false;
    for line in text.lines().filter(|l| !l.is_empty()) {
        match parse_link_line(line, link_path) {
            Ok(entry) => swaps.push(entry),
            Err(line_id) => {
                damaged = true;
                if let Some(rid) = line_id {
                    recover_ids.insert(rid);
                }
            }
        }
    }
    if damaged || swaps.is_empty() {
        recover_ids.insert(id);
    }
    let mut incomplete = false;
    for rid in recover_ids {
        let (found, partial) = recover_links(rid, link_dirs);
        incomplete |= partial;
        swaps.extend(found);
    }
    swaps.iter().for_each(|(swap, link)| swap.clear(link));
    if !incomplete && !swaps.iter().any(|(swap, _)| swap.left()) {
        let _ = std::fs::remove_file(record);
    }
}

pub fn sweep(
    journal: &Path,
    link_path: impl Fn(SkillTarget, &str) -> PathBuf,
    link_dirs: &[PathBuf],
) {
    if !is(journal, std::fs::Metadata::is_dir) {
        return;
    }
    let Ok(records) = std::fs::read_dir(journal) else {
        return;
    };
    for record in records.flatten() {
        let path = record.path();
        let Some(name) = record.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let (stem, part) = name
            .strip_suffix(".part")
            .map_or((name.as_str(), false), |stem| (stem, true));
        let (stem, batch) = stem
            .strip_suffix(".links")
            .map_or((stem, false), |id| (id, true));
        let Some(id) = Uuid::parse_str(stem)
            .ok()
            .filter(|id| id.to_string() == stem)
        else {
            continue;
        };
        if !is(&path, std::fs::Metadata::is_file) {
            continue;
        }
        let writable = File::options().read(true).write(true).open(&path);
        let read_only = writable.is_err();
        let Ok(mut file) = writable.or_else(|_| File::open(&path)) else {
            continue;
        };
        // WHY: NFS refuses to lock a read-only handle, so an error there can't tell a live record from a
        // dead one; on a writable handle it means the volume has no locks.
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::Error(_)) if !read_only => {}
            Err(_) => continue,
        }
        let text = (!part)
            .then(|| {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)
                    .ok()
                    .map(|_| String::from_utf8_lossy(&bytes).into_owned())
            })
            .flatten();
        if batch {
            if part {
                let _ = std::fs::remove_file(&path);
            } else if let Some(text) = text {
                clear_links(&path, id, &text, &link_path, link_dirs);
            }
            continue;
        }
        let (swaps, incomplete) = match text.and_then(|text| {
            parse(&text).map(|(side, folder, kind)| {
                let link = link_path(side, folder);
                vec![(swap(None, kind, &link, id), link)]
            })
        }) {
            Some(swaps) => (swaps, false),
            None => recover(id, link_dirs),
        };
        swaps.iter().for_each(|(swap, link)| swap.clear(link));
        if !incomplete && !swaps.iter().any(|(swap, _)| swap.left()) {
            let _ = std::fs::remove_file(&path);
        }
    }
    let _ = std::fs::remove_dir(journal);
}
