use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use crate::ssh::ConfigTrace;

use super::SshDestination;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Extension {
    Microsoft,
    Cursor,
    Windsurf,
}

impl Extension {
    // WHY: each parses `[user@]host[:port]` its own way and refuses or misreads other names; an
    // IPv6 host is untested there.
    pub(super) fn authority(self, destination: &SshDestination) -> Option<String> {
        let extra: &[char] = match self {
            Extension::Microsoft => &['@'],
            Extension::Cursor => &[],
            Extension::Windsurf => &['@', '\\'],
        };
        let user = destination.user.as_deref().unwrap_or_default();
        let user_ok = user.chars().all(|c| {
            c.is_ascii_alphanumeric() || ['.', '-', '_'].contains(&c) || extra.contains(&c)
        }) && !user.contains("\\x");
        (user_ok && !destination.host.contains(':'))
            .then(|| address(destination))
            .flatten()
    }
}

// WHY: an editor keeps an open window's address with all after its first `@` in lowercase, and
// restores that. Each extension also reads this hex of JSON, and writes it for its own windows.
fn address(destination: &SshDestination) -> Option<String> {
    let plain = destination.display();
    let folded = plain.split_once('@').map_or(plain.as_str(), |(_, at)| at);
    match folded.contains(|c: char| c.is_ascii_uppercase()) {
        true => serde_json::to_string(destination)
            .ok()
            .map(|json| json.bytes().map(|b| format!("{b:02x}")).collect()),
        false => Some(plain),
    }
}

// WHY: ssh's own limit on nested Includes.
const MAX_DEPTH: usize = 16;
const MAX_PATHS: usize = 100_000;
// WHY: an extension's time to match a name grows with a power of these, to minutes.
const MAX_STARS: usize = 5;

struct Budget {
    until: Instant,
    paths: usize,
}

impl Budget {
    fn spend(&mut self) -> Option<()> {
        self.paths = self.paths.checked_sub(1)?;
        (Instant::now() < self.until).then_some(())
    }
}

pub(super) struct Reading {
    trace: ConfigTrace,
    renaming: Vec<Hosts>,
    domains: Vec<(Vec<String>, Vec<String>)>,
    includes_folder: bool,
}

impl Reading {
    // WHY: covers every file an extension may read: those ssh read, which it names even from a
    // block it skipped, and any an Include leads only the extension to. `None` where one can't be
    // read as the extensions do, or there are too many to read by `until`.
    pub(super) fn of(trace: ConfigTrace, until: Instant) -> Option<Self> {
        let mut budget = Budget {
            until,
            paths: MAX_PATHS,
        };
        let files: Vec<&PathBuf> = trace.files.iter().filter(|file| !file.is_dir()).collect();
        let dirs: BTreeSet<&Path> = files.iter().filter_map(|file| file.parent()).collect();
        let mut unread: Vec<(PathBuf, usize)> = files
            .iter()
            .map(|file| Some((file.canonicalize().ok()?, 0)))
            .collect::<Option<_>>()?;
        let (mut read, mut expanded) = (BTreeSet::new(), BTreeSet::new());
        let mut config = Vec::new();
        let mut includes_folder = false;
        while let Some((file, depth)) = unread.pop() {
            if !read.insert(file.clone()) {
                continue;
            }
            budget.spend()?;
            (depth <= MAX_DEPTH).then_some(())?;
            let found = directives(&String::from_utf8_lossy(&std::fs::read(file).ok()?))?;
            let above = found
                .iter()
                .take_while(|d| !["host", "match"].contains(&d.keyword.as_str()))
                .count();
            let includes = found.iter().enumerate();
            for (at, include) in includes.filter(|(_, d)| d.keyword == "include") {
                let followed = at < above;
                for pattern in included(&include.words, &dirs)? {
                    if expanded.insert((followed, pattern.clone())) {
                        for path in expand(&pattern, &mut budget)? {
                            budget.spend()?;
                            includes_folder |= followed && path.is_dir();
                            unread.extend(
                                Some(path)
                                    .filter(|path| path.is_file())
                                    .and_then(|path| Some((path.canonicalize().ok()?, depth + 1))),
                            );
                        }
                    }
                }
            }
            config.push(found);
        }
        let blocks: Vec<Block> = config.iter().flat_map(|found| blocks(found)).collect();
        let mut patterns = blocks.iter().flat_map(|block| block.hosts.iter().flatten());
        (!patterns.any(|pattern| starry(pattern))).then_some(())?;
        Some(Self {
            renaming: blocks
                .iter()
                .filter(|block| block.values("hostname").next().is_some())
                .map(|block| block.hosts.clone())
                .collect(),
            domains: blocks
                .iter()
                .filter(|block| {
                    block
                        .values("canonicalizehostname")
                        .any(|on| *on == ["yes"])
                })
                .filter_map(|block| {
                    let domains = block
                        .values("canonicaldomains")
                        .filter(|domains| domains.len() > 1)
                        .flatten();
                    Some((block.hosts.clone()?, domains.cloned().collect()))
                })
                .collect(),
            includes_folder,
            trace,
        })
    }

