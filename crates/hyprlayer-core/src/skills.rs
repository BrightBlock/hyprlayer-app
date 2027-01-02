use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hyprlayer_models::{SkillSourceKind, SkillTarget};
use serde::{Deserialize, Serialize};

use crate::skill_sources::lock::{self, SkillLock};
use crate::skill_sources::{SkillOrigin, layout};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SlashKind {
    Skill,
    Command,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub source: String,
    pub kind: SlashKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSkill {
    pub name: String,
    pub description: String,
    pub source: String,
    pub plugin: Option<String>,
    pub chars: u32,
    pub user_only: bool,
}

pub(crate) const MAX_SKILL_BYTES: u64 = 1024 * 1024;
const MAX_ASSET_DEPTH: usize = 4;
const MAX_ASSETS: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillField {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillAsset {
    pub rel_path: String,
    pub bytes: f64,
}

/// A bundled file for the detail viewer: `text` is `None` for a binary or oversized file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillAssetText {
    pub bytes: f64,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillFile {
    pub path: String,
    pub dir: String,
    pub source: String,
    pub plugin: Option<String>,
    pub rank: u32,
    pub managed: bool,
    pub name: String,
    pub slash_name: String,
    pub agent_ref: String,
    pub description: String,
    pub user_only: bool,
    pub chars: u32,
    pub bytes: f64,
    pub frontmatter: Vec<SkillField>,
    pub assets: Vec<SkillAsset>,
    pub targets: Vec<SkillTarget>,
    pub installed: bool,
    pub origin: Option<SkillOrigin>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillHome {
    /// Claude's config dir: `CLAUDE_CONFIG_DIR`, else `<home>/.claude`.
    pub claude: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl SkillHome {
    pub fn under(home: &Path) -> Self {
        Self {
            claude: Some(home.join(".claude")),
            home: Some(home.to_path_buf()),
        }
    }
}

pub fn local_skill_names(cwd: &str, home: &Path) -> HashSet<String> {
    list_skills(Some(Path::new(cwd)), &SkillHome::under(home))
        .into_iter()
        .map(|skill| skill.name)
        .collect()
}

/// 1-64 of `[A-Za-z0-9_-]`, first character alphanumeric.
pub fn is_valid_skill_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `launch_plugin` is the server's orchestration plugin, which claude and codex launches get.
pub fn list_slash_commands(
    worktree: &Path,
    home: &SkillHome,
    launch_plugin: Option<&Path>,
) -> Vec<SlashCommand> {
    let mut found: Vec<SlashCommand> = Vec::new();

    let mut roots: Vec<(PathBuf, &str)> = vec![(worktree.join(".claude"), "project")];
    if let Some(claude) = &home.claude {
        roots.push((claude.clone(), "user"));
    }
    for (root, source) in &roots {
        collect_skills(&root.join("skills"), source, &mut found);
        collect_commands(&root.join("commands"), "", source, &mut found);
    }

    collect_plugins(&mut found, home.claude.as_deref());
    if let Some(dir) = launch_plugin {
        collect_launch_plugin(dir, &mut found);
    }

    found.extend(builtin_commands());

    let mut seen = std::collections::HashSet::new();
    found.retain(|c| seen.insert(c.name.clone()));
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

pub fn list_skills(worktree: Option<&Path>, home: &SkillHome) -> Vec<AgentSkill> {
    let mut out: Vec<AgentSkill> = Vec::new();

    let mut roots: Vec<(PathBuf, &str)> = Vec::new();
    if let Some(wt) = worktree {
        roots.push((wt.join(".claude"), "project"));
    }
    if let Some(claude) = &home.claude {
        roots.push((claude.clone(), "user"));
    }
    for (root, source) in &roots {
        for entry in scan_skills(&root.join("skills")) {
            let name = entry.declared.unwrap_or(entry.dir);
            if out.iter().any(|s| s.name == name) {
                continue;
            }
            out.push(AgentSkill {
                name,
                description: entry.description.unwrap_or_default(),
                source: source.to_string(),
                plugin: None,
                chars: entry.chars,
                user_only: entry.user_only,
            });
        }
    }

    let enabled = enabled_plugins(worktree, home.claude.as_deref());
    for install in plugin_installs(home.claude.as_deref()) {
        if !enabled.contains(&install.key) {
            continue;
        }
        for entry in scan_skills(&install.path.join("skills")) {
            let name = format!("{}:{}", install.label, entry.dir);
            if out.iter().any(|s| s.name == name) {
                continue;
            }
            out.push(AgentSkill {
                name,
                description: entry.description.unwrap_or_default(),
                source: "plugin".into(),
                plugin: Some(install.label.clone()),
                chars: entry.chars,
                user_only: entry.user_only,
            });
        }
    }

    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn skill_roots(worktree: Option<&Path>, home: &SkillHome) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(wt) = worktree {
        roots.push(wt.join(".claude/skills"));
    }
    if let Some(claude) = &home.claude {
        roots.push(claude.join("skills"));
    }
    roots.retain(|r| r.is_dir());
    roots
}

struct PluginInstall {
    key: String,
    label: String,
    path: PathBuf,
}

fn plugin_installs(claude: Option<&Path>) -> Vec<PluginInstall> {
    let mut out = Vec::new();
    let Some(claude) = claude else {
        return out;
    };
    let manifest = claude.join("plugins/installed_plugins.json");
    let Ok(text) = std::fs::read_to_string(&manifest) else {
        return out;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return out;
    };
    let Some(plugins) = json.get("plugins").and_then(|p| p.as_object()) else {
        return out;
    };
    for (key, entries) in plugins {
        let label = key.split('@').next().unwrap_or(key).to_string();
        let Some(installs) = entries.as_array() else {
            continue;
        };
        for install in installs {
            if let Some(path) = install.get("installPath").and_then(|p| p.as_str()) {
                out.push(PluginInstall {
                    key: key.clone(),
                    label: label.clone(),
                    path: PathBuf::from(path),
                });
            }
        }
    }
    out
}

fn settings_chain(worktree: Option<&Path>, claude: Option<&Path>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(claude) = claude {
        files.push(claude.join("settings.json"));
    }
    if let Some(wt) = worktree {
        files.push(wt.join(".claude/settings.json"));
        files.push(wt.join(".claude/settings.local.json"));
    }
    files.push(PathBuf::from(if cfg!(target_os = "windows") {
        r"C:\Program Files\ClaudeCode\managed-settings.json"
    } else if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode/managed-settings.json"
    } else {
        "/etc/claude-code/managed-settings.json"
    }));
    files
}

fn enabled_plugins(
    worktree: Option<&Path>,
    claude: Option<&Path>,
) -> std::collections::HashSet<String> {
    let mut on = std::collections::HashSet::new();
    for file in settings_chain(worktree, claude) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(map) = json.get("enabledPlugins").and_then(|p| p.as_object()) else {
            continue;
        };
        for (key, value) in map {
            if value.as_bool().unwrap_or(false) {
                on.insert(key.clone());
            } else {
                on.remove(key);
            }
        }
    }
    on
}

fn collect_plugins(out: &mut Vec<SlashCommand>, claude: Option<&Path>) {
    for install in plugin_installs(claude) {
        collect_skills(&install.path.join("skills"), "plugin", out);
        collect_commands(&install.path.join("commands"), "", "plugin", out);
    }
}

/// Named as claude names a plugin's skills, `<plugin>:<skill>`; the menu offers them to claude and codex only.
fn collect_launch_plugin(dir: &Path, out: &mut Vec<SlashCommand>) {
    let Some(plugin) = std::fs::read(dir.join(".claude-plugin/plugin.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|manifest| manifest.get("name")?.as_str().map(str::to_string))
    else {
        return;
    };
    for entry in scan_skills(&dir.join("skills")) {
        out.push(SlashCommand {
            name: format!("{plugin}:{}", entry.dir),
            description: entry.description.unwrap_or_default(),
            source: "agent-control".to_string(),
            kind: SlashKind::Skill,
        });
    }
}

fn builtin_commands() -> Vec<SlashCommand> {
    const BUILTINS: &[(&str, &str)] = &[
        (
            "init",
            "Initialize a CLAUDE.md with codebase documentation.",
        ),
        ("review", "Review a pull request."),
        (
            "security-review",
            "Review the pending changes on this branch for security issues.",
        ),
        (
            "pr-comments",
            "Fetch and summarize review comments from a GitHub pull request.",
        ),
    ];
    BUILTINS
        .iter()
        .map(|(name, description)| SlashCommand {
            name: name.to_string(),
            description: description.to_string(),
            source: "builtin".to_string(),
            kind: SlashKind::Command,
        })
        .collect()
}

struct SkillEntry {
    dir: String,
    declared: Option<String>,
    description: Option<String>,
    chars: u32,
    user_only: bool,
}

fn scan_skills(dir: &Path) -> Vec<SkillEntry> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let skill_file = entry.path().join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&skill_file) else {
            continue;
        };
        let parsed = crate::docs::frontmatter::parse(&text);
        let pick = |key: &str| {
            parsed
                .fm
                .extra
                .get(key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let body = &text[parsed.body_offset..];
        out.push(SkillEntry {
            dir: entry.file_name().to_string_lossy().to_string(),
            declared: pick("name"),
            description: pick("description").or_else(|| first_prose_line(body)),
            chars: body.chars().count() as u32,
            user_only: pick("disable-model-invocation").as_deref() == Some("true"),
        });
    }
    out
}

pub(crate) fn skill_count(dir: &Path) -> u32 {
    scan_skills(dir).len() as u32
}

fn collect_skills(dir: &Path, source: &str, out: &mut Vec<SlashCommand>) {
    for entry in scan_skills(dir) {
        let name = entry.declared.unwrap_or(entry.dir);
        out.push(SlashCommand {
            name,
            description: entry.description.unwrap_or_default(),
            source: source.to_string(),
            kind: SlashKind::Skill,
        });
    }
}

fn collect_commands(dir: &Path, prefix: &str, source: &str, out: &mut Vec<SlashCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().to_string();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            let nested = if prefix.is_empty() {
                file_name
            } else {
                format!("{prefix}:{file_name}")
            };
            collect_commands(&path, &nested, source, out);
        } else if let Some(stem) = file_name.strip_suffix(".md") {
            let name = if prefix.is_empty() {
                stem.to_string()
            } else {
                format!("{prefix}:{stem}")
            };
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let (_, description) = parse_meta(&text);
            out.push(SlashCommand {
                name,
                description: description.unwrap_or_default(),
                source: source.to_string(),
                kind: SlashKind::Command,
            });
        }
    }
}

fn parse_meta(text: &str) -> (Option<String>, Option<String>) {
    let parsed = crate::docs::frontmatter::parse(text);
    let pick = |key: &str| {
        parsed
            .fm
            .extra
            .get(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let name = pick("name");
    let description = pick("description").or_else(|| first_prose_line(&text[parsed.body_offset..]));
    (name, description)
}

pub(crate) fn first_prose_line(body: &str) -> Option<String> {
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('-') && !l.starts_with('#'))
        .map(|l| l.to_string())
}

pub fn list_skill_files(
    worktree: Option<&Path>,
    home: &SkillHome,
    bundle_store: Option<&Path>,
    global_store: Option<&Path>,
) -> Vec<SkillFile> {
    let project_store = worktree.map(layout::project_store);
    let project_lock = worktree.map(|wt| read_lock(&wt.join(".agents/hyprlayer/skills.lock")));
    let global_lock = global_store.map(|s| read_lock(&layout::global_lock_path(s)));
    let project = |root: PathBuf, target| Scan {
        root,
        source: "project",
        rank: 0,
        plugin: None,
        target,
        installed_in: project_store.as_deref().zip(project_lock.as_ref()),
    };
    let user = |root: PathBuf, target| Scan {
        root,
        source: "user",
        rank: 1,
        plugin: None,
        target,
        installed_in: global_store.zip(global_lock.as_ref()),
    };

    let mut found: Vec<Found> = Vec::new();
    if let Some(wt) = worktree {
        found.extend(scan_skill_files(
            &project(wt.join(".claude/skills"), SkillTarget::Claude),
            bundle_store,
        ));
        found.extend(scan_skill_files(
            &project(wt.join(".agents/skills"), SkillTarget::Agents),
            bundle_store,
        ));
    }
    if let Some(claude) = &home.claude {
        found.extend(scan_skill_files(
            &user(claude.join("skills"), SkillTarget::Claude),
            bundle_store,
        ));
    }
    if let Some(root) = &home.home {
        found.extend(scan_skill_files(
            &user(root.join(".agents/skills"), SkillTarget::Agents),
            bundle_store,
        ));
    }

    let enabled = enabled_plugins(worktree, home.claude.as_deref());
    let mut seen = std::collections::HashSet::new();
    for install in plugin_installs(home.claude.as_deref()) {
        if !enabled.contains(&install.key) {
            continue;
        }
        let scan = Scan {
            root: install.path.join("skills"),
            source: "plugin",
            rank: 2,
            plugin: Some(&install.label),
            target: SkillTarget::Claude,
            installed_in: None,
        };
        let rows = scan_skill_files(&scan, bundle_store);
        found.extend(rows.into_iter().filter(|s| seen.insert(s.row.path.clone())));
    }

    let mut out = collapse_links(found);
    out.sort_by_cached_key(|s| (s.name.to_lowercase(), s.rank, s.path.clone()));
    out
}

/// An unreadable lock lists nothing as installed; install and remove surface the error.
fn read_lock(path: &Path) -> SkillLock {
    lock::read(path).unwrap_or_default()
}

struct Found {
    row: SkillFile,
    real: PathBuf,
}

/// One row per real folder: the lowest rank wins, a `.claude` link beating `.agents` on a tie.
fn collapse_links(found: Vec<Found>) -> Vec<SkillFile> {
    let mut index: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    let mut out: Vec<SkillFile> = Vec::new();
    let mut scanned_as: Vec<SkillTarget> = Vec::new();
    for Found { row, real } in found {
        let own = row.targets[0];
        let Some(&at) = index.get(&real) else {
            index.insert(real, out.len());
            scanned_as.push(own);
            out.push(row);
            continue;
        };
        let kept = &mut out[at];
        let mut targets = std::mem::take(&mut kept.targets);
        targets.extend(row.targets.iter().copied());
        targets.sort();
        targets.dedup();
        let managed = kept.managed || row.managed;
        let installed = kept.installed || row.installed;
        let origin = kept.origin.take().or_else(|| row.origin.clone());
        if row.rank < kept.rank
            || (row.rank == kept.rank
                && own == SkillTarget::Claude
                && scanned_as[at] != SkillTarget::Claude)
        {
            *kept = row;
            scanned_as[at] = own;
        }
        kept.targets = targets;
        kept.managed = managed;
        kept.installed = installed;
        kept.origin = origin;
    }
    out
}

/// WHY: Windows can't follow a link whose target was written with `/`, and a checkout without symlinks
/// writes a committed link as a text file holding its target; either is read through the store dir it
/// names, and only when that dir really is inside a skill store.
fn readable_dir(link: &Path, stores: &[&Path]) -> PathBuf {
    let folder = link
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    std::fs::read_link(link)
        .ok()
        .filter(|_| !link.exists())
        .map(|target| {
            link.parent()
                .unwrap_or(Path::new(""))
                .join(target.components().collect::<PathBuf>())
        })
        .or_else(|| {
            stores
                .iter()
                .find_map(|store| layout::text_link_dir(link, store, folder))
        })
        .filter(|dir| inside_store(dir, stores))
        .unwrap_or_else(|| link.to_path_buf())
}

fn skill_stores<'a>(project: Option<&'a Path>, global: Option<&'a Path>) -> Vec<&'a Path> {
    project.into_iter().chain(global).collect()
}

fn inside_store(dir: &Path, stores: &[&Path]) -> bool {
    std::fs::canonicalize(dir).is_ok_and(|real| {
        stores
            .iter()
            .filter_map(|store| std::fs::canonicalize(store).ok())
            .any(|store| real.starts_with(store))
    })
}

struct Scan<'a> {
    root: PathBuf,
    source: &'a str,
    rank: u32,
    plugin: Option<&'a str>,
    target: SkillTarget,
    /// The store and lock whose links make a row installed; none for plugins.
    installed_in: Option<(&'a Path, &'a SkillLock)>,
}

fn scan_skill_files(scan: &Scan, store_root: Option<&Path>) -> Vec<Found> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&scan.root) else {
        return out;
    };
    let stores: Vec<&Path> = scan
        .installed_in
        .map(|(store, _)| store)
        .into_iter()
        .collect();
    for entry in entries.flatten() {
        // Dot entries are install scratch (`.<folder>.tmp-*`), never skills.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let dir = entry.path();
        let files = readable_dir(&dir, &stores);
        if !files.is_dir() {
            continue;
        }
        let skill_file = files.join("SKILL.md");
        let Ok(meta) = std::fs::metadata(&skill_file) else {
            continue;
        };
        if meta.len() > MAX_SKILL_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&skill_file) else {
            continue;
        };
        let parsed = crate::docs::frontmatter::parse(&text);
        let pick = |key: &str| {
            parsed
                .fm
                .extra
                .get(key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let dir_name = entry.file_name().to_string_lossy().to_string();
        let installed = scan
            .installed_in
            .is_some_and(|(store, lock)| layout::owned(&dir, store, &dir_name, lock));
        let copied = installed && std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir());
        let real = scan
            .installed_in
            .filter(|_| copied)
            .map_or(files.clone(), |(store, _)| store.join(&dir_name));
        let origin = scan
            .installed_in
            .filter(|_| installed)
            .and_then(|(_, lock)| lock.skills.get(&dir_name))
            .and_then(|entry| {
                Some(SkillOrigin {
                    source: SkillSourceKind::parse(&entry.source)?,
                    repo: entry.repo.clone(),
                    path: entry.path.clone(),
                    git_ref: entry.git_ref.clone(),
                    commit: entry.commit.clone(),
                })
            });
        let name = pick("name").unwrap_or_else(|| dir_name.clone());
        let agent_ref = match scan.plugin {
            Some(label) => format!("{label}:{dir_name}"),
            None => name.clone(),
        };
        let body = &text[parsed.body_offset..];
        let row = SkillFile {
            path: dir.join("SKILL.md").to_string_lossy().into_owned(),
            dir: dir.to_string_lossy().into_owned(),
            source: scan.source.to_string(),
            plugin: scan.plugin.map(str::to_string),
            rank: scan.rank,
            managed: store_root.is_some_and(|store| crate::agents::link_targets_store(&dir, store)),
            slash_name: name.clone(),
            name,
            agent_ref,
            description: pick("description")
                .or_else(|| first_prose_line(body))
                .unwrap_or_default(),
            user_only: pick("disable-model-invocation").as_deref() == Some("true"),
            chars: body.chars().count() as u32,
            bytes: meta.len() as f64,
            frontmatter: skill_fields(&text, &parsed.fm.extra),
            assets: skill_assets(&files),
            targets: vec![scan.target],
            installed,
            origin,
        };
        out.push(Found {
            row,
            real: std::fs::canonicalize(&real).unwrap_or(real),
        });
    }
    out
}

