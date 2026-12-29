use crate::cmd::{Cmd, dry_run};
use crate::config::{env, home};
use crate::names::Names;
use crate::processes::Processes;
use crate::{prune, ui, volumes};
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
const CRATES: [&str; 9] = [
    "hyprlayer-models",
    "hyprlayer-core",
    "hyprlayer-proto",
    "hyprlayer-server",
    "hyprlayer-client",
    "hyprlayer-ui",
    "hyprlayer-desktop",
    "hyprlayer-e2e",
    "hyprlayer-verify",
];

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Off,
    List,
    Remove,
}

impl Mode {
    pub fn now() -> Result<Self> {
        match env("HYPRLAYER_SWEEP").as_deref() {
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
    LeadScratch,
    Worktree,
}

impl Place {
    fn name(self) -> &'static str {
        match self {
            Self::Throwaway => "throwaway copy",
            Self::LeadScratch => "copy in lead-scratch",
            Self::Worktree => "worktree",
        }
    }

    fn idle(self) -> Duration {
        match self {
            Self::Throwaway => THROWAWAY_IDLE,
            Self::LeadScratch | Self::Worktree => WORKTREE_IDLE,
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
    let swept = Mode::now().and_then(|mode| match mode {
        Mode::Off => Ok(()),
        // WHY: prune-e2e.ps1 cleans the Windows test host.
        mode if dry_run() || cfg!(windows) => prune::after(root, mode),
        mode => clean(root, mode),
    });
    warn(swept);
}

fn warn(swept: Result<()>) {
    if let Err(e) = swept {
        ui::warn(format!("sweep: {e:#}"));
    }
}

fn clean(root: &Path, mode: Mode) -> Result<()> {
    need_home()?;
    let throwaway = match env("HYPRLAYER_E2E_KEEP") {
        Some(_) => Ok(false),
        None => own(root, mode),
    };
    if !matches!(throwaway, Ok(true)) {
        warn(prune::after(root, mode));
    }
    warn(throwaway.map(|_| ()));
    let _held = match mode {
        Mode::Remove => match hold_host()? {
            None => return Ok(()),
            held => held,
        },
        _ => None,
    };
    sweep_volumes(root, mode)?;
    sweep(root, &everywhere(root), When::Idle, mode)
}

fn own(root: &Path, mode: Mode) -> Result<bool> {
    let Ok(target) = std::fs::canonicalize(prune::target_dir(root)?) else {
        return Ok(true);
    };
    remove_run_copies(root, &target, mode)?;
    let throwaway = place(&target, &throwaway_roots(), &[]) == Place::Throwaway;
    if throwaway {
        sweep(root, &builds_in(&[target], 2, root), When::Now, mode)?;
    }
    Ok(throwaway)
}

// WHY: without a home the lock and the log would land in the current folder, and a home would pass for a folder of checkouts.
fn need_home() -> Result<()> {
    match home().is_absolute() && crate::e2e::cache().is_absolute() {
        true => Ok(()),
        false => bail!("HOME or XDG_CACHE_HOME names no folder, so nothing is swept"),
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
    if mode == Mode::Off {
        ui::say("sweep: HYPRLAYER_SWEEP is off, so nothing goes");
        return Ok(0);
    }
    need_home()?;
    let below = |dir: &str| -> Result<Vec<Build>> {
        let dir = std::fs::canonicalize(dir).with_context(|| format!("resolving {dir}"))?;
        Ok(builds_in(&[dir], DEPTH, root))
    };
    match rest[..] {
        [] => clean(root, mode)?,
        [how @ ("--under" | "--now"), dir] => {
            let builds = below(dir)?;
            if builds.is_empty() {
                bail!("no cargo target folder at or below {dir}");
            }
            let when = match how {
                "--now" => When::Now,
                _ => When::Idle,
            };
            sweep(root, &builds, when, mode)?
        }
        _ => bail!("usage: cargo xtask sweep [--list] [--under <dir> | --now <dir>]"),
    }
    Ok(0)
}

fn sweep_volumes(root: &Path, mode: Mode) -> Result<()> {
    for volume in volumes::finished(&archived(root))? {
        let volumes::Volume { name, size, why } = &volume;
        match mode {
            Mode::Off => {}
            Mode::List => println!("would remove\t{size}\tDocker volume {name}\t{why}"),
            Mode::Remove => match volumes::remove(&volume) {
                Ok(()) => say(
                    root,
                    format!("removed Docker volume {name}, {size} ({why})"),
                ),
                Err(e) => say(root, format!("left Docker volume {name}: {e}")),
            },
        }
    }
    Ok(())
}

// WHY: the Linux test host has no worktree list, so the machine that starts a run there sends these names along.
pub const ARCHIVED: &str = "HYPRLAYER_ARCHIVED_CHECKOUTS";

pub fn archived(root: &Path) -> BTreeSet<String> {
    match env(ARCHIVED) {
        Some(names) => names.split('/').map(str::to_string).collect(),
        None => crate::git::archived_worktrees(root),
    }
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
    let deep = [throwaway_roots(), lead_scratch(root)].concat();
    builds_in(&deep, DEPTH, root)
        .into_iter()
        .chain(builds_in(&checkouts, 2, root))
        .fold(Vec::new(), |mut all: Vec<Build>, build| {
            if !all.iter().any(|b| b.target == build.target) {
                all.push(build);
            }
            all
        })
}

fn throwaway_roots() -> Vec<PathBuf> {
    real([std::env::temp_dir(), "/tmp".into(), "/var/tmp".into()])
}

fn lead_scratch(root: &Path) -> Vec<PathBuf> {
    let data = match cfg!(target_os = "macos") {
        true => home().join("Library/Application Support"),
        false => env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local/share")),
    };
    real(
        [false, true]
            .into_iter()
            .filter_map(|dev| Names::load_with(root, dev).ok())
            .map(|names| data.join(names.get("IDENTIFIER")).join("lead-scratch")),
    )
}

fn real(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    dirs.into_iter()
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

fn place(path: &Path, throwaway: &[PathBuf], lead_scratch: &[PathBuf]) -> Place {
    let below = |roots: &[PathBuf]| roots.iter().any(|root| path.starts_with(root));
    let subagents = path
        .ancestors()
        .any(|dir| dir.ends_with(".claude/worktrees"));
    match (subagents || below(throwaway), below(lead_scratch)) {
        (true, _) => Place::Throwaway,
        (false, true) => Place::LeadScratch,
        (false, false) => Place::Worktree,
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
    let (throwaway, scratch) = (throwaway_roots(), lead_scratch(root));
    let mut found = Vec::new();
    let mut left: Vec<(PathBuf, usize)> = starts.iter().map(|s| (s.clone(), 0)).collect();
    while let Some((dir, at)) = left.pop() {
        let dirs = subdirs(&dir).into_iter().filter(|d| mine(d));
        let (profiles, others): (Vec<PathBuf>, Vec<PathBuf>) =
            dirs.partition(|d| d.join(".cargo-lock").is_file());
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
                place: place(&dir, &throwaway, &scratch),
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

#[cfg(unix)]
fn mine(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes no argument and always succeeds.
    let me = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.uid() == me)
}

#[cfg(not(unix))]
fn mine(_: &Path) -> bool {
    true
}

fn someone_elses(path: &Path) -> Option<PathBuf> {
    match mine(path) {
        false => Some(path.to_path_buf()),
        true if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) => entries(path)
            .iter()
            .find_map(|entry| someone_elses(&entry.path())),
        true => None,
    }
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
        // WHY: the process check cannot see what another user's processes have open.
        .or_else(|| {
            someone_elses(profile).map(|p| format!("{} belongs to another user", p.display()))
        })
        .map(Verdict::Stays)
        .unwrap_or_else(|| {
            Verdict::Goes(format!(
                "{}, idle {}; {proof}",
                build.place.name(),
                hours(idle)
            ))
        })
}

fn sweep(root: &Path, builds: &[Build], when: When, mode: Mode) -> Result<()> {
    match mode {
        Mode::Off => Ok(()),
        Mode::List => {
            let processes = Processes::now()?;
            builds.iter().for_each(|b| list(b, when, &processes));
            Ok(())
        }
        Mode::Remove => remove_builds(root, builds, when),
    }
}

fn remove_builds(root: &Path, builds: &[Build], when: When) -> Result<()> {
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
                say(
                    root,
                    "out of time, the rest goes at the end of the next run",
                );
                return Ok(());
            }
            let Verdict::Goes(why) = verdict(build, profile, idle, when, &Processes::now()?) else {
                continue;
            };
            let before = size(&parts);
            let removed = remove(&parts);
            let gone = before.saturating_sub(size(&parts));
            freed += gone;
            let (profile, gone) = (profile.display(), gigabytes(gone));
            say(
                root,
                match removed {
                    Ok(()) => format!("removed {profile}, {gone} of build output ({why})"),
                    Err(e) => format!("left part of {profile}, {gone} went: {e:#}"),
                },
            );
        }
    }
    if freed > 0 {
        say(root, format!("freed {}", gigabytes(freed)));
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

fn say(root: &Path, msg: impl AsRef<str>) {
    use std::io::Write;
    crate::e2e::select::to_stderr(format!("sweep: {}", msg.as_ref()));
    let line = format!(
        "{} {} (a run in {})\n",
        crate::files::utc_now(),
        msg.as_ref(),
        root.display()
    );
    let _ = File::options()
        .create(true)
        .append(true)
        .open(crate::e2e::cache().join("sweep.log"))
        .and_then(|mut log| log.write_all(line.as_bytes()));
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

fn remove_run_copies(root: &Path, target: &Path, mode: Mode) -> Result<()> {
    let copies: Vec<PathBuf> = RUN_COPIES
        .iter()
        .map(|c| target.join("e2e").join(c))
        .filter(|c| std::fs::symlink_metadata(c).is_ok_and(|m| m.is_dir()))
        .collect();
    if copies.is_empty() {
        return Ok(());
    }
    let build = Build {
        target: target.to_path_buf(),
        profiles: subdirs(target)
            .into_iter()
            .filter(|d| d.join(".cargo-lock").is_file() && name(d) != "xtask")
            .collect(),
        place: Place::Worktree,
    };
    // WHY: a test of another run in this checkout starts its server from the same copy, and between two tests only
    // that run's marker or its nextest shows.
    let Some(_held) = hold_locks(&build) else {
        return Ok(());
    };
    let processes = Processes::now()?;
    let used = build
        .profiles
        .iter()
        .chain(&copies)
        .find_map(|dir| processes.user_of(dir, checkout(target)));
    if used.is_some() {
        return Ok(());
    }
    copies.iter().try_for_each(|copy| {
        let copy = std::slice::from_ref(copy);
        let what = format!(
            "{}, {:.0} MB, this run's copied server",
            copy[0].display(),
            size(copy) as f64 / 1e6
        );
        match mode {
            Mode::Off => {}
            Mode::List => println!("would remove {what}"),
            Mode::Remove => {
                remove(copy)?;
                say(root, format!("removed {what}"));
            }
        }
        Ok(())
    })
}
