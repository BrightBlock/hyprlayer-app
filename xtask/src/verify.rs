use crate::cmd::Cmd;
use crate::e2e::select::{base, changed, quoted, to_stderr, to_stdout};
use crate::git::{git, is_ancestor};
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::path::Path;

const MAP: &str = "crates/hyprlayer-verify/affected.toml";
const CRATE: &str = "crates/hyprlayer-verify/";
const TRAILER: &str = "Model-Reviewed:";
// WHY: the merge queue tests squashes that drop the branches' messages; each PR's own Lint has read those.
const QUEUE: &str = "merge-line@localhost";

const USAGE: &str = "\
usage: cargo xtask verify <command>
  affected [args…]        checks the klaw areas this branch's own changes reach (crates/hyprlayer-verify/affected.toml),
                          then names those whose code changed but whose model did not
  all [args…]             checks every area
  list                    prints the areas affected would check
  diff <area> <commit>    git diff --stat of the area's code since that commit
  check                   the affected.toml and model review checks (cargo xtask lint)
  args go to hyprlayer-verify: --only TEXT, --config NAME, --out DIR, --audit STATES";

fn say(msg: impl AsRef<str>) {
    to_stderr(format!("verify: {}", msg.as_ref()));
}

struct Area {
    name: String,
    code: Vec<String>,
}