pub fn read_skill_file(
    worktree: Option<&Path>,
    home: &SkillHome,
    global_store: Option<&Path>,
    path: &Path,
) -> crate::error::Result<String> {
    let refuse = || crate::error::CoreError::InvalidPath {
        path: path.to_string_lossy().into_owned(),
    };
    if path.file_name().and_then(|n| n.to_str()) != Some("SKILL.md") {
        return Err(refuse());
    }
    // Lexical containment: bundle skills are symlinks whose targets sit outside every root.
    if !skill_file_roots(worktree, home)
        .iter()
        .any(|root| crate::agents::path_is_within(path, root))
    {
        return Err(refuse());
    }
    let project_store = worktree.map(layout::project_store);
    let stores = skill_stores(project_store.as_deref(), global_store);
    let file = readable_dir(path.parent().ok_or_else(refuse)?, &stores).join("SKILL.md");
    if std::fs::metadata(&file)?.len() > MAX_SKILL_BYTES {
        return Err(refuse());
    }
    Ok(std::fs::read_to_string(&file)?)
}

/// `rel_path` inside the folder of `skill_path` (a SKILL.md the read model lists).
pub fn read_skill_asset(
    worktree: Option<&Path>,
    home: &SkillHome,
    global_store: Option<&Path>,
    skill_path: &Path,
    rel_path: &str,
) -> crate::error::Result<SkillAssetText> {
    let refuse = || crate::error::CoreError::InvalidPath {
        path: rel_path.to_string(),
    };
    let rel = Path::new(rel_path);
    if rel_path.is_empty()
        || !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(refuse());
    }
    if skill_path.file_name().and_then(|n| n.to_str()) != Some("SKILL.md")
        || !skill_file_roots(worktree, home)
            .iter()
            .any(|root| crate::agents::path_is_within(skill_path, root))
    {
        return Err(refuse());
    }
    let project_store = worktree.map(layout::project_store);
    let stores = skill_stores(project_store.as_deref(), global_store);
    let dir = readable_dir(skill_path.parent().ok_or_else(refuse)?, &stores);
    // Canonical containment: a symlink inside the folder must not reach a file outside it.
    let real_dir = std::fs::canonicalize(&dir)?;
    let real = std::fs::canonicalize(dir.join(rel))?;
    if !real.starts_with(&real_dir) || !real.is_file() {
        return Err(refuse());
    }
    let len = std::fs::metadata(&real)?.len();
    let text = if len > MAX_SKILL_BYTES {
        None
    } else {
        let raw = std::fs::read(&real)?;
        (!raw.contains(&0))
            .then(|| String::from_utf8(raw).ok())
            .flatten()
    };
    Ok(SkillAssetText {
        bytes: len as f64,
        text,
    })
}

