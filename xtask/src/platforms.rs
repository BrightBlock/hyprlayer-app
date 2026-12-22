use crate::cmd::{Cmd, dry_run};
use crate::e2e::select::{E2E, say, to_stderr};
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Linux,
    Windows,
    Macos,
}

pub const SKIP: &str = "--skip-platform";

impl Platform {
    pub const ALL: [Platform; 3] = [Self::Linux, Self::Windows, Self::Macos];

    pub fn name(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Macos => "macos",
        }
    }

    fn parse(word: &str) -> Result<Self> {
        match word {
            "linux" => Ok(Self::Linux),
            "windows" => Ok(Self::Windows),
            "macos" | "mac" => Ok(Self::Macos),
            _ => bail!("{SKIP} takes linux, windows or macos, not {word}"),
        }
    }

    pub fn reports(self, root: &Path) -> PathBuf {
        root.join("target/e2e/platforms").join(self.name())
    }

    fn log(self, root: &Path, kind: &str) -> PathBuf {
        root.join("target")
            .join(format!("{kind}-{}.log", self.name()))
    }
}

pub fn parse_skips(words: &[String]) -> Result<Vec<Platform>> {
    words
        .iter()
        .flat_map(|w| w.split(','))
        .filter(|w| !w.is_empty())
        .map(Platform::parse)
        .collect()
}

pub fn split_skips(args: &[String]) -> Result<(Vec<Platform>, Vec<String>)> {
    let mut skips = Vec::new();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.strip_prefix(&format!("{SKIP}=")) {
            Some(value) => skips.push(value.to_string()),
            None if arg == SKIP => match it.next() {
                Some(value) => skips.push(value.clone()),
                None => bail!("{SKIP} needs a platform: linux, windows or macos"),
            },
            None => rest.push(arg.clone()),
        }
    }
    Ok((parse_skips(&skips)?, rest))
}

pub fn any_left(skips: &[Platform]) -> Result<()> {
    match Platform::ALL.iter().all(|p| skips.contains(p)) {
        true => bail!("{SKIP} leaves out every platform, so nothing would run"),
        false => Ok(()),
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    Pass,
    Fail(String),
    NoMatch,
    Skipped,
    DryRun,
}

type Run<'a> = Box<dyn FnOnce(&std::fs::File) -> Result<i32> + Send + 'a>;

pub struct Leg<'a> {
    pub platform: Platform,
    pub check: Box<dyn FnOnce() -> Result<()> + Send + 'a>,
    pub run: Run<'a>,
}

pub struct Done {
    pub platform: Platform,
    pub outcome: Outcome,
    pub log: Option<PathBuf>,
    pub reports: usize,
    pub differs: Vec<PathBuf>,
}

fn outcome(code: Result<i32>, filtered: bool, log: &std::fs::File) -> Outcome {
    match code {
        Ok(_) if dry_run() => Outcome::DryRun,
        Ok(0) => Outcome::Pass,
        Ok(4) if filtered => Outcome::NoMatch,
        Ok(4) => Outcome::Fail("no test ran".into()),
        Ok(crate::gate::HELD) => {
            Outcome::Fail("another gate or full E2E run holds the host's lock".into())
        }
        Ok(crate::windows::LOW_DISK) => Outcome::Fail(
            "the Windows test host has under HYPRLAYER_E2E_WINDOWS_MIN_FREE_GB free after the prune (the log gives how much): see `cargo xtask e2e prune-windows --list`".into(),
        ),
        Ok(code) => Outcome::Fail(format!("exit {code}")),
        Err(e) => {
            use std::io::Write;
            let _ = writeln!(&*log, "{e:#}");
            Outcome::Fail(format!("{e:#}"))
        }
    }
}