    // WHY: Cursor's and Windsurf's extensions pass ssh the destination as it is, so a config they
    // can read is enough, but Windsurf's hangs on a folder matched by an Include it follows: one
    // above its file's first Host or Match. Microsoft's resolves the config itself and connects
    // elsewhere when its reading and ssh's differ.
    pub(super) fn reaches(&self, extension: Extension, destination: &SshDestination) -> bool {
        extension
            .authority(destination)
            .is_some_and(|authority| match extension {
                Extension::Microsoft => self.agrees(&authority, destination),
                Extension::Cursor => true,
                Extension::Windsurf => !self.includes_folder,
            })
    }

    // WHY: Remote-SSH looks up the authority, `host:port` and the host in turn, with `*` and `?`
    // matching across `@` and `:`, and each again under a domain its block completes it with. It
    // ignores a config that sets no HostName, and for one that does passes ssh the name it looked
    // up, without our port: right for a bare name, itself the first.
    fn agrees(&self, authority: &str, destination: &SshDestination) -> bool {
        let (host, port) = (&destination.host, destination.port);
        let ported = format!(
            "{host}:{}",
            port.map_or_else(|| "undefined".to_string(), |port| port.to_string())
        );
        let completed = |name: &str| -> Vec<String> {
            self.domains
                .iter()
                .filter(|(patterns, _)| patterns.iter().any(|pattern| touches(pattern, name)))
                .flat_map(|(_, domains)| domains.iter().map(|domain| format!("{name}.{domain}")))
                .collect()
        };
        let [sent, port_added, bare] = [authority, &ported, host]
            .map(|name| [vec![name.to_string()], completed(name)].concat());
        let hits = |pattern: &String, names: &[String]| names.iter().any(|n| touches(pattern, n));
        let looked_up = [&sent[..], &port_added, &bare].concat();
        let touching = self
            .renaming
            .iter()
            .filter_map(|hosts| match hosts {
                None => Some(None),
                Some(patterns) => patterns
                    .iter()
                    .any(|pattern| hits(pattern, &looked_up))
                    .then_some(Some(patterns)),
            })
            .collect::<Option<Vec<_>>>();
        match touching.as_deref() {
            None => false,
            Some([]) => self.trace.canonical || self.trace.hostname.eq_ignore_ascii_case(host),
            Some(sections) if authority == host => sections
                .iter()
                .flat_map(|patterns| patterns.iter())
                .all(|pattern| match pattern.starts_with('!') {
                    true => !hits(pattern, &bare),
                    false => touches(pattern, host) || !hits(pattern, &port_added),
                }),
            Some([patterns]) => {
                (port.is_none() || self.trace.port == port)
                    && patterns
                        .iter()
                        .all(|pattern| bare.contains(pattern) || !hits(pattern, &looked_up))
            }
            Some(_) => false,
        }
    }
}

