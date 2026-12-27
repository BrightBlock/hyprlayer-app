//! The remote host list and which one is active, at `<app_config_dir>/hosts.json`, not
//! `settings.json` (ADR-0009). Only desktops read it, since deciding which server to reach
//! is local; every desktop client of a profile may write it, so writes merge (`save`).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use hyprlayer_server::socket::profile_hash;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    /// The `ssh` destination, e.g. `buildbox` or `dev@buildbox.local`.
    pub destination: String,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HostsFile {
    pub hosts: Vec<Host>,
    /// The active host's `destination`, or `None` for the local server.
    pub active: Option<String>,
    /// With no active host, another profile's data dir on this machine whose
    /// running server to attach to in place of this app's own.
    pub local_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostsChange {
    Add(Host),
    Edit {
        destination: String,
        host: Host,
    },
    Remove(String),
    Reorder(Vec<String>),
    Switch {
        active: Option<String>,
        local_profile: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    Gone(String),
    Taken(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Saved(HostsFile),
    Refused { file: HostsFile, refused: Refused },
    Damaged,
}

pub fn diff(base: &HostsFile, next: &HostsFile) -> Vec<HostsChange> {
    let in_base = |d: &str| base.hosts.iter().any(|h| h.destination == d);
    let in_next = |d: &str| next.hosts.iter().any(|h| h.destination == d);
    let renames: Vec<(String, Host)> = base
        .hosts
        .iter()
        .zip(next.hosts.iter())
        .filter(|(b, n)| !in_next(&b.destination) && !in_base(&n.destination))
        .map(|(b, n)| (b.destination.clone(), n.clone()))
        .collect();
    let renamed_from = |d: &str| renames.iter().any(|(from, _)| from == d);
    let renamed_to = |d: &str| renames.iter().any(|(_, to)| to.destination == d);

    let removes = base
        .hosts
        .iter()
        .filter(|b| !in_next(&b.destination) && !renamed_from(&b.destination))
        .map(|b| HostsChange::Remove(b.destination.clone()));

    let label_edits = next.hosts.iter().filter_map(|n| {
        base.hosts
            .iter()
            .find(|b| b.destination == n.destination && *b != n)
            .map(|_| HostsChange::Edit {
                destination: n.destination.clone(),
                host: n.clone(),
            })
    });

    let rename_edits = renames.iter().map(|(from, to)| HostsChange::Edit {
        destination: from.clone(),
        host: to.clone(),
    });

    let adds = next
        .hosts
        .iter()
        .filter(|n| !in_base(&n.destination) && !renamed_to(&n.destination))
        .cloned()
        .map(HostsChange::Add);

    let base_order: Vec<&str> = base
        .hosts
        .iter()
        .filter_map(|b| {
            renames
                .iter()
                .find(|(from, _)| *from == b.destination)
                .map(|(_, to)| to.destination.as_str())
                .or_else(|| in_next(&b.destination).then_some(b.destination.as_str()))
        })
        .collect();
    let next_order: Vec<&str> = next
        .hosts
        .iter()
        .filter(|n| base_order.contains(&n.destination.as_str()))
        .map(|n| n.destination.as_str())
        .collect();
    let reorder = (base_order != next_order)
        .then(|| HostsChange::Reorder(next.hosts.iter().map(|h| h.destination.clone()).collect()));

    let active_dropped = base.active.as_deref().is_some_and(|a| !in_next(a));
    let switch = (base.active != next.active || base.local_profile != next.local_profile)
        .then(|| {
            let cleared_by_edit_or_remove =
                next.active.is_none() && next.local_profile == base.local_profile && active_dropped;
            (!cleared_by_edit_or_remove).then(|| HostsChange::Switch {
                active: next.active.clone(),
                local_profile: next.local_profile.clone(),
            })
        })
        .flatten();

    removes
        .chain(label_edits)
        .chain(rename_edits)
        .chain(adds)
        .chain(reorder)
        .chain(switch)
        .collect()
}

pub fn apply(file: &mut HostsFile, change: &HostsChange) -> Result<(), Refused> {
    let at = |destination: &str| file.hosts.iter().position(|h| h.destination == destination);
    match change {
        HostsChange::Add(host) => match at(&host.destination) {
            Some(i) if file.hosts[i] != *host => {
                return Err(Refused::Taken(host.destination.clone()));
            }
            Some(_) => {}
            None => file.hosts.push(host.clone()),
        },
        HostsChange::Edit { destination, host } => match at(destination) {
            Some(i) => {
                if host.destination != *destination {
                    if at(&host.destination).is_some() {
                        return Err(Refused::Taken(host.destination.clone()));
                    }
                    file.active = file.active.take().filter(|a| a != destination);
                }
                file.hosts[i] = host.clone();
            }
            None if host.destination != *destination
                && at(&host.destination).is_some_and(|i| file.hosts[i] == *host) => {}
            None => return Err(Refused::Gone(destination.clone())),
        },
        HostsChange::Remove(destination) => {
            file.hosts.retain(|h| h.destination != *destination);
            file.active = file.active.take().filter(|a| a != destination);
        }
        HostsChange::Reorder(order) => file.hosts.sort_by_key(|h| {
            order
                .iter()
                .position(|d| *d == h.destination)
                .unwrap_or(order.len())
        }),
        HostsChange::Switch {
            active: Some(destination),
            ..
        } => {
            at(destination).ok_or_else(|| Refused::Gone(destination.clone()))?;
            file.active = Some(destination.clone());
            file.local_profile = None;
        }
        HostsChange::Switch {
            active: None,
            local_profile,
        } => {
            file.active = None;
            file.local_profile = local_profile.clone();
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Own,
    /// Never spawned or evicted: it belongs to whoever started it.
    LocalProfile(PathBuf),
    Remote(Host),
}

impl Target {
    pub fn profile_id(&self) -> String {
        match self {
            Target::Own => LOCAL_PROFILE.to_string(),
            Target::LocalProfile(dir) => dir.display().to_string(),
            Target::Remote(host) => host.destination.clone(),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Target::Own => "this machine".to_string(),
            Target::LocalProfile(dir) => server_name(dir),
            Target::Remote(host) if !host.label.is_empty() => host.label.clone(),
            Target::Remote(host) => host.destination.clone(),
        }
    }
}

const ADJECTIVES: &[&str] = &[
    "amber", "bold", "brave", "bright", "calm", "clever", "cosmic", "crisp", "dapper", "eager",
    "frosty", "gentle", "golden", "happy", "jolly", "keen", "lively", "lucky", "mellow", "merry",
    "nimble", "noble", "plucky", "quiet", "rapid", "rustic", "silver", "snappy", "sunny", "swift",
    "tidy", "witty",
];

const ANIMALS: &[&str] = &[
    "badger", "beaver", "bison", "cougar", "crane", "dingo", "falcon", "ferret", "gecko", "heron",
    "ibis", "jackal", "koala", "lemur", "lynx", "marten", "moose", "narwhal", "ocelot", "otter",
    "owl", "panda", "puffin", "quokka", "raven", "seal", "sloth", "stoat", "tapir", "toucan",
    "walrus", "wombat",
];

pub fn server_name(data_dir: &Path) -> String {
    let hash = usize::from_str_radix(&profile_hash(data_dir), 16).unwrap_or_default();
    let adjective = ADJECTIVES[hash % ADJECTIVES.len()];
    let animal = ANIMALS[hash / ADJECTIVES.len() % ANIMALS.len()];
    format!("{adjective}-{animal}")
}

fn hosts_path(app_config_dir: &Path) -> PathBuf {
    app_config_dir.join("hosts.json")
}

/// Tolerant: a missing or unreadable file is an empty list, not an error —
/// there is nothing a fresh profile or a rolled-back binary should fail on.
/// Logged, though: an empty list means the local server, whatever was active.
pub fn load(app_config_dir: &Path) -> HostsFile {
    let path = hosts_path(app_config_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HostsFile::default(),
        Err(e) => {
            log::warn!("cannot read {}; using this machine: {e}", path.display());
            return HostsFile::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        log::warn!("{} is not valid; using this machine: {e}", path.display());
        HostsFile::default()
    })
}

/// Read, merge, write under an advisory lock: two clients may share this file, so keys this
/// writer does not own survive, and each write uses a unique temp file before atomic rename.
pub fn save(app_config_dir: &Path, file: &HostsFile) -> std::io::Result<()> {
    let _lock = acquire_exclusive_lock(app_config_dir)?;
    let path = hosts_path(app_config_dir);
    let keys = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Map<_, _>>(&bytes).unwrap_or_default(),
        Err(_) => serde_json::Map::new(),
    };
    write_merged(app_config_dir, &path, keys, file)
}

pub fn update(app_config_dir: &Path, changes: &[HostsChange]) -> std::io::Result<UpdateOutcome> {
    let _lock = acquire_exclusive_lock(app_config_dir)?;
    let path = hosts_path(app_config_dir);
    let Some((keys, disk_file)) = read_disk_strict(&path)? else {
        return Ok(UpdateOutcome::Damaged);
    };
    let mut file = disk_file.clone();
    for change in changes {
        if let Err(refused) = apply(&mut file, change) {
            return Ok(UpdateOutcome::Refused {
                file: disk_file,
                refused,
            });
        }
    }
    write_merged(app_config_dir, &path, keys, &file)?;
    Ok(UpdateOutcome::Saved(file))
}

fn lock_path(app_config_dir: &Path) -> PathBuf {
    app_config_dir.join("hosts.json.lock")
}

fn acquire_exclusive_lock(app_config_dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(app_config_dir)?;
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path(app_config_dir))?;
    lock_file.lock()?;
    Ok(lock_file)
}

type DiskState = (serde_json::Map<String, serde_json::Value>, HostsFile);

fn read_disk_strict(path: &Path) -> std::io::Result<Option<DiskState>> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some((serde_json::Map::new(), HostsFile::default())));
        }
        read => read?,
    };
    let Ok(keys) = serde_json::from_slice::<serde_json::Map<_, _>>(&bytes)
        .inspect_err(|e| log::warn!("{} is not valid: {e}", path.display()))
    else {
        return Ok(None);
    };
    let Ok(file) = serde_json::from_value(serde_json::Value::Object(keys.clone()))
        .inspect_err(|e| log::warn!("{} is not valid: {e}", path.display()))
    else {
        return Ok(None);
    };
    Ok(Some((keys, file)))
}

