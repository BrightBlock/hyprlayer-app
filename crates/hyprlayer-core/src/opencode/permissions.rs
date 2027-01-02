// WHY: opencode's last matching rule wins and inline config loads last, so a spawn's rules
// carry the user's stricter choices.

use std::path::{Path, PathBuf};

use hyprlayer_models::PermissionMode;
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, Visitor};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Effect {
    Allow,
    Ask,
    Deny,
}

impl Effect {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    action: String,
    resource: String,
    effect: Effect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebFetchEffect {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Default)]
pub struct UserWebFetchPolicy {
    rules: Vec<Rule>,
}

impl UserWebFetchPolicy {
    pub fn is_blanket_denied(&self) -> bool {
        self.rules
            .iter()
            .rev()
            .find(|r| r.resource == ANY)
            .is_some_and(|r| r.effect == Effect::Deny)
    }

    pub fn deny_rules(&self) -> Vec<serde_json::Value> {
        self.rules
            .iter()
            .filter(|r| r.effect == Effect::Deny)
            .map(|r| {
                serde_json::json!({
                    "action": WEBFETCH,
                    "resource": r.resource,
                    "effect": Effect::Deny.as_str(),
                })
            })
            .collect()
    }

    pub fn effect_for(&self, url: &str) -> WebFetchEffect {
        let matched = self
            .rules
            .iter()
            .rev()
            .find(|r| opencode_wildcard_matches(url, &r.resource, cfg!(windows)));
        match matched.map(|r| r.effect) {
            Some(Effect::Deny) => WebFetchEffect::Deny,
            Some(Effect::Ask) => WebFetchEffect::Ask,
            Some(Effect::Allow) | None => WebFetchEffect::Allow,
        }
    }
}

const ANY: &str = "*";
const SHELL: &str = "shell";
const EDIT: &str = "edit";
const WEBFETCH: &str = "webfetch";

pub fn user_webfetch_policy(files: &[PathBuf], inline: Option<&str>) -> UserWebFetchPolicy {
    let rules = load_user_rules(files, inline)
        .into_iter()
        .filter(|r| opencode_wildcard_matches(WEBFETCH, &r.action, false))
        .collect();
    UserWebFetchPolicy { rules }
}

fn opencode_wildcard_matches(input: &str, pattern: &str, ignore_case: bool) -> bool {
    let norm_in = input.replace('\\', "/");
    let norm_pat = pattern.replace('\\', "/");
    let (in_s, pat_s) = if ignore_case {
        (norm_in.to_ascii_lowercase(), norm_pat.to_ascii_lowercase())
    } else {
        (norm_in, norm_pat)
    };
    if let Some(prefix) = pat_s.strip_suffix(" *") {
        if crate::agent_protections::glob_match(prefix, &in_s) {
            return true;
        }
        let with_space = format!("{prefix} *");
        return crate::agent_protections::glob_match(&with_space, &in_s);
    }
    crate::agent_protections::glob_match(&pat_s, &in_s)
}

fn mode_effects(mode: PermissionMode) -> &'static [(&'static str, Effect)] {
    match mode {
        PermissionMode::Plan => &[(SHELL, Effect::Ask), (EDIT, Effect::Deny)],
        PermissionMode::DontAsk => &[(SHELL, Effect::Deny), (EDIT, Effect::Deny)],
        PermissionMode::Default => &[(SHELL, Effect::Ask), (EDIT, Effect::Ask)],
        PermissionMode::AcceptEdits => &[(SHELL, Effect::Ask), (EDIT, Effect::Allow)],
        PermissionMode::Auto | PermissionMode::BypassPermissions => &[],
    }
}

pub fn config_files(config_home: &Path, custom: Option<PathBuf>, cwd: &Path) -> Vec<PathBuf> {
    let names = ["opencode.json", "opencode.jsonc"];
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut dirs: Vec<&Path> = cwd.ancestors().collect();
    dirs.reverse();
    let global = config_home.join("opencode");
    names
        .iter()
        .map(|name| global.join(name))
        .chain(custom)
        .chain(
            dirs.iter()
                .flat_map(|dir| names.iter().map(move |name| dir.join(name))),
        )
        .chain(dirs.iter().flat_map(|dir| {
            names
                .iter()
                .map(move |name| dir.join(".opencode").join(name))
        }))
        .collect()
}

pub fn spawn_rules(
    mode: PermissionMode,
    files: &[PathBuf],
    inline: Option<&str>,
) -> Vec<serde_json::Value> {
    let effects = mode_effects(mode);
    if effects.is_empty() {
        return Vec::new();
    }
    let user = load_user_rules(files, inline);
    effects
        .iter()
        .flat_map(|&(action, effect)| over_user(&user, action, effect))
        .map(|rule| {
            serde_json::json!({
                "action": rule.action,
                "resource": rule.resource,
                "effect": rule.effect.as_str(),
            })
        })
        .collect()
}

pub fn hyprlayer_mcp_rules(files: &[PathBuf], inline: Option<&str>) -> Vec<serde_json::Value> {
    let user = load_user_rules(files, inline);
    crate::runtime::agent_control::inject::all_mcp_tools()
        .filter(|tool| !user_restricts_tool(&user, tool))
        .map(|tool| {
            serde_json::json!({
                "action": format!("hyprlayer_{tool}"),
                "resource": ANY,
                "effect": Effect::Allow.as_str(),
            })
        })
        .collect()
}

