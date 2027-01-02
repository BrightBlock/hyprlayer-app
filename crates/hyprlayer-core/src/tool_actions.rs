use std::collections::BTreeSet;
use std::sync::LazyLock;

use hyprlayer_models::{ActionCount, ActionKind, Harness};
use regex::Regex;
use serde_json::{Map, Value};

pub type Titles<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Clone, Copy, Default)]
pub struct Naming<'a> {
    pub harness: Option<Harness>,
    pub mcp_servers: &'a [String],
    pub cwd: Option<&'a str>,
    pub titles: Option<Titles<'a>>,
}

impl Naming<'_> {
    pub fn codex(&self) -> bool {
        self.harness.is_some_and(Harness::wraps_shell_calls)
    }
}

pub fn parse_input(input: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str(input).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

const BOOKKEEPING: [&str; 7] = [
    "ToolSearch",
    "ScheduleWakeup",
    "TodoWrite",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
];

pub fn is_bookkeeping(name: &str) -> bool {
    BOOKKEEPING.contains(&name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub to: String,
    pub text: String,
    pub waits: bool,
}

pub fn sent_message(name: &str, input: Option<&Map<String, Value>>) -> Option<SentMessage> {
    let own = own_tool(name);
    let (to, text, waits): (&[&str], &[&str], bool) = match (name, own) {
        ("SendMessage", _) => (
            &["to", "recipient"],
            &["message", "content", "summary"],
            false,
        ),
        (_, Some(tool @ ("message_agent" | "prompt_and_wait"))) => (
            &["session_id", "terminal_id"],
            &["text", "message"],
            tool == "prompt_and_wait",
        ),
        (_, Some("message_lead" | "hand_over")) => (&["project"], &["text", "summary"], false),
        _ => return None,
    };
    let field = |keys: &[&str]| {
        input
            .and_then(|obj| keys.iter().find_map(|key| obj.get(*key)?.as_str()))
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let title =
        Some(field(&["title"])).filter(|title| own == Some("hand_over") && !title.is_empty());
    let to = Some(field(to)).filter(|to| !to.is_empty() || !is_letter(name));
    Some(SentMessage {
        to: to.unwrap_or_else(|| "another project's Lead".into()),
        text: match title {
            Some(title) => format!("{title}\n\n{}", field(text)),
            None => field(text),
        },
        waits,
    })
}

pub fn is_letter(name: &str) -> bool {
    matches!(own_tool(name), Some("message_lead" | "hand_over"))
}

fn own_tool(name: &str) -> Option<&str> {
    ["mcp__hyprlayer__", "hyprlayer_"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Hidden,
    Ask,
    Action(ActionCount),
}

fn one(kind: ActionKind) -> ActionCount {
    ActionCount {
        kind,
        server: None,
        to: None,
        count: 1,
    }
}

pub fn classify(name: &str, input: Option<&Map<String, Value>>, naming: Naming) -> Call {
    if let Some(message) = sent_message(name, input) {
        return Call::Action(ActionCount {
            to: Some(message.to),
            ..one(ActionKind::Message)
        });
    }
    let kind = match name {
        _ if is_bookkeeping(name) => return Call::Hidden,
        "AskUserQuestion" => return Call::Ask,
        "Read" => ActionKind::Read,
        "Grep" | "Glob" => ActionKind::Search,
        "Bash" => input.map_or(ActionKind::Command, |obj| command_kind(obj, naming)),
        "BashOutput" => ActionKind::Command,
        "Write" => ActionKind::Write,
        "Edit" | "MultiEdit" | "NotebookEdit" => {
            return Call::Action(ActionCount {
                count: edited_files(input),
                ..one(ActionKind::Edit)
            });
        }
        "Skill" => ActionKind::Skill,
        "Task" | "Agent" => ActionKind::Agent,
        _ => return Call::Action(mcp_action(name, naming)),
    };
    Call::Action(one(kind))
}

pub fn classify_terminal(name: &str, input: Option<&Map<String, Value>>, naming: Naming) -> Call {
    let kind = match name {
        "update_plan" | "update_steps" => return Call::Hidden,
        "ask_question" => return Call::Ask,
        "run_command" => shell_kind(input, "CommandLine"),
        "command_status" | "send_command_input" => ActionKind::Command,
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "view_image" => {
            ActionKind::Read
        }
        "grep_search" | "find_by_name" | "codebase_search" | "glob" => ActionKind::Search,
        "list_dir" => ActionKind::List,
        "write_file" | "write_to_file" => ActionKind::Write,
        "edit_file" | "replace_file_content" | "multi_replace_file_content" => ActionKind::Edit,
        "apply_patch" => return Call::Action(patch_action(input)),
        "spawn_agent" | "invoke_subagent" | "start_subagent" | "browser_subagent" => {
            ActionKind::Agent
        }
        "call_mcp_tool" => {
            let server = input.and_then(|obj| {
                ["ServerName", "server_name", "serverName"]
                    .iter()
                    .find_map(|key| obj.get(*key)?.as_str())
                    .filter(|server| !server.is_empty())
            });
            return Call::Action(server.map_or(one(ActionKind::Other), |server| ActionCount {
                server: Some(server.to_string()),
                ..one(ActionKind::Mcp)
            }));
        }
        _ => return classify(name, input, naming),
    };
    Call::Action(one(kind))
}

fn mcp_action(name: &str, naming: Naming) -> ActionCount {
    match mcp_parts(name, naming) {
        Some((server, _)) => ActionCount {
            server: Some(server),
            ..one(ActionKind::Mcp)
        },
        None => one(ActionKind::Other),
    }
}

fn edited_files(input: Option<&Map<String, Value>>) -> u32 {
    let path = |obj: &Map<String, Value>| Some(obj.get("file_path")?.as_str()?.to_string());
    let edits = input
        .and_then(|obj| obj.get("edits")?.as_array())
        .map_or(&[][..], Vec::as_slice);
    let files: BTreeSet<String> = (edits.iter().filter_map(Value::as_object))
        .chain(input)
        .filter_map(path)
        .collect();
    files.len().max(1) as u32
}

fn patch_action(input: Option<&Map<String, Value>>) -> ActionCount {
    let patch = input
        .and_then(|obj| obj.get("command")?.as_str())
        .unwrap_or_default();
    let files = |header: &str| patch.lines().filter(|l| l.starts_with(header)).count() as u32;
    let added = files("*** Add File: ");
    let changed = files("*** Update File: ") + files("*** Delete File: ");
    match (added, changed) {
        (1.., 0) => ActionCount {
            count: added,
            ..one(ActionKind::Write)
        },
        _ => ActionCount {
            count: (added + changed).max(1),
            ..one(ActionKind::Edit)
        },
    }
}

fn mcp_id_segment(server: &str) -> String {
    let id: String = server
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !server.starts_with("claude.ai ") {
        return id;
    }
    let mut squeezed = String::new();
    for c in id.chars() {
        if !(c == '_' && squeezed.ends_with('_')) {
            squeezed.push(c);
        }
    }
    squeezed.trim_matches('_').to_string()
}

pub fn mcp_parts(name: &str, naming: Naming) -> Option<(String, String)> {
    let mut parts = name.split("__");
    let (prefix, server) = (parts.next()?, parts.next()?);
    let tool = parts.collect::<Vec<_>>().join("__");
    if prefix != "mcp" || server.is_empty() || tool.is_empty() {
        return None;
    }
    if naming.codex() {
        return Some((server.into(), tool));
    }
    let named = naming
        .mcp_servers
        .iter()
        .find(|s| mcp_id_segment(s) == server)
        .cloned();
    Some((named.unwrap_or_else(|| server.into()), tool))
}

fn shell_word(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (String::new(), 0);
    while i < chars.len() && !chars[i].is_whitespace() {
        match chars[i] {
            '\'' => {
                let end = chars[i + 1..].iter().position(|&c| c == '\'')? + i + 1;
                out.extend(&chars[i + 1..end]);
                i = end + 1;
            }
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' && chars.get(i + 1).is_some_and(|c| "\"\\$`\n".contains(*c))
                    {
                        i += 1;
                    }
                    out.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    return None;
                }
                i += 1;
            }
            '\\' => {
                if let Some(c) = chars.get(i + 1) {
                    out.push(*c);
                }
                i += 2;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    let rest: String = chars.get(i..).unwrap_or_default().iter().collect();
    rest.trim().is_empty().then_some(out)
}

// WHY: codex reports a command as one shlex-joined `bash -lc <script>` string.
static SHELL_WRAPPER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\S*/)?(?:ba|z)?sh\s+-l?c\s+").expect("a valid pattern"));

pub fn shell_command(command: String, naming: Naming) -> String {
    if !naming.codex() {
        return command;
    }
    SHELL_WRAPPER
        .find(&command)
        .and_then(|m| shell_word(&command[m.end()..]))
        .filter(|w| !w.is_empty())
        .unwrap_or(command)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    List,
    Read,
    Search,
    Ignore,
}

// WHY: Claude Code's read-only command classes for collapsing Bash, and codex's `sed -n`/`nl`/`cd` reads.
fn command_class(name: &str) -> Option<Class> {
    Some(match name {
        "find" | "grep" | "rg" | "ag" | "ack" | "locate" | "which" | "whereis" => Class::Search,
        "cat" | "head" | "tail" | "less" | "more" | "wc" | "stat" | "file" | "strings" | "jq"
        | "awk" | "cut" | "sort" | "uniq" | "tr" | "sed" | "nl" => Class::Read,
        "ls" | "tree" | "du" => Class::List,
        "echo" | "printf" | "true" | "false" | ":" | "cd" | "pwd" => Class::Ignore,
        _ => return None,
    })
}

fn rank(class: Class) -> u8 {
    match class {
        Class::List => 1,
        Class::Read => 2,
        Class::Search => 3,
        Class::Ignore => 0,
    }
}

static WRITING_FLAGS: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
    let re = |p: &str| Regex::new(p).expect("a valid pattern");
    [
        ("find", re(r"^-(exec|execdir|ok|okdir|delete|fprint)")),
        ("sed", re(r"^(-i|--in-place)")),
        ("sort", re(r"^(-o|--output)")),
    ]
});
static SAFE_REDIRECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d?>&\d|\d?>\s*/dev/null").expect("a valid pattern"));
static UNSAFE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[`<>]|\$\(").expect("a valid pattern"));
static SEPARATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"&&|\|\||[;|\n]").expect("a valid pattern"));
pub static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'[^']*'|"[^"]*"|\S+"#).expect("a valid pattern"));

pub fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let cut = trimmed.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let base = &trimmed[cut..];
    if base.is_empty() { trimmed } else { base }
}

pub fn command_name(token: &str) -> &str {
    let bare = token.trim_start_matches(['\'', '"']);
    let bare = bare.trim_suffix(['\'', '"']);
    base_name(bare)
}

fn command_kind(obj: &Map<String, Value>, naming: Naming) -> ActionKind {
    if obj.get("run_in_background") == Some(&Value::Bool(true)) {
        return ActionKind::Command;
    }
    let command = obj.get("command").and_then(Value::as_str);
    command
        .and_then(|command| shell_explore(&shell_command(command.to_string(), naming)))
        .unwrap_or(ActionKind::Command)
}

fn shell_kind(input: Option<&Map<String, Value>>, key: &str) -> ActionKind {
    input
        .and_then(|obj| shell_explore(obj.get(key)?.as_str()?))
        .unwrap_or(ActionKind::Command)
}

fn shell_explore(command: &str) -> Option<ActionKind> {
    if UNSAFE.is_match(&SAFE_REDIRECT.replace_all(command, "")) {
        return None;
    }
    let mut kind: Option<Class> = None;
    for part in SEPARATOR.split(command) {
        let tokens: Vec<&str> = TOKEN.find_iter(part).map(|m| m.as_str()).collect();
        let Some(first) = tokens.first() else {
            continue;
        };
        let name = command_name(first);
        let class = command_class(name)?;
        let writes = WRITING_FLAGS
            .iter()
            .find(|(n, _)| *n == name)
            .is_some_and(|(_, re)| tokens.iter().any(|t| re.is_match(t)));
        if writes {
            return None;
        }
        if class != Class::Ignore && kind.is_none_or(|k| rank(class) > rank(k)) {
            kind = Some(class);
        }
    }
    match kind? {
        Class::Read => Some(ActionKind::Read),
        Class::Search => Some(ActionKind::Search),
        Class::List => Some(ActionKind::List),
        Class::Ignore => None,
    }
}

pub fn tally(counts: &mut Vec<ActionCount>, action: ActionCount) {
    match counts
        .iter_mut()
        .find(|seen| seen.kind == action.kind && seen.server == action.server)
    {
        Some(seen) => seen.count += action.count,
        None => counts.push(action),
    }
}

#[derive(Clone, Debug, Default)]
struct Part {
    after_spawn: Option<String>,
    counts: Vec<ActionCount>,
}

// WHY: the chat hides a subagent's call while it runs, so its run goes on past one, and starts
// over there once the subagent is done.
#[derive(Clone, Debug, Default)]
pub struct ActionRun {
    parts: Vec<Part>,
    ended: bool,
}

impl ActionRun {
    pub fn counts(&self) -> Vec<ActionCount> {
        self.parts
            .iter()
            .flat_map(|part| &part.counts)
            .fold(Vec::new(), |mut counts, action| {
                tally(&mut counts, action.clone());
                counts
            })
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    // WHY: the last run stays readable until the next call, so a row never blinks to empty.
    pub fn end(&mut self) {
        self.ended = true;
    }

    pub fn call(&mut self, action: ActionCount) {
        let alone = matches!(
            action.kind,
            ActionKind::Edit | ActionKind::Write | ActionKind::Skill | ActionKind::Message
        );
        if self.ended || alone {
            self.clear();
        }
        self.add(action);
        self.ended = alone;
    }

    pub fn spawn(&mut self, id: &str, action: ActionCount) {
        if self.ended {
            self.clear();
        }
        self.add(action);
        self.parts.push(Part {
            after_spawn: Some(id.to_string()),
            counts: Vec::new(),
        });
    }

    pub fn spawn_done(&mut self, id: &str) {
        let Some(at) = self
            .parts
            .iter()
            .position(|part| part.after_spawn.as_deref() == Some(id))
        else {
            return;
        };
        match self.parts[at..].iter().all(|part| part.counts.is_empty()) {
            true => self.ended = true,
            false if !self.ended => {
                self.parts.drain(..at);
            }
            false => {}
        }
    }

    pub fn batch(&mut self, action: ActionCount) {
        if self.counts().iter().any(|seen| seen.kind != action.kind) {
            self.clear();
        }
        self.add(action);
        self.ended = true;
    }

    fn add(&mut self, action: ActionCount) {
        if self.parts.is_empty() {
            self.parts.push(Part::default());
        }
        if let Some(part) = self.parts.last_mut() {
            tally(&mut part.counts, action);
        }
    }
}
