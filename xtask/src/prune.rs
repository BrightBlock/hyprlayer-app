use crate::cmd::dry_run;
use crate::ui;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const UNUSED: Duration = Duration::from_secs(14 * 24 * 3600);
const LEDGER: &str = "hl-prune.json";
const LOCK: &str = "hl-prune.lock";
const START: &str = "hl-prune-start";

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    steps: BTreeMap<String, u64>,
    units: BTreeMap<String, BTreeMap<String, u64>>,
    #[serde(default)]
    incremental: BTreeMap<String, BTreeSet<String>>,
}

struct Used {
    unit: String,
    compiled: Option<String>,
}

pub fn target_dir(root: &Path, target: Option<PathBuf>) -> PathBuf {
    target
        .or_else(|| crate::config::env("CARGO_TARGET_DIR").map(PathBuf::from))
        .unwrap_or_else(|| root.join("target"))
}

pub fn messages(target: &Path, step: &str) -> PathBuf {
    target.join(format!("hl-prune-{step}.jsonl"))
}

pub fn start(target: &Path, step: &str) -> Result<()> {
    match dry_run() {
        true => Ok(()),
        false => crate::files::write(
            &messages(target, step),
            &format!(
                "{{\"reason\":\"{START}\",\"at\":{}}}\n",
                secs(SystemTime::now())
            ),
        ),
    }
}

pub fn record(target: &Path, step: &str) -> Result<()> {
    let msgs = messages(target, step);
    if dry_run() {
        println!("  \x1b[2mwould record {} as {step}\x1b[0m", msgs.display());
        return Ok(());
    }
    let text =
        std::fs::read_to_string(&msgs).with_context(|| format!("reading {}", msgs.display()))?;
    std::fs::remove_file(&msgs).with_context(|| format!("removing {}", msgs.display()))?;
    let target = std::fs::canonicalize(target)?;
    let lines: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let used = used_units(&target, &lines);
    if used.is_empty() {
        ui::warn(format!(
            "prune-target: {step}'s messages name no unit under {}, so it is not recorded",
            target.display()
        ));
        return Ok(());
    }
    let _lock = lock(&target)?;
    let mut ledger = load(&target)?;
    let now = secs(SystemTime::now());
    ledger.steps.insert(step.to_string(), now);
    used.iter().for_each(|u| {
        ledger
            .units
            .entry(u.unit.clone())
            .or_default()
            .insert(step.to_string(), now);
    });
    let started = lines
        .iter()
        .find(|m| m["reason"] == START)
        .and_then(|m| m["at"].as_u64());
    if let Some(started) = started {
        let touched = touched_incremental(&target, started);
        used.iter()
            .filter_map(|u| Some((u, profile_of(&u.unit)?, u.compiled.as_deref()?)))
            .flat_map(|(u, profile, krate)| {
                touched
                    .get(&(profile.to_string(), krate.to_string()))
                    .into_iter()
                    .flatten()
                    .map(move |dir| (dir.clone(), u.unit.clone()))
            })
            .for_each(|(dir, unit)| {
                ledger.incremental.entry(dir).or_default().insert(unit);
            });
    }
    save(&target, &ledger)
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
    let _lock = match dry_run() {
        true => None,
        false => Some(lock(&target)?),
    };
    let mut ledger = match load(&target) {
        Ok(ledger) => ledger,
        Err(e) => {
            ui::warn(format!("prune-target: {e:#}; nothing is pruned"));
            return Ok(());
        }
    };
    let exists = |rel: &String| target.join(rel).is_dir();
    ledger
        .units
        .retain(|unit, _| target.join(unit).join("fingerprint").is_dir());
    ledger.incremental.retain(|dir, _| exists(dir));
    let cutoff = secs(SystemTime::now() - UNUSED);
    let stale: BTreeSet<String> = ledger
        .units
        .iter()
        .filter(|(_, used)| is_stale(&ledger.steps, used, cutoff))
        .map(|(unit, _)| unit.clone())
        .collect();
    let orphaned: Vec<String> = ledger
        .incremental
        .iter()
        .filter(|(_, units)| {
            units
                .iter()
                .all(|u| stale.contains(u) || !ledger.units.contains_key(u))
        })
        .map(|(dir, _)| dir.clone())
        .collect();
    let doomed: Vec<PathBuf> = stale
        .iter()
        .chain(&orphaned)
        .map(|rel| target.join(rel))
        .collect();
    let mut seen = HashSet::new();
    let freed: u64 = doomed.iter().map(|dir| du(dir, &mut seen)).sum();
    let kept = ledger.units.len() - stale.len();
    let verb = match dry_run() {
        true => "would remove",
        false => {
            doomed.iter().try_for_each(|dir| {
                std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))
            })?;
            ledger.units.retain(|unit, _| !stale.contains(unit));
            ledger.incremental.retain(|dir, _| !orphaned.contains(dir));
            save(&target, &ledger)?;
            "removed"
        }
    };
    println!(
        "prune-target: {verb} {} MB from {}: {} unit(s) no step uses any more and {} incremental dir(s) of theirs; {kept} unit(s) in use",
        freed / 1_000_000,
        target.display(),
        stale.len(),
        orphaned.len(),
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

fn lock(target: &Path) -> Result<File> {
    let path = target.join(LOCK);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock()?;
    Ok(file)
}

fn load(target: &Path) -> Result<Ledger> {
    let path = target.join(LEDGER);
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        Ok(text) => serde_json::from_str(&text).with_context(|| {
            format!(
                "{} is unreadable: remove it to start a new ledger",
                path.display()
            )
        }),
    }
}

