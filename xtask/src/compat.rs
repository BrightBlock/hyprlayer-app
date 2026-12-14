//! `cargo xtask check-server-compat`: fails when the app calls an RPC that the oldest server it accepts
//! (MIN_SERVER_VERSION) lacks or has with a different signature (ADR-0009).
//! A call on the line after `// server-compat: gated on <feature>` is made only to a server whose hello lists
//! that feature, so it is checked only when the oldest server's hyprlayer-proto names the feature.
//! `scripts/test-server-compat.sh` runs it against fixture repos and compares the output with its golden.

use fancy_regex::Regex;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RPC: &str = "crates/hyprlayer-server/src/rpc.rs";
const PROTO: &str = "crates/hyprlayer-proto/src/lib.rs";
const SERVER_TOML: &str = "crates/hyprlayer-server/Cargo.toml";
const MIN_FILE: &str = "crates/hyprlayer-client/src/server_version.rs";
const APP_ROOTS: &[&str] = &[
    "crates/hyprlayer-client/src",
    "crates/hyprlayer-desktop/src",
    "crates/hyprlayer-ui/src",
];

/// Each failure is a report: its first line is the problem, the rest its detail and fix.
pub type Failures = Vec<Vec<String>>;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .envs(crate::config::child_env())
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn tag_exists(root: &Path, tag: &str) -> bool {
    git(
        root,
        &["rev-parse", "-q", "--verify", &format!("refs/tags/{tag}")],
    )
    .is_some()
}

fn read(root: &Path, path: &str) -> Result<String, Failures> {
    std::fs::read_to_string(root.join(path)).map_err(|e| vec![vec![format!("{path}: {e}")]])
}

fn version_key(v: &str) -> Vec<u64> {
    v.split('+')
        .next()
        .unwrap_or(v)
        .split('.')
        .map(|n| n.parse().unwrap_or(0))
        .collect()
}

fn cmp_version(a: &str, b: &str) -> Ordering {
    version_key(a).cmp(&version_key(b))
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Drops whitespace except between two word characters (`dyn Foo`, `&'a mut T`).
fn normalize(s: &str) -> String {
    let collapsed: Vec<char> = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    collapsed
        .iter()
        .enumerate()
        .filter(|&(i, &c)| {
            let next_word = collapsed.get(i + 1).is_none_or(|&n| is_word(n));
            let prev_word = i == 0 || is_word(collapsed[i - 1]);
            c != ' ' || (next_word && prev_word)
        })
        .map(|(_, c)| *c)
        .collect::<String>()
        .trim()
        .to_string()
}

struct Entry {
    variant: String,
    sig: String,
}

type Table = BTreeMap<String, Entry>;

/// method -> `Variant(args) -> Ret`: the variant is the wire tag and arg names are its body fields.
fn parse_table(src: &str, place: &str) -> Result<Table, Failures> {
    let die = |lines: Vec<String>| vec![lines];
    let start = re(r"hyprlayer_proto::commands!\s*\{")
        .find(src)
        .ok()
        .flatten()
        .ok_or_else(|| {
            die(vec![format!(
                "no hyprlayer_proto::commands! table in {place}"
            )])
        })?
        .start();
    let open = start + src[start..].find('{').unwrap_or(0) + 1;
    // No string literals in the table, so any `//` starts a comment.
    let body = re(r"(?m)//.*$").replace_all(&src[open..], "");
    // `<>` isn't tracked: `->` would unbalance it, and only `[T; N]` puts a `;` inside a type.
    let mut entries = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in body.chars() {
        if depth == 0 && ch == '}' {
            break;
        }
        if "([{".contains(ch) {
            depth += 1;
        }
        if ")]}".contains(ch) {
            depth -= 1;
        }
        if depth == 0 && ch == ';' {
            entries.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let client = re(r"^client\s*=");
    let entry_re = re(r"(?s)^([A-Za-z0-9_]+)\s*:\s*([A-Za-z0-9_]+)\s*\((.*)\)\s*->\s*(.+)$");
    entries
        .iter()
        .filter(|e| !client.is_match(e).unwrap_or(false))
        .map(|entry| {
            let caps = entry_re.captures(entry).ok().flatten().ok_or_else(|| {
                die(vec![
                    format!("unparseable command table entry in {place}:"),
                    entry.clone(),
                ])
            })?;
            let [variant, method, args, ret] = [1, 2, 3, 4].map(|i| caps[i].to_string());
            let args = normalize(&args);
            let args = args.strip_suffix(',').unwrap_or(&args);
            let sig = format!("{variant}({args}) -> {}", normalize(&ret));
            Ok((method, Entry { variant, sig }))
        })
        .collect()
}

fn table_at(root: &Path, tag: &str) -> Result<Table, Failures> {
    let src = git(root, &["show", &format!("{tag}:{RPC}")])
        .ok_or_else(|| vec![vec![format!("{tag} has no {RPC} to compare against.")]])?;
    parse_table(&src, &format!("{tag}:{RPC}"))
}

fn rust_files(root: &Path, dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(root.join(dir)) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        (name.to_lowercase(), name)
    });
    entries
        .iter()
        .flat_map(|e| {
            let path = dir.join(e.file_name());
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                rust_files(root, &path)
            } else if path.extension().is_some_and(|x| x == "rs") {
                vec![path]
            } else {
                Vec::new()
            }
        })
        .collect()
}

