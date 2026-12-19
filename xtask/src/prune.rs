use crate::cmd::{Cmd, dry_run};
use crate::ui;
use anyhow::{Context, Result, bail};
use regex::bytes::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const IDLE: Duration = Duration::from_secs(14 * 24 * 3600);
const RECENT: Duration = Duration::from_secs(3600);
const KEEP_INCREMENTAL: usize = 4;
const LEDGER: &str = "hl-prune.json";
const LOCK: &str = "hl-prune.lock";
const CARGO_LOCKS: [&str; 3] = [".cargo-build-lock", ".cargo-artifact-lock", ".cargo-lock"];
const FILTER_FLAGS: [&str; 3] = ["-E", "--filterset", "--filter-expr"];
const OBJECT: &str = ".rcgu.o";

static OBJECT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_.-]+\.rcgu\.o").expect("a valid regex"));

#[derive(Default, Serialize, Deserialize)]
struct Ledger {
    run: u64,
    steps: BTreeMap<String, StepRun>,
    units: BTreeMap<String, Unit>,
}

#[derive(Serialize, Deserialize)]
struct StepRun {
    command: String,
    at: u64,
    full: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Unit {
    #[serde(rename = "crate")]
    krate: String,
    by: BTreeMap<String, Use>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Use {
    run: u64,
    at: u64,
    full: u64,
}

struct Dirs {
    build: PathBuf,
    target: PathBuf,
}

#[derive(Default)]
struct Named {
    units: BTreeMap<String, String>,
    unmapped: usize,
    compiled: usize,
    complete: bool,
}

pub fn step(cmd: &Cmd) -> Result<i32> {
    if dry_run() || cmd.program() != "cargo" {
        return cmd.code();
    }
    let words = cmd.words();
    let command = step_text(&words);
    let key = step_key(&command);
    let mut messages: Vec<Value> = Vec::new();
    let mut recorded = false;
    let mut forwarding = true;
    let file = |messages: &[Value]| {
        if let Err(e) = record(cmd, &key, &command, messages) {
            ui::warn(format!("prune-target: {command} is not recorded: {e:#}"));
        }
    };
    let code =
        cmd.with_args(with_messages(&words)).code_lines(|line| {
            match serde_json::from_str::<Value>(line)
                .ok()
                .filter(|v| v["reason"].is_string())
            {
                Some(msg) => {
                    let finished = msg["reason"] == "build-finished";
                    messages.push(msg);
                    if finished && !recorded {
                        file(&messages);
                        recorded = true;
                    }
                }
                None if forwarding => forwarding = say(line),
                None => {}
            }
        })?;
    if !recorded {
        file(&messages);
    }
    Ok(code)
}

pub fn cli(root: &Path, args: &[String]) -> Result<i32> {
    match args.split_first() {
        Some((run, rest)) if run == "--run" => {
            let words = match rest.first().map(String::as_str) {
                Some("--") => &rest[1..],
                _ => rest,
            };
            match words.split_first() {
                Some((cargo, args)) if cargo == "cargo" => {
                    step(&Cmd::new("cargo").args(args).forward_signals())
                }
                _ => bail!("usage: cargo xtask prune-target --run -- cargo <args…>"),
            }
        }
        _ => {
            let target = match args {
                [] => None,
                [flag, dir] if flag == "--target-dir" => Some(PathBuf::from(dir)),
                _ => bail!("usage: cargo xtask prune-target [--target-dir <dir>]"),
            };
            match target {
                Some(dir) => prune(&dir)?,
                None => prune(&locate(&Cmd::new("cargo").dir(root))?.build)?,
            }
            Ok(0)
        }
    }
}

pub fn after(root: &Path) {
    let pruned = locate(&Cmd::new("cargo").dir(root)).and_then(|dirs| prune(&dirs.build));
    if let Err(e) = pruned {
        ui::warn(format!("prune-target: {e:#}"));
    }
}

pub fn after_dir(build: &Path) {
    if let Err(e) = prune(build) {
        ui::warn(format!("prune-target: {e:#}"));
    }
}

fn say(line: impl AsRef<str>) -> bool {
    writeln!(std::io::stdout(), "{}", line.as_ref()).is_ok()
}

fn step_text(words: &[String]) -> String {
    let attached = |w: &str| {
        FILTER_FLAGS.iter().any(|f| w.starts_with(&format!("{f}=")))
            || (w.len() > 2 && w.starts_with("-E"))
    };
    let mut out = vec!["cargo".to_string()];
    let mut it = words.iter();
    while let Some(word) = it.next() {
        match word.as_str() {
            w if FILTER_FLAGS.contains(&w) => {
                it.next();
            }
            w if attached(w) => {}
            w => out.push(w.to_string()),
        }
    }
    out.join(" ")
}

fn step_key(command: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(command.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn with_messages(words: &[String]) -> Vec<String> {
    let flag: &[&str] = match words.first().map(String::as_str) {
        Some("nextest") => &["--cargo-message-format", "json-render-diagnostics"],
        _ => &["--message-format", "json-render-diagnostics"],
    };
    let at = words.iter().position(|w| w == "--").unwrap_or(words.len());
    words[..at]
        .iter()
        .cloned()
        .chain(flag.iter().map(|f| f.to_string()))
        .chain(words[at..].iter().cloned())
        .collect()
}

fn locate(cmd: &Cmd) -> Result<Dirs> {
    let words = cmd.words();
    let manifest: Vec<String> = words
        .iter()
        .position(|w| w == "--manifest-path")
        .and_then(|i| words.get(i..i + 2))
        .map(<[String]>::to_vec)
        .unwrap_or_default();
    let meta: Value = serde_json::from_str(
        &cmd.with_args(
            ["metadata", "--format-version", "1", "--no-deps"]
                .iter()
                .map(|s| s.to_string())
                .chain(manifest),
        )
        .read()?,
    )
    .context("cargo metadata printed no JSON")?;
    let dir = |key: &str| meta[key].as_str().map(PathBuf::from);
    let target = dir("target_directory").context("cargo metadata names no target_directory")?;
    let build = dir("build_directory").unwrap_or_else(|| target.clone());
    Ok(Dirs { build, target })
}

fn canonical(dirs: Dirs) -> Result<Dirs> {
    let canon =
        |p: &Path| std::fs::canonicalize(p).with_context(|| format!("resolving {}", p.display()));
    Ok(Dirs {
        build: canon(&dirs.build)?,
        target: canon(&dirs.target).unwrap_or(dirs.target),
    })
}

fn record(cmd: &Cmd, key: &str, command: &str, messages: &[Value]) -> Result<()> {
    let dirs = canonical(locate(cmd)?)?;
    let named = name_units(&dirs, messages);
    if named.units.is_empty() {
        if messages.iter().any(|m| m["reason"] == "compiler-artifact") {
            ui::warn(format!(
                "prune-target: {command}: its messages name no unit under {}, so it is not recorded",
                dirs.build.display()
            ));
        }
        return Ok(());
    }
    let _lock = lock(&dirs.build)?;
    let mut ledger = load(&dirs.build)?;
    ledger.run += 1;
    let (run, now) = (ledger.run, secs(SystemTime::now()));
    let full = match named.complete && named.unmapped == 0 {
        true => run,
        false => 0,
    };
    let step = ledger.steps.entry(key.to_string()).or_insert(StepRun {
        command: command.to_string(),
        at: now,
        full: 0,
    });
    step.at = now;
    step.command = command.to_string();
    step.full = step.full.max(full);
    named.units.iter().for_each(|(unit, krate)| {
        let entry = ledger.units.entry(unit.clone()).or_default();
        if !krate.is_empty() {
            entry.krate = krate.clone();
        }
        let used = entry.by.entry(key.to_string()).or_insert(Use {
            run,
            at: now,
            full: 0,
        });
        used.run = run;
        used.at = now;
        used.full = used.full.max(full);
    });
    save(&dirs.build, &ledger)?;
    say(format!(
        "  prune-target: recorded {} unit(s), {} compiled, {}{}",
        named.units.len(),
        named.compiled,
        match full {
            0 => "as a partial build",
            _ => "as its whole build",
        },
        match named.unmapped {
            0 => String::new(),
            n => format!(" ({n} artifact(s) matched no unit)"),
        }
    ));
    Ok(())
}

fn name_units(dirs: &Dirs, messages: &[Value]) -> Named {
    messages.iter().fold(Named::default(), |mut named, msg| {
        let paths: Vec<PathBuf> = match msg["reason"].as_str() {
            Some("build-finished") => {
                named.complete = msg["success"] == true;
                Vec::new()
            }
            Some("compiler-artifact") => msg["filenames"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(std::iter::once(&msg["executable"]))
                .filter_map(|f| f.as_str().map(PathBuf::from))
                .collect(),
            Some("build-script-executed") => msg["out_dir"]
                .as_str()
                .map(PathBuf::from)
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        if paths.is_empty() {
            return named;
        }
        if msg["fresh"] == false {
            named.compiled += 1;
        }
        let krate = msg["target"]["name"]
            .as_str()
            .map(|n| n.replace('-', "_"))
            .unwrap_or_default();
        let canon: Vec<PathBuf> = paths
            .iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .collect();
        let direct: BTreeSet<String> = canon
            .iter()
            .filter_map(|p| unit_of(&dirs.build, p))
            .collect();
        let units = match direct.is_empty() {
            false => direct,
            true => {
                let package = msg["package_id"].as_str().and_then(package_name);
                canon
                    .iter()
                    .flat_map(|p| uplifted_from(dirs, p, package))
                    .collect()
            }
        };
        match units.is_empty() {
            true => named.unmapped += 1,
            false => units.into_iter().for_each(|u| {
                named.units.insert(u, krate.clone());
            }),
        }
        named
    })
}

fn parts(base: &Path, path: &Path) -> Option<Vec<String>> {
    Some(
        path.strip_prefix(base)
            .ok()?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect(),
    )
}

fn unit_of(build: &Path, path: &Path) -> Option<String> {
    let parts = parts(build, path)?;
    let at = (1..=2).find(|&i| parts.get(i).is_some_and(|p| p == "build"))?;
    (parts.len() >= at + 3).then(|| parts[..at + 3].join("/"))
}

fn package_name(id: &str) -> Option<&str> {
    let (url, fragment) = id.rsplit_once('#')?;
    Some(match fragment.split_once('@') {
        Some((name, _)) => name,
        None => url.split('?').next()?.rsplit('/').next()?,
    })
}

fn uplifted_from(dirs: &Dirs, path: &Path, package: Option<&str>) -> Vec<String> {
    let (Some(package), Some(name), Ok(meta)) = (package, path.file_name(), path.metadata()) else {
        return Vec::new();
    };
    let Some(rel) = path
        .parent()
        .and_then(|p| p.strip_prefix(&dirs.target).ok())
    else {
        return Vec::new();
    };
    let candidates: Vec<(PathBuf, std::fs::Metadata)> = rel
        .ancestors()
        .map(|r| dirs.build.join(r).join("build").join(package))
        .find(|d| d.is_dir())
        .and_then(|d| std::fs::read_dir(d).ok())
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let out = e.ok()?.path().join("out");
            let built = [
                name.to_os_string(),
                name.to_string_lossy().replace('-', "_").into(),
            ]
            .iter()
            .find_map(|n| out.join(n).metadata().ok())?;
            Some((out.parent()?.to_path_buf(), built))
        })
        .collect();
    let same = |test: &dyn Fn(&std::fs::Metadata) -> bool| -> Vec<&PathBuf> {
        candidates
            .iter()
            .filter(|(_, m)| test(m))
            .map(|(u, _)| u)
            .collect()
    };
    let by_inode = same(&|m| same_inode(m, &meta));
    let by_stamp = same(&|m| m.len() == meta.len() && m.modified().ok() == meta.modified().ok());
    [
        by_inode,
        by_stamp,
        candidates.iter().map(|(u, _)| u).collect(),
    ]
    .into_iter()
    .find(|found| !found.is_empty())
    .unwrap_or_default()
    .into_iter()
    .filter_map(|unit| Some(parts(&dirs.build, unit)?.join("/")))
    .collect()
}

#[cfg(unix)]
fn same_inode(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    false
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn lock(build: &Path) -> Result<File> {
    let path = build.join(LOCK);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock()?;
    Ok(file)
}

fn load(build: &Path) -> Result<Ledger> {
    let path = build.join(LEDGER);
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        Ok(bytes) => serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "{} is unreadable; nothing is pruned or recorded until it is removed",
                path.display()
            )
        }),
    }
}

fn save(build: &Path, ledger: &Ledger) -> Result<()> {
    let path = build.join(LEDGER);
    let tmp = build.join(format!("{LEDGER}.tmp"));
    let written = File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(&serde_json::to_vec(ledger)?)?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(|| format!("cannot write {}", path.display()))
}

fn keeps(step: Option<&StepRun>, used: &Use, cutoff: u64) -> bool {
    step.is_some_and(|s| {
        s.at >= cutoff
            && ((s.full != 0 && used.full == s.full) || (used.run > s.full && used.at >= cutoff))
    })
}

fn profiles(build: &Path) -> Vec<PathBuf> {
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect()
    };
    subdirs(build)
        .into_iter()
        .flat_map(|d| match d.join("build").is_dir() {
            true => vec![d],
            false => subdirs(&d)
                .into_iter()
                .filter(|p| p.join("build").is_dir())
                .collect(),
        })
        .collect()
}

