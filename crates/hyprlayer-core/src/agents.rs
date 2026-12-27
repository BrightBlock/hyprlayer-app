use std::fs::File;
use std::path::{Path, PathBuf};

use same_file::Handle;
use serde::{Deserialize, Serialize};

use crate::docs::frontmatter::{
    FmPatch, FmValue, bom_len, extract_block, first_eol, patch_frontmatter,
};
use crate::docs::parts::match_eol;
use crate::error::Result;
use crate::hyprcli::AiPlatformStatus;

const MAX_AGENT_BYTES: u64 = 1024 * 1024;

const KEY_NAME: &str = "name";
const KEY_DESCRIPTION: &str = "description";
const KEY_TOOLS: &str = "tools";
const KEY_MODEL: &str = "model";
const KEY_COLOR: &str = "color";
const KEY_MEMORY: &str = "memory";
const KEY_SKILLS: &str = "skills";
const KEY_CATEGORY: &str = "category";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFile {
    pub path: String,
    pub source: String,
    pub plugin: Option<String>,
    pub managed: bool,
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
    pub skills: Vec<String>,
    pub model: Option<String>,
    pub color: Option<String>,
    pub memory: Option<String>,
    pub category: Option<String>,
    pub prompt: String,
    pub updated_at: Option<f64>,
    pub shipped_path: Option<String>,
    pub modified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessCounts {
    pub platform_id: String,
    pub agents: u32,
    pub skills: u32,
}

pub fn harness_counts(platforms: &[AiPlatformStatus], home: &Path) -> Vec<HarnessCounts> {
    platforms
        .iter()
        .filter_map(|p| {
            let root = crate::repos::expand_user_path(p.location.as_deref()?, Some(home)).ok()?;
            let ext = if p.id == "codex" { "toml" } else { "md" };
            Some(HarnessCounts {
                platform_id: p.id.clone(),
                agents: count_files(&root.join("agents"), ext),
                skills: crate::skills::skill_count(&root.join("skills")),
            })
        })
        .collect()
}

fn count_files(dir: &Path, ext: &str) -> u32 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    let path = e.path();
                    path.is_file() && path.extension().is_some_and(|x| x == ext)
                })
                .count() as u32
        })
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRule {
    pub id: String,
    pub action: String,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCollaborator {
    pub name: String,
    pub email: String,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentOverlay {
    pub effort: String,
    pub harness: String,
    pub folder: String,
    pub status: String,
    pub permission_mode: String,
    pub rules: Vec<AgentRule>,
    pub network: bool,
    pub outside_worktree: bool,
    pub context: Vec<String>,
    pub delegates: Vec<String>,
    pub visibility: String,
    pub collaborators: Vec<AgentCollaborator>,
}

impl Default for AgentOverlay {
    fn default() -> Self {
        Self {
            effort: "high".into(),
            harness: "claude".into(),
            folder: String::new(),
            status: "published".into(),
            permission_mode: "default".into(),
            rules: Vec::new(),
            network: true,
            outside_worktree: false,
            context: Vec::new(),
            delegates: Vec::new(),
            visibility: "private".into(),
            collaborators: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentContextFile {
    pub path: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMcpServer {
    pub name: String,
    pub scope: String,
    pub transport: String,
}

pub(crate) fn agents_dir(claude_root: &Path) -> PathBuf {
    claude_root.join("agents")
}

fn roots(worktree: Option<&Path>, home: Option<&Path>) -> Vec<(PathBuf, &'static str)> {
    let mut out = Vec::new();
    if let Some(wt) = worktree {
        out.push((agents_dir(&wt.join(".claude")), "project"));
    }
    if let Some(home) = home {
        out.push((agents_dir(&home.join(".claude")), "user"));
    }
    out
}

pub fn agents_dir_for(
    worktree: Option<&Path>,
    home: Option<&Path>,
    source: &str,
) -> Option<PathBuf> {
    roots(worktree, home)
        .into_iter()
        .find(|(_, s)| *s == source)
        .map(|(dir, _)| dir)
}

pub fn parse_agent(path: &Path, source: &str, text: &str) -> AgentFile {
    let parsed = crate::docs::frontmatter::parse(text);
    let pick = |key: &str| {
        parsed
            .fm
            .extra
            .get(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    AgentFile {
        path: path.to_string_lossy().into_owned(),
        source: source.to_string(),
        plugin: None,
        managed: false,
        name: pick(KEY_NAME).unwrap_or(stem),
        description: pick(KEY_DESCRIPTION).unwrap_or_default(),
        tools: pick(KEY_TOOLS)
            .as_deref()
            .map(split_list)
            .unwrap_or_default(),
        skills: pick(KEY_SKILLS)
            .as_deref()
            .map(split_list)
            .unwrap_or_default(),
        model: pick(KEY_MODEL),
        color: pick(KEY_COLOR),
        memory: pick(KEY_MEMORY),
        category: pick(KEY_CATEGORY),
        prompt: text[parsed.body_offset..]
            .trim_start_matches(['\r', '\n'])
            .to_string(),
        updated_at: mtime_ms(path),
        shipped_path: None,
        modified: false,
    }
}

fn split_list(raw: &str) -> Vec<String> {
    if let Ok(items) = serde_json::from_str::<Vec<String>>(raw) {
        return items.into_iter().flat_map(|s| split_scalar(&s)).collect();
    }
    split_scalar(raw)
}

fn split_scalar(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut push = |current: &mut String| {
        let entry = current.trim();
        if !entry.is_empty() {
            out.push(entry.to_string());
        }
        current.clear();
    };
    for ch in raw.chars() {
        match ch {
            '(' => {
                depth += 1;
                current.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            c if depth == 0 && (c == ',' || c.is_whitespace()) => push(&mut current),
            _ => current.push(ch),
        }
    }
    push(&mut current);
    out
}

fn mtime_ms(path: &Path) -> Option<f64> {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
}

fn collect_with_store_root(
    dir: &Path,
    source: &str,
    plugin: Option<&str>,
    store_root: Option<&Path>,
    out: &mut Vec<AgentFile>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        if entry
            .metadata()
            .map(|m| m.len() > MAX_AGENT_BYTES)
            .unwrap_or(true)
        {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mut agent = parse_agent(&path, source, &text);
            agent.plugin = plugin.map(|p| p.to_string());
            agent.managed = store_root.is_some_and(|root| link_targets_store(&path, root));
            out.push(agent);
        }
    }
}

fn collect_plugin_agents(out: &mut Vec<AgentFile>, home: Option<&Path>, store_root: Option<&Path>) {
    let Some(home) = home else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(home.join(".claude/plugins/installed_plugins.json"))
    else {
        return;
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(plugins) = json.get("plugins").and_then(|p| p.as_object()) else {
        return;
    };
    for (key, entries) in plugins {
        let label = key.split('@').next().unwrap_or(key);
        let Some(installs) = entries.as_array() else {
            continue;
        };
        for install in installs {
            let Some(path) = install.get("installPath").and_then(|p| p.as_str()) else {
                continue;
            };
            collect_with_store_root(
                &Path::new(path).join("agents"),
                "plugin",
                Some(label),
                store_root,
                out,
            );
        }
    }
}

pub fn list_agents(
    worktree: Option<&Path>,
    home: Option<&Path>,
    store_root: Option<&Path>,
) -> Vec<AgentFile> {
    let mut owned: Vec<AgentFile> = Vec::new();
    for (dir, source) in roots(worktree, home) {
        let mut found = Vec::new();
        collect_with_store_root(&dir, source, None, store_root, &mut found);
        for agent in found {
            if !owned.iter().any(|a| a.name == agent.name) {
                owned.push(agent);
            }
        }
    }

    let mut plugins = Vec::new();
    collect_plugin_agents(&mut plugins, home, store_root);

    let mut out: Vec<AgentFile> = Vec::new();
    for mut shipped in plugins {
        if out.iter().any(|a| a.name == shipped.name) {
            continue;
        }
        match owned.iter().position(|a| a.name == shipped.name) {
            Some(i) => {
                let override_file = owned.remove(i);
                out.push(AgentFile {
                    shipped_path: Some(shipped.path),
                    modified: true,
                    source: "plugin".into(),
                    plugin: shipped.plugin,
                    ..override_file
                });
            }
            None => {
                shipped.shipped_path = Some(shipped.path.clone());
                out.push(shipped);
            }
        }
    }
    out.append(&mut owned);

    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

pub fn render_agent(original: &str, agent: &AgentFile) -> Result<String> {
    let current = parse_agent(Path::new(&agent.path), &agent.source, original);
    let written = crate::docs::frontmatter::parse(original).fm.extra;
    let mut patch = FmPatch::default();
    // Claude Code skips an agent file whose frontmatter lacks `name` or
    // `description`, so a key parse_agent filled from the file stem is written.
    for (key, was, now) in [
        (KEY_NAME, &current.name, &agent.name),
        (KEY_DESCRIPTION, &current.description, &agent.description),
    ] {
        let missing = written.get(key).is_none_or(|v| v.trim().is_empty());
        if was != now || (missing && !now.is_empty()) {
            patch.set.push((key.into(), FmValue::Str(now.clone())));
        }
    }
    for (key, was, now) in [
        (KEY_TOOLS, &current.tools, &agent.tools),
        (KEY_SKILLS, &current.skills, &agent.skills),
    ] {
        if was == now && !now.is_empty() {
            continue;
        }
        if now.is_empty() {
            patch.remove.push(key.into());
        } else {
            patch.set.push((key.into(), FmValue::Str(now.join(", "))));
        }
    }
    for (key, was, now) in [
        (KEY_MODEL, &current.model, &agent.model),
        (KEY_COLOR, &current.color, &agent.color),
        (KEY_MEMORY, &current.memory, &agent.memory),
        (KEY_CATEGORY, &current.category, &agent.category),
    ] {
        match now {
            Some(v) if !v.is_empty() => {
                if was.as_deref() != Some(v.as_str()) {
                    patch.set.push((key.into(), FmValue::Str(v.clone())));
                }
            }
            _ => patch.remove.push(key.into()),
        }
    }

    let patched = patch_frontmatter(original, &patch)?;
    if agent.prompt.replace("\r\n", "\n") == current.prompt.replace("\r\n", "\n") {
        return Ok(patched);
    }

    let (head_len, joint) = match extract_block(&patched) {
        Some((_, offset)) if !patched[..offset].ends_with('\n') => (offset, first_eol(original)),
        Some((_, offset)) => (offset, ""),
        None => (bom_len(&patched), ""),
    };
    let (head, body) = patched.split_at(head_len);
    let gap = body.strip_suffix(current.prompt.as_str()).unwrap_or("");
    let kept = current.prompt.trim_end_matches(['\r', '\n']).len();
    let trail = if current.prompt.is_empty() {
        "\n".to_string()
    } else {
        current.prompt[kept..].replace("\r\n", "\n")
    };
    let text = format!("{}{trail}", agent.prompt.trim_end_matches(['\r', '\n']));
    let prompt = match_eol(original, &current.prompt, &text);
    Ok(format!("{head}{joint}{gap}{prompt}"))
}

pub fn save_agent(agent: &AgentFile, store_root: Option<&Path>) -> Result<AgentFile> {
    let path = PathBuf::from(&agent.path);
    reject_managed_link(&path, store_root)?;
    let original = std::fs::read_to_string(&path).unwrap_or_default();
    let contents = render_agent(&original, agent)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, contents.as_bytes())?;
    let mut saved = parse_agent(&path, &agent.source, &contents);
    saved.plugin = agent.plugin.clone();
    saved.shipped_path = agent.shipped_path.clone();
    saved.modified = agent.shipped_path.is_some();
    Ok(saved)
}

pub fn delete_agent(path: &Path, store_root: Option<&Path>) -> Result<()> {
    reject_managed_link(path, store_root)?;
    std::fs::remove_file(path)?;
    Ok(())
}

fn reject_managed_link(path: &Path, store_root: Option<&Path>) -> Result<()> {
    if store_root.is_some_and(|root| link_targets_store(path, root)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is managed by Hyprlayer and cannot be edited or deleted; duplicate it to create a personal agent",
                path.display()
            ),
        )
        .into());
    }
    Ok(())
}

pub(crate) fn link_targets_store(path: &Path, store_root: &Path) -> bool {
    if let Ok(target) = std::fs::read_link(path) {
        let resolved = if target.is_absolute() {
            target
        } else {
            path.parent().unwrap_or_else(|| Path::new("")).join(target)
        };
        if path_is_within(&resolved, store_root) {
            return true;
        }
    }
    // The agents directory itself may be the symlink into the store (an atomic
    // pair switch), leaving each file a plain entry read_link cannot classify;
    // canonicalizing the file catches that layout. The read_link check above
    // still covers dangling per-file links, which canonicalize refuses.
    std::fs::canonicalize(path).is_ok_and(|canonical| path_is_within(&canonical, store_root))
        || is_store_file(path, store_root)
}

// WHY: where Windows refuses a symlink the CLI makes a hard link, which reads as an ordinary file: only being
// the same file as one in the store tells it from the person's own, even one with the same content.
pub(crate) fn is_store_file(path: &Path, store_root: &Path) -> bool {
    let Some(file) = path
        .is_file()
        .then(|| File::open(path).ok())
        .flatten()
        .filter(may_have_other_names)
        .and_then(|file| Handle::from_file(file).ok())
    else {
        return false;
    };
    let (namesakes, others): (Vec<_>, Vec<_>) = walkdir::WalkDir::new(store_root)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .partition(|entry| Some(entry.file_name()) == path.file_name());
    namesakes
        .iter()
        .chain(&others)
        .any(|entry| Handle::from_path(entry.path()).is_ok_and(|stored| stored == file))
}

#[cfg(unix)]
fn may_have_other_names(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata().map_or(true, |m| m.nlink() > 1)
}

#[cfg(windows)]
fn may_have_other_names(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` keeps the handle open for the call, and `info` outlives it.
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
    !read || info.nNumberOfLinks > 1
}

pub(crate) fn path_is_within(path: &Path, root: &Path) -> bool {
    let Some(path) = absolute_lexical(path) else {
        return false;
    };
    let Some(root) = absolute_lexical(root) else {
        return false;
    };
    if path.starts_with(&root) {
        return true;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(root)) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

// Every real caller (agent files under a `.claude`/store root, both always
// absolute) already passes an absolute path; a relative one is treated as
// unverifiable rather than resolved against the process cwd, which would be
// an ambient read core must not perform.
fn absolute_lexical(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    Some(normalized)
}

pub fn file_stem_for(name: &str) -> String {
    let slug: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let collapsed = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if collapsed.is_empty() {
        "agent".to_string()
    } else {
        collapsed
    }
}

pub fn context_candidates(worktree: Option<&Path>) -> Vec<AgentContextFile> {
    let Some(wt) = worktree else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if wt.join("CLAUDE.md").is_file() {
        out.push(AgentContextFile {
            path: "CLAUDE.md".into(),
            note: "project root".into(),
        });
    }
    if let Ok(entries) = std::fs::read_dir(wt.join(".claude/rules")) {
        let mut rules: Vec<String> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
            .collect();
        rules.sort();
        for file in rules {
            let stem = file.trim_end_matches(".md").replace('-', " ");
            out.push(AgentContextFile {
                path: format!(".claude/rules/{file}"),
                note: stem,
            });
        }
    }
    if let Ok(entries) = std::fs::read_dir(wt.join("docs/adr")) {
        let count = entries
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("md"))
            .count();
        if count > 0 {
            out.push(AgentContextFile {
                path: "docs/adr/".into(),
                note: format!("{count} decisions"),
            });
        }
    }
    out
}

pub fn mcp_servers(worktree: Option<&Path>, home: Option<&Path>) -> Vec<AgentMcpServer> {
    let mut out: Vec<AgentMcpServer> = Vec::new();
    let mut sources: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(wt) = worktree {
        sources.push((wt.join(".mcp.json"), "project"));
    }
    if let Some(home) = home {
        sources.push((home.join(".claude.json"), "user"));
    }
    for (file, scope) in sources {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(servers) = json.get("mcpServers").and_then(|m| m.as_object()) else {
            continue;
        };
        for (name, cfg) in servers {
            if out.iter().any(|s| s.name == *name) {
                continue;
            }
            let transport =
                cfg.get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or(if cfg.get("url").is_some() {
                        "http"
                    } else {
                        "stdio"
                    });
            out.push(AgentMcpServer {
                name: name.clone(),
                scope: scope.into(),
                transport: transport.to_string(),
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn agent_deny_rules(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| !n.contains(['(', ')', ',']))
        .map(|n| format!("Agent({n})"))
        .collect()
}

pub fn export_agent(agent: &AgentFile, overlay: &AgentOverlay, dir: &Path) -> Result<String> {
    std::fs::create_dir_all(dir)?;
    let target = dir.join(format!("{}.agent.json", file_stem_for(&agent.name)));
    let body = serde_json::json!({
        "name": agent.name,
        "description": agent.description,
        "tools": agent.tools,
        "skills": agent.skills,
        "model": agent.model,
        "color": agent.color,
        "category": agent.category,
        "prompt": agent.prompt,
        "hyprlayer": overlay,
    });
    std::fs::write(
        &target,
        serde_json::to_string_pretty(&body).unwrap_or_default(),
    )?;
    Ok(target.to_string_lossy().into_owned())
}
