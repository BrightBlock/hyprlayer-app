//! `cargo xtask lint`: the repo-wide checks no compiler makes. `private` fails when a tracked file's path or
//! text names a private host, user, path or address, a signing identity or key, or an email address outside
//! ALLOWED_EMAIL. The specific names come from the untracked hosts.env (scripts/hosts.env.example), so this
//! file leaks none. Signing and personal values come from config only (docs/RELEASING-desktop.md).

use anyhow::{Context, Result, bail};
use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A vendor model name in the OpenCode catalog snapshot matches a private stem.
const SKIP: &[&str] = &["crates/hyprlayer-core/src/opencode/opencode_catalog_snapshot.json"];
const ALLOWED_EMAIL: &[&str] = &[
    "aur@aur.archlinux.org",
    "codex@openai.com",
    "ghp_abc@github.com",
];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// A pattern from hosts.env: the fast engine, or fancy-regex for one with lookaround or a backreference.
enum Pattern {
    Fast(Regex),
    Fancy(fancy_regex::Regex),
}

impl Pattern {
    /// `pattern` is JavaScript's flavor, matched case-insensitively.
    fn new(pattern: &str) -> Result<Self> {
        Regex::new(&format!("(?i){}", ascii_classes(pattern, false)))
            .map(Self::Fast)
            .or_else(|_| {
                fancy_regex::Regex::new(&format!("(?i){}", ascii_classes(pattern, true)))
                    .map(Self::Fancy)
                    .with_context(|| {
                        format!("hosts.env holds a pattern that does not compile: {pattern}")
                    })
            })
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Fast(r) => r.is_match(text),
            Self::Fancy(r) => r.is_match(text).unwrap_or(false),
        }
    }
}

/// Ten capitals and digits with at least one of each: a team id, or an App Store Connect key id.
fn id10(value: &str) -> bool {
    value.len() == 10
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && value.chars().any(|c| c.is_ascii_digit())
        && value.chars().any(|c| c.is_ascii_uppercase())
}

/// An issuer id, except the all-zero placeholder the docs use.
fn uuid(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
        && value.chars().any(|c| c != '0' && c != '-')
}

fn hosts_env_path() -> PathBuf {
    std::env::var_os("HL_HOSTS_ENV")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
                })
                .join("hyprlayer-dev/hosts.env")
        })
}

/// `HL_*` values from hosts.env and the environment, the environment winning, so a value set only there
/// (hosts.env missing, or without that key) is checked too. A file that is there but cannot be read fails, since
/// passing without its patterns would pass what they exist to catch; a stray non-UTF-8 byte is replaced, as
/// JavaScript's reader did.
fn hosts_env(path: &Path) -> Result<HashMap<String, String>> {
    let line = re(r"^(HL_[A-Z0-9_]+)=(.*)$");
    let key = re(r"^HL_[A-Z0-9_]+$");
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => bail!("cannot read {}: {e}", path.display()),
    };
    let from_file = String::from_utf8_lossy(&bytes)
        .split('\n')
        .filter_map(|l| line.captures(l))
        .map(|c| (c[1].to_string(), c[2].trim().to_string()))
        .collect::<Vec<_>>();
    let from_env = std::env::vars().filter(|(k, v)| key.is_match(k) && !v.is_empty());
    Ok(from_file.into_iter().chain(from_env).collect())
}