fn save(target: &Path, ledger: &Ledger) -> Result<()> {
    let path = target.join(LEDGER);
    let tmp = target.join(format!("{LEDGER}.tmp"));
    let written = std::fs::write(&tmp, serde_json::to_string(ledger)?)
        .and_then(|_| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(|| format!("cannot write {}", path.display()))
}

fn used_units(target: &Path, messages: &[serde_json::Value]) -> Vec<Used> {
    messages
        .iter()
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
            let compiled = (msg["reason"] == "compiler-artifact" && msg["fresh"] == false)
                .then(|| msg["target"]["name"].as_str().map(|n| n.replace('-', "_")))
                .flatten();
            let package = msg["package_id"].as_str().and_then(package_name);
            paths
                .iter()
                .filter_map(|path| std::fs::canonicalize(path).ok())
                .flat_map(|path| {
                    unit_of(target, &path)
                        .map(|unit| vec![unit])
                        .unwrap_or_else(|| uplifted_from(target, &path, package))
                })
                .map(|unit| Used {
                    unit,
                    compiled: compiled.clone(),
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

fn profile_of(unit: &str) -> Option<&str> {
    unit.split_once("/build/").map(|(profile, _)| profile)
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

fn session_micros(name: &str) -> Option<u128> {
    name.strip_prefix("s-")?
        .split('-')
        .next()?
        .chars()
        .try_fold(0u128, |n, c| Some(n * 36 + c.to_digit(36)? as u128))
}

fn touched_incremental(target: &Path, started: u64) -> BTreeMap<(String, String), Vec<String>> {
    let since = u128::from(started.saturating_sub(1)) * 1_000_000;
    profiles(target)
        .iter()
        .filter_map(|profile| Some((components(target, profile)?.join("/"), profile)))
        .flat_map(|(rel, profile)| {
            std::fs::read_dir(profile.join("incremental"))
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .filter_map(move |entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let (krate, _) = name.rsplit_once('-')?;
                    let newest = std::fs::read_dir(entry.path())
                        .ok()?
                        .filter_map(|s| session_micros(&s.ok()?.file_name().to_string_lossy()))
                        .max()?;
                    (newest >= since).then(|| {
                        (
                            (rel.clone(), krate.to_string()),
                            format!("{rel}/incremental/{name}"),
                        )
                    })
                })
                .collect::<Vec<_>>()
        })
        .fold(BTreeMap::new(), |mut by, (key, dir)| {
            by.entry(key).or_insert_with(Vec::new).push(dir);
            by
        })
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
