use crate::cmd::{Cmd, dry_run};
use crate::config::{env, home};
use crate::names::Names;
use crate::processes::Processes;
use crate::{prune, ui};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const HOUR: Duration = Duration::from_secs(3600);
const THROWAWAY_IDLE: Duration = HOUR;
const WORKTREE_IDLE: Duration = Duration::from_secs(12 * 3600);
const BUDGET: Duration = Duration::from_secs(120);
const DEPTH: usize = 10;

const CARGO_DIRS: [&str; 5] = ["examples", "incremental", ".fingerprint", "deps", "build"];
const CARGO_FILES: [&str; 11] = [
    "", "d", "rlib", "rmeta", "dylib", "so", "a", "dll", "lib", "exe", "pdb",
];
const RUN_COPIES: [&str; 3] = ["server", "linux", "linux-amd64"];
const CRATES: [&str; 8] = [
    "hyprlayer-models",
    "hyprlayer-core",
    "hyprlayer-proto",
    "hyprlayer-server",
    "hyprlayer-client",
    "hyprlayer-ui",
    "hyprlayer-desktop",
    "hyprlayer-e2e",
];

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    List,
    Remove,
}

impl Mode {
    fn now() -> Result<Self> {
        match env("HYPRLAYER_SWEEP").as_deref() {
            // WHY: prune-e2e.ps1 cleans the Windows test host.
            _ if dry_run() || cfg!(windows) => Ok(Self::Off),
            Some("off") => Ok(Self::Off),
            Some("list") => Ok(Self::List),
            None => Ok(Self::Remove),
            Some(other) => bail!("HYPRLAYER_SWEEP is off or list, not {other}"),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Throwaway,
    Worktree,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Self::Throwaway => "throwaway copy",
            Self::Worktree => "worktree",
        }
    }

    fn idle(self) -> Duration {
        match self {
            Self::Throwaway => THROWAWAY_IDLE,
            Self::Worktree => WORKTREE_IDLE,
        }
    }
}

struct Build {
    target: PathBuf,
    profiles: Vec<PathBuf>,
    place: Place,
}

enum Verdict {
    Goes(String),
    Stays(String),
}

#[derive(Clone, Copy)]
enum When {
    Idle,
    Now,
}

pub fn after(root: &Path) {
    let kept = env("HYPRLAYER_E2E_KEEP").is_some();
    let ended = || -> Result<bool> {
        if kept || Mode::now()? != Mode::Remove {
            return Ok(false);
        }
        let Ok(target) = std::fs::canonicalize(prune::target_dir(root)?) else {
            return Ok(true);
        };
        remove_run_copies(&target)?;
        let throwaway = place(&target, &throwaway_roots(root)) == Place::Throwaway;
        if throwaway {
            sweep(&builds_in(&[target], 2, root), When::Now, Mode::Remove)?;
        }
        Ok(throwaway)
    };
    match ended() {
        Ok(true) => {}
        Ok(false) => prune::after(root),
        Err(e) => {
            ui::warn(format!("sweep: {e:#}"));
            prune::after(root);
        }
    }
    idle(root);
}

pub fn idle(root: &Path) {
    let swept = Mode::now().and_then(|mode| match mode {
        Mode::Off => Ok(()),
        mode => match hold_host()? {
            Some(_held) => {
                sweep_volumes(root, mode);
                sweep(&everywhere(root), When::Idle, mode)
            }
            None => Ok(()),
        },
    });
    if let Err(e) = swept {
        ui::warn(format!("sweep: {e:#}"));
    }
}

pub fn cli(root: &Path, args: &[String]) -> Result<i32> {
    let list = dry_run() || args.iter().any(|a| a == "--list");
    let rest: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "--list")
        .collect();
    let mode = match list {
        true => Mode::List,
        false => Mode::now()?,
    };
    let below = |dir: &str| -> Result<Vec<Build>> {
        let dir = std::fs::canonicalize(dir).with_context(|| format!("resolving {dir}"))?;
        Ok(builds_in(&[dir], DEPTH, root))
    };
    match rest[..] {
        [] if list => {
            sweep_volumes(root, mode);
            sweep(&everywhere(root), When::Idle, mode)?
        }
        [] => after(root),
        [how @ ("--under" | "--now"), dir] => {
            let builds = below(dir)?;
            if builds.is_empty() {
                bail!("no cargo target folder at or below {dir}");
            }
            let when = match how {
                "--now" => When::Now,
                _ => When::Idle,
            };
            sweep(&builds, when, mode)?
        }
        _ => bail!("usage: cargo xtask sweep [--list] [--under <dir> | --now <dir>]"),
    }
    Ok(0)
}