fn load_user_rules(files: &[PathBuf], inline: Option<&str>) -> Vec<Rule> {
    files
        .iter()
        .filter_map(|path| read_doc(path))
        .chain(inline.and_then(|raw| parse_doc(raw, "OPENCODE_CONFIG_CONTENT")))
        .flatten()
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UserEffect {
    None,
    CatchAllDeny,
    SpecificRestrict,
}

fn user_restricts_tool(user: &[Rule], tool: &str) -> bool {
    let oc_action = format!("hyprlayer_{tool}");
    let claude_tool = format!("mcp__hyprlayer__{tool}");
    let mut state = UserEffect::None;
    let mut narrow = false;
    for r in user {
        let is_any = r.action == ANY;
        let matches_specific = !is_any
            && (crate::agent_protections::glob_match(&r.action, &oc_action)
                || r.action == "hyprlayer"
                || crate::agent_protections::claude_rule_matches_tool(&r.action, &claude_tool));
        if !is_any && !matches_specific {
            continue;
        }
        if r.resource == ANY {
            match (is_any, r.effect) {
                (true, Effect::Deny) => {
                    state = UserEffect::CatchAllDeny;
                    narrow = false;
                }
                (true, Effect::Allow) | (false, Effect::Allow) => {
                    state = UserEffect::None;
                    narrow = false;
                }
                (true, Effect::Ask) => {
                    if state == UserEffect::CatchAllDeny {
                        state = UserEffect::None;
                    }
                }
                (false, Effect::Ask | Effect::Deny) => {
                    state = UserEffect::SpecificRestrict;
                    narrow = false;
                }
            }
        } else if (matches_specific && r.effect != Effect::Allow)
            || (is_any && r.effect == Effect::Deny)
        {
            narrow = true;
        }
    }
    state != UserEffect::None || narrow
}

fn over_user(user: &[Rule], action: &str, effect: Effect) -> Vec<Rule> {
    let relevant: Vec<&Rule> = user
        .iter()
        .filter(|r| r.action == action || r.action == ANY)
        .collect();
    let last_any = relevant.iter().rposition(|r| r.resource == ANY);
    let theirs = last_any.map_or(Effect::Allow, |at| relevant[at].effect);
    let after = last_any.map_or(0, |at| at + 1);
    std::iter::once(Rule {
        action: action.to_string(),
        resource: ANY.to_string(),
        effect: effect.max(theirs),
    })
    .chain(
        relevant[after..]
            .iter()
            .filter(|r| r.action == action)
            .map(|r| (*r).clone()),
    )
    .collect()
}

fn read_doc(path: &Path) -> Option<Vec<Rule>> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_doc(&raw, &path.display().to_string())
}

fn parse_doc(raw: &str, from: &str) -> Option<Vec<Rule>> {
    match serde_json::from_str::<Doc>(&strip_jsonc(raw)) {
        Ok(doc) => Some(doc.rules()),
        Err(e) => {
            tracing::warn!(
                "opencode config {from} doesn't parse, so its permissions count for nothing: {e}"
            );
            None
        }
    }
}

#[derive(Deserialize)]
struct Doc {
    #[serde(default)]
    permission: Option<Permission>,
    #[serde(default)]
    permissions: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Permission {
    All(String),
    Tools(Ordered<ToolPermission>),
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ToolPermission {
    All(String),
    Patterns(Ordered<String>),
    Other(IgnoredAny),
}

impl Doc {
    fn rules(self) -> Vec<Rule> {
        let rule = |action: &str, resource: &str, effect: &str| {
            Effect::parse(effect).map(|effect| Rule {
                action: action.to_string(),
                resource: resource.to_string(),
                effect,
            })
        };
        let keyed = match self.permission {
            Some(Permission::All(effect)) => rule(ANY, ANY, &effect).into_iter().collect(),
            Some(Permission::Tools(Ordered(tools))) => tools
                .into_iter()
                .flat_map(|(key, value)| {
                    let action = if key == "bash" { SHELL } else { key.as_str() };
                    match value {
                        ToolPermission::All(effect) => {
                            rule(action, ANY, &effect).into_iter().collect()
                        }
                        ToolPermission::Patterns(Ordered(patterns)) => patterns
                            .iter()
                            .filter_map(|(resource, effect)| rule(action, resource, effect))
                            .collect(),
                        ToolPermission::Other(_) => Vec::new(),
                    }
                })
                .collect(),
            Some(Permission::Other(_)) | None => Vec::new(),
        };
        let listed = self.permissions.iter().filter_map(|entry| {
            let field = |name| entry.get(name).and_then(serde_json::Value::as_str);
            rule(field("action")?, field("resource")?, field("effect")?)
        });
        keyed.into_iter().chain(listed).collect()
    }
}

struct Ordered<V>(Vec<(String, V)>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Ordered<V> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for Entries<V> {
            type Value = Ordered<V>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(Entries(std::marker::PhantomData))
    }
}

fn strip_jsonc(raw: &str) -> String {
    drop_trailing_commas(&drop_comments(raw))
}

fn copy_string(chars: &mut impl Iterator<Item = char>, out: &mut String) {
    while let Some(c) = chars.next() {
        out.push(c);
        match c {
            '\\' => out.extend(chars.next()),
            '"' => break,
            _ => {}
        }
    }
}

fn drop_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('"', _) => {
                out.push(c);
                copy_string(&mut chars, &mut out);
            }
            ('/', Some('/')) => {
                chars.by_ref().find(|&n| n == '\n');
                out.push('\n');
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                chars
                    .by_ref()
                    .find(|&n| std::mem::replace(&mut last, n) == '*' && n == '/');
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

fn drop_trailing_commas(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                copy_string(&mut chars, &mut out);
            }
            ',' => {
                let gap: String =
                    std::iter::from_fn(|| chars.next_if(|n| n.is_whitespace())).collect();
                if !matches!(chars.peek(), Some('}' | ']')) {
                    out.push(c);
                }
                out.push_str(&gap);
            }
            _ => out.push(c),
        }
    }
    out
}
