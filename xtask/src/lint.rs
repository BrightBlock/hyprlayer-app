//! `cargo xtask lint`: the repo-wide checks no compiler makes. `private` fails when a tracked file's path or
//! text names a private host, user, path or address, a signing identity or key, or an email address outside
//! ALLOWED_EMAIL. The specific names come from the untracked hosts.env (scripts/hosts.env.example), so this
//! file leaks none. Signing and personal values come from config only (docs/RELEASING-desktop.md).

use anyhow::{bail, Context, Result};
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
    fn new(pattern: &str) -> Result<Self> {
        Regex::new(pattern).map(Self::Fast).or_else(|_| {
            fancy_regex::Regex::new(pattern)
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

/// `HL_*` values from hosts.env, the environment winning.
fn hosts_env(path: &Path) -> HashMap<String, String> {
    let line = re(r"^(HL_[A-Z0-9_]+)=(.*)$");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .split('\n')
        .filter_map(|l| line.captures(l))
        .map(|c| {
            let key = c[1].to_string();
            let value = std::env::var(&key)
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| c[2].trim().to_string());
            (key, value)
        })
        .collect()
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
            format!(r"(?:^|[^\w.-]){e}@|/(home|Users)/{e}(?-u:\b)|Users\\+{e}(?-u:\b)|-(home|Users)-{e}-")
        });
        let generic = [
            r"\.ts\.net(?-u:\b)".to_string(),
            // Default macOS hostnames embed the owner's name.
            r"(?-u:\b)\w+(-|'s )macbook(-(pro|air))?(?-u:\b)".into(),
            r"(?:^|[^\d.])100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}(?:$|[^\d.])"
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
            .map(|p| Pattern::new(&format!("(?i){p}")))
            .collect::<Result<_>>()?;
        // A value after its label, as in `APPLE_TEAM_ID=…`, `${APPLE_API_KEY:-…}` or `--issuer …`: the label
        // is matched in any case, the value only in the shape Apple issues it.
        let sep = r#"["'\s:={(-]+"#;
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
            || ALLOWED_EMAIL.contains(&address.trim_start_matches('-'))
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
    let rules = Rules::new(&hosts_env(&env_path))?;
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
            "check-private: {} missing, so only the generic patterns ran",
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

/// Every lint: the private names, then the server compat check.
pub fn run(root: &Path) -> Result<()> {
    private(root)?;
    crate::compat::require(root)
}
