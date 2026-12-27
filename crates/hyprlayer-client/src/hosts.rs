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
        HostsChange::Edit { destination, host } => {
            let i = at(destination).ok_or_else(|| Refused::Gone(destination.clone()))?;
            if host.destination != *destination {
                if at(&host.destination).is_some() {
                    return Err(Refused::Taken(host.destination.clone()));
                }
                file.active = file.active.take().filter(|a| a != destination);
            }
            file.hosts[i] = host.clone();
        }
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
    read(app_config_dir).unwrap_or_default()
}

/// Read, merge, write under an advisory lock: two clients may share this file, so keys this
/// writer does not own survive, and each write uses a unique temp file before atomic rename.
pub fn save(app_config_dir: &Path, file: &HostsFile) -> std::io::Result<()> {
    let _lock = acquire_exclusive_lock(app_config_dir)?;
    let path = hosts_path(app_config_dir);
    write_merged(app_config_dir, &path, read_disk(&path)?, file).map(|_| ())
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

#[derive(Default)]
struct OnDisk {
    keys: serde_json::Map<String, serde_json::Value>,
    file: Option<HostsFile>,
    damaged: Option<Vec<u8>>,
}

fn read_disk(path: &Path) -> std::io::Result<OnDisk> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(OnDisk::default()),
        read => read?,
    };
    let keys = serde_json::from_slice::<serde_json::Map<_, _>>(&bytes);
    let file = match &keys {
        Ok(keys) => serde_json::from_value(serde_json::Value::Object(keys.clone())),
        Err(e) => Err(serde::de::Error::custom(e)),
    }
    .inspect_err(|e| log::warn!("{} is not valid: {e}", path.display()))
    .ok();
    Ok(OnDisk {
        keys: keys.unwrap_or_default(),
        damaged: file.is_none().then_some(bytes),
        file,
    })
}

fn keep_damaged(app_config_dir: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use sha2::{Digest as _, Sha256};
    let digest: String = Sha256::digest(bytes)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();
    let copy = app_config_dir.join(format!("hosts.json.damaged-{digest}"));
    std::fs::write(&copy, bytes)?;
    Ok(copy)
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
    disk: OnDisk,
    file: &HostsFile,
) -> std::io::Result<Option<PathBuf>> {
    let mut merged = disk.keys;
    if let serde_json::Value::Object(owned) =
        serde_json::to_value(file).map_err(std::io::Error::other)?
    {
        merged.extend(owned);
    }
    let json = serde_json::to_string_pretty(&merged).map_err(std::io::Error::other)?;
    let kept = disk
        .damaged
        .map(|bytes| keep_damaged(app_config_dir, &bytes))
        .transpose()?;
    write_atomic(app_config_dir, path, &json)?;
    Ok(kept)
}

pub fn read(app_config_dir: &Path) -> Option<HostsFile> {
    let path = hosts_path(app_config_dir);
    read_disk(&path)
        .inspect_err(|e| log::warn!("cannot read {}: {e}", path.display()))
        .ok()?
        .file
}

#[derive(Debug)]
pub struct Updated {
    pub file: HostsFile,
    pub refused: Option<Refused>,
    pub damaged_copy: Option<PathBuf>,
    pub restored: bool,
}

pub fn update(
    app_config_dir: &Path,
    change: &HostsChange,
    last_good: &HostsFile,
) -> std::io::Result<Updated> {
    let _lock = acquire_exclusive_lock(app_config_dir)?;
    let path = hosts_path(app_config_dir);
    let disk = read_disk(&path)?;
    let found = disk.file.clone();
    let restored = found.is_none() && *last_good != HostsFile::default();
    let mut file = found.unwrap_or_else(|| last_good.clone());
    let refused = apply(&mut file, change).err();
    let damaged_copy = match refused {
        Some(_) => None,
        None => write_merged(app_config_dir, &path, disk, &file)?,
    };
    Ok(Updated {
        restored: restored && refused.is_none(),
        file,
        refused,
        damaged_copy,
    })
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