struct Gated {
    file: String,
    feature: String,
}

/// Any `.method(` naming a table command counts, wherever the client came from; a same-named method on
/// another type fails closed.
fn app_calls(root: &Path, table: &Table) -> (BTreeMap<String, String>, Vec<(String, Gated)>) {
    let by_variant: BTreeMap<&str, &str> = table
        .iter()
        .map(|(method, c)| (c.variant.as_str(), method.as_str()))
        .collect();
    let gate = re(r"^\s*//\s*server-compat: gated on ([A-Za-z0-9_]+)\s*$");
    let line_comment = re(r"(?m)^[ \t]*//.*$");
    let method_call = re(r"\.\s*([A-Za-z0-9_]+)\s*(?:::<[^>]*>)?\s*\(");
    let request = re(r"\bRequest::([A-Za-z0-9_]+)");
    let mut calls: BTreeMap<String, String> = BTreeMap::new();
    let mut gated: Vec<(String, Gated)> = Vec::new();
    for file in APP_ROOTS
        .iter()
        .flat_map(|d| rust_files(root, Path::new(d)))
    {
        let Ok(raw) = std::fs::read_to_string(root.join(&file)) else {
            continue;
        };
        let file = file.to_string_lossy().into_owned();
        let lines: Vec<&str> = raw.split('\n').collect();
        // Stripping keeps every newline, so a match's line is the same in both.
        let src = line_comment.replace_all(&raw, "").into_owned();
        let mut note = |method: &str, index: usize| {
            let line = src[..index].matches('\n').count();
            let feature = line
                .checked_sub(1)
                .and_then(|l| lines.get(l))
                .and_then(|l| gate.captures(l).ok().flatten())
                .map(|c| c[1].to_string());
            match feature {
                None => {
                    calls.entry(method.to_string()).or_insert(file.clone());
                }
                Some(feature) if !gated.iter().any(|(m, _)| m == method) => gated.push((
                    method.to_string(),
                    Gated {
                        file: file.clone(),
                        feature,
                    },
                )),
                Some(_) => {}
            }
        };
        method_call
            .captures_iter(&src)
            .flatten()
            .filter(|c| table.contains_key(&c[1]))
            .for_each(|c| note(&c[1], c.get(0).map_or(0, |m| m.start())));
        request
            .captures_iter(&src)
            .flatten()
            .filter_map(|c| {
                by_variant
                    .get(&c[1])
                    .map(|m| (m.to_string(), c.get(0).map_or(0, |m| m.start())))
            })
            .for_each(|(method, at)| note(&method, at));
    }
    gated.retain(|(method, _)| !calls.contains_key(method));
    (calls, gated)
}