fn write_atomic(app_config_dir: &Path, path: &Path, json: &str) -> std::io::Result<()> {
    let tmp = app_config_dir.join(format!(
        "hosts.json.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let staged = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(json.as_bytes())?;
        if let Err(e) = file.sync_all() {
            log::warn!("could not flush {}: {e}", tmp.display());
        }
        Ok(())
    })();
    if let Err(err) = staged.and_then(|()| replace_file(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp, path)
}

#[cfg(windows)]
fn replace_file(tmp: &Path, path: &Path) -> std::io::Result<()> {
    // WHY: Windows MoveFileExW fails with access-denied/sharing-violation while an external reader
    // or scanner momentarily holds the target open; retry briefly unless the target is a directory.
    const SHARING_VIOLATION: i32 = 32;
    for attempt in 0..10u64 {
        match std::fs::rename(tmp, path) {
            Ok(()) => return Ok(()),
            Err(e)
                if !path.is_dir()
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(SHARING_VIOLATION))
                    && attempt < 9 =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
            }
            Err(e) => return Err(e),
        }
    }
    std::fs::rename(tmp, path)
}

fn write_merged(
    app_config_dir: &Path,
    path: &Path,
    mut merged: serde_json::Map<String, serde_json::Value>,
    file: &HostsFile,
) -> std::io::Result<()> {
    if let serde_json::Value::Object(owned) =
        serde_json::to_value(file).map_err(std::io::Error::other)?
    {
        merged.extend(owned);
    }
    let json = serde_json::to_string_pretty(&merged).map_err(std::io::Error::other)?;
    write_atomic(app_config_dir, path, &json)
}

/// An active destination that names no listed host counts as no host.
pub fn target(app_config_dir: &Path) -> Target {
    let file = load(app_config_dir);
    let active = file.active;
    match file
        .hosts
        .into_iter()
        .find(|h| Some(&h.destination) == active.as_ref())
    {
        Some(host) => Target::Remote(host),
        None => {
            if let Some(active) = &active {
                log::warn!("the active host {active} is not in hosts.json; ignoring it");
            }
            file.local_profile
                .map_or(Target::Own, |dir| Target::LocalProfile(PathBuf::from(dir)))
        }
    }
}

/// The local server's profile name, reserved so no host can claim it
/// (`src/lib/domain/hosts.ts` rejects it on the way in).
pub const LOCAL_PROFILE: &str = "local";

/// The webview's localStorage namespace. The *configured* active host, not the
/// connected one: a host that is asleep still owns its own tabs.
pub fn profile_id(app_config_dir: &Path) -> String {
    target(app_config_dir).profile_id()
}
