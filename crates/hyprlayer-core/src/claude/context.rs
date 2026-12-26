use std::path::Path;

use hyprlayer_models::{ContextBreakdown, ContextItem, ContextKind, ContextRow};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    categories: Vec<Category>,
    total_tokens: f64,
    max_tokens: f64,
    percentage: f64,
    #[serde(default)]
    memory_files: Vec<MemoryFile>,
    #[serde(default)]
    mcp_tools: Vec<McpTool>,
    #[serde(default)]
    mcp_instructions: Vec<McpInstructions>,
    #[serde(default)]
    agents: Vec<Agent>,
    skills: Option<Skills>,
}

#[derive(Deserialize)]
struct Category {
    id: Option<String>,
    name: String,
    tokens: f64,
    kind: Option<String>,
}

#[derive(Deserialize)]
struct MemoryFile {
    path: String,
    tokens: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpTool {
    name: String,
    server_name: String,
    tokens: f64,
    is_loaded: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpInstructions {
    server_name: String,
    tokens: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Agent {
    agent_type: String,
    tokens: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Skills {
    #[serde(default)]
    skill_frontmatter: Vec<Skill>,
}

#[derive(Deserialize)]
struct Skill {
    name: String,
    tokens: f64,
}

pub(super) struct Places<'a> {
    pub cwd: &'a Path,
    pub home: Option<&'a Path>,
}

impl Places<'_> {
    fn shorten(&self, path: &str) -> String {
        let under = |root: &Path| {
            Path::new(path)
                .strip_prefix(root)
                .ok()
                .map(|rest| rest.to_string_lossy().into_owned())
                .filter(|rest| !rest.is_empty())
        };
        under(self.cwd)
            .or_else(|| {
                let rest = under(self.home?)?;
                Some(format!("~{}{rest}", std::path::MAIN_SEPARATOR))
            })
            .unwrap_or_else(|| path.to_string())
    }
}

pub(super) fn breakdown(reply: Value, places: &Places) -> Option<ContextBreakdown> {
    let usage: Usage = serde_json::from_value(reply).ok()?;
    let window = usage.max_tokens as u32;
    if window == 0 {
        return None;
    }
    let mut rows: Vec<ContextRow> = usage
        .categories
        .iter()
        .filter_map(|category| {
            let tokens = category.tokens as u32;
            let items =
                (category.id.as_deref()).map_or_else(Vec::new, |id| items_of(id, &usage, places));
            Some(ContextRow {
                name: category.name.clone(),
                tokens,
                kind: kind_of(category.kind.as_deref()?)?,
                items: adding_up_to(tokens, items),
            })
        })
        .collect();
    rows.sort_by_key(|row| row.kind);
    Some(ContextBreakdown {
        tokens: usage.total_tokens as u32,
        window,
        percent: usage.percentage.round().clamp(0.0, 100.0) as u32,
        rows,
    })
}

fn kind_of(kind: &str) -> Option<ContextKind> {
    match kind {
        "used" => Some(ContextKind::Used),
        "free" => Some(ContextKind::Free),
        "buffer" => Some(ContextKind::Buffer),
        "deferred" => Some(ContextKind::Deferred),
        _ => None,
    }
}

fn adding_up_to(tokens: u32, items: Vec<ContextItem>) -> Vec<ContextItem> {
    let sum: u64 = items.iter().map(|item| u64::from(item.tokens)).sum();
    match sum == u64::from(tokens) {
        true => items,
        false => Vec::new(),
    }
}

fn items_of(category: &str, usage: &Usage, places: &Places) -> Vec<ContextItem> {
    match category {
        "memory_files" => largest_first(
            (usage.memory_files.iter()).map(|file| item(places.shorten(&file.path), file.tokens)),
        ),
        "custom_agents" => largest_first(
            (usage.agents.iter()).map(|agent| item(agent.agent_type.clone(), agent.tokens)),
        ),
        "skills" => largest_first(
            (usage.skills.iter())
                .flat_map(|skills| &skills.skill_frontmatter)
                .map(|skill| item(skill.name.clone(), skill.tokens)),
        ),
        "mcp_instructions" => largest_first(
            (usage.mcp_instructions.iter())
                .map(|server| item(server.server_name.clone(), server.tokens)),
        ),
        "mcp_tools" => servers(&usage.mcp_tools, true),
        "mcp_tools_deferred" => servers(&usage.mcp_tools, false),
        _ => Vec::new(),
    }
}

fn item(name: String, tokens: f64) -> ContextItem {
    ContextItem {
        name,
        tokens: tokens as u32,
        items: Vec::new(),
    }
}

fn largest_first(items: impl Iterator<Item = ContextItem>) -> Vec<ContextItem> {
    let mut items: Vec<ContextItem> = items.collect();
    items.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
    items
}

fn servers(tools: &[McpTool], loaded: bool) -> Vec<ContextItem> {
    let tools: Vec<&McpTool> = (tools.iter())
        .filter(|tool| tool.is_loaded.unwrap_or(true) == loaded)
        .collect();
    let names: std::collections::BTreeSet<&str> =
        tools.iter().map(|tool| tool.server_name.as_str()).collect();
    largest_first(names.into_iter().map(|server| {
        let items = largest_first(
            (tools.iter())
                .filter(|tool| tool.server_name == server)
                .map(|tool| item(tool_name(&tool.name).to_string(), tool.tokens)),
        );
        ContextItem {
            name: server.to_string(),
            tokens: items.iter().map(|tool| tool.tokens).sum(),
            items,
        }
    }))
}

fn tool_name(name: &str) -> &str {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map_or(name, |(_, tool)| tool)
}