fn hold_cargo_locks(profiles: &[PathBuf]) -> Option<Vec<File>> {
    profiles
        .iter()
        .flat_map(|p| CARGO_LOCKS.iter().map(move |l| p.join(l)))
        .filter_map(|path| File::open(path).ok())
        .map(|file| file.try_lock().ok().map(|()| file))
        .collect()
}

struct Plan {
    units: Vec<PathBuf>,
    unfinished: Vec<PathBuf>,
    incremental: Vec<PathBuf>,
    objects: Vec<PathBuf>,
    kept: usize,
}

pub fn prune(build: &Path) -> Result<()> {
    if !build.is_dir() {
        return Ok(());
    }
    let build = std::fs::canonicalize(build)?;
    let profiles = profiles(&build);
    let _held = match dry_run() {
        true => None,
        false => {
            let own = lock(&build)?;
            match hold_cargo_locks(&profiles) {
                Some(cargo) => Some((own, cargo)),
                None => {
                    say(format!(
                        "prune-target: a build holds {}, so it is left as it is",
                        build.display()
                    ));
                    return Ok(());
                }
            }
        }
    };
    let mut ledger = match load(&build) {
        Ok(ledger) => ledger,
        Err(e) => {
            ui::warn(format!("prune-target: {e:#}"));
            return Ok(());
        }
    };
    let now = SystemTime::now();
    let plan = plan(&build, &profiles, &mut ledger, now);
    let doomed: Vec<&PathBuf> = plan
        .units
        .iter()
        .chain(&plan.unfinished)
        .chain(&plan.incremental)
        .chain(&plan.objects)
        .collect();
    let freed = freed_bytes(&doomed);
    let verb = match dry_run() {
        true => "would free",
        false => {
            doomed.iter().try_for_each(|p| {
                match p.is_dir() {
                    true => std::fs::remove_dir_all(p),
                    false => std::fs::remove_file(p),
                }
                .with_context(|| format!("removing {}", p.display()))
            })?;
            save(&build, &ledger)?;
            "freed"
        }
    };
    say(format!(
        "prune-target: {verb} {:.2} GB in {}: {} unit(s) no step uses, {} unfinished unit(s), {} surplus incremental dir(s), {} stale object file(s); {} recorded unit(s) in use",
        freed as f64 / 1e9,
        build.display(),
        plan.units.len(),
        plan.unfinished.len(),
        plan.incremental.len(),
        plan.objects.len(),
        plan.kept,
    ));
    Ok(())
}

