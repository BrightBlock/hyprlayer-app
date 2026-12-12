use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct BranchPrefix {
    pub label: String,
    pub prefix: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum PrefixSource {
    Builtin,
    Global,
    Repo,
}

pub const BUILTIN_PREFIXES: &[(&str, &str, &[&str])] = &[
    (
        "Feature",
        "feat/",
        &["feature", "add", "new", "implement", "support", "introduce"],
    ),
    (
        "Bug fix",
        "fix/",
        &[
            "fix",
            "bug",
            "crash",
            "broken",
            "regression",
            "error",
            "fails",
            "failing",
        ],
    ),
    (
        "Hotfix",
        "hotfix/",
        &["hotfix", "urgent", "revert", "emergency", "critical"],
    ),
    (
        "Chore",
        "chore/",
        &[
            "chore",
            "bump",
            "upgrade",
            "cleanup",
            "deps",
            "dependency",
            "release",
        ],
    ),
    (
        "Docs",
        "docs/",
        &[
            "docs",
            "doc",
            "documentation",
            "readme",
            "changelog",
            "comment",
        ],
    ),
    (
        "Refactor",
        "refactor/",
        &[
            "refactor",
            "rename",
            "extract",
            "simplify",
            "restructure",
            "tidy",
        ],
    ),
];

pub fn builtin_prefixes() -> Vec<BranchPrefix> {
    BUILTIN_PREFIXES
        .iter()
        .map(|&(label, prefix, keywords)| BranchPrefix {
            label: label.to_string(),
            prefix: prefix.to_string(),
            keywords: keywords.iter().map(|k| k.to_string()).collect(),
        })
        .collect()
}

impl BranchPrefix {
    pub fn match_words(&self) -> Vec<String> {
        if !self.keywords.is_empty() {
            let mut seen = std::collections::HashSet::new();
            let mut words = Vec::new();
            for k in &self.keywords {
                let word = k.trim().to_lowercase();
                if word.is_empty() || !seen.insert(word.clone()) {
                    continue;
                }
                words.push(word);
            }
            return words;
        }
        self.label
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| w.to_string())
            .collect()
    }

    pub fn with_effective_keywords(self) -> Self {
        let keywords = self.match_words();
        Self { keywords, ..self }
    }
}

pub fn prefix_source(global: Option<&[BranchPrefix]>, repo: &[BranchPrefix]) -> PrefixSource {
    if !repo.is_empty() {
        PrefixSource::Repo
    } else if global.is_some_and(|g| !g.is_empty()) {
        PrefixSource::Global
    } else {
        PrefixSource::Builtin
    }
}

pub fn resolve_prefixes(
    global: Option<&[BranchPrefix]>,
    repo: &[BranchPrefix],
) -> Vec<BranchPrefix> {
    match prefix_source(global, repo) {
        PrefixSource::Repo => repo.to_vec(),
        PrefixSource::Global => global.unwrap_or_default().to_vec(),
        PrefixSource::Builtin => builtin_prefixes(),
    }
}

pub fn validate_prefix(prefix: &str) -> Result<()> {
    let Some(caps) = INVALID_PREFIX.captures(prefix.trim()) else {
        return Ok(());
    };
    let detail = if caps.name("lead_slash").is_some() {
        format!("branch prefix {prefix:?} must not start with '/'")
    } else if caps.name("lead_dash").is_some() {
        format!("branch prefix {prefix:?} must not start with '-'")
    } else if caps.name("double_slash").is_some() {
        format!("branch prefix {prefix:?} must not contain '//'")
    } else if caps.name("dot_dot").is_some() {
        format!("branch prefix {prefix:?} must not contain '..'")
    } else if caps.name("reflog").is_some() {
        format!("branch prefix {prefix:?} must not contain '@{{'")
    } else if caps.name("ws_ctl").is_some() {
        format!("branch prefix {prefix:?} must not contain whitespace or control characters")
    } else if let Some(m) = caps.name("forbidden") {
        format!("branch prefix {prefix:?} must not contain '{}'", m.as_str())
    } else if caps.name("dot_segment").is_some() {
        format!("branch prefix {prefix:?} has a path segment starting with '.'")
    } else {
        debug_assert!(caps.name("lock_segment").is_some());
        format!("branch prefix {prefix:?} has a path segment ending in '.lock'")
    };
    Err(CoreError::BranchPrefixInvalid { detail })
}

static INVALID_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?P<lead_slash>^/)
        # `check-ref-format` ALLOWS a leading '-', but the branch name is the
        # argument to `git worktree add -b`, and the `git branch` it runs
        # internally re-parses it as a switch bundle: a `-fix/` prefix
        # reports `error: unknown switch 'x'` over a `git branch` usage dump,
        # naming neither the prefix nor the workstream. Anchored to the
        # START of the whole prefix, not each component — `fix/-x/` creates
        # a branch fine.
        | (?P<lead_dash>^-)
        | (?P<double_slash>//)
        | (?P<dot_dot>\.\.)
        # The reflog selector syntax. Rejected by `check-ref-format` anywhere
        # in the name, so without this a saved `fix@{/` prefix passes every
        # settings write and then fails at every isolated create with a bare
        # `fatal: '...' is not a valid branch name`. A lone '@' is fine.
        | (?P<reflog>@\{)
        | (?P<ws_ctl>[\x00-\x20\x7f])
        | (?P<forbidden>[~^:?*\[\\])
        # A path segment cannot start with '.'. Prepending cannot rescue this,
        # so the rule holds even for the unfinished last segment: `fix/.hidden`
        # becomes the equally illegal `fix/.hidden<slug>`.
        | (?P<dot_segment>(?:^|/)\.)
        # A SUFFIX rule, and — unlike `dot_segment` above — only for a segment
        # the prefix actually FINISHES, i.e. one followed by another '/'. The
        # slug always finishes the last segment: `fix/x.lock` builds
        # `fix/x.lockadd-login-a1b2`, which git creates happily, so matching
        # a trailing `.lock` with nothing after it would be a false positive.
        # `fix/x.lock/` — where the '/' closes the segment — is the shape
        # git really refuses.
        | (?P<lock_segment>\.lock/)
        ",
    )
    .expect("branch-prefix regex is a fixed literal")
});

pub fn normalize_prefixes(prefixes: Vec<BranchPrefix>) -> Vec<BranchPrefix> {
    prefixes
        .into_iter()
        .map(|p| BranchPrefix {
            label: p.label.trim().to_string(),
            prefix: p.prefix.trim().to_string(),
            keywords: p
                .keywords
                .into_iter()
                .map(|k| k.trim().to_lowercase())
                .filter(|k| !k.is_empty())
                .collect(),
        })
        .collect()
}

pub fn validate_prefixes(list: &[BranchPrefix]) -> Result<()> {
    let invalid = |detail: String| CoreError::BranchPrefixInvalid { detail };
    let mut seen_prefixes = std::collections::HashSet::new();
    for entry in list {
        validate_prefix(&entry.prefix)?;
        if entry.label.trim().is_empty() {
            return Err(invalid("every branch type needs a label".to_string()));
        }
        let prefix = entry.prefix.trim();
        if prefix.is_empty() {
            return Err(invalid(format!(
                "\"{}\" needs a prefix",
                entry.label.trim()
            )));
        }
        if !seen_prefixes.insert(prefix) {
            return Err(invalid(format!(
                "more than one branch type uses the prefix {prefix:?}"
            )));
        }
    }
    Ok(())
}
