use std::path::{Path, PathBuf};

use hyprlayer_models::Harness;
use serde::{Deserialize, Serialize};

use crate::agents::link_targets_store;
use crate::hyprcli::{AiConflict, AiStatus};
use crate::repos::expand_user_path;

pub const BUNDLE_REFS_URL: &str =
    "https://github.com/BrightBlock/hyprlayer-cli.git/info/refs?service=git-upload-pack";

const MASTER_REFNAME: &str = "refs/heads/master";
const MANAGEABLE_AGENT_TOOL: &str = "Claude + Codex";
const REQUIRED_PLATFORMS: [&str; 2] = ["claude", "codex"];

pub fn parse_master_sha(body: &str) -> Option<String> {
    body.lines().find_map(|line| {
        let line = line.split('\0').next().unwrap_or(line).trim_end();
        if !line.ends_with(MASTER_REFNAME) {
            return None;
        }
        let idx = line.len() - MASTER_REFNAME.len();
        let sha = line.get(idx.checked_sub(41)?..idx.checked_sub(1)?)?;
        (sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit())).then(|| sha.to_string())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BundleSource {
    ReleaseAsset,
    Fallback,
    Unknown,
}

pub fn reinstall_source(stdout: &str) -> BundleSource {
    if stdout.contains("trying the next source") {
        return BundleSource::Fallback;
    }
    stdout
        .lines()
        .find(|line| line.trim_start().starts_with("Downloaded "))
        .map(|line| {
            if line.contains("release asset") {
                BundleSource::ReleaseAsset
            } else {
                BundleSource::Fallback
            }
        })
        .unwrap_or(BundleSource::Unknown)
}

pub fn is_stale(installed: Option<&str>, wanted: &str) -> bool {
    installed != Some(wanted)
}

pub fn desired_version<'a>(pinned: Option<&'a str>, binary: Option<&'a str>) -> Option<&'a str> {
    pinned.or(binary)
}

/// Whether answering "is my bundle behind" needs the network. Only an
/// unversioned CLI does: from 1.6.0 on, `assetsVersion` against the desired
/// version answers it locally and the SHA would answer a different question
/// ("has master moved") — see ADR-0002.
pub fn needs_sha_probe(status: &AiStatus) -> bool {
    is_manageable_pair(status)
        && desired_version(
            status.pinned_version.as_deref(),
            status.binary_version.as_deref(),
        )
        .is_none()
}

pub fn update_available(status: &AiStatus, latest_sha: Option<&str>) -> bool {
    if !is_manageable_pair(status) {
        return false;
    }
    match desired_version(
        status.pinned_version.as_deref(),
        status.binary_version.as_deref(),
    ) {
        Some(desired) => is_stale(status.assets_version.as_deref(), desired),
        None => latest_sha
            .is_some_and(|latest| is_stale(status.agents_installed_sha.as_deref(), latest)),
    }
}

pub fn is_current(status: &AiStatus) -> bool {
    let desired = desired_version(
        status.pinned_version.as_deref(),
        status.binary_version.as_deref(),
    );
    desired.is_some() && status.assets_version.as_deref() == desired
}

pub fn is_manageable_pair(status: &AiStatus) -> bool {
    status.installed
        && status.agent_tool.as_deref() == Some(MANAGEABLE_AGENT_TOOL)
        && REQUIRED_PLATFORMS.iter().all(|required| {
            status
                .platforms
                .iter()
                .any(|platform| platform.id == *required && platform.installed)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictKind {
    File,
    Folder,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConflict {
    pub path: String,
    pub kind: ConflictKind,
    pub kept: bool,
}

pub fn is_linked(status: &AiStatus, harness: Harness) -> bool {
    let platform = |id: &str| status.platforms.iter().any(|p| p.id == id && p.installed);
    let provider = |id: &str| status.providers.iter().any(|p| p.id == id && p.linked);
    match harness {
        _ if !status.providers.is_empty() => provider(harness.as_str()),
        Harness::Claude | Harness::Codex => platform(harness.as_str()),
        Harness::Opencode | Harness::Antigravity => REQUIRED_PLATFORMS.into_iter().all(platform),
    }
}

pub fn conflicts(status: &AiStatus, home: &Path) -> Vec<AiConflict> {
    if status.providers.is_empty() {
        find_conflicts(status, home)
    } else {
        status.conflicts.clone()
    }
}

struct LinkFolder {
    platform: &'static str,
    under_home: [&'static str; 2],
    shipped_in: [&'static str; 2],
}

const fn link_folder(
    platform: &'static str,
    under_home: [&'static str; 2],
    shipped_in: [&'static str; 2],
) -> LinkFolder {
    LinkFolder {
        platform,
        under_home,
        shipped_in,
    }
}

// WHY: CLI 1.6.5 doesn't say what is in its way, so these are the five folders it fills and what it fills
// each with. Codex reads its skills in two places.
const LINK_FOLDERS: [LinkFolder; 5] = [
    link_folder("claude", [".claude", "skills"], ["claude", "skills"]),
    link_folder("claude", [".claude", "agents"], ["claude", "agents"]),
    link_folder("codex", [".codex", "agents"], ["codex", "agents"]),
    link_folder("codex", [".agents", "skills"], ["claude", "skills"]),
    link_folder("codex", [".codex", "skills"], ["claude", "skills"]),
];

fn find_conflicts(status: &AiStatus, home: &Path) -> Vec<AiConflict> {
    let version = desired_version(
        status.pinned_version.as_deref(),
        status.binary_version.as_deref(),
    );
    let store = status
        .location
        .as_deref()
        .and_then(|root| expand_user_path(root, Some(home)).ok());
    let (Some(store), Some(version)) = (store, version) else {
        return Vec::new();
    };
    let unlinked = |id: &str| status.platforms.iter().any(|p| p.id == id && !p.installed);
    let mut found: Vec<AiConflict> = LINK_FOLDERS
        .iter()
        .filter(|folder| unlinked(folder.platform))
        .flat_map(|folder| {
            let shipped = store
                .join(version)
                .join(folder.shipped_in.iter().collect::<PathBuf>());
            let filled = home.join(folder.under_home.iter().collect::<PathBuf>());
            in_the_way(&store, &shipped, &filled)
                .into_iter()
                .map(|conflict| AiConflict {
                    conflict,
                    affects: [folder.platform, "opencode", "antigravity"]
                        .map(str::to_string)
                        .to_vec(),
                })
        })
        .collect();
    found.sort_by(|a, b| a.conflict.path.cmp(&b.conflict.path));
    found
}

fn in_the_way(store: &Path, shipped: &Path, filled: &Path) -> Vec<AgentConflict> {
    match std::fs::symlink_metadata(filled) {
        Err(_) => Vec::new(),
        Ok(meta) if !meta.is_dir() => vec![conflict_at(filled, &meta)],
        Ok(_) => std::fs::read_dir(shipped)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| filled.join(entry.file_name()))
            .filter(|path| !link_targets_store(path, store))
            .filter_map(|path| Some(conflict_at(&path, &std::fs::symlink_metadata(&path).ok()?)))
            .collect(),
    }
}

fn conflict_at(path: &Path, meta: &std::fs::Metadata) -> AgentConflict {
    AgentConflict {
        path: path.display().to_string(),
        kind: match meta.file_type() {
            t if t.is_symlink() => ConflictKind::Link,
            t if t.is_dir() => ConflictKind::Folder,
            _ => ConflictKind::File,
        },
        kept: false,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollisionReport {
    /// Units removed because every file in them matched the bundle byte for byte.
    pub replaced: Vec<String>,
    /// Units renamed aside because their contents differed from the bundle.
    pub backed_up: Vec<String>,
}

impl CollisionReport {
    pub fn is_empty(&self) -> bool {
        self.replaced.is_empty() && self.backed_up.is_empty()
    }
}