fn plan(build: &Path, profiles: &[PathBuf], ledger: &mut Ledger, now: SystemTime) -> Plan {
    let cutoff = secs(now - IDLE);
    ledger.units.retain(|unit, _| build.join(unit).is_dir());
    let steps = std::mem::take(&mut ledger.steps);
    ledger.units.values_mut().for_each(|unit| {
        unit.by
            .retain(|key, used| keeps(steps.get(key), used, cutoff))
    });
    let stale: BTreeSet<String> = ledger
        .units
        .iter()
        .filter(|(_, unit)| unit.by.is_empty())
        .map(|(key, _)| key.clone())
        .collect();
    ledger.units.retain(|key, _| !stale.contains(key));
    ledger.steps = steps.into_iter().filter(|(_, s)| s.at >= cutoff).collect();
    let in_use = ledger
        .units
        .iter()
        .filter_map(|(key, unit)| {
            let (profile, _) = key.rsplit_once("/build/")?;
            Some((profile.to_string(), unit.krate.clone()))
        })
        .fold(BTreeMap::<(String, String), usize>::new(), |mut n, k| {
            *n.entry(k).or_default() += 1;
            n
        });
    let units: Vec<PathBuf> = stale.iter().map(|u| build.join(u)).collect();
    let doomed: HashSet<&PathBuf> = units.iter().collect();
    let kept: HashSet<PathBuf> = ledger.units.keys().map(|u| build.join(u)).collect();
    let (unfinished, live): (Vec<PathBuf>, Vec<PathBuf>) = profiles
        .iter()
        .flat_map(|p| unit_dirs(p))
        .filter(|u| !doomed.contains(u))
        .partition(|u| !kept.contains(u) && unfinished(u));
    let objects = live.iter().flat_map(|u| stale_objects(u)).collect();
    Plan {
        unfinished,
        incremental: surplus_incremental(build, profiles, &in_use, now - RECENT),
        objects,
        kept: ledger.units.len(),
        units,
    }
}