fn sweep_volumes(root: &Path, mode: Mode) {
    let script = Cmd::new("bash")
        .arg(root.join("scripts/sweep-target-volumes.sh"))
        .timeout(BUDGET.as_secs());
    let script = match mode {
        Mode::List => script.env("HYPRLAYER_SWEEP", "list"),
        _ => script,
    };
    let _ = script.code();
}

fn hold_host() -> Result<Option<File>> {
    let dir = crate::e2e::cache();
    std::fs::create_dir_all(&dir)?;
    let lock = File::options()
        .create(true)
        .append(true)
        .open(dir.join("sweep.lock"))?;
    Ok(lock.try_lock().is_ok().then_some(lock))
}

fn everywhere(root: &Path) -> Vec<Build> {
    let checkouts = checkouts(root);
    builds_in(&throwaway_roots(root), DEPTH, root)
        .into_iter()
        .chain(builds_in(&checkouts, 2, root))
        .fold(Vec::new(), |mut all: Vec<Build>, build| {
            if !all.iter().any(|b| b.target == build.target) {
                all.push(build);
            }
            all
        })
}

fn throwaway_roots(root: &Path) -> Vec<PathBuf> {
    let data = match cfg!(target_os = "macos") {
        true => home().join("Library/Application Support"),
        false => env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local/share")),
    };
    let lead_scratch = [false, true]
        .into_iter()
        .filter_map(|dev| Names::load_with(root, dev).ok())
        .map(|names| data.join(names.get("IDENTIFIER")).join("lead-scratch"));
    [std::env::temp_dir(), "/tmp".into(), "/var/tmp".into()]
        .into_iter()
        .chain(lead_scratch)
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn checkouts(root: &Path) -> Vec<PathBuf> {
    // WHY: the Linux test host's synced trees have no .git, and git would then answer for a repo above them.
    let listed = match root.join(".git").exists() {
        true => Cmd::new("git")
            .args(["worktree", "list", "--porcelain"])
            .dir(root)
            .read()
            .unwrap_or_default(),
        false => String::new(),
    };
    let known: BTreeSet<PathBuf> = listed
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(PathBuf::from)
        .chain([root.to_path_buf()])
        .filter_map(|dir| std::fs::canonicalize(dir).ok())
        .collect();
    let beside: BTreeSet<PathBuf> = known
        .iter()
        .filter(|dir| !dir.join(".git").is_dir())
        .filter_map(|dir| dir.parent())
        .filter(|dir| *dir != home())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .flat_map(subdirs)
        .collect();
    known.union(&beside).cloned().collect()
}

fn place(path: &Path, throwaway: &[PathBuf]) -> Place {
    let subagents = path
        .ancestors()
        .any(|dir| dir.ends_with(".claude/worktrees"));
    match subagents || throwaway.iter().any(|root| path.starts_with(root)) {
        true => Place::Throwaway,
        false => Place::Worktree,
    }
}

fn entries(dir: &Path) -> Vec<std::fs::DirEntry> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    entries(dir)
        .iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn builds_in(starts: &[PathBuf], depth: usize, root: &Path) -> Vec<Build> {
    let throwaway = throwaway_roots(root);
    let mut found = Vec::new();
    let mut left: Vec<(PathBuf, usize)> = starts.iter().map(|s| (s.clone(), 0)).collect();
    while let Some((dir, at)) = left.pop() {
        let dirs = subdirs(&dir);
        let (profiles, others): (Vec<PathBuf>, Vec<PathBuf>) = dirs
            .into_iter()
            .partition(|d| d.join(".cargo-lock").is_file());
        let inside: Vec<PathBuf> = match (profiles.is_empty(), dir.join("Cargo.toml").is_file()) {
            (false, _) => others
                .into_iter()
                .filter(|d| name(d).matches('-').count() >= 2)
                .collect(),
            (true, true) => others
                .into_iter()
                .filter(|d| name(d).contains("target"))
                .collect(),
            (true, false) => others
                .into_iter()
                .filter(|d| ![".git", "node_modules"].contains(&name(d).as_str()))
                .collect(),
        };
        if !profiles.is_empty() {
            found.push(Build {
                place: place(&dir, &throwaway),
                target: dir,
                profiles,
            });
        }
        if at < depth {
            left.extend(inside.into_iter().map(|d| (d, at + 1)));
        }
    }
    found.sort_by(|a, b| a.target.cmp(&b.target));
    found
}

fn checkout(target: &Path) -> Option<&Path> {
    target.ancestors().skip(1).take(3).find(|dir| {
        dir.join("crates/hyprlayer-core/Cargo.toml").is_file()
            && dir.join("xtask/Cargo.toml").is_file()
    })
}

fn proof(target: &Path, profile: &Path) -> Option<String> {
    let built_from = |krate: &str, source: &str| {
        subdirs(&profile.join("build").join(krate))
            .iter()
            .flat_map(|unit| entries(&unit.join("out")))
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "d"))
            .any(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains(&format!(" {source}"))))
            .then(|| format!("cargo built it from {source}"))
    };
    CRATES
        .iter()
        .find_map(|krate| built_from(krate, &format!("crates/{krate}/src/")))
        .or_else(|| built_from("xtask", "xtask/src/prune.rs"))
        .or_else(|| checkout(target).map(|_| "it is in a copy of this repo".to_string()))
}

