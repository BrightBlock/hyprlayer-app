//! Ports of `ComposerAutocomplete.tsx`'s triggers and filters and `prompts.ts`'s custom prompt
//! matching, so the composer offers what the webview's does. GPUI-free.

use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use hyprlayer_core::Harness;
use hyprlayer_core::agent_protections::{ProtectionPolicy, check_provider_protections};
use hyprlayer_core::agents::{AgentFile, AgentOverlay, claude_agent_name, overlay_lookup_keys};
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::skills::{SlashCommand, SlashKind};
use hyprlayer_core::slash::{self, Action, Builtin};
use hyprlayer_models::Session;
use hyprlayer_server::rpc::PromptContext;
use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Command,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub kind: TriggerKind,
    /// Byte offset of the sigil.
    pub start: usize,
    pub query: String,
}

impl Trigger {
    pub fn key(&self) -> String {
        format!("{:?}:{}:{}", self.kind, self.start, self.query)
    }
}

/// The `/` or `@` token the caret (a byte offset) ends.
pub fn detect_trigger(text: &str, caret: usize) -> Option<Trigger> {
    let caret = caret.min(text.len());
    let before = text.get(..caret)?;
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    let token = &before[start..];
    let kind = match token.chars().next()? {
        '/' => TriggerKind::Command,
        '@' => TriggerKind::File,
        _ => return None,
    };
    Some(Trigger {
        kind,
        start,
        query: token[1..].to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuggestionKind {
    Command,
    File,
    Agent {
        key: String,
        name: String,
        claude_name: String,
        harness: Harness,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub badge: Option<&'static str>,
    pub sigil: String,
    pub kind: SuggestionKind,
}

impl Suggestion {
    pub fn identity(&self) -> String {
        match &self.kind {
            SuggestionKind::Command => format!("cmd:{}", self.value),
            SuggestionKind::File => format!("file:{}", self.value),
            SuggestionKind::Agent { key, .. } => format!("agent:{key}"),
        }
    }
}

pub fn filter_agents<'a>(all: &[&'a AgentFile], query: &str) -> Vec<&'a AgentFile> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return all.to_vec();
    }
    let (prefix, substr): (Vec<_>, Vec<_>) = all
        .iter()
        .copied()
        .filter_map(|a| {
            let name = a.name.to_lowercase();
            let desc = a.description.to_lowercase();
            if name.starts_with(&q) {
                Some((true, a))
            } else if name.contains(&q) || desc.contains(&q) {
                Some((false, a))
            } else {
                None
            }
        })
        .partition(|(is_prefix, _)| *is_prefix);
    prefix.into_iter().chain(substr).map(|(_, a)| a).collect()
}

fn delegate_matches(
    peer: &AgentFile,
    peer_name: &str,
    delegates: &[String],
    project_root: &Path,
) -> bool {
    let keys = overlay_lookup_keys(peer, Some(project_root));
    let peer_file = Path::new(&peer.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    delegates.iter().any(|entry| {
        if entry == peer_name || keys.iter().any(|k| k == entry) {
            return true;
        }
        if peer.source == "plugin"
            && let Some(plugin) = peer.plugin.as_deref()
            && !peer_file.is_empty()
            && entry.contains(plugin)
            && Path::new(entry)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == peer_file)
        {
            return true;
        }
        false
    })
}

pub fn running_helper_allowed(
    agent: &AgentFile,
    overlay: &AgentOverlay,
    project_root: &Path,
    session: &Session,
    server_os: &str,
    protections_supported: bool,
) -> bool {
    if session.harness != Harness::Claude {
        return false;
    }
    if agent.parse_error.is_some() {
        return false;
    }
    if !agent.managed && overlay.is_draft() {
        return false;
    }
    let policy = ProtectionPolicy::from_overlay(overlay, false);
    if !policy.is_empty() && !protections_supported {
        return false;
    }
    if check_provider_protections(&agent.name, &policy, Harness::Claude, server_os).is_err() {
        return false;
    }
    let keys = overlay_lookup_keys(agent, Some(project_root));
    if let Some(chat_key) = session.agent_key.as_deref()
        && keys.iter().any(|k| k == chat_key)
    {
        return false;
    }
    let claude_name = claude_agent_name(agent);
    if let Some(helpers) = session.agent_helpers.as_ref() {
        if !helpers.agent_tool {
            return false;
        }
        if helpers
            .denied_agents
            .iter()
            .any(|d| d == &claude_name || keys.iter().any(|k| k == d))
        {
            return false;
        }
        if let Some(allowed) = helpers.allowed_delegates.as_ref()
            && !delegate_matches(agent, &claude_name, allowed, project_root)
        {
            return false;
        }
    }
    true
}