/// `x.y.z`, with an optional `-pre` or `+build` after it.
fn semver_like(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// The success line, or every failure.
pub fn check(root: &Path) -> Result<String, Failures> {
    let names = |src: &str, feature: &str| src.contains(&format!("\"{feature}\""));
    let server_version = re(r#"(?m)^version\s*=\s*"([^"]+)""#)
        .captures(&read(root, SERVER_TOML)?)
        .ok()
        .flatten()
        .map(|c| c[1].to_string())
        .ok_or_else(|| vec![vec![format!("no version line in {SERVER_TOML}")]])?;
    let min_version = re(r#"MIN_SERVER_VERSION\s*:\s*&str\s*=\s*"([^"]+)""#)
        .captures(&read(root, MIN_FILE)?)
        .ok()
        .flatten()
        .map(|c| c[1].to_string())
        .ok_or_else(|| vec![vec![format!("no MIN_SERVER_VERSION in {MIN_FILE}")]])?;
    // The versions name tags as server-v<version>, so a `v` of their own, or any other spelling, would compare
    // against a tag that is never there.
    if let Some((what, v)) = [
        ("MIN_SERVER_VERSION", &min_version),
        (SERVER_TOML, &server_version),
    ]
    .into_iter()
    .find(|(_, v)| !semver_like(v))
    {
        return Err(vec![vec![format!(
            "{what} reads {v}, which is not a version like 0.9.2: write it without a `v`."
        )]]);
    }
    if let Some(missing) = APP_ROOTS.iter().find(|d| !root.join(d).is_dir()) {
        return Err(vec![vec![format!(
            "no {missing}: the app's sources moved, so APP_ROOTS in xtask/src/compat.rs must follow them."
        )]]);
    }
    if cmp_version(&min_version, &server_version) == Ordering::Greater {
        return Err(vec![vec![
            format!(
                "MIN_SERVER_VERSION {min_version} is above the server crate's version {server_version}."
            ),
            format!("Lower it in {MIN_FILE}, or bump the version in {SERVER_TOML}."),
        ]]);
    }

    let head = parse_table(&read(root, RPC)?, RPC)?;
    let mut failures: Failures = Vec::new();
    let mut skipped = 0;

    // Bumping after a server change is the release's gate; here only the app's own calls matter.
    // MIN equal to an untagged server version is this tree, published by the release later.
    let server_tag = format!("server-v{server_version}");
    let min_tag = format!("server-v{min_version}");
    let min_released = tag_exists(root, &min_tag);
    if min_released || cmp_version(&min_version, &server_version) == Ordering::Less {
        if !min_released {
            return Err(vec![vec![
                format!(
                    "tag {min_tag} (MIN_SERVER_VERSION) is not in this clone, so its command table can't be compared."
                ),
                "Run `git fetch --tags` and re-run.".into(),
            ]]);
        }
        let min = table_at(root, &min_tag)?;
        let (mut calls, gated) = app_calls(root, &head);
        let (head_proto, min_proto) = if gated.is_empty() {
            (String::new(), String::new())
        } else {
            (
                std::fs::read_to_string(root.join(PROTO)).unwrap_or_default(),
                git(root, &["show", &format!("{min_tag}:{PROTO}")]).unwrap_or_default(),
            )
        };
        let mut unknown = Vec::new();
        for (method, Gated { file, feature }) in gated {
            if !names(&head_proto, &feature) {
                unknown.push(format!(
                    "{method} (called in {file}): gated on {feature}, which {PROTO} doesn't name"
                ));
            } else if names(&min_proto, &feature) {
                calls.insert(method, file);
            } else {
                skipped += 1;
            }
        }
        let sig_of = |t: &Table, m: &str| t.get(m).map(|c| c.sig.clone());
        let stale: Vec<(&String, &String)> = calls
            .iter()
            .filter(|(method, _)| sig_of(&min, method) != sig_of(&head, method))
            .collect();
        let broken: Vec<String> = stale
            .iter()
            .flat_map(|(method, file)| match min.get(*method) {
                Some(was) => vec![
                    format!("{method} (called in {file}): signature differs"),
                    format!("  {min_tag}: {}", was.sig),
                    format!("  now: {}", head[*method].sig),
                ],
                None => vec![format!("{method} (called in {file}): not in {min_tag}")],
            })
            .collect();
        let released = if tag_exists(root, &server_tag) {
            Some(table_at(root, &server_tag)?)
        } else {
            None
        };
        let released = released.as_ref().unwrap_or(&head);
        let needs_bump = stale
            .iter()
            .any(|(method, _)| sig_of(released, method) != sig_of(&head, method));
        if !broken.is_empty() {
            let fix = if needs_bump {
                format!(
                    "Bump the version in {SERVER_TOML}, then raise MIN_SERVER_VERSION in {MIN_FILE} to it."
                )
            } else {
                format!(
                    "Raise MIN_SERVER_VERSION in {MIN_FILE} to {server_version}, the crates/hyprlayer-server version."
                )
            };
            failures.push(
                std::iter::once(format!("the app calls commands that server {min_version} (MIN_SERVER_VERSION) lacks or has with another signature:"))
                    .chain(broken)
                    .chain(std::iter::once(fix))
                    .collect(),
            );
        }
        if !unknown.is_empty() {
            failures.push(
                std::iter::once(
                    "the app gates calls on hello features the server doesn't have:".to_string(),
                )
                .chain(unknown)
                .chain(std::iter::once(format!(
                    "Name the feature as it is in {PROTO}."
                )))
                .collect(),
            );
        }
    }

    if !failures.is_empty() {
        return Err(failures);
    }
    let gated_note = if skipped > 0 {
        format!("; {skipped} gated on hello features it lacks")
    } else {
        String::new()
    };
    Ok(format!(
        "✓ server compat: app RPCs match server {min_version} (MIN_SERVER_VERSION); server {server_version}{gated_note}"
    ))
}

/// A report as the check prints it: `✗ ` before the first line, two spaces before the rest.
pub fn render(failures: &Failures) -> String {
    failures
        .iter()
        .map(|lines| {
            lines
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    if i == 0 {
                        format!("✗ {l}")
                    } else {
                        format!("  {l}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// For the release: the check, as an error naming every failure.
pub fn require(root: &Path) -> anyhow::Result<()> {
    match check(root) {
        Ok(line) => {
            println!("{line}");
            Ok(())
        }
        Err(failures) => {
            eprintln!("{}", render(&failures));
            anyhow::bail!("the server compat check failed (above)")
        }
    }
}