// WHY: cargo writes a unit's fingerprint JSON only when it compiled, and rebuilds a unit without one, so such a dir
// holds nothing a build reuses: it is what a failed compile leaves, and no message ever names it.
fn unfinished(unit: &Path) -> bool {
    std::fs::read_dir(unit.join("fingerprint")).is_ok_and(|entries| {
        !entries
            .filter_map(|e| e.ok())
            .any(|e| e.path().extension().is_some_and(|x| x == "json"))
    })
}

fn unit_dirs(profile: &Path) -> Vec<PathBuf> {
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect()
    };
    subdirs(&profile.join("build"))
        .iter()
        .flat_map(|pkg| subdirs(pkg))
        .collect()
}

// WHY: rustc's macOS default split-debuginfo=unpacked leaves every earlier compile's objects in out/, and only a
// unit's artifacts name the current ones.
fn stale_objects(unit: &Path) -> Vec<PathBuf> {
    let files: Vec<(PathBuf, String)> = std::fs::read_dir(unit.join("out"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| (e.path(), e.file_name().to_string_lossy().into_owned()))
        .collect();
    let (objects, others): (Vec<_>, Vec<_>) = files
        .into_iter()
        .partition(|(_, name)| name.ends_with(OBJECT));
    if objects.is_empty() {
        return Vec::new();
    }
    let referenced: HashSet<Vec<u8>> = others
        .iter()
        .filter(|(_, name)| !name.ends_with(".d") && !name.ends_with(".rmeta"))
        .filter_map(|(path, _)| std::fs::read(path).ok())
        .flat_map(|bytes| {
            OBJECT_NAME
                .find_iter(&bytes)
                .map(|m| m.as_bytes().to_vec())
                .collect::<Vec<_>>()
        })
        .collect();
    match referenced.is_empty() {
        true => Vec::new(),
        false => objects
            .into_iter()
            .filter(|(_, name)| !referenced.contains(name.as_bytes()))
            .map(|(path, _)| path)
            .collect(),
    }
}

fn surplus_incremental(
    build: &Path,
    profiles: &[PathBuf],
    in_use: &BTreeMap<(String, String), usize>,
    cutoff: SystemTime,
) -> Vec<PathBuf> {
    profiles
        .iter()
        .filter_map(|p| Some((parts(build, p)?.join("/"), p)))
        .flat_map(|(rel, profile)| {
            std::fs::read_dir(profile.join("incremental"))
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .filter_map(move |entry| {
                    let meta = entry.metadata().ok().filter(|m| m.is_dir())?;
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let (krate, _) = name.rsplit_once('-')?;
                    Some((
                        (rel.clone(), krate.to_string()),
                        entry.path(),
                        meta.modified().ok()?,
                    ))
                })
        })
        .fold(
            BTreeMap::<(String, String), Vec<(PathBuf, SystemTime)>>::new(),
            |mut by, (key, dir, touched)| {
                by.entry(key).or_default().push((dir, touched));
                by
            },
        )
        .into_iter()
        .flat_map(|(key, mut dirs)| {
            dirs.sort_by_key(|(_, touched)| std::cmp::Reverse(*touched));
            let keep = in_use.get(&key).copied().unwrap_or(0).max(KEEP_INCREMENTAL);
            dirs.into_iter().skip(keep)
        })
        .filter(|(_, touched)| *touched < cutoff)
        .map(|(dir, _)| dir)
        .collect()
}

fn freed_bytes(paths: &[&PathBuf]) -> u64 {
    let mut seen: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();
    paths.iter().for_each(|p| walk(p, &mut seen));
    seen.values()
        .filter(|(_, links, found)| found >= links)
        .map(|(bytes, _, _)| bytes)
        .sum()
}

fn walk(path: &Path, seen: &mut HashMap<(u64, u64), (u64, u64, u64)>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    match meta.is_dir() {
        true => std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .for_each(|e| walk(&e.path(), seen)),
        false => {
            let (id, bytes, links) = file_id(&meta);
            seen.entry(id).or_insert((bytes, links, 0)).2 += 1;
        }
    }
}

#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> ((u64, u64), u64, u64) {
    use std::os::unix::fs::MetadataExt;
    ((meta.dev(), meta.ino()), meta.blocks() * 512, meta.nlink())
}

#[cfg(not(unix))]
fn file_id(meta: &std::fs::Metadata) -> ((u64, u64), u64, u64) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    ((0, id), meta.len(), 1)
}