/// A JavaScript pattern's `\w`, `\d`, `\b` and their negations made ASCII, as they are in JavaScript; Rust's are
/// Unicode, so `é` would end a word and `٣` be a digit; `\s` and `\S` take in U+FEFF, as JavaScript's do.
/// `fancy` spells them for fancy-regex, which takes no `(?-u)`: classes, and `\b` as lookarounds.
fn ascii_classes(pattern: &str, fancy: bool) -> String {
    const WORD: &str = "A-Za-z0-9_";
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match (c, in_class) {
            ('\\', _) => {
                let e = chars.next();
                let ascii = match (e, in_class, fancy) {
                    (Some(e @ ('w' | 'W' | 'd' | 'D' | 'b' | 'B')), false, false) => {
                        Some(format!("(?-u:\\{e})"))
                    }
                    (Some('w'), false, true) => Some(format!("[{WORD}]")),
                    (Some('W'), false, true) => Some(format!("[^{WORD}]")),
                    (Some('d'), false, true) => Some("[0-9]".into()),
                    (Some('D'), false, true) => Some("[^0-9]".into()),
                    (Some('b'), false, true) => Some(format!(
                        "(?:(?<![{WORD}])(?=[{WORD}])|(?<=[{WORD}])(?![{WORD}]))"
                    )),
                    (Some('B'), false, true) => Some(format!(
                        "(?:(?<=[{WORD}])(?=[{WORD}])|(?<![{WORD}])(?![{WORD}]))"
                    )),
                    (Some('s'), false, _) => Some(r"[\s\x{FEFF}]".into()),
                    (Some('S'), false, _) => Some(r"[^\s\x{FEFF}]".into()),
                    (Some('s'), true, _) => Some(r"\s\x{FEFF}".into()),
                    (Some('w'), true, _) => Some(WORD.into()),
                    (Some('d'), true, _) => Some("0-9".into()),
                    (Some('W'), true, false) => Some("[:^word:]".into()),
                    (Some('D'), true, false) => Some("[:^digit:]".into()),
                    _ => None,
                };
                match (ascii, e) {
                    (Some(a), _) => out.push_str(&a),
                    (None, Some(e)) => {
                        out.push('\\');
                        out.push(e);
                    }
                    (None, None) => out.push('\\'),
                }
            }
            ('[', false) => {
                in_class = true;
                out.push('[');
                // A `]` or `^]` right after the opening is a literal, not the class's end.
                let rest = chars.as_str();
                let lead = match () {
                    _ if rest.starts_with("^]") => 2,
                    _ if rest.starts_with(']') || rest.starts_with('^') => 1,
                    _ => 0,
                };
                (0..lead).for_each(|_| out.extend(chars.next()));
            }
            (']', true) => {
                in_class = false;
                out.push(']');
            }
            (c, _) => out.push(c),
        }
    }
    out
}

/// A label's pattern, its value captured, and the shape that value must have to count.
type Labelled = (Regex, fn(&str) -> bool);

struct Rules {
    /// ASCII word boundaries throughout, as in the JavaScript this replaced, and so the fast engine takes them.
    /// Everything below in one pass over a whole file: most files match none of it, so skip their lines.
    prefilter: Regex,
    private: Vec<Pattern>,
    secrets: Vec<Regex>,
    team_id: Regex,
    labelled: Vec<Labelled>,
    secret_file: Regex,
    email: Regex,
    allowed_domain: Regex,
    not_an_address: Regex,
    no_reply: Regex,
    ssh_user: Regex,
}