pub fn strip_chat_agent_token(text: &str, range: Range<usize>, plain_name: &str) -> String {
    if range.start > range.end
        || range.end > text.len()
        || !text.is_char_boundary(range.start)
        || !text.is_char_boundary(range.end)
    {
        return text.trim().to_string();
    }
    let before = &text[..range.start];
    let after = &text[range.end..];
    let has_before = !before.trim().is_empty();
    let has_after = !after.trim().is_empty();
    if has_before && has_after {
        return format!("{before}{plain_name}{after}").trim().to_string();
    }
    if !has_before && !has_after {
        return String::new();
    }
    if !has_before {
        return after.trim().to_string();
    }
    before.trim().to_string()
}

pub fn format_helper_mentions(text: &str, mentions: &[(Range<usize>, String)]) -> String {
    if mentions.is_empty() {
        return text.trim().to_string();
    }
    let mut sorted: Vec<(Range<usize>, &str)> = mentions
        .iter()
        .filter(|(r, _)| {
            r.start < r.end
                && r.end <= text.len()
                && text.is_char_boundary(r.start)
                && text.is_char_boundary(r.end)
        })
        .map(|(r, name)| (r.clone(), name.as_str()))
        .collect();
    sorted.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(text.len() + sorted.len() * 12);
    let mut cursor = 0;
    for (range, claude_name) in sorted {
        if range.start < cursor {
            continue;
        }
        out.push_str(&text[cursor..range.start]);
        out.push_str(&format!("@\"{claude_name} (agent)\""));
        cursor = range.end;
    }
    out.push_str(&text[cursor..]);
    out.trim().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperSegment<'a> {
    Text(&'a str),
    Agent { raw: &'a str, name: &'a str },
}

pub fn parse_helper_mentions(text: &str) -> Vec<HelperSegment<'_>> {
    let mut out = Vec::new();
    let mut emit_from = 0;
    let mut scan = 0;
    while let Some(rel) = text[scan..].find("@\"") {
        let start = scan + rel;
        let name_start = start + 2;
        let rest = &text[name_start..];
        let Some(close_quote) = rest.find('"') else {
            break;
        };
        let inner = &rest[..close_quote];
        let end = name_start + close_quote + 1;
        let name = inner.strip_suffix(" (agent)");
        let valid =
            name.is_some_and(|n| !n.trim().is_empty() && !n.contains('\n') && !n.contains('\r'));
        if let (true, Some(name)) = (valid, name) {
            if start > emit_from {
                out.push(HelperSegment::Text(&text[emit_from..start]));
            }
            out.push(HelperSegment::Agent {
                raw: &text[start..end],
                name,
            });
            emit_from = end;
            scan = end;
        } else {
            scan = name_start;
        }
    }
    if emit_from < text.len() {
        out.push(HelperSegment::Text(&text[emit_from..]));
    }
    out
}

pub fn has_helper_mentions(text: &str) -> bool {
    parse_helper_mentions(text)
        .iter()
        .any(|seg| matches!(seg, HelperSegment::Agent { .. }))
}

/// Prefix matches first, then substring matches, each in list order.
pub fn filter_commands<'a>(all: &'a [Command], query: &str) -> Vec<&'a Command> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return all.iter().collect();
    }
    let (prefix, substr): (Vec<_>, Vec<_>) = all
        .iter()
        .filter_map(|c| {
            let name = c.name.to_lowercase();
            name.contains(&q).then_some((name.starts_with(&q), c))
        })
        .partition(|(is_prefix, _)| *is_prefix);
    prefix.into_iter().chain(substr).map(|(_, c)| c).collect()
}

/// A slash command or an offered custom prompt, as the dropdown lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub description: String,
    pub prompt: bool,
    pub skill: bool,
}

pub fn skill_sigil(harness: Option<Harness>, model: Option<&str>) -> &'static str {
    match harness {
        None | Some(Harness::Claude | Harness::Antigravity) => "/",
        Some(Harness::Opencode) if model.is_some_and(is_claude_family) => "/",
        _ => "$",
    }
}

fn is_claude_family(model: &str) -> bool {
    let id = model.to_lowercase();
    id.starts_with("anthropic/") || id.contains("claude")
}

