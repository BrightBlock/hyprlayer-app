use crate::cmd::Cmd;
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

pub const E2E: &str = "crates/hyprlayer-e2e";
pub const MAP: &str = "crates/hyprlayer-e2e/affected.toml";
const ROOTS: [&str; 2] = [
    "crates/hyprlayer-e2e/tests/e2e.rs",
    "crates/hyprlayer-e2e/tests/e2e_gpui.rs",
];
const GPUI_ROOT: &str = "crates/hyprlayer-e2e/tests/e2e_gpui.rs";

pub const SMOKES: [(&str, &str); 4] = [
    ("claude", "claude_driver_smoke"),
    ("codex", "codex_driver_smoke"),
    ("opencode", "opencode_driver_smoke"),
    ("prompts", "pty_prompt_smoke"),
];
const SCREEN_BASELINE: &str =
    "test(=shared_terminal_screen::baseline::shared_terminal_screen_baseline)";
pub const CONTAINERS: &str =
    "test(/^remote_/) | test(=server_memory::remote_server_memory) | test(/^ssh_sign_in::/)";

static MOD_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^mod ([a-z0-9_]+);").expect("a valid regex"));
static SAFE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_./=:@,+-]+$").expect("a valid regex"));

pub fn say(msg: impl AsRef<str>) {
    to_stderr(format!("e2e: {}", msg.as_ref()));
}

pub fn to_stderr(line: impl AsRef<str>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{}", line.as_ref());
}

pub fn to_stdout(line: impl AsRef<str>) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{}", line.as_ref());
}

pub fn module(name: &str) -> String {
    format!("test(/^{name}::/)")
}

fn scenarios(names: &[String]) -> String {
    format!("test(/^({})::/)", names.join("|"))
}

pub fn gate_filter() -> String {
    let excluded: Vec<String> = SMOKES
        .iter()
        .map(|(_, m)| module(m))
        .chain([SCREEN_BASELINE.to_string()])
        .collect();
    format!("not ({})", excluded.join(" | "))
}

pub fn quoted<S: AsRef<str>>(words: &[S]) -> String {
    words
        .iter()
        .map(|w| match SAFE_WORD.is_match(w.as_ref()) {
            true => w.as_ref().to_string(),
            false => format!("'{}'", w.as_ref().replace('\'', r"'\''")),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    fn class(p: &[char], c: char) -> Option<(bool, usize)> {
        let negated = matches!(p.first(), Some('!' | '^'));
        let start = usize::from(negated);
        let close = (start + 1..p.len()).find(|&i| p[i] == ']')?;
        let set = &p[start..close];
        let mut i = 0;
        let mut hit = false;
        while i < set.len() {
            if i + 2 < set.len() && set[i + 1] == '-' {
                hit |= (set[i]..=set[i + 2]).contains(&c);
                i += 3;
            } else {
                hit |= set[i] == c;
                i += 1;
            }
        }
        Some((hit != negated, close + 1))
    }
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some('[') => match (t.first(), class(&p[1..], *t.first().unwrap_or(&'\0'))) {
                (Some(_), Some((true, used))) => go(&p[1 + used..], &t[1..]),
                (Some(_), Some((false, _))) | (None, _) => false,
                (Some(c), None) => *c == '[' && go(&p[1..], &t[1..]),
            },
            Some('\\') if p.len() > 1 => t.first() == Some(&p[1]) && go(&p[2..], &t[1..]),
            Some(c) => t.first() == Some(c) && go(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}

pub struct Map {
    pub lines: Vec<(String, Vec<String>)>,
}

impl Map {
    pub fn load(root: &Path) -> Result<Self> {
        let names = |key: &str, value: &toml::Value| -> Result<Vec<String>> {
            value
                .as_array()
                .with_context(|| format!("{MAP}: {key} is not an array"))?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .with_context(|| format!("{MAP}: {key} holds a non-string entry"))
                })
                .collect()
        };
        let src =
            std::fs::read_to_string(root.join(MAP)).with_context(|| format!("reading {MAP}"))?;
        let table: toml::Table = src.parse().with_context(|| format!("parsing {MAP}"))?;
        let expand = |name: String| -> Result<Vec<String>> {
            match name.starts_with('@') {
                true => names(
                    &name,
                    table
                        .get(&name)
                        .with_context(|| format!("{MAP}: no group {name}"))?,
                ),
                false => Ok(vec![name]),
            }
        };
        let mut lines: Vec<(String, Vec<String>)> = table
            .iter()
            .filter(|(glob, _)| !glob.starts_with('@'))
            .map(|(glob, value)| {
                let tests = names(glob, value)?
                    .into_iter()
                    .map(expand)
                    .collect::<Result<Vec<_>>>()?
                    .concat();
                Ok((glob.clone(), tests))
            })
            .collect::<Result<_>>()?;
        lines.sort_by_key(|(glob, _)| src.find(&format!("\"{glob}\"")));
        let stale: Vec<String> = lines
            .iter()
            .map(|(glob, tests)| {
                let tracked = !Cmd::new("git")
                    .args(["ls-files", "--", glob])
                    .dir(root)
                    .read()?
                    .is_empty();
                Ok((!tracked)
                    .then(|| glob.clone())
                    .into_iter()
                    .chain(
                        tests
                            .iter()
                            .filter(|t| !root.join(format!("{E2E}/tests/{t}.rs")).is_file())
                            .map(|t| format!("{glob} names {t}, which has no {E2E}/tests/{t}.rs")),
                    )
                    .collect::<Vec<_>>())
            })
            .collect::<Result<Vec<_>>>()?
            .concat();
        if !stale.is_empty() {
            bail!(
                "{MAP} is stale: a file or test it names was moved or deleted. Retarget each line to where the code lives now, or remove it:\n  {}",
                stale.join("\n  ")
            );
        }
        Ok(Self { lines })
    }
}

pub fn base(root: &Path) -> Result<String> {
    if !Cmd::new("git")
        .args(["fetch", "-q", "origin", "main"])
        .dir(root)
        .status()
    {
        say("fetch failed; diffing against the local origin/main");
    }
    Cmd::new("git")
        .args(["merge-base", "origin/main", "HEAD"])
        .dir(root)
        .read()
}

pub fn changed(root: &Path, base: &str) -> Result<BTreeSet<String>> {
    let git = |args: &[&str]| Cmd::new("git").args(args).dir(root).read();
    Ok(git(&["diff", "--name-only", "--no-renames", base])?
        .lines()
        .chain(git(&["ls-files", "--others", "--exclude-standard"])?.lines())
        .map(str::to_string)
        .collect())
}

fn root_mods(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| MOD_LINE.captures(l).map(|c| c[1].to_string()))
        .collect()
}