fn touches(pattern: &str, name: &str) -> bool {
    matches(pattern.trim_start_matches('!').as_bytes(), name.as_bytes())
}

fn starry(pattern: &str) -> bool {
    pattern.matches('*').count() > MAX_STARS
}

fn matches(pattern: &[u8], name: &[u8]) -> bool {
    let start: Vec<bool> = (0..=name.len()).map(|end| end == 0).collect();
    let ends = pattern.iter().fold(start, |ends, c| {
        (0..=name.len())
            .scan(false, |before, end| {
                *before = match c {
                    b'*' => *before || ends[end],
                    b'?' => ends[end] || (end > 0 && ends[end - 1]),
                    c => end > 0 && ends[end - 1] && name[end - 1] == *c,
                };
                Some(*before)
            })
            .collect()
    });
    ends[name.len()]
}

// WHY: Remote-SSH takes an Include's value as one glob and the others split it on commas, each
// with a glob library whose braces, `**` and ignored case ssh doesn't share. `None` is a pattern
// that isn't just names, `*` and `?`.
fn included(words: &[String], dirs: &BTreeSet<&Path>) -> Option<BTreeSet<PathBuf>> {
    let patterns: BTreeSet<&str> = words
        .iter()
        .flat_map(|value| std::iter::once(value.as_str()).chain(value.split(',').map(str::trim)))
        .filter(|pattern| !pattern.is_empty())
        .collect();
    let odd = |pattern: &&str| {
        pattern.contains(['{', '}', '[', ']', '(', ')'])
            || pattern.contains("**")
            || pattern.split(std::path::is_separator).any(starry)
            || (cfg!(not(windows)) && pattern.contains('\\'))
    };
    if patterns.iter().any(odd) {
        return None;
    }
    let home = std::env::home_dir().unwrap_or_default();
    Some(
        patterns
            .into_iter()
            .map(|pattern| match pattern.strip_prefix('~') {
                Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
                    home.join(rest.trim_start_matches(std::path::is_separator))
                }
                _ => drive_path(pattern).into(),
            })
            .flat_map(|pattern| dirs.iter().map(move |dir| dir.join(&pattern)))
            .map(|pattern| lexical(&pattern))
            .collect(),
    )
}

// WHY: Remote-SSH reads `/c:/dir` as `c:/dir` on Windows.
fn drive_path(pattern: &str) -> &str {
    pattern
        .strip_prefix('/')
        .filter(|rest| cfg!(windows) && rest.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(pattern)
}

// WHY: the extensions drop `x/..` by name, so they follow an Include ssh can't when x is missing.
fn lexical(path: &Path) -> PathBuf {
    path.components()
        .fold(PathBuf::new(), |mut resolved, part| {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                _ => resolved.push(part),
            }
            resolved
        })
}

fn expand(pattern: &Path, budget: &mut Budget) -> Option<Vec<PathBuf>> {
    budget.spend()?;
    pattern
        .components()
        .try_fold(vec![PathBuf::new()], |found, part| match part {
            Component::Normal(name) if name.to_string_lossy().contains(['*', '?']) => {
                let name = name.to_string_lossy().to_lowercase();
                found.iter().try_fold(Vec::new(), |mut all, dir| {
                    all.extend(entries(dir, &name, budget)?);
                    Some(all)
                })
            }
            _ => Some(found.iter().map(|dir| dir.join(part)).collect()),
        })
}

fn entries(dir: &Path, pattern: &str, budget: &mut Budget) -> Option<Vec<PathBuf>> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let spent = budget.spend();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            let named = (pattern.starts_with('.') || !name.starts_with('.'))
                && matches(pattern.as_bytes(), name.as_bytes());
            (named || spent.is_none()).then(|| spent.map(|()| entry.path()))
        })
        .collect()
}

// WHY: `None` is a Match block, or lines above the first block: no name rules them out.
type Hosts = Option<Vec<String>>;

struct Block<'a> {
    hosts: Hosts,
    lines: Vec<&'a Directive>,
}

