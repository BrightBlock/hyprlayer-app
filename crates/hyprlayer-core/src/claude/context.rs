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
#[serde(rename_all = "camelCase")]
struct Category {
    id: Option<String>,
    name: String,
    tokens: f64,
    kind: Option<String>,
    is_deferred: Option<bool>,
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
    let window = whole(usage.max_tokens);
    if window == 0 {
        return None;
    }
    let mut rows: Vec<ContextRow> = usage
        .categories
        .iter()
        .filter_map(|category| {
            let parts = (category.id.as_deref()).map(|id| parts_of(id, &usage, places));
            Some(ContextRow {
                name: category.name.clone(),
                tokens: whole(category.tokens),
                kind: kind_of(category)?,
                items: (parts.filter(|parts| parts.add_up_to(category.tokens)))
                    .map_or_else(Vec::new, |parts| parts.items),
            })
        })
        .collect();
    rows.sort_by_key(|row| row.kind);
    Some(ContextBreakdown {
        tokens: whole(usage.total_tokens),
        window,
        percent: whole(usage.percentage),
        rows,
    })
}

fn whole(figure: f64) -> u32 {
    figure.round() as u32
}

fn kind_of(category: &Category) -> Option<ContextKind> {
    // WHY: claude 2.1.257 sends a category's name alone.
    let id = category.id.as_deref().unwrap_or(&category.name);
    match (category.kind.as_deref(), id) {
        (Some("used"), _) => Some(ContextKind::Used),
        (Some("free"), _) | (None, "free_space" | "Free space") => Some(ContextKind::Free),
        (Some("buffer"), _) | (None, "autocompact_buffer" | "Autocompact buffer") => {
            Some(ContextKind::Buffer)
        }
        (Some("deferred"), _) => Some(ContextKind::Deferred),
        (Some(_), _) => None,
        (None, _) if category.is_deferred == Some(true) => Some(ContextKind::Deferred),
        (None, _) => Some(ContextKind::Used),
    }
}

#[derive(Default)]
struct Parts {
    items: Vec<ContextItem>,
    sum: f64,
}

impl Parts {
    fn largest_first(parts: impl Iterator<Item = (String, f64, Vec<ContextItem>)>) -> Self {
        let mut all = parts.fold(Self::default(), |mut all, (name, tokens, items)| {
            all.sum += tokens;
            all.items.push(ContextItem {
                name,
                tokens: whole(tokens),
                items,
            });
            all
        });
        (all.items).sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
        all
    }

    fn of<'a>(named: impl Iterator<Item = (&'a str, f64)>) -> Self {
        Self::largest_first(named.map(|(name, tokens)| (name.to_string(), tokens, Vec::new())))
    }

    // WHY: claude can count an item in fractions of a token and its row in whole ones.
    fn add_up_to(&self, tokens: f64) -> bool {
        (self.sum - tokens).abs() < 1.0
    }
}

fn parts_of(category: &str, usage: &Usage, places: &Places) -> Parts {
    match category {
        "memory_files" => Parts::largest_first(
            (usage.memory_files.iter())
                .map(|file| (places.shorten(&file.path), file.tokens, Vec::new())),
        ),
        "custom_agents" => {
            Parts::of((usage.agents.iter()).map(|agent| (agent.agent_type.as_str(), agent.tokens)))
        }
        "skills" => Parts::of(
            (usage.skills.iter())
                .flat_map(|skills| &skills.skill_frontmatter)
                .map(|skill| (skill.name.as_str(), skill.tokens)),
        ),
        "mcp_instructions" => Parts::of(
            (usage.mcp_instructions.iter())
                .map(|server| (server.server_name.as_str(), server.tokens)),
        ),
        "mcp_tools" => servers(&usage.mcp_tools, true),
        "mcp_tools_deferred" => servers(&usage.mcp_tools, false),
        _ => Parts::default(),
    }
}

fn servers(tools: &[McpTool], loaded: bool) -> Parts {
    let tools: Vec<&McpTool> = (tools.iter())
        .filter(|tool| tool.is_loaded.unwrap_or(true) == loaded)
        .collect();
    let names: std::collections::BTreeSet<&str> =
        tools.iter().map(|tool| tool.server_name.as_str()).collect();
    Parts::largest_first(names.into_iter().map(|server| {
        let of_server = Parts::of(
            (tools.iter())
                .filter(|tool| tool.server_name == server)
                .map(|tool| (tool_name(&tool.name), tool.tokens)),
        );
        (server.to_string(), of_server.sum, of_server.items)
    }))
}

fn tool_name(name: &str) -> &str {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .map_or(name, |(_, tool)| tool)
}
