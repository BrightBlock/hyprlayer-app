use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agents::is_store_file;
use crate::hyprcli::AiStatus;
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

/// `YYYYMMDD-HHMMSS` in UTC, for naming a backup the user can read at a glance.
pub fn backup_stamp(epoch_secs: u64) -> String {
    let (days, rem) = (epoch_secs / 86_400, epoch_secs % 86_400);
    let (year, month, day) = crate::store::civil_from_days(days as i64);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Clear every target path blocking a link, across each platform the status reports.
pub fn clear_link_collisions(
    status: &AiStatus,
    stamp: &str,
    home: Option<&Path>,
) -> CollisionReport {
    let (Some(root), Some(version)) = (
        status.location.as_deref(),
        desired_version(
            status.pinned_version.as_deref(),
            status.binary_version.as_deref(),
        ),
    ) else {
        return CollisionReport::default();
    };
    let mut report = CollisionReport::default();
    for platform in &status.platforms {
        let Some(target) = platform.location.as_deref() else {
            continue;
        };
        let Ok(target) = expand_user_path(target, home) else {
            continue;
        };
        let Ok(store) = expand_user_path(root, home) else {
            continue;
        };
        // codex is linked its skills out of the claude bundle, and its own manifest never
        // mentions them, so every bundle has to be checked against every target
        for source in &status.platforms {
            let bundle = store.join(version).join(&source.id);
            let one = resolve_collisions(&store, &bundle, &target, stamp);
            report.replaced.extend(one.replaced);
            report.backed_up.extend(one.backed_up);
        }
    }
    report.replaced.sort();
    report.replaced.dedup();
    report.backed_up.sort();
    report.backed_up.dedup();
    report
}

/// The CLI links every bundle file into its target except the ones it records in the
/// target-side manifest, which it copies once and then keeps.
const TARGET_MANIFEST: &str = ".hyprlayer-manifest.json";

#[derive(Debug, Clone, Deserialize)]
struct ManifestFile {
    path: String,
    sha256: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Manifest {
    #[serde(default)]
    files: Vec<ManifestFile>,
}

fn read_manifest(path: &Path) -> Vec<ManifestFile> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Manifest>(&raw).ok())
        .map(|m| m.files)
        .unwrap_or_default()
}

fn sha256_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{:x}", Sha256::digest(&bytes)))
}

/// The CLI links whole skill directories but individual agent files, so the unit that has
/// to be cleared is the first two path components — `skills/commit`, `agents/herald.md`.
fn link_unit(rel: &str) -> String {
    let mut parts = rel.split('/');
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!("{a}/{b}"),
        (Some(a), None) => a.to_string(),
        _ => rel.to_string(),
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

fn unit_matches_bundle(unit_dir: &Path, bundle_unit: &Path, expected: &[&ManifestFile]) -> bool {
    let mut seen = 0usize;
    for entry in walkdir::WalkDir::new(unit_dir).follow_links(false) {
        let Ok(entry) = entry else { return false };
        if entry.file_type().is_symlink() || entry.file_type().is_dir() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(unit_dir) else {
            return false;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // an extra file the bundle does not know about is the user's, never ours to delete
        let Some(want) = expected.iter().find(|f| {
            Path::new(&f.path)
                .strip_prefix(bundle_unit)
                .map(|p| p.to_string_lossy().replace('\\', "/") == rel)
                .unwrap_or(false)
        }) else {
            return false;
        };
        if sha256_file(entry.path()).as_deref() != Some(want.sha256.as_str()) {
            return false;
        }
        seen += 1;
    }
    seen == expected.len()
}

/// Clear the target paths that block the CLI from linking its bundle: delete the ones that
/// already match it byte for byte, rename the rest aside as `<name>.bak-<stamp>`.
pub fn resolve_collisions(
    store_root: &Path,
    bundle_dir: &Path,
    target: &Path,
    stamp: &str,
) -> CollisionReport {
    let bundle_files = read_manifest(&bundle_dir.join("manifest.json"));
    let copied: Vec<String> = read_manifest(&target.join(TARGET_MANIFEST))
        .into_iter()
        .map(|f| f.path)
        .collect();

    let mut units: Vec<String> = Vec::new();
    for file in &bundle_files {
        if copied.iter().any(|c| c == &file.path) {
            continue;
        }
        let unit = link_unit(&file.path);
        if !units.contains(&unit) {
            units.push(unit);
        }
    }

    let mut report = CollisionReport::default();
    for unit in units {
        let path = target.join(&unit);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || is_store_file(&path, store_root) {
            continue;
        }
        let expected: Vec<&ManifestFile> = bundle_files
            .iter()
            .filter(|f| link_unit(&f.path) == unit)
            .collect();
        let identical = if meta.is_dir() {
            unit_matches_bundle(&path, Path::new(&unit), &expected)
        } else {
            expected.len() == 1
                && sha256_file(&path).as_deref() == Some(expected[0].sha256.as_str())
        };

        if identical {
            let removed = if meta.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if removed.is_ok() {
                report.replaced.push(unit);
            }
            continue;
        }
        let backup = path.with_file_name(format!(
            "{}.bak-{stamp}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        if std::fs::rename(&path, &backup).is_ok() {
            report.backed_up.push(unit);
        }
    }
    report
}