impl Rules {
    fn new(env: &HashMap<String, String>) -> Result<Self> {
        let values = |suffix: &str| -> Vec<String> {
            let mut v: Vec<(&String, &String)> = env
                .iter()
                .filter(|(k, v)| k.ends_with(suffix) && !v.is_empty())
                .collect();
            v.sort();
            v.into_iter().map(|(_, v)| v.clone()).collect()
        };
        let hosts = values("_HOST").into_iter().flat_map(|h| {
            let stem = h.contains('.').then(|| {
                format!(
                    r"(?-u:\b){}(?-u:\b)",
                    regex::escape(h.split('.').next().unwrap_or_default())
                )
            });
            std::iter::once(regex::escape(&h)).chain(stem)
        });
        let users = values("_USER").into_iter().map(|u| {
            let e = regex::escape(&u);
            format!(r"(?:^|[^A-Za-z0-9_.-]){e}@|/(home|Users)/{e}(?-u:\b)|Users\\+{e}(?-u:\b)|-(home|Users)-{e}-")
        });
        let generic = [
            r"\.ts\.net(?-u:\b)".to_string(),
            // Default macOS hostnames embed the owner's name.
            r"(?-u:\b)[A-Za-z0-9_]+(-|'s )macbook(-(pro|air))?(?-u:\b)".into(),
            r"(?:^|[^0-9.])100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]{1,3}\.[0-9]{1,3}(?:$|[^0-9.])"
                .into(),
        ];
        let private: Vec<Pattern> = generic
            .into_iter()
            .chain(hosts)
            .chain(users)
            .chain(
                env.get("HL_PRIVATE_PATTERNS")
                    .filter(|p| !p.is_empty())
                    .cloned(),
            )
            .map(|p| Pattern::new(&p))
            .collect::<Result<_>>()?;
        // A value after its label, as in `APPLE_TEAM_ID=…`, `${APPLE_API_KEY:-…}` or `--issuer …`: the label
        // is matched in any case, the value only in the shape Apple issues it.
        // U+FEFF too: JavaScript's \s, which this replaced, counts it as a space, and Rust's does not.
        let sep = r#"["'\s\x{FEFF}:={(-]+"#;
        let labelled: Vec<Labelled> = vec![
            (
                re(&format!(
                    r"(?i)(?:team[_ -]?id(?:entifier)?|apple[_-]team(?:[_-]id)?|development[_-]team){sep}([A-Za-z0-9]{{10}})(?-u:\b)"
                )),
                id10,
            ),
            (
                re(&format!(
                    r"(?i)(?:apple[_-]api[_-]key(?:[_-]id)?|key[_-]id|api[_-]key[_-]id){sep}([A-Za-z0-9]{{10}})(?-u:\b)"
                )),
                id10,
            ),
            (
                re(&format!(
                    r"(?i)(?:apple[_-]api[_-]issuer|issuer(?:[_-]id)?){sep}([0-9A-Fa-f-]{{36}})(?-u:\b)"
                )),
                uuid,
            ),
        ];
        let mut sources: Vec<String> = private
            .iter()
            .filter_map(|p| match p {
                Pattern::Fast(r) => Some(r.as_str().to_string()),
                Pattern::Fancy(_) => None,
            })
            .collect();
        sources.extend(labelled.iter().map(|(r, _)| r.as_str().to_string()));
        sources.extend(
            [
                r"Developer ID (Application|Installer): ",
                r"AuthKey_",
                r"\([A-Z0-9]{10}\)",
                "@",
            ]
            .map(String::from),
        );
        let prefilter = re(&format!(
            "(?m){}",
            sources
                .iter()
                .map(|s| format!("(?:{s})"))
                .collect::<Vec<_>>()
                .join("|")
        ));
        Ok(Self {
            prefilter,
            private,
            // Case-sensitive: an identity names a person or company, a team id is ten caps and digits with
            // both, and App Store Connect key ids are what AuthKey_<id>.p8 is named after.
            secrets: vec![
                re(r"Developer ID (Application|Installer): [\p{L}\d]"),
                re(r"AuthKey_[A-Z0-9]{6,}\.p8"),
            ],
            team_id: re(r"\(([A-Z0-9]{10})\)"),
            labelled,
            // Key and certificate files never belong in the tree, whatever their contents.
            secret_file: re(
                r"(?i)(^|/)AuthKey_[^/]*$|\.(p8|p12|pfx|cer|mobileprovision|keychain(-db)?)$|(^|/)hyprlayer_updater\.key$",
            ),
            email: re(r"[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})(?-u:\b)"),
            allowed_domain: re(
                r"(?i)(^|\.)(example(\.(com|org|net))?|invalid|test|local|lan|localhost|somewhere\.else)$",
            ),
            not_an_address: re(r"(?i)\.(png|jpe?g|svg|gif|webp|ico)$"),
            no_reply: re(r"(?i)(^|[.-])no-?reply([.@+-]|$)"),
            ssh_user: re(r"^-?git@"),
        })
    }