pub fn run(
    root: &Path,
    kind: &str,
    skips: &[Platform],
    filtered: bool,
    legs: Vec<Leg<'_>>,
) -> Result<Vec<Done>> {
    any_left(skips)?;
    std::fs::create_dir_all(root.join("target"))?;
    let (mut run, skipped): (Vec<Leg>, Vec<Leg>) =
        legs.into_iter().partition(|l| !skips.contains(&l.platform));
    let refused: Vec<String> = run
        .iter_mut()
        .filter_map(|l| {
            let check = std::mem::replace(&mut l.check, Box::new(|| Ok(())));
            check()
                .err()
                .map(|e| format!("{}: {e:#}", l.platform.name()))
        })
        .collect();
    if !refused.is_empty() {
        bail!(
            "no leg started, since one cannot:\n  {}\nfix it, or leave that platform out with {SKIP} <platform>",
            refused.join("\n  ")
        );
    }
    if !dry_run() {
        run.iter().try_for_each(|l| {
            let dir = l.platform.reports(root);
            match dir.exists() {
                true => std::fs::remove_dir_all(&dir),
                false => Ok(()),
            }
        })?;
    }
    let go = |leg: Leg| -> (Platform, Outcome, PathBuf) {
        let path = leg.platform.log(root, kind);
        say(format!("{}: log {}", leg.platform.name(), path.display()));
        let outcome = match std::fs::File::create(&path) {
            Ok(log) => outcome((leg.run)(&log), filtered, &log),
            Err(e) => Outcome::Fail(format!("cannot write {}: {e}", path.display())),
        };
        (leg.platform, outcome, path)
    };
    let finished: Vec<(Platform, Outcome, PathBuf)> = match dry_run() {
        true => run
            .into_iter()
            .map(|leg| {
                say(format!("{} leg:", leg.platform.name()));
                go(leg)
            })
            .collect(),
        false => std::thread::scope(|scope| {
            let handles: Vec<_> = run
                .into_iter()
                .map(|leg| {
                    let platform = leg.platform;
                    (platform, scope.spawn(|| go(leg)))
                })
                .collect();
            handles
                .into_iter()
                .map(|(platform, h)| {
                    h.join().unwrap_or_else(|_| {
                        (
                            platform,
                            Outcome::Fail("the leg panicked".into()),
                            platform.log(root, kind),
                        )
                    })
                })
                .collect()
        }),
    };
    let done = finished
        .into_iter()
        .map(|(platform, outcome, log)| {
            let (reports, differs) = compare(root, &platform.reports(root));
            let outcome = match (&outcome, differs.is_empty(), reports) {
                (Outcome::Pass, false, _) => Outcome::Fail(format!(
                    "{} reports differ from their goldens",
                    differs.len()
                )),
                (Outcome::Pass, true, 0) if !filtered => {
                    Outcome::Fail("no reports came back from the host".into())
                }
                _ => outcome,
            };
            Done {
                platform,
                outcome,
                log: Some(log),
                reports,
                differs,
            }
        })
        .chain(skipped.into_iter().map(|l| Done {
            platform: l.platform,
            outcome: Outcome::Skipped,
            log: None,
            reports: 0,
            differs: Vec::new(),
        }));
    let mut done: Vec<Done> = done.collect();
    done.sort_by_key(|d| Platform::ALL.iter().position(|p| *p == d.platform));
    Ok(done)
}

fn same_json(a: &Path, b: &Path) -> bool {
    let read = |p: &Path| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    };
    matches!((read(a), read(b)), (Some(x), Some(y)) if x == y)
}

fn compare(root: &Path, dir: &Path) -> (usize, Vec<PathBuf>) {
    let mut reports: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path().join("report.json")))
        .filter(|r| r.is_file())
        .collect();
    reports.sort();
    let differs = reports
        .iter()
        .filter(|r| {
            let name = r
                .parent()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let golden = root.join(E2E).join("golden").join(format!("{name}.json"));
            golden.is_file() && !same_json(r, &golden)
        })
        .cloned()
        .collect();
    (reports.len(), differs)
}

pub fn with_reports(code: i32, fetched: Result<()>) -> Result<i32> {
    match (code, fetched) {
        (0, Err(e)) => Err(e.context("the tests passed, but their reports did not all come back")),
        (_, Err(e)) => {
            say(format!("the reports did not all come back: {e:#}"));
            Ok(code)
        }
        (_, Ok(())) => Ok(code),
    }
}

fn collect_local(root: &Path, target: &Path, since: SystemTime) -> Result<()> {
    let out = Platform::Macos.reports(root);
    let from = target.join("e2e");
    std::fs::read_dir(&from)
        .with_context(|| format!("reading {}", from.display()))?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|dir| dir.join("report.json").is_file())
        .filter(|dir| {
            std::fs::metadata(dir.join("report.json"))
                .and_then(|m| m.modified())
                .is_ok_and(|m| m >= since)
        })
        .try_for_each(|dir| {
            let to = out.join(dir.file_name().unwrap_or_default());
            std::fs::create_dir_all(&to)?;
            std::fs::copy(dir.join("report.json"), to.join("report.json")).map(drop)
        })?;
    Ok(())
}