/// The server's `builtin` rows are Claude's; each harness's own come from `slash::builtins`.
pub fn resolves_in_harness(command: &SlashCommand, harness: Option<Harness>) -> bool {
    if command.source == "builtin" {
        return false;
    }
    // The server's orchestration plugin reaches claude and codex launches only.
    if command.source == "agent-control" {
        return matches!(
            harness,
            None | Some(Harness::Claude | Harness::Codex | Harness::Antigravity)
        );
    }
    harness != Some(Harness::Codex) || matches!(command.kind, SlashKind::Skill)
}

pub fn prompt_slug(name: &str) -> String {
    let slug =
        name.to_lowercase()
            .chars()
            .fold(String::with_capacity(name.len()), |mut slug, c| {
                if c.is_ascii_lowercase() || c.is_ascii_digit() {
                    slug.push(c);
                } else if !slug.ends_with('-') {
                    slug.push('-');
                }
                slug
            });
    slug.trim_matches('-').to_string()
}

pub fn effective_body<'a>(prompt: &'a CustomPrompt, project: &str) -> &'a str {
    prompt
        .overrides
        .get(project)
        .map_or(prompt.body.as_str(), String::as_str)
}

/// `offeredPrompts`: runnable prompts by slug, skipping a name the harness already takes.
pub fn offered<'a>(
    prompts: &'a [CustomPrompt],
    project: &str,
    taken: &[SlashCommand],
) -> Vec<(String, &'a CustomPrompt)> {
    let mut seen = std::collections::HashSet::new();
    prompts
        .iter()
        .filter_map(|p| {
            let slug = prompt_slug(&p.name);
            let eligible = !slug.is_empty()
                && !taken.iter().any(|c| c.name == slug)
                && !effective_body(p, project).trim().is_empty()
                && seen.insert(slug.clone());
            eligible.then_some((slug, p))
        })
        .collect()
}

/// Names a custom prompt can't take: the harness's built-ins and the server's commands.
pub fn taken(slash: &[SlashCommand], harness: Harness) -> Vec<SlashCommand> {
    let builtins = slash::builtins(&hyprlayer_core::agent::support(harness).slash)
        .iter()
        .map(|b| SlashCommand {
            name: b.name.to_string(),
            description: b.description.to_string(),
            source: "builtin".into(),
            kind: SlashKind::Command,
        });
    let own = slash.iter().filter(|c| c.source != "builtin").cloned();
    builtins.chain(own).collect()
}

/// Offered prompts first, then the harness's built-ins and commands by name.
pub fn commands(
    offered: &[(String, &CustomPrompt)],
    project: &str,
    slash: &[SlashCommand],
    harness: Option<Harness>,
) -> Vec<Command> {
    let prompts = offered.iter().map(|(slug, p)| Command {
        name: slug.clone(),
        description: effective_body(p, project)
            .split('\n')
            .next()
            .unwrap_or_default()
            .to_string(),
        prompt: true,
        skill: true,
    });
    let builtins =
        slash::builtins(&hyprlayer_core::agent::support(harness.unwrap_or_default()).slash);
    let own = slash
        .iter()
        .filter(|c| resolves_in_harness(c, harness))
        .filter(|c| !builtins.iter().any(|b| b.name == c.name))
        .map(|c| Command {
            name: c.name.clone(),
            description: c.description.clone(),
            prompt: false,
            skill: matches!(c.kind, SlashKind::Skill),
        });
    let mut listed: Vec<Command> = builtins
        .iter()
        .map(|b| Command {
            name: b.name.to_string(),
            description: b.description.to_string(),
            prompt: false,
            skill: false,
        })
        .chain(own)
        .collect();
    listed.sort_by(|a, b| a.name.cmp(&b.name));
    prompts.chain(listed).collect()
}

/// What a sent draft does before it reaches the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// One of the harness's commands the app runs itself, with what was typed after it.
    App(Action, String),
    /// A command only the harness's terminal UI has: refused, never sent to the model.
    TerminalOnly(String),
    Send,
}

/// A custom prompt, skill or command of the same name wins over a built-in.
pub fn typed(
    draft: &str,
    harness: Harness,
    slash: &[SlashCommand],
    offered: &[(String, &CustomPrompt)],
) -> Typed {
    let Some((name, args)) = slash::invocation(draft) else {
        return Typed::Send;
    };
    let own = offered.iter().any(|(slug, _)| slug == name)
        || slash
            .iter()
            .any(|c| c.name == name && resolves_in_harness(c, Some(harness)));
    if own {
        return Typed::Send;
    }
    let table = &hyprlayer_core::agent::support(harness).slash;
    match slash::find(table, name).map(|b: &Builtin| b.action) {
        Some(Action::Passthrough | Action::Protocol(_)) => Typed::Send,
        Some(action) => Typed::App(action, args.to_string()),
        None if slash::terminal_only(table, name) => Typed::TerminalOnly(name.to_string()),
        None => Typed::Send,
    }
}