    fn private(&self, text: &str) -> bool {
        self.private.iter().any(|p| p.is_match(text))
    }

    /// An address passes when its domain is reserved for examples or private use, it is a no-reply address,
    /// or it is a service's ssh user or a vendor's commit trailer.
    fn allowed_email(&self, address: &str, domain: &str) -> bool {
        self.allowed_domain.is_match(domain)
            || self.not_an_address.is_match(domain)
            || self.no_reply.is_match(address)
            || self.ssh_user.is_match(address)
            || ALLOWED_EMAIL.contains(&address.trim_prefix('-'))
    }

    fn personal(&self, file: &str, line: &str) -> bool {
        self.secrets.iter().any(|r| r.is_match(line))
            || self.team_id.captures_iter(line).any(|c| id10(&c[1]))
            || self
                .labelled
                .iter()
                .any(|(label, shape)| label.captures_iter(line).any(|c| shape(&c[1])))
            // Vendored code keeps its upstream authors' addresses.
            || (!file.starts_with("vendor/")
                && self
                    .email
                    .captures_iter(line)
                    .any(|c| !self.allowed_email(&c[0], &c[1])))
    }

    fn hits(&self, root: &Path, file: &str) -> Vec<String> {
        if self.private(file) {
            return vec![format!("{file}: path")];
        }
        if self.secret_file.is_match(file) {
            return vec![format!("{file}: a key or certificate file")];
        }
        if SKIP.contains(&file) {
            return Vec::new();
        }
        let Ok(bytes) = std::fs::read(root.join(file)) else {
            return Vec::new();
        };
        if bytes.contains(&0) {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&bytes);
        let fancy = self.private.iter().any(|p| matches!(p, Pattern::Fancy(_)));
        if !fancy && !self.prefilter.is_match(&text) {
            return Vec::new();
        }
        text.split('\n')
            .enumerate()
            .filter(|(_, line)| self.private(line) || self.personal(file, line))
            .map(|(i, _)| format!("{file}:{}", i + 1))
            .collect()
    }
}

/// The private-names check over every tracked file.
pub fn private(root: &Path) -> Result<()> {
    let env_path = hosts_env_path();
    let rules = Rules::new(&hosts_env(&env_path)?)?;
    let listed = std::process::Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .context("running git ls-files")?;
    if !listed.status.success() {
        bail!("git ls-files failed in {}", root.display());
    }
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    let files: Vec<&str> = listed.split('\0').filter(|f| !f.is_empty()).collect();
    let hits: Vec<String> = files.iter().flat_map(|f| rules.hits(root, f)).collect();
    if !env_path.exists() {
        println!(
            "check-private: {} missing, so only the generic patterns and the environment's HL_* values ran",
            env_path.display()
        );
    }
    if !hits.is_empty() {
        bail!(
            "check-private: {} line(s) name a private host, user, path, address, signing identity or key:\n{}",
            hits.len(),
            hits.join("\n")
        );
    }
    println!("check-private: {} tracked files clean", files.len());
    Ok(())
}

