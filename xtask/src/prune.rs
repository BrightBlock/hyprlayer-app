use crate::cmd::dry_run;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const KEEP_INCREMENTAL: usize = 4;
const RECENT: Duration = Duration::from_secs(3600);
const UNUSED: Duration = Duration::from_secs(14 * 24 * 3600);
const LEDGER: &str = "hl-prune.json";

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    steps: BTreeMap<String, u64>,
    units: BTreeMap<String, BTreeMap<String, u64>>,
}

struct Incremental {
    dir: PathBuf,
    krate: String,
    touched: SystemTime,
}

pub fn target_dir(root: &Path, target: Option<PathBuf>) -> PathBuf {
    target
        .or_else(|| crate::config::env("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| root.join("target"))
}

pub fn messages(target: &Path, step: &str) -> PathBuf {
    target.join(format!("hl-prune-{step}.jsonl"))
}

pub fn record(target: &Path, step: &str) -> Result<()> {
    let msgs = messages(target, step);
    if dry_run() {
        println!("  \x1b[2mwould record {} as {step}\x1b[0m", msgs.display());
        return Ok(());
    }
    let text =
        std::fs::read_to_string(&msgs).with_context(|| format!("reading {}", msgs.display()))?;
    let target = std::fs::canonicalize(target)?;
    let used = used_units(&target, &text);
    let (mut file, mut ledger) = open_ledger(&target)?;
    let now = secs(SystemTime::now());
    ledger.steps.insert(step.to_string(), now);
    used.into_iter().for_each(|unit| {
        ledger
            .units
            .entry(unit)
            .or_default()
            .insert(step.to_string(), now);
    });
    save(&mut file, &ledger)?;
    std::fs::remove_file(&msgs).with_context(|| format!("removing {}", msgs.display()))
}

pub fn run(root: &Path, target: Option<PathBuf>) -> Result<()> {
    let target = target_dir(root, target);
    if !target.is_dir() {
        return Ok(());
    }
    let target = std::fs::canonicalize(&target)?;
    let building = match dry_run() {
        true => Some(Vec::new()),
        false => profiles(&target)
            .iter()
            .map(|p| build_lock(p))
            .collect::<Option<Vec<File>>>(),
    };
    let Some(_building) = building else {
        println!(
            "prune-target: a build holds {}, left as it is",
            target.display()
        );
        return Ok(());
    };
    let crates = crates(root)?;
    let (mut ledger, mut file) = match dry_run() {
        true => (read_ledger(&target), None),
        false => open_ledger(&target).map(|(file, ledger)| (ledger, Some(file)))?,
    };
    let now = SystemTime::now();
    ledger
        .units
        .retain(|unit, _| target.join(unit).join("fingerprint").is_dir());
    let stale: Vec<String> = ledger
        .units
        .iter()
        .filter(|(_, used)| is_stale(&ledger.steps, used, secs(now - UNUSED)))
        .map(|(unit, _)| unit.clone())
        .collect();
    let incremental = stale_incremental(&target, &crates, now - RECENT);
    let doomed: Vec<PathBuf> = stale
        .iter()
        .map(|unit| target.join(unit))
        .chain(incremental.iter().cloned())
        .collect();
    let mut seen = HashSet::new();
    let freed: u64 = doomed.iter().map(|dir| du(dir, &mut seen)).sum();
    let kept = ledger.units.len() - stale.len();
    let verb = match file.as_mut() {
        None => "would remove",
        Some(file) => {
            doomed.iter().try_for_each(|dir| {
                std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))
            })?;
            stale.iter().for_each(|unit| {
                ledger.units.remove(unit);
            });
            save(file, &ledger)?;
            "removed"
        }
    };
    println!(
        "prune-target: {verb} {} MB from {}: {} unit(s) no step uses any more, {} incremental dir(s); {kept} unit(s) in use",
        freed / 1_000_000,
        target.display(),
        stale.len(),
        incremental.len(),
    );
    Ok(())
}