fn root_rest(text: &str) -> String {
    text.split('\n')
        .filter(|l| !MOD_LINE.is_match(l))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end_matches('\n')
        .to_string()
}

fn root_tests(root: &Path, base: &str, path: &str) -> Result<Option<Vec<String>>> {
    let now = std::fs::read_to_string(root.join(path))?;
    let Ok(was) = Cmd::new("git")
        .args(["show", &format!("{base}:{path}")])
        .dir(root)
        .read()
    else {
        return Ok(Some(root_mods(&now)));
    };
    let (was_mods, now_mods): (BTreeSet<String>, BTreeSet<String>) = (
        root_mods(&was).into_iter().collect(),
        root_mods(&now).into_iter().collect(),
    );
    match root_rest(&was) != root_rest(&now) || !was_mods.is_subset(&now_mods) {
        true => {
            say(format!("{path} changed beyond added mod lines"));
            Ok(None)
        }
        false => Ok(Some(now_mods.difference(&was_mods).cloned().collect())),
    }
}

fn golden_owners(root: &Path, golden: &str) -> Result<Vec<String>> {
    let name = Path::new(golden)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let needle = format!("\"{}\"", name.strip_suffix(".json").unwrap_or(&name));
    let mut owners: Vec<String> = std::fs::read_dir(root.join(E2E).join("tests"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter(|p| std::fs::read_to_string(p).is_ok_and(|t| t.contains(&needle)))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    owners.sort();
    Ok(owners)
}

pub fn gpui_mods(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join(GPUI_ROOT))
        .map(|t| root_mods(&t))
        .unwrap_or_default()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    Full,
    Scenarios(Vec<String>),
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Scenarios(names) if names.is_empty())
    }

    pub fn names(&self) -> Vec<String> {
        match self {
            Self::Full => vec!["full".to_string()],
            Self::Scenarios(names) => names.clone(),
        }
    }
}