/// Checks that every glob in `crates/hyprlayer-e2e/affected.toml` matches a tracked file and every
/// test name has a `crates/hyprlayer-e2e/tests/<name>.rs` file, matching `scripts/e2e.sh check`.
pub fn affected(root: &Path) -> Result<()> {
    fn as_names<'a>(map_rel: &str, key: &str, value: &'a toml::Value) -> Result<Vec<&'a str>> {
        value
            .as_array()
            .with_context(|| format!("{map_rel}: {key} is not an array"))?
            .iter()
            .map(|v| {
                v.as_str()
                    .with_context(|| format!("{map_rel}: {key} holds a non-string entry"))
            })
            .collect()
    }
    let map_rel = "crates/hyprlayer-e2e/affected.toml";
    let src = std::fs::read_to_string(root.join(map_rel))
        .with_context(|| format!("reading {map_rel}"))?;
    let table: toml::Table = src.parse().with_context(|| format!("parsing {map_rel}"))?;
    let groups: HashMap<&str, Vec<&str>> = table
        .iter()
        .filter(|(k, _)| k.starts_with('@'))
        .map(|(k, v)| Ok((k.as_str(), as_names(map_rel, k, v)?)))
        .collect::<Result<_>>()?;
    let mut stale = Vec::new();
    let mut paths = 0usize;
    for (glob, value) in table.iter().filter(|(k, _)| !k.starts_with('@')) {
        paths += 1;
        let listed = std::process::Command::new("git")
            .args(["ls-files", "--", glob])
            .current_dir(root)
            .output()
            .context("running git ls-files")?;
        if !listed.status.success() {
            bail!("git ls-files failed in {}", root.display());
        }
        if listed.stdout.is_empty() {
            stale.push(glob.clone());
        }
        for name in as_names(map_rel, glob, value)? {
            let expanded: &[&str] = match name.starts_with('@') {
                true => groups
                    .get(name)
                    .with_context(|| format!("{map_rel}: no group {name}"))?
                    .as_slice(),
                false => std::slice::from_ref(&name),
            };
            for test in expanded {
                let path = root.join(format!("crates/hyprlayer-e2e/tests/{test}.rs"));
                if !path.is_file() {
                    stale.push(format!(
                        "{glob} names {test}, which has no crates/hyprlayer-e2e/tests/{test}.rs"
                    ));
                }
            }
        }
    }
    if !stale.is_empty() {
        bail!(
            "{map_rel} is stale: a file or test it names was moved or deleted. Retarget each line or remove it:\n  {}",
            stale.join("\n  ")
        );
    }
    println!("affected-map: {paths} paths, all tracked");
    Ok(())
}

const SCENARIO_ROOTS: &[&str] = &["e2e", "e2e_gpui"];

pub fn scenario_roots(root: &Path) -> Result<()> {
    let tests = root.join("crates/hyprlayer-e2e/tests");
    let declared: Vec<String> = SCENARIO_ROOTS
        .iter()
        .map(|name| {
            std::fs::read_to_string(tests.join(format!("{name}.rs")))
                .with_context(|| format!("reading crates/hyprlayer-e2e/tests/{name}.rs"))
        })
        .collect::<Result<Vec<_>>>()?
        .iter()
        .flat_map(|src| {
            src.lines()
                .filter_map(|l| l.strip_prefix("mod ")?.strip_suffix(';'))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut files: Vec<String> = std::fs::read_dir(&tests)
        .context("reading crates/hyprlayer-e2e/tests")?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension()? == "rs").then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .filter(|stem| !SCENARIO_ROOTS.contains(&stem.as_str()))
        .collect();
    files.sort();
    let problems: Vec<String> = files
        .iter()
        .filter_map(|file| match declared.iter().filter(|m| *m == file).count() {
            1 => None,
            0 => Some(format!("tests/{file}.rs is in no root: add `mod {file};` to tests/e2e.rs, or tests/e2e_gpui.rs for a GPUI scenario")),
            n => Some(format!("tests/{file}.rs is declared {n} times across the roots")),
        })
        .collect();
    if !problems.is_empty() {
        bail!("crates/hyprlayer-e2e/tests:\n  {}", problems.join("\n  "));
    }
    println!(
        "scenario-roots: {} scenarios, each in one root",
        files.len()
    );
    Ok(())
}

/// Every lint: no unit tests, the private names, the E2E affected map, then the server compat check.
pub fn run(root: &Path) -> Result<()> {
    crate::unit_tests::check(root)?;
    crate::comments::check(root, None)?;
    private(root)?;
    affected(root)?;
    scenario_roots(root)?;
    crate::contrast::check()?;
    crate::compat::require(root)
}
