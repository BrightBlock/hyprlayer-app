mod check;
mod kit;
mod models;

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;

use check::{Check, Options, Verdict};

pub struct Area {
    pub name: &'static str,
    pub separator: &'static str,
    pub checks: fn() -> Vec<Box<dyn Check>>,
}

const USAGE: &str = "usage: hyprlayer-verify [AREA...] [--only TEXT] [--out DIR] [--configs] [--every-value] [--audit STATES]
  AREA           the part of a verify-* skill's name after verify- (default: every area)
  --only TEXT    checks the configs whose name contains TEXT and compares nothing
  --config NAME  checks the one config with that name and compares nothing
  --out DIR      keeps the path to each broken rule there (default: target/verify)
  --configs      prints each config's constants and rules, and checks nothing
  --every-value  keeps the values a model drops because nothing reads them again
  --audit STATES first proves, on that many states, that the dropped values change nothing
  HYPRLAYER_VERIFY_THREADS sets the threads (default: half of this machine's)";

struct Args {
    areas: Vec<String>,
    only: Option<String>,
    config: Option<String>,
    out: PathBuf,
    configs: bool,
    options: Options,
}

fn root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn threads() -> Result<NonZeroUsize, String> {
    match std::env::var("HYPRLAYER_VERIFY_THREADS") {
        Ok(threads) => threads
            .parse()
            .map_err(|_| format!("HYPRLAYER_VERIFY_THREADS is not a number of threads: {threads}")),
        Err(_) => {
            let all = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
            Ok(NonZeroUsize::new(all / 2).unwrap_or(NonZeroUsize::MIN))
        }
    }
}

fn args() -> Result<Args, String> {
    let mut given = std::env::args().skip(1);
    let mut args = Args {
        areas: Vec::new(),
        only: None,
        config: None,
        out: root().join("target/verify"),
        configs: false,
        options: Options {
            threads: threads()?,
            every_value: false,
            audit: None,
        },
    };
    while let Some(arg) = given.next() {
        let mut value = || given.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--only" => args.only = Some(value()?),
            "--config" => args.config = Some(value()?),
            "--out" => args.out = value()?.into(),
            "--audit" => {
                let states = value()?;
                let states = states
                    .parse()
                    .map_err(|_| format!("not a number of states: {states}"))?;
                args.options.audit = Some(states);
            }
            "--configs" => args.configs = true,
            "--every-value" => args.options.every_value = true,
            area if models::AREAS.iter().any(|known| known.name == area) => args.areas.push(arg),
            _ => return Err(format!("unknown argument {arg}\n{USAGE}")),
        }
    }
    Ok(args)
}

fn expected(area: &Area) -> Result<BTreeSet<String>, String> {
    let file = root().join(format!(".claude/skills/verify-{}/expected.txt", area.name));
    let text =
        std::fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
    let verdict = |line: &str| {
        line.split('#')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    Ok(text
        .lines()
        .map(verdict)
        .filter(|line| !line.is_empty())
        .collect())
}

fn check(area: &Area, args: &Args) -> Result<bool, String> {
    let expected = expected(area)?;
    let mut got = BTreeSet::new();
    for config in (area.checks)() {
        let name = config.name();
        let left_out = |wanted: &Option<String>, same: fn(&str, &str) -> bool| {
            wanted.as_ref().is_some_and(|wanted| !same(name, wanted))
        };
        if left_out(&args.only, |name, only| name.contains(only))
            || left_out(&args.config, |name, config| name == config)
        {
            continue;
        }
        if args.configs {
            println!("{} {name} {}", area.name, config.describe());
            continue;
        }
        let outcome = config.run(&args.options);
        for finding in outcome.findings {
            let label = match name {
                "" => finding.rule.to_string(),
                _ => format!("{name}{}{}", area.separator, finding.rule),
            };
            let verdict = match finding.verdict {
                Verdict::Pass => "PASS",
                Verdict::Fail => "FAIL",
                Verdict::Error => "ERROR",
            };
            let line = format!("{verdict} {label}");
            println!("{line}");
            if let Some(path) = finding.path {
                check::keep(&args.out.join(area.name), &label, &path);
                if !expected.contains(&line) {
                    println!("{path}");
                }
            }
            got.insert(line);
        }
        eprintln!(
            "  {} {name}: {} states, {:.2}s",
            area.name,
            outcome
                .distinct
                .map_or("every rule broke,".into(), |states| states.to_string()),
            outcome.took.as_secs_f64()
        );
    }
    if args.only.is_some() || args.config.is_some() || args.configs {
        return Ok(true);
    }
    for line in expected.difference(&got) {
        println!("- {line}");
    }
    for line in got.difference(&expected) {
        println!("+ {line}");
    }
    let same = expected == got;
    println!(
        "{}: {} expected.txt",
        area.name,
        if same { "matches" } else { "differs from" }
    );
    Ok(same)
}

fn main() -> ExitCode {
    let checked = args().and_then(|args| {
        models::AREAS
            .iter()
            .filter(|area| args.areas.is_empty() || args.areas.iter().any(|name| name == area.name))
            .try_fold(true, |same, area| Ok(check(area, &args)? && same))
    });
    match checked {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