#[cfg(unix)]
fn touched(meta: &std::fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    // WHY: a copy that keeps mtimes looks as old as its original; its ctime is when it was made.
    let changed = SystemTime::UNIX_EPOCH + Duration::from_secs(meta.ctime().max(0) as u64);
    Some(meta.modified().ok()?.max(changed))
}

#[cfg(not(unix))]
fn touched(meta: &std::fs::Metadata) -> Option<SystemTime> {
    Some(meta.modified().ok()?.max(meta.created().ok()?))
}

fn idle_for(build: &Build) -> Duration {
    let inside = |dir: &Path| {
        entries(dir)
            .into_iter()
            .map(|e| e.path())
            .collect::<Vec<_>>()
    };
    let deep = build
        .profiles
        .iter()
        .flat_map(|profile| CARGO_DIRS.iter().map(|d| profile.join(d)))
        .chain(build.profiles.iter().cloned())
        .chain([build.target.join("e2e")]);
    let newest = deep
        .flat_map(|dir| inside(&dir))
        .chain(inside(&build.target))
        .chain([build.target.clone()])
        .filter_map(|p| std::fs::symlink_metadata(p).ok())
        .filter_map(|meta| touched(&meta))
        .max();
    newest
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .unwrap_or_default()
}

fn hold_locks(build: &Build) -> Option<Vec<File>> {
    let mut held = prune::hold_cargo_locks(&build.profiles)?;
    let steps = [Some(build.target.as_path()), build.target.parent()]
        .into_iter()
        .flatten()
        .filter_map(|dir| File::open(dir.join(prune::ACTIVE)).ok())
        .map(|file| file.try_lock().ok().map(|()| file))
        .collect::<Option<Vec<_>>>()?;
    held.extend(steps);
    Some(held)
}

fn still_wanted(build: &Build, idle: Duration, when: When) -> Option<String> {
    let own_clone = build.place == Place::Worktree
        && checkout(&build.target).is_some_and(|dir| dir.join(".git").is_dir());
    match (own_clone, when) {
        (true, _) => Some("a main checkout, which belongs to a person".to_string()),
        (false, When::Idle) if idle < build.place.idle() => Some(format!(
            "used {} ago, under the {} a {} gets",
            hours(idle),
            hours(build.place.idle()),
            build.place.name()
        )),
        _ => None,
    }
}

fn hours(time: Duration) -> String {
    match time.as_secs() {
        s if s < 5400 => format!("{} min", s / 60),
        s if s < 48 * 3600 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86400),
    }
}

fn verdict(
    build: &Build,
    profile: &Path,
    idle: Duration,
    when: When,
    processes: &Processes,
) -> Verdict {
    let Some(proof) = proof(&build.target, profile) else {
        return Verdict::Stays("nothing proves it is this repo's".to_string());
    };
    still_wanted(build, idle, when)
        .or_else(|| processes.user_of(profile, checkout(&build.target)))
        .map(Verdict::Stays)
        .unwrap_or_else(|| {
            Verdict::Goes(format!(
                "{}, idle {}; {proof}",
                build.place.name(),
                hours(idle)
            ))
        })
}

fn sweep(builds: &[Build], when: When, mode: Mode) -> Result<()> {
    match mode {
        Mode::Off => Ok(()),
        Mode::List => {
            let processes = Processes::now()?;
            builds.iter().for_each(|b| list(b, when, &processes));
            Ok(())
        }
        Mode::Remove => remove_builds(builds, when),
    }
}