fn skill_file_roots(worktree: Option<&Path>, home: &SkillHome) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(wt) = worktree {
        roots.push(wt.join(".claude/skills"));
        roots.push(wt.join(".agents/skills"));
    }
    if let Some(claude) = &home.claude {
        roots.push(claude.join("skills"));
    }
    if let Some(root) = &home.home {
        roots.push(root.join(".agents/skills"));
    }
    let enabled = enabled_plugins(worktree, home.claude.as_deref());
    roots.extend(
        plugin_installs(home.claude.as_deref())
            .into_iter()
            .filter(|install| enabled.contains(&install.key))
            .map(|install| install.path.join("skills")),
    );
    roots
}

fn skill_fields(
    text: &str,
    recovered: &std::collections::BTreeMap<String, String>,
) -> Vec<SkillField> {
    use crate::docs::frontmatter::{extract_block, tokenize_keys, yaml_value_display};

    let Some((block, _)) = extract_block(text) else {
        return Vec::new();
    };
    if let Ok(map) = serde_yaml::from_str::<serde_yaml::Mapping>(block) {
        return map
            .iter()
            .filter_map(|(key, value)| {
                Some(SkillField {
                    key: key.as_str()?.to_string(),
                    value: yaml_value_display(value),
                })
            })
            .collect();
    }
    let mut seen = std::collections::HashSet::new();
    tokenize_keys(block)
        .into_iter()
        .filter(|key| seen.insert(key.clone()))
        .map(|key| {
            let value = recovered.get(&key).cloned().unwrap_or_default();
            SkillField { key, value }
        })
        .collect()
}

fn skill_assets(dir: &Path) -> Vec<SkillAsset> {
    fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<SkillAsset>) {
        if depth == 0 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= MAX_ASSETS {
                return;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let rel_path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                walk(&entry.path(), &rel_path, depth - 1, out);
            } else if rel_path != "SKILL.md" {
                let Ok(meta) = std::fs::metadata(entry.path()) else {
                    continue;
                };
                if meta.is_file() {
                    out.push(SkillAsset {
                        rel_path,
                        bytes: meta.len() as f64,
                    });
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", MAX_ASSET_DEPTH, &mut out);
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}