impl Block<'_> {
    fn values(&self, keyword: &str) -> impl Iterator<Item = &Vec<String>> {
        self.lines
            .iter()
            .filter(move |line| line.keyword == keyword)
            .map(|line| &line.words)
    }
}

fn blocks(config: &[Directive]) -> Vec<Block<'_>> {
    let first = Block {
        hosts: None,
        lines: Vec::new(),
    };
    config.iter().fold(vec![first], |mut blocks, line| {
        match line.keyword.as_str() {
            "host" | "match" => blocks.push(Block {
                hosts: (line.keyword == "host").then(|| patterns(&line.words)),
                lines: Vec::new(),
            }),
            _ => {
                if let Some(block) = blocks.last_mut() {
                    block.lines.push(line);
                }
            }
        }
        blocks
    })
}

fn patterns(words: &[String]) -> Vec<String> {
    match words {
        [one] => one.split(',').map(str::to_string).collect(),
        many => many.to_vec(),
    }
}

struct Directive {
    keyword: String,
    words: Vec<String>,
}

const LISTS: &[&str] = &[
    "globalknownhostsfile",
    "host",
    "ipqos",
    "sendenv",
    "userknownhostsfile",
    "proxycommand",
    "match",
    "canonicaldomains",
];

// WHY: reads as the parser in all three extensions does, not as ssh does: a keyword keeps its
// quotes and ends only at a space, tab or `=`, and a bare one takes the next line for its value.
// `None` is a config that parser throws on.
fn directives(text: &str) -> Option<Vec<Directive>> {
    let mut found = Vec::new();
    let mut rest = text.trim_matches(is_space);
    while !rest.is_empty() {
        let line = rest.trim_start_matches(is_space);
        if line.starts_with('#') {
            rest = &line[line.find(['\r', '\n']).unwrap_or(line.len())..];
            continue;
        }
        let (keyword, after) = line.split_at(line.find([' ', '\t', '=']).unwrap_or(line.len()));
        let after = after.trim_start_matches(is_space);
        let after = after.strip_prefix('=').unwrap_or(after);
        let keyword = keyword.to_ascii_lowercase();
        let (words, end) = value(
            after.trim_start_matches(is_space),
            LISTS.contains(&keyword.as_str()),
        )?;
        rest = end;
        if keyword.is_empty() {
            (!found.is_empty()).then_some(())?;
            continue;
        }
        (keyword != "match" || complete(&words)).then_some(())?;
        found.push(Directive { keyword, words });
    }
    Some(found)
}

fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

fn value(text: &str, list: bool) -> Option<(Vec<String>, &str)> {
    let (mut words, mut word) = (Vec::new(), String::new());
    let (mut quoted, mut escaped) = (false, false);
    let mut end = text.len();
    for (at, c) in text.char_indices() {
        match c {
            '\r' | '\n' => {
                end = at;
                break;
            }
            _ if escaped => {
                word.extend((c != '"').then_some('\\').into_iter().chain([c]));
                escaped = false;
            }
            '"' if list || quoted || word.is_empty() => quoted = !quoted,
            '\\' => escaped = true,
            _ if quoted => word.push(c),
            '#' if !list || !words.is_empty() => {
                end = at;
                break;
            }
            ' ' | '\t' | '=' if list => {
                words.extend(Some(std::mem::take(&mut word)).filter(|word| !word.is_empty()));
            }
            _ => word.push(c),
        }
    }
    match list {
        true => words.extend(Some(word).filter(|word| !word.is_empty())),
        false => words.push(word.trim_matches(is_space).to_string()),
    }
    (!quoted && !escaped && !words.is_empty()).then(|| (words, &text[end..]))
}

fn complete(criteria: &[String]) -> bool {
    match criteria {
        [] => true,
        [one, rest @ ..]
            if ["all", "canonical", "final"].contains(&one.to_ascii_lowercase().as_str()) =>
        {
            complete(rest)
        }
        [_, _, rest @ ..] => complete(rest),
        [_] => false,
    }
}
