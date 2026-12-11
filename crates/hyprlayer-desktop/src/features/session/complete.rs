//! Ports of `ComposerAutocomplete.tsx`'s triggers and filters and `prompts.ts`'s custom prompt
//! matching, so the composer offers what the webview's does. GPUI-free.

use std::sync::LazyLock;

use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::skills::{SlashCommand, SlashKind};
use hyprlayer_core::slash::{self, Action, Builtin};
use hyprlayer_core::Harness;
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
pub struct Suggestion {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub badge: Option<&'static str>,
    pub sigil: String,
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
        None | Some(Harness::Claude) => "/",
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
        return matches!(harness, None | Some(Harness::Claude | Harness::Codex));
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
    let builtins = slash::builtins(harness).iter().map(|b| SlashCommand {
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
    let builtins = slash::builtins(harness.unwrap_or_default());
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
    match slash::find(harness, name).map(|b: &Builtin| b.action) {
        Some(Action::Passthrough | Action::Protocol(_)) => Typed::Send,
        Some(action) => Typed::App(action, args.to_string()),
        None if slash::terminal_only(harness, name) => Typed::TerminalOnly(name.to_string()),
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

#[cfg(test)]
mod tests {
    use hyprlayer_core::slash::Action;

    use super::*;

    fn server(name: &str, source: &str, kind: SlashKind) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: format!("{name} from {source}"),
            source: source.into(),
            kind,
        }
    }

    /// What `list_slash_commands` answers: Claude's built-ins, a skill, a project command.
    fn listed() -> Vec<SlashCommand> {
        vec![
            server("init", "builtin", SlashKind::Command),
            server("pr-comments", "builtin", SlashKind::Command),
            server("create_plan", "user", SlashKind::Skill),
            server("deploy", "project", SlashKind::Command),
        ]
    }

    fn names(harness: Harness) -> Vec<String> {
        commands(&[], "/repo", &listed(), Some(harness))
            .into_iter()
            .map(|c| c.name)
            .collect()
    }

    #[test]
    fn each_harness_lists_its_own_built_ins() {
        let claude = names(Harness::Claude);
        for name in [
            "compact",
            "context",
            "security-review",
            "init",
            "model",
            "deploy",
        ] {
            assert!(
                claude.iter().any(|n| n == name),
                "claude lacks /{name}: {claude:?}"
            );
        }
        assert!(
            !claude.iter().any(|n| n == "pr-comments"),
            "gone from claude 2.1.345"
        );

        let codex = names(Harness::Codex);
        for name in ["compact", "review", "init", "new", "create_plan"] {
            assert!(
                codex.iter().any(|n| n == name),
                "codex lacks /{name}: {codex:?}"
            );
        }
        for name in ["security-review", "context", "deploy"] {
            assert!(!codex.iter().any(|n| n == name), "codex lists /{name}");
        }

        let opencode = names(Harness::Opencode);
        for name in ["compact", "variants", "undo", "models", "deploy"] {
            assert!(
                opencode.iter().any(|n| n == name),
                "opencode lacks /{name}: {opencode:?}"
            );
        }
        assert!(!opencode.iter().any(|n| n == "security-review"));
    }

    #[test]
    fn the_list_is_by_name_and_each_name_once() {
        for harness in [Harness::Claude, Harness::Codex, Harness::Opencode] {
            let listed = names(harness);
            let mut sorted = listed.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(listed, sorted, "{harness:?}");
        }
    }

    #[test]
    fn a_built_in_takes_its_name_from_a_custom_prompt() {
        let prompt = |name: &str| CustomPrompt {
            id: name.into(),
            name: name.into(),
            body: "do it".into(),
            overrides: Default::default(),
            chord: None,
            pinned: false,
        };
        let prompts = [prompt("Compact"), prompt("Ship it")];
        let taken = taken(&listed(), Harness::Codex);
        let slugs: Vec<_> = offered(&prompts, "/repo", &taken)
            .into_iter()
            .map(|(slug, _)| slug)
            .collect();
        assert_eq!(slugs, ["ship-it"]);
    }

    #[test]
    fn a_sent_command_runs_in_the_app_or_is_refused() {
        let slash = listed();
        let run = |text: &str, harness| typed(text, harness, &slash, &[]);
        assert_eq!(
            run("/model", Harness::Claude),
            Typed::App(Action::Model, "".into())
        );
        assert_eq!(
            run("/models", Harness::Opencode),
            Typed::App(Action::Model, "".into())
        );
        assert_eq!(
            run("/effort", Harness::Claude),
            Typed::App(Action::Effort, "".into())
        );
        assert_eq!(
            run("/thinking", Harness::Opencode),
            Typed::App(Action::Effort, "".into())
        );
        assert_eq!(
            run("/clear", Harness::Codex),
            Typed::App(Action::Clear, "".into())
        );
        assert_eq!(
            run("/new", Harness::Opencode),
            Typed::App(Action::Clear, "".into())
        );
        assert_eq!(
            run("/plan", Harness::Codex),
            Typed::App(Action::Plan, "".into())
        );
        assert_eq!(
            run("/undo", Harness::Opencode),
            Typed::App(Action::Rewind, "".into())
        );
        assert_eq!(
            run("/goal ship the parser", Harness::Codex),
            Typed::App(Action::Goal, "ship the parser".into())
        );
        assert_eq!(
            run("/vim", Harness::Claude),
            Typed::TerminalOnly("vim".into())
        );
        assert_eq!(
            run("/theme", Harness::Codex),
            Typed::TerminalOnly("theme".into())
        );
        assert_eq!(
            run("/exit", Harness::Opencode),
            Typed::TerminalOnly("exit".into())
        );
    }

    #[test]
    fn a_harness_or_model_command_is_sent() {
        let slash = listed();
        let run = |text: &str, harness| typed(text, harness, &slash, &[]);
        assert_eq!(
            run("/compact", Harness::Claude),
            Typed::Send,
            "claude reads it"
        );
        assert_eq!(
            run("/compact", Harness::Codex),
            Typed::Send,
            "codex's driver maps it"
        );
        assert_eq!(run("/review auth", Harness::Codex), Typed::Send);
        assert_eq!(run("/init", Harness::Opencode), Typed::Send);
        assert_eq!(run("/deploy", Harness::Claude), Typed::Send);
        assert_eq!(run("/unknown", Harness::Claude), Typed::Send);
        assert_eq!(run("fix /vim mode", Harness::Claude), Typed::Send);
    }

    #[test]
    fn a_skill_or_prompt_of_the_same_name_wins() {
        let mut slash = listed();
        slash.push(server("status", "user", SlashKind::Skill));
        assert_eq!(typed("/status", Harness::Claude, &slash, &[]), Typed::Send);
        let prompt = CustomPrompt {
            id: "p".into(),
            name: "vim".into(),
            body: "b".into(),
            overrides: Default::default(),
            chord: None,
            pinned: false,
        };
        let offered = [("vim".to_string(), &prompt)];
        assert_eq!(
            typed("/vim", Harness::Claude, &slash, &offered),
            Typed::Send
        );
    }
}