impl Area {
    fn covers(&self, path: &str) -> bool {
        self.code.iter().any(|code| {
            path.strip_prefix(code.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    fn models(&self, path: &str) -> bool {
        path.strip_prefix(CRATE)
            .and_then(|p| p.strip_prefix("src/models/"))
            .and_then(|p| p.strip_prefix(&self.name.replace('-', "_")))
            .is_some_and(|rest| rest == ".rs" || rest.starts_with('/'))
    }

    fn judges(&self, path: &str) -> bool {
        path.strip_prefix(&skill(&self.name))
            .is_some_and(|file| ["/check.sh", "/expected.txt"].contains(&file))
    }
}

fn skill(area: &str) -> String {
    format!(".claude/skills/verify-{area}")
}

fn tracked(root: &Path, path: &str) -> Result<Vec<String>> {
    Ok(git(root)
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .args(["--", path])
        .read()?
        .lines()
        .filter(|file| root.join(file).is_file())
        .map(str::to_string)
        .collect())
}

fn load(root: &Path) -> Result<Vec<Area>> {
    let src = std::fs::read_to_string(root.join(MAP)).with_context(|| format!("reading {MAP}"))?;
    let table: toml::Table = src.parse().with_context(|| format!("parsing {MAP}"))?;
    let areas = table
        .iter()
        .map(|(name, area)| {
            let code = area
                .get("code")
                .and_then(toml::Value::as_array)
                .and_then(|code| {
                    code.iter()
                        .map(|path| path.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()
                })
                .filter(|code| !code.is_empty())
                .with_context(|| format!("{MAP}: [{name}] needs code = [\"path\", …]"))?;
            Ok(Area {
                name: name.clone(),
                code,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut problems = Vec::new();
    for area in &areas {
        for code in &area.code {
            if tracked(root, code)?.is_empty() {
                problems.push(format!(
                    "[{}] names {code}, which was moved or deleted: name where the code lives now",
                    area.name
                ));
            }
        }
        if !tracked(root, CRATE)?.iter().any(|path| area.models(path)) {
            problems.push(format!("[{}] has no model in {CRATE}src/models", area.name));
        }
    }
    for path in tracked(root, ".claude/skills/verify-*/expected.txt")? {
        if !areas.iter().any(|area| area.judges(&path)) {
            problems.push(format!("no area covers {path}: add its section"));
        }
    }
    if !problems.is_empty() {
        bail!("{MAP} is stale:\n  {}", problems.join("\n  "));
    }
    Ok(areas)
}

fn reached<'a>(areas: &'a [Area], changed: &BTreeSet<String>) -> Vec<&'a Area> {
    let harness = changed.iter().any(|path| {
        path.starts_with(CRATE) && path != MAP && !areas.iter().any(|area| area.models(path))
    });
    areas
        .iter()
        .filter(|area| {
            harness
                || changed
                    .iter()
                    .any(|path| area.covers(path) || area.models(path) || area.judges(path))
        })
        .collect()
}

struct Review {
    commit: String,
    areas: Vec<String>,
}

fn reviews(root: &Path, base: &str, areas: &[Area]) -> Result<Vec<Review>> {
    let log = git(root)
        .args(["log", "--format=%x1e%H%n%B", &format!("{base}..HEAD")])
        .read()?;
    let mut found = Vec::new();
    for entry in log.split('\u{1e}') {
        let mut lines = entry.lines();
        let commit = lines.next().unwrap_or_default().trim().to_string();
        for given in lines.filter_map(|line| line.trim().strip_prefix(TRAILER)) {
            let (names, why) = given.split_once(':').unwrap_or((given, ""));
            let names: Vec<String> = names.split(',').map(|n| n.trim().to_string()).collect();
            if let Some(name) = names.iter().find(|n| !areas.iter().any(|a| a.name == **n)) {
                bail!("{commit:.9}: {TRAILER}{given} names no area {name:?} of {MAP}");
            }
            if why.trim().is_empty() {
                bail!(
                    "{commit:.9}: {TRAILER}{given} needs a reason: {TRAILER} <area>[, <area>]: <why the model still matches>"
                );
            }
            found.push(Review {
                commit: commit.clone(),
                areas: names,
            });
        }
    }
    Ok(found)
}

fn unreviewed(root: &Path, base: &str, areas: &[Area]) -> Result<Vec<String>> {
    let on_branch = changed(root, base)?;
    let uncommitted = changed(root, "HEAD")?;
    let reviews = reviews(root, base, areas)?;
    let mut open = Vec::new();
    for area in areas {
        let code: Vec<&str> = on_branch
            .iter()
            .filter(|path| area.covers(path))
            .map(String::as_str)
            .collect();
        if code.is_empty() || on_branch.iter().any(|path| area.models(path)) {
            continue;
        }
        let commits = git(root)
            .args(["log", "--format=%H %ce", &format!("{base}..HEAD"), "--"])
            .args(&area.code)
            .read()?;
        let read = !uncommitted.iter().any(|path| area.covers(path))
            && commits
                .lines()
                .filter_map(|line| line.split_once(' '))
                .filter(|(_, committer)| *committer != QUEUE)
                .all(|(commit, _)| {
                    reviews.iter().any(|review| {
                        review.areas.contains(&area.name)
                            && is_ancestor(root, commit, &review.commit)
                    })
                });
        if !read {
            open.push(format!("{}: {}", area.name, code.join(", ")));
        }
    }
    Ok(open)
}

fn advice(open: &[String]) -> String {
    let names: Vec<&str> = open
        .iter()
        .filter_map(|line| line.split(':').next())
        .collect();
    format!(
        "this branch changes code these klaw models describe, and not the models:\n  {}\n\
         Read each diff against the area's .claude/skills/verify-<area>/SKILL.md. Change the model if it no longer\n\
         matches. If it still does, put this line in the message of the commit that changes the code, or a later one:\n  \
         {TRAILER} {}: <why the model still matches>",
        open.join("\n  "),
        names.join(", ")
    )
}

pub fn check(root: &Path) -> Result<()> {
    let areas = load(root)?;
    let Ok(base) = git(root).args(["merge-base", "origin/main", "HEAD"]).read() else {
        println!(
            "klaw-map: {} areas; no origin/main, so no model review check",
            areas.len()
        );
        return Ok(());
    };
    let open = unreviewed(root, &base, &areas)?;
    if !open.is_empty() {
        bail!("klaw-map: {}", advice(&open));
    }
    println!(
        "klaw-map: {} areas, every changed one's model changed or reviewed",
        areas.len()
    );
    Ok(())
}

fn klaw(root: &Path, areas: &[&Area], args: &[String]) -> Result<i32> {
    let command: Vec<String> = ["run", "-q", "--profile", "verify", "-p", "hyprlayer-verify"]
        .into_iter()
        .chain(["--"])
        .chain(areas.iter().map(|area| area.name.as_str()))
        .chain(args.iter().map(String::as_str))
        .map(str::to_string)
        .collect();
    say(format!("cargo {}", quoted(&command)));
    Cmd::new("cargo").args(command).dir(root).code()
}

pub fn run(root: &Path, args: &[String]) -> Result<i32> {
    let (command, rest) = args
        .split_first()
        .map_or(("", &[][..]), |(command, rest)| (command.as_str(), rest));
    match (command, rest) {
        ("affected", args) => {
            let areas = load(root)?;
            let base = base(root)?;
            let reached = reached(&areas, &changed(root, &base)?);
            if reached.is_empty() {
                say("no klaw model covers this branch's changes");
                return Ok(0);
            }
            let code = klaw(root, &reached, args)?;
            let open = unreviewed(root, &base, &areas)?;
            if !open.is_empty() {
                say(advice(&open));
            }
            Ok(code)
        }
        ("all", args) => klaw(root, &load(root)?.iter().collect::<Vec<_>>(), args),
        ("list", []) => {
            let areas = load(root)?;
            let base = base(root)?;
            let reached = reached(&areas, &changed(root, &base)?);
            if reached.is_empty() {
                say("no klaw model covers this branch's changes");
            }
            for area in reached {
                to_stdout(&area.name);
            }
            Ok(0)
        }
        ("diff", [name, commit]) => {
            let areas = load(root)?;
            let area = areas
                .iter()
                .find(|area| area.name == *name)
                .with_context(|| format!("{MAP} has no area {name}"))?;
            git(root)
                .args(["diff", "--stat", commit, "--"])
                .args(&area.code)
                .code()
        }
        ("check", []) => check(root).map(|()| 0),
        ("help" | "--help" | "-h", _) => {
            to_stdout(USAGE);
            Ok(0)
        }
        _ => {
            to_stderr(USAGE);
            Ok(2)
        }
    }
}