pub fn select(root: &Path, base: &str) -> Result<Selection> {
    let map = Map::load(root)?;
    let tests_glob = format!("{E2E}/tests/*.rs");
    let golden_glob = format!("{E2E}/golden/*.json");
    let hits = changed(root, base)?
        .into_iter()
        .map(|f| {
            let exists = root.join(&f).is_file();
            if ROOTS.contains(&f.as_str()) {
                if exists {
                    return root_tests(root, base, &f);
                }
            } else if glob_match(&tests_glob, &f) {
                return Ok(Some(
                    exists
                        .then(|| Path::new(&f).file_stem())
                        .flatten()
                        .map(|s| s.to_string_lossy().into_owned())
                        .into_iter()
                        .collect(),
                ));
            } else if glob_match(&golden_glob, &f) {
                let owners = golden_owners(root, &f)?;
                if !owners.is_empty() {
                    return Ok(Some(owners));
                }
            }
            let matched: Vec<&(String, Vec<String>)> = map
                .lines
                .iter()
                .filter(|(glob, _)| glob_match(glob, &f))
                .collect();
            match matched.is_empty() {
                true => {
                    say(format!("{f} is outside {MAP}"));
                    Ok(None)
                }
                false => Ok(Some(
                    matched
                        .into_iter()
                        .flat_map(|(_, tests)| tests.iter().cloned())
                        .collect(),
                )),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(match hits.iter().any(Option::is_none) {
        true => Selection::Full,
        false => Selection::Scenarios(
            hits.into_iter()
                .flatten()
                .flatten()
                .filter(|t| !t.is_empty())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        ),
    })
}

#[derive(Default)]
pub struct UserArgs {
    pub filters: Vec<String>,
    pub args: Vec<String>,
}

impl UserArgs {
    pub fn split(raw: &[String]) -> Result<Self> {
        let mut out = Self::default();
        let mut it = raw.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-E" | "--filterset" | "--filter-expr" => out.filters.push(
                    it.next()
                        .with_context(|| format!("{arg} needs a filterset"))?
                        .clone(),
                ),
                a if ["-E=", "--filterset=", "--filter-expr="]
                    .iter()
                    .any(|p| a.starts_with(p)) =>
                {
                    out.filters
                        .push(a.split_once('=').map(|(_, v)| v).unwrap_or("").to_string())
                }
                a if a.len() > 2 && a.starts_with("-E") => out.filters.push(a[2..].to_string()),
                a => out.args.push(a.to_string()),
            }
        }
        Ok(out)
    }

    pub fn filterset(&self, selection: &str) -> String {
        let user = self
            .filters
            .iter()
            .map(|f| format!("({f})"))
            .collect::<Vec<_>>()
            .join(" | ");
        match (selection.is_empty(), user.is_empty()) {
            (false, false) => format!("({selection}) & ({user})"),
            _ => format!("{selection}{user}"),
        }
    }
}

pub fn gives(args: &[String], flags: &[&str]) -> bool {
    args.iter().take_while(|a| *a != "--").any(|a| {
        flags.iter().any(|f| match f.starts_with("--") {
            true => a
                .strip_prefix(f)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('=')),
            false => a.starts_with(f),
        })
    })
}

pub fn keep_going(args: &[String]) -> Vec<String> {
    let set = gives(
        args,
        &[
            "--no-fail-fast",
            "--nff",
            "--fail-fast",
            "--ff",
            "--max-fail",
            "--no-run",
        ],
    );
    (!set)
        .then(|| "--no-fail-fast".to_string())
        .into_iter()
        .chain(args.iter().cloned())
        .collect()
}

pub struct Leg {
    pub gpui: bool,
    pub ignored: Option<&'static str>,
    pub filter: String,
}

impl Leg {
    pub fn binary(&self) -> &'static str {
        match self.gpui {
            true => "e2e_gpui",
            false => "e2e",
        }
    }

    pub fn nextest(&self) -> Vec<String> {
        ["nextest", "run", "-p", "hyprlayer-e2e"]
            .into_iter()
            .chain(
                self.gpui
                    .then_some(["--features", "gpui"])
                    .into_iter()
                    .flatten(),
            )
            .chain(["--test", self.binary()])
            .chain(
                self.ignored
                    .map(|i| ["--run-ignored", i])
                    .into_iter()
                    .flatten(),
            )
            .map(str::to_string)
            .collect()
    }

    pub fn command(&self, user: &UserArgs) -> Vec<String> {
        let filter = user.filterset(&self.filter);
        std::iter::once("cargo".to_string())
            .chain(self.nextest())
            .chain(
                (!filter.is_empty())
                    .then(|| ["-E".to_string(), filter])
                    .into_iter()
                    .flatten(),
            )
            .chain(user.args.iter().cloned())
            .collect()
    }
}

pub fn legs(selection: &Selection, gpui: &[String]) -> Vec<Leg> {
    let leg = |is_gpui: bool, filter: String| Leg {
        gpui: is_gpui,
        ignored: None,
        filter,
    };
    match selection {
        Selection::Full => vec![leg(false, String::new()), leg(true, String::new())],
        Selection::Scenarios(names) => {
            let (ui, plain): (Vec<String>, Vec<String>) =
                names.iter().cloned().partition(|n| gpui.contains(n));
            [(false, plain), (true, ui)]
                .into_iter()
                .filter(|(_, names)| !names.is_empty())
                .map(|(is_gpui, names)| leg(is_gpui, scenarios(&names)))
                .collect()
        }
    }
}