pub fn local_e2e_full(
    root: &Path,
    args: &[String],
    without: &[&str],
    log: &std::fs::File,
) -> Result<i32> {
    let target = match dry_run() {
        true => root.join("target"),
        false => crate::prune::target_dir(root)?,
    };
    let since = SystemTime::now();
    let cmd = Cmd::new(std::env::current_exe()?.to_string_lossy())
        .args(["e2e", "full"])
        .args(args)
        .env("E2E_HOST", "local");
    let code = without
        .iter()
        .fold(cmd, |cmd, var| cmd.env_remove(*var))
        .dir(root)
        .stdin(Vec::new())
        .forward_signals()
        .code_logged(log)?;
    match dry_run() {
        true => Ok(code),
        false => with_reports(code, collect_local(root, &target, since)),
    }
}

pub fn summary(root: &Path, done: &[Done]) {
    let tail = Regex::new(r"^ *(Summary \[|(FAIL|SIGSEGV|TIMEOUT) \[)").expect("a valid regex");
    let rel = |p: &Path| {
        p.strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    };
    say("per platform:");
    done.iter().for_each(|d| {
        let word = match &d.outcome {
            Outcome::Pass => "PASS".to_string(),
            Outcome::Fail(why) => format!("FAIL ({why})"),
            Outcome::NoMatch => "no test matched the -E filter".to_string(),
            Outcome::Skipped => format!("SKIPPED ({SKIP}): not run, not passed"),
            Outcome::DryRun => "dry run: printed, not run".to_string(),
        };
        to_stderr(format!("  {:<8} {word}", d.platform.name()));
        if !matches!(d.outcome, Outcome::Skipped | Outcome::DryRun) {
            to_stderr(format!(
                "           goldens: {} reports, {} differ; reports in {}/{}",
                d.reports,
                d.differs.len(),
                rel(&d.platform.reports(root)),
                d.log
                    .as_deref()
                    .map(|l| format!("; log {}", rel(l)))
                    .unwrap_or_default()
            ));
        }
        d.differs
            .iter()
            .for_each(|r| to_stderr(format!("           differs: {}", rel(r))));
        let text = d
            .log
            .as_deref()
            .and_then(|l| std::fs::read_to_string(l).ok())
            .unwrap_or_default();
        let mut seen = std::collections::BTreeSet::new();
        text.lines()
            .filter(|l| tail.is_match(l))
            .map(str::trim)
            .filter(|l| seen.insert(l.to_string()))
            .for_each(|l| to_stderr(format!("           {l}")));
    });
}

pub fn code(done: &[Done]) -> i32 {
    let ran: Vec<&Done> = done
        .iter()
        .filter(|d| d.outcome != Outcome::Skipped)
        .collect();
    match (
        ran.iter().any(|d| matches!(d.outcome, Outcome::Fail(_))),
        ran.iter().all(|d| d.outcome == Outcome::NoMatch),
    ) {
        (true, _) => 1,
        (false, true) => 4,
        (false, false) => 0,
    }
}

pub fn fetch_linux_reports(root: &Path, log: &std::fs::File) -> Result<()> {
    let dest = Platform::Linux.reports(root);
    crate::config::load_hosts();
    let host = crate::gate::TestHost::from_env()?.with_tree(root);
    if !dry_run() {
        std::fs::create_dir_all(&dest)?;
    }
    let code = host.fetch_logged(
        "target/e2e/",
        &format!("{}/", dest.display()),
        &[
            "-m",
            "--exclude=/cli*/",
            "--exclude=/server/",
            "--exclude=/linux*/",
            "--exclude=/remote/",
            "--exclude=/platforms/",
            "--include=/*/",
            "--include=/*/report.json",
            "--exclude=*",
        ],
        log,
    )?;
    match code {
        0 => Ok(()),
        _ => bail!("fetching the Linux reports failed (rsync exit {code})"),
    }
}

pub fn check_linux() -> Result<()> {
    crate::config::load_hosts();
    crate::gate::TestHost::from_env()?.probe()
}

pub fn check_windows() -> Result<()> {
    crate::config::load_hosts();
    let host = crate::windows::test_host()?;
    match dry_run() {
        true => {
            println!(
                "  \x1b[2mwould check {host} is reachable and runs neither Hyprlayer nor its server\x1b[0m"
            );
            Ok(())
        }
        false => crate::windows::idle_check(&host),
    }
}

pub fn check_here() -> Result<()> {
    match crate::gate::local_free()? {
        true => Ok(()),
        false => bail!("another release gate or full E2E run holds this Mac's gate lock"),
    }
}