fn remove_builds(builds: &[Build], when: When) -> Result<()> {
    let start = Instant::now();
    let mut freed = 0;
    for build in builds {
        if still_wanted(build, idle_for(build), when).is_some() {
            continue;
        }
        // WHY: the age and the processes are read once the locks are held, so no build can start after the look.
        let Some(_held) = hold_locks(build) else {
            continue;
        };
        let idle = idle_for(build);
        for profile in &build.profiles {
            let parts = cargo_output(profile);
            if parts.is_empty() {
                continue;
            }
            if start.elapsed() > BUDGET {
                say("out of time, the rest goes at the end of the next run");
                return Ok(());
            }
            let Verdict::Goes(why) = verdict(build, profile, idle, when, &Processes::now()?) else {
                continue;
            };
            let size = size(&parts);
            remove(&parts)?;
            freed += size;
            say(format!(
                "removed {} of build output from {} ({why})",
                gigabytes(size),
                profile.display()
            ));
        }
    }
    if freed > 0 {
        say(format!("freed {}", gigabytes(freed)));
    }
    Ok(())
}

fn list(build: &Build, when: When, processes: &Processes) {
    let idle = idle_for(build);
    let held = hold_locks(build).is_none();
    for profile in &build.profiles {
        let parts = cargo_output(profile);
        if parts.is_empty() {
            continue;
        }
        let (word, why) = match verdict(build, profile, idle, when, processes) {
            Verdict::Goes(_) if held => ("keeps", "a build or a recorded run holds it".to_string()),
            Verdict::Goes(why) => ("would remove", why),
            Verdict::Stays(why) => ("keeps", why),
        };
        println!(
            "{word}\t{}\t{}\t{why}",
            gigabytes(size(&parts)),
            profile.display()
        );
    }
}

fn size(parts: &[PathBuf]) -> u64 {
    prune::freed_bytes(&parts.iter().collect::<Vec<_>>())
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

fn say(msg: impl AsRef<str>) {
    crate::e2e::select::to_stderr(format!("sweep: {}", msg.as_ref()));
}

fn crate_name(file: &str) -> Option<String> {
    let stem = file.split('.').next().filter(|stem| !stem.is_empty())?;
    let stem = stem.strip_prefix("lib").unwrap_or(stem).replace('-', "_");
    Some(match stem.rsplit_once('_') {
        Some((name, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
            name.to_string()
        }
        _ => stem,
    })
}

fn cargo_output(profile: &Path) -> Vec<PathBuf> {
    let built: BTreeSet<String> = subdirs(&profile.join("build"))
        .iter()
        .flat_map(|package| subdirs(package))
        .map(|unit| unit.join("out"))
        .chain([profile.join("deps")])
        .flat_map(|dir| entries(&dir))
        .filter_map(|e| crate_name(&e.file_name().to_string_lossy()))
        .collect();
    let copied_up = entries(profile)
        .into_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            let extension = p.extension().unwrap_or_default().to_string_lossy();
            CARGO_FILES.contains(&extension.as_ref())
                && crate_name(&name(p)).is_some_and(|krate| built.contains(&krate))
        });
    // WHY: the copied-up files go first, since only the dirs after them say which files those are.
    copied_up
        .chain(
            CARGO_DIRS
                .iter()
                .map(|d| profile.join(d))
                .filter(|d| std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir())),
        )
        .collect()
}

fn remove(parts: &[PathBuf]) -> Result<()> {
    parts.iter().try_for_each(|p| {
        match p.is_dir() {
            true => std::fs::remove_dir_all(p),
            false => std::fs::remove_file(p),
        }
        .with_context(|| format!("removing {}", p.display()))
    })
}

fn remove_run_copies(target: &Path) -> Result<()> {
    let copies: Vec<PathBuf> = RUN_COPIES
        .iter()
        .map(|c| target.join("e2e").join(c))
        .filter(|c| std::fs::symlink_metadata(c).is_ok_and(|m| m.is_dir()))
        .collect();
    if copies.is_empty() {
        return Ok(());
    }
    let processes = Processes::now()?;
    let profiles = subdirs(target)
        .into_iter()
        .filter(|d| d.join(".cargo-lock").is_file() && name(d) != "xtask");
    // WHY: a test of another run in this checkout starts its server from the same copy.
    match profiles
        .chain(copies.clone())
        .find_map(|dir| processes.user_of(&dir, None))
    {
        Some(_) => Ok(()),
        None => remove(&copies),
    }
}