fn is_stale(steps: &BTreeMap<String, u64>, used: &BTreeMap<String, u64>, unused: u64) -> bool {
    used.iter()
        .all(|(step, at)| steps.get(step).is_some_and(|last| last > at))
        || used.values().max().is_none_or(|at| *at < unused)
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn open_ledger(target: &Path) -> Result<(File, Ledger)> {
    let path = target.join(LEDGER);
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock()?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok((file, serde_json::from_str(&text).unwrap_or_default()))
}

fn read_ledger(target: &Path) -> Ledger {
    std::fs::read_to_string(target.join(LEDGER))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save(file: &mut File, ledger: &Ledger) -> Result<()> {
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(serde_json::to_string(ledger)?.as_bytes())?;
    Ok(())
}

fn used_units(target: &Path, messages: &str) -> HashSet<String> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .flat_map(|msg| {
            let paths: Vec<PathBuf> = match msg["reason"].as_str() {
                Some("compiler-artifact") => msg["filenames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str().map(PathBuf::from))
                    .collect(),
                Some("build-script-executed") => msg["out_dir"]
                    .as_str()
                    .map(PathBuf::from)
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            };
            let package = msg["package_id"].as_str().and_then(package_name);
            paths
                .iter()
                .flat_map(|path| {
                    unit_of(target, path)
                        .map(|unit| vec![unit])
                        .unwrap_or_else(|| uplifted_from(target, path, package))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn components(target: &Path, path: &Path) -> Option<Vec<String>> {
    Some(
        path.strip_prefix(target)
            .ok()?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect(),
    )
}

fn unit_of(target: &Path, path: &Path) -> Option<String> {
    let parts = components(target, path)?;
    let build = parts.iter().take(3).position(|p| p == "build")?;
    (build >= 1 && parts.len() > build + 2).then(|| parts[..build + 3].join("/"))
}

fn package_name(id: &str) -> Option<&str> {
    let (url, fragment) = id.rsplit_once('#')?;
    Some(match fragment.split_once('@') {
        Some((name, _)) => name,
        None => url.rsplit('/').next()?,
    })
}

fn uplifted_from(target: &Path, path: &Path, package: Option<&str>) -> Vec<String> {
    let (Some(package), Some(profile), Some(name), Ok(meta)) = (
        package,
        path.parent(),
        path.file_name()
            .map(|n| n.to_string_lossy().replace('-', "_")),
        path.metadata(),
    ) else {
        return Vec::new();
    };
    let candidates: Vec<(PathBuf, std::fs::Metadata)> =
        std::fs::read_dir(profile.join("build").join(package))
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let dir = e.ok()?.path();
                let built = dir.join("out").join(&name).metadata().ok()?;
                Some((dir, built))
            })
            .collect();
    let same: Vec<&PathBuf> = candidates
        .iter()
        .filter(|(_, built)| {
            built.len() == meta.len() && built.modified().ok() == meta.modified().ok()
        })
        .map(|(dir, _)| dir)
        .collect();
    match same.is_empty() {
        true => candidates.iter().map(|(dir, _)| dir).collect(),
        false => same,
    }
    .into_iter()
    .filter_map(|dir| Some(components(target, dir)?.join("/")))
    .collect()
}

fn crates(root: &Path) -> Result<HashSet<String>> {
    let out = crate::cmd::Cmd::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .dir(root)
        .read()?;
    let meta: serde_json::Value = serde_json::from_str(&out).context("parsing cargo metadata")?;
    Ok(meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["targets"].as_array().into_iter().flatten())
        .filter_map(|t| t["name"].as_str().map(|n| n.replace('-', "_")))
        .collect())
}

fn profiles(target: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(target)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("build").is_dir())
        .collect()
}

fn build_lock(profile: &Path) -> Option<File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(profile.join(".cargo-build-lock"))
        .ok()?;
    file.try_lock().ok().map(|_| file)
}

fn stale_incremental(target: &Path, crates: &HashSet<String>, cutoff: SystemTime) -> Vec<PathBuf> {
    profiles(target)
        .iter()
        .flat_map(|profile| {
            std::fs::read_dir(profile.join("incremental"))
                .into_iter()
                .flatten()
        })
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let (krate, _) = name.rsplit_once('-')?;
            crates.contains(krate).then_some(())?;
            Some(Incremental {
                krate: krate.to_string(),
                touched: entry.metadata().ok()?.modified().ok()?,
                dir: entry.path(),
            })
        })
        .fold(
            BTreeMap::<String, Vec<Incremental>>::new(),
            |mut by, dir| {
                by.entry(dir.krate.clone()).or_default().push(dir);
                by
            },
        )
        .into_values()
        .flat_map(|mut dirs| {
            dirs.sort_by_key(|d| std::cmp::Reverse(d.touched));
            dirs.into_iter().skip(KEEP_INCREMENTAL)
        })
        .filter(|d| d.touched < cutoff)
        .map(|d| d.dir)
        .collect()
}

fn du(path: &Path, seen: &mut HashSet<(u64, u64)>) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    match meta.is_dir() {
        true => std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| du(&e.path(), seen))
            .sum(),
        false => on_disk(&meta, seen),
    }
}

#[cfg(unix)]
fn on_disk(meta: &std::fs::Metadata, seen: &mut HashSet<(u64, u64)>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    match seen.insert((meta.dev(), meta.ino())) {
        true => meta.blocks() * 512,
        false => 0,
    }
}

#[cfg(not(unix))]
fn on_disk(meta: &std::fs::Metadata, _seen: &mut HashSet<(u64, u64)>) -> u64 {
    meta.len()
}