static COMPOSER_PROMPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/([a-z0-9-]+)(?:\s+([\s\S]*))?$").expect("a valid pattern"));

/// `matchComposerPrompt`: an offered prompt the draft runs, and what was typed after it.
pub fn match_prompt<'a>(
    draft: &str,
    offered: &[(String, &'a CustomPrompt)],
) -> Option<(&'a CustomPrompt, String)> {
    let m = COMPOSER_PROMPT.captures(draft.trim())?;
    let prompt = offered.iter().find(|(s, _)| s == &m[1])?.1;
    let typed = m.get(2).map_or("", |t| t.as_str()).trim().to_string();
    Some((prompt, typed))
}

static INPUT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{input(?::([^}]*))?\}\}").expect("a valid pattern"));

/// `promptInputs`: each distinct `{{input}}` token with its label.
pub fn prompt_inputs(body: &str) -> Vec<(String, String)> {
    let mut seen = std::collections::HashSet::new();
    INPUT
        .captures_iter(body)
        .filter_map(|m| {
            let token = m[0].to_string();
            seen.insert(token.clone()).then(|| {
                let label = m.get(1).map_or("", |l| l.as_str()).trim().to_string();
                (token, label)
            })
        })
        .collect()
}

/// `pendingComposerArg`: the label of the one argument a typed-less prompt still needs.
pub fn pending_arg(prompt: &CustomPrompt, typed: &str, project: &str) -> Option<String> {
    if !typed.is_empty() {
        return None;
    }
    let inputs = prompt_inputs(effective_body(prompt, project));
    (inputs.len() == 1).then(|| {
        let label = &inputs[0].1;
        if label.is_empty() {
            "argument".into()
        } else {
            label.clone()
        }
    })
}

const VARS: [&str; 5] = [
    "{{branch}}",
    "{{base_branch}}",
    "{{changed_files}}",
    "{{diff}}",
    "{{last_commit}}",
];

pub fn has_vars(body: &str) -> bool {
    VARS.iter().any(|v| body.contains(v))
}

/// `substituteTokens`: one left-to-right pass, so a value is never substituted again.
fn substitute(body: &str, pairs: &[(String, String)]) -> String {
    let (mut out, mut rest) = (String::new(), body);
    loop {
        let next = pairs
            .iter()
            .filter_map(|(token, value)| rest.find(token.as_str()).map(|i| (i, token, value)))
            .min_by_key(|(i, _, _)| *i);
        let Some((i, token, value)) = next else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..i]);
        out.push_str(value);
        rest = &rest[i + token.len()..];
    }
}

const TITLE_ARG_MAX: usize = 60;

pub struct Resolved {
    pub text: String,
    pub title: String,
}

/// `resolveCustomPrompt` for a prompt with at most one argument, typed after its name.
pub fn resolve(
    prompt: &CustomPrompt,
    typed: &str,
    project: &str,
    ctx: Option<&PromptContext>,
) -> Resolved {
    let body = effective_body(prompt, project);
    let inputs = prompt_inputs(body);
    let mut pairs: Vec<(String, String)> = Vec::new();
    if let Some(ctx) = ctx {
        let values = [
            &ctx.branch,
            &ctx.base_branch,
            &ctx.changed_files,
            &ctx.diff,
            &ctx.last_commit,
        ];
        pairs.extend(
            VARS.iter()
                .zip(values)
                .map(|(t, v)| (t.to_string(), v.clone())),
        );
    }
    for (i, (token, _)) in inputs.iter().enumerate() {
        let value = if i == 0 { typed } else { "" };
        pairs.push((token.clone(), value.to_string()));
    }
    let resolved = substitute(body, &pairs);
    let text = if inputs.is_empty() && !typed.is_empty() {
        format!("{resolved}\n\n{typed}")
    } else {
        resolved
    };
    let name = if prompt.name.is_empty() {
        "Prompt"
    } else {
        prompt.name.as_str()
    };
    let title = if typed.is_empty() {
        name.to_string()
    } else if typed.chars().count() > TITLE_ARG_MAX {
        let short: String = typed.chars().take(TITLE_ARG_MAX - 1).collect();
        format!("{name}: {short}…")
    } else {
        format!("{name}: {typed}")
    };
    Resolved { text, title }
}
