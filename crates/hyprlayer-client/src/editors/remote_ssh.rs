use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::ssh::{ConfigTrace, Ssh};

use super::SshDestination;

// WHY: Remote-SSH resolves the ssh config itself and connects elsewhere when its reading and
// ssh's differ, so its editors are offered only where the two must agree.
pub(super) async fn agrees(destination: &SshDestination, authority: &str, ssh: &Ssh) -> bool {
    let host = destination.host.as_str();
    let login = match &destination.user {
        Some(user) => format!("{user}@{host}"),
        None => host.to_string(),
    };
    let Some(trace) = ssh.trace_config(&login).await else {
        return false;
    };
    let Some(renaming) = renaming(&trace) else {
        return false;
    };
    extension_agrees(&renaming, authority, &trace, destination)
}

// WHY: Remote-SSH looks up the authority, `host:port` and the host in turn, with `*` and `?`
// matching across `@` and `:`. It ignores a config that sets no HostName, and for one that does
// passes ssh the name it looked up, without our port: right for a bare name, itself the first.
fn extension_agrees(
    renaming: &[Section],
    authority: &str,
    trace: &ConfigTrace,
    destination: &SshDestination,
) -> bool {
    let (host, port) = (&destination.host, destination.port);
    let ported = format!(
        "{host}:{}",
        port.map_or_else(|| "undefined".to_string(), |port| port.to_string())
    );
    let lookups = [authority, &ported, host];
    let touching = renaming
        .iter()
        .filter_map(|section| match section {
            Section::Everywhere => Some(None),
            Section::Host(patterns) => patterns
                .iter()
                .any(|pattern| lookups.iter().any(|name| touches(pattern, name)))
                .then_some(Some(patterns)),
        })
        .collect::<Option<Vec<_>>>();
    match touching.as_deref() {
        None => false,
        Some([]) => trace.hostname.eq_ignore_ascii_case(host),
        Some(sections) if authority == host => sections
            .iter()
            .flat_map(|patterns| patterns.iter())
            .all(|pattern| match pattern.starts_with('!') {
                true => !touches(pattern, host),
                false => touches(pattern, host) || !touches(pattern, &ported),
            }),
        Some([patterns]) => {
            (port.is_none() || trace.port == port)
                && patterns.iter().all(|pattern| {
                    pattern == host || !lookups.iter().any(|name| touches(pattern, name))
                })
        }
        Some(_) => false,
    }
}

fn touches(pattern: &str, name: &str) -> bool {
    matches(pattern.trim_start_matches('!').as_bytes(), name.as_bytes())
}

fn matches(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => {
            matches(rest, name) || (!name.is_empty() && matches(pattern, &name[1..]))
        }
        Some((b'?', rest)) => {
            matches(rest, name) || (!name.is_empty() && matches(rest, &name[1..]))
        }
        Some((c, rest)) => name.first() == Some(c) && matches(rest, &name[1..]),
    }
}

enum Section {
    Everywhere,
    Host(Vec<String>),
}

// WHY: ssh names every file it read, those included from a block it skipped among them. The files
// Remote-SSH reads must be among those too.
fn renaming(trace: &ConfigTrace) -> Option<Vec<Section>> {
    let files: Vec<&PathBuf> = trace.files.iter().filter(|file| !file.is_dir()).collect();
    let texts = files
        .iter()
        .map(|file| {
            std::fs::read(file)
                .ok()
                .map(|text| String::from_utf8_lossy(&text).into_owned())
        })
        .collect::<Option<Vec<_>>>()?;
    let dirs: BTreeSet<&Path> = files.iter().filter_map(|file| file.parent()).collect();
    let read: BTreeSet<PathBuf> = files
        .iter()
        .filter_map(|file| file.canonicalize().ok())
        .collect();
    texts
        .iter()
        .flat_map(|text| directives(text))
        .filter(|(keyword, _)| keyword == "include")
        .all(|(_, value)| {
            included(value, &dirs).is_some_and(|files| {
                files
                    .iter()
                    .all(|file| file.canonicalize().is_ok_and(|file| read.contains(&file)))
            })
        })
        .then(|| texts.iter().flat_map(|text| sections(text)).collect())
}

// WHY: Remote-SSH expands an Include with its own glob library, whose braces, `**` and ignored
// case ssh doesn't share. `None` is a pattern that isn't just names, `*` and `?`.
fn included(value: &str, dirs: &BTreeSet<&Path>) -> Option<Vec<PathBuf>> {
    let value = value.trim().trim_start_matches('=').trim_start();
    let patterns = match value.strip_prefix('"') {
        Some(quoted) => vec![quoted.strip_suffix('"')?],
        None => value.split_whitespace().collect(),
    };
    let odd = |pattern: &&str| {
        pattern.contains(['{', '}', '[', ']', '(', ')', '"', '\''])
            || pattern.contains("**")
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
                Some(rest) if rest.starts_with(std::path::is_separator) => {
                    home.join(rest.trim_start_matches(std::path::is_separator))
                }
                _ => drive_path(pattern).into(),
            })
            .flat_map(|pattern| dirs.iter().map(move |dir| dir.join(&pattern)))
            .flat_map(|pattern| expand(&pattern))
            .filter(|file| file.is_file())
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

fn expand(pattern: &Path) -> Vec<PathBuf> {
    pattern
        .components()
        .fold(vec![PathBuf::new()], |found, part| match part {
            Component::Normal(name) if name.to_string_lossy().contains(['*', '?']) => found
                .iter()
                .flat_map(|dir| entries(dir, &name.to_string_lossy().to_lowercase()))
                .collect(),
            _ => found.iter().map(|dir| dir.join(part)).collect(),
        })
}

fn entries(dir: &Path, pattern: &str) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            (pattern.starts_with('.') || !name.starts_with('.'))
                && matches(pattern.as_bytes(), name.as_bytes())
        })
        .map(|entry| entry.path())
        .collect()
}

fn sections(text: &str) -> Vec<Section> {
    let (_, renaming) = directives(text).fold(
        (None, Vec::new()),
        |(hosts, mut renaming): (Option<Vec<String>>, _), (keyword, value)| match keyword.as_str() {
            "host" => (Some(patterns(value)), renaming),
            "match" => (None, renaming),
            "hostname" => {
                renaming.push(hosts.clone().map_or(Section::Everywhere, Section::Host));
                (hosts, renaming)
            }
            _ => (hosts, renaming),
        },
    );
    renaming
}

fn directives(text: &str) -> impl Iterator<Item = (String, &str)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(directive)
}

fn directive(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let keyword = line[..end].trim_matches('"').to_ascii_lowercase();
    (!keyword.is_empty() && !keyword.starts_with('#')).then(|| (keyword, &line[end..]))
}

fn patterns(value: &str) -> Vec<String> {
    value
        .split(|c: char| c.is_whitespace() || matches!(c, '=' | ',' | '"'))
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_string)
        .collect()
}
