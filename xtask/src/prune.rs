use anyhow::{Context, Result};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const KEEP: usize = 2;
const KEEP_INCREMENTAL: usize = 4;
const RECENT: Duration = Duration::from_secs(3600);

struct Unit {
    dir: PathBuf,
    key: (String, String, String),
    touched: SystemTime,
}

struct Members {
    packages: HashSet<String>,
    crates: HashSet<String>,
}

pub fn run(root: &Path, target: Option<PathBuf>) -> Result<()> {
    let target = target
        .or_else(|| crate::config::env("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| root.join("target"));
    let members = members(root)?;
    let freed: u64 = profiles(&target)
        .iter()
        .map(|profile| prune_profile(profile, &members))
        .sum::<Result<u64>>()?;
    println!(
        "prune-target: {} MB of stale workspace units removed from {}",
        freed / 1_000_000,
        target.display()
    );
    Ok(())
}

fn members(root: &Path) -> Result<Members> {
    let out = crate::cmd::Cmd::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .dir(root)
        .read()?;
    let meta: serde_json::Value = serde_json::from_str(&out).context("parsing cargo metadata")?;
    let packages = || meta["packages"].as_array().into_iter().flatten();
    Ok(Members {
        packages: packages()
            .filter_map(|p| p["name"].as_str().map(str::to_string))
            .collect(),
        crates: packages()
            .flat_map(|p| p["targets"].as_array().into_iter().flatten())
            .filter_map(|t| t["name"].as_str().map(|n| n.replace('-', "_")))
            .collect(),
    })
}

fn profiles(target: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(target)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("build").is_dir())
        .collect()
}

fn prune_profile(profile: &Path, members: &Members) -> Result<u64> {
    let Some(_lock) = build_lock(profile) else {
        println!(
            "prune-target: {} is being built, left as it is",
            profile.display()
        );
        return Ok(0);
    };
    let cutoff = SystemTime::now() - RECENT;
    let groups = members
        .packages
        .iter()
        .flat_map(|package| units(&profile.join("build").join(package)))
        .chain(incremental(&profile.join("incremental"), &members.crates))
        .fold(BTreeMap::<_, Vec<Unit>>::new(), |mut groups, unit| {
            groups.entry(unit.key.clone()).or_default().push(unit);
            groups
        });
    groups
        .into_values()
        .flat_map(|mut units| {
            units.sort_by_key(|u| std::cmp::Reverse(u.touched));
            let keep = match units[0].key.1.as_str() {
                "incremental" => KEEP_INCREMENTAL,
                _ => KEEP,
            };
            units.into_iter().skip(keep)
        })
        .filter(|unit| unit.touched < cutoff)
        .map(|unit| {
            let size = du(&unit.dir);
            std::fs::remove_dir_all(&unit.dir)
                .with_context(|| format!("removing {}", unit.dir.display()))?;
            Ok(size)
        })
        .sum()
}

#[cfg(unix)]
fn build_lock(profile: &Path) -> Option<std::fs::File> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(profile.join(".cargo-build-lock"))
        .ok()?;
    // SAFETY: flock(2) on a descriptor this File owns; closing it releases the lock.
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(file)
}

#[cfg(not(unix))]
fn build_lock(_profile: &Path) -> Option<std::fs::File> {
    None
}

fn units(package: &Path) -> Vec<Unit> {
    let name = package
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::read_dir(package)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|dir| {
            let fingerprints: Vec<PathBuf> = std::fs::read_dir(dir.join("fingerprint"))
                .ok()?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .collect();
            let json = fingerprints
                .iter()
                .find(|p| p.extension().is_some_and(|x| x == "json"))?;
            let features = std::fs::read_to_string(json)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| v["features"].as_str().map(str::to_string))
                .unwrap_or_default();
            let touched = fingerprints
                .iter()
                .filter_map(|p| p.metadata().ok()?.modified().ok())
                .max()?;
            let unit = json.file_stem()?.to_string_lossy().into_owned();
            Some(Unit {
                key: (name.clone(), unit, features),
                dir,
                touched,
            })
        })
        .collect()
}

fn incremental(dir: &Path, crates: &HashSet<String>) -> Vec<Unit> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (krate, _) = name.rsplit_once('-')?;
            crates.contains(krate).then_some(())?;
            Some(Unit {
                key: (krate.to_string(), "incremental".to_string(), String::new()),
                touched: entry.metadata().ok()?.modified().ok()?,
                dir: entry.path(),
            })
        })
        .collect()
}

fn du(path: &Path) -> u64 {
    std::fs::symlink_metadata(path)
        .map(|m| match m.is_dir() {
            true => std::fs::read_dir(path)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .map(|e| du(&e.path()))
                .sum(),
            false => m.len(),
        })
        .unwrap_or(0)
}
