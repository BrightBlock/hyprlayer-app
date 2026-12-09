//! Port of `toolDisplay.ts`'s naming and summaries: how a tool call reads collapsed, as Claude
//! Code's own transcript writes it. GPUI-free.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::docs::vocab::DocType;
use hyprlayer_core::Harness;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

/// `ToolNaming`: the session's harness, its MCP servers and its worktree.
#[derive(Clone, Copy, Default)]
pub struct Naming<'a> {
    pub harness: Option<Harness>,
    pub mcp_servers: &'a [String],
    pub cwd: Option<&'a str>,
}

fn codex(naming: Naming) -> bool {
    naming.harness == Some(Harness::Codex)
}

pub fn parse_input(input: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str(input).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// JS `String(value)` for scalars, else empty.
fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn field(obj: &Map<String, Value>, key: &str) -> String {
    text(obj.get(key))
}

fn first_non_empty(values: impl IntoIterator<Item = String>) -> String {
    values
        .into_iter()
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn first_line(value: &str) -> String {
    let trimmed = value.trim();
    match trimmed.split_once('\n') {
        Some((head, _)) => format!("{} …", head.trim()),
        None => trimmed.to_string(),
    }
}

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

const COMMAND_MAX_CHARS: usize = 160;
const ARGS_MAX_CHARS: usize = 160;

fn command_summary(value: &str) -> String {
    let command = value
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ⏎ ")
        .replace('\t', " ");
    let clipped = clip(&command, COMMAND_MAX_CHARS);
    if clipped.len() < command.len() {
        format!("{}…", clipped.trim_end())
    } else {
        command
    }
}

fn args_summary(obj: &Map<String, Value>) -> String {
    let text = obj
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join(", ");
    if text.chars().count() > ARGS_MAX_CHARS {
        format!("{}…", clip(&text, ARGS_MAX_CHARS).trim())
    } else {
        text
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

fn mcp_parts(name: &str, naming: Naming) -> Option<(String, String)> {
    let mut parts = name.split("__");
    let (prefix, server) = (parts.next()?, parts.next()?);
    let tool = parts.collect::<Vec<_>>().join("__");
    if prefix != "mcp" || server.is_empty() || tool.is_empty() {
        return None;
    }
    if codex(naming) {
        return Some((server.into(), tool));
    }
    let named = naming
        .mcp_servers
        .iter()
        .find(|s| mcp_id_segment(s) == server)
        .cloned();
    Some((named.unwrap_or_else(|| server.into()), tool))
}

/// Claude Code 2.1.300's `userFacingName` for its built-in tools.
const DISPLAY_NAMES: [(&str, &str); 8] = [
    ("Grep", "Search"),
    ("Glob", "Search"),
    ("Edit", "Update"),
    ("MultiEdit", "Update"),
    ("NotebookEdit", "Edit Notebook"),
    ("WebFetch", "Fetch"),
    ("WebSearch", "Web Search"),
    ("TaskStop", "Stop Task"),
];

pub fn display_name(name: &str, naming: Naming) -> String {
    match mcp_parts(name, naming) {
        Some((server, tool)) if codex(naming) => format!("{server}.{tool}"),
        Some((server, tool)) => format!("{server} - {tool} (MCP)"),
        None => DISPLAY_NAMES
            .iter()
            .find(|(k, _)| *k == name)
            .map_or(name, |(_, v)| v)
            .to_string(),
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

/// Calls Claude Code leaves out of its transcript unless they fail.
pub fn is_hidden(name: &str, failed: bool) -> bool {
    BOOKKEEPING.contains(&name) && !failed
}

fn relative_path(path: &str, cwd: Option<&str>) -> String {
    let Some(root) = cwd.map(|c| c.trim_end_matches(['/', '\\'])) else {
        return path.into();
    };
    if root.is_empty() || !path.starts_with(root) {
        return path.into();
    }
    let rest = &path[root.len()..];
    if rest.is_empty() {
        return ".".into();
    }
    match rest.strip_prefix(['/', '\\']) {
        Some(rel) => rel.into(),
        None => path.into(),
    }
}

/// One shell word with its quotes removed; `None` if anything follows it.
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

// codex reports a command as one shlex-joined `bash -lc <script>` string.
static SHELL_WRAPPER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\S*/)?(?:ba|z)?sh\s+-l?c\s+").expect("a valid pattern"));

fn shell_command(obj: &Map<String, Value>, naming: Naming) -> String {
    let command = field(obj, "command");
    if !codex(naming) {
        return command;
    }
    SHELL_WRAPPER
        .find(&command)
        .and_then(|m| shell_word(&command[m.end()..]))
        .filter(|w| !w.is_empty())
        .unwrap_or(command)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Explore {
    Read,
    Search,
    List,
    Mcp(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    List,
    Read,
    Search,
    Ignore,
}

// Claude Code's read-only command classes for collapsing Bash; codex's `sed -n`/`nl`/`cd` reads join them.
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
static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'[^']*'|"[^"]*"|\S+"#).expect("a valid pattern"));

fn command_name(token: &str) -> &str {
    let bare = token.trim_start_matches(['\'', '"']);
    let bare = bare.strip_suffix(['\'', '"']).unwrap_or(bare);
    base_name(bare)
}

fn shell_explore(command: &str) -> Option<Explore> {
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
        Class::Read => Some(Explore::Read),
        Class::Search => Some(Explore::Search),
        Class::List => Some(Explore::List),
        Class::Ignore => None,
    }
}

/// How a read-only call counts toward a collapsed run, or `None` when it can't fold.
pub fn explore_kind(name: &str, input: &str, naming: Naming) -> Option<Explore> {
    match name {
        "Read" => Some(Explore::Read),
        "Grep" | "Glob" => Some(Explore::Search),
        "Bash" => {
            let obj = parse_input(input)?;
            if obj.get("run_in_background") == Some(&Value::Bool(true)) {
                return None;
            }
            shell_explore(&shell_command(&obj, naming))
        }
        _ => mcp_parts(name, naming).map(|(server, _)| Explore::Mcp(server)),
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Claude Code's one-line summary of a collapsed run of reads, searches and MCP calls.
pub fn explore_label(kinds: &[Explore], active: bool) -> String {
    let (mut read, mut search, mut list) = (0, 0, 0);
    let mut servers: Vec<(String, usize)> = Vec::new();
    for k in kinds {
        match k {
            Explore::Read => read += 1,
            Explore::Search => search += 1,
            Explore::List => list += 1,
            Explore::Mcp(server) => match servers.iter_mut().find(|(s, _)| s == server) {
                Some((_, n)) => *n += 1,
                None => servers.push((server.clone(), 1)),
            },
        }
    }
    let verb = |now: &str, done: &str| if active { now } else { done }.to_string();
    let counted = [
        (read > 0).then(|| {
            let files = count(read, "file", "files");
            format!("{} {files}", verb("reading", "read"))
        }),
        (search > 0).then(|| {
            let patterns = count(search, "pattern", "patterns");
            format!("{} for {patterns}", verb("searching", "searched"))
        }),
        (list > 0).then(|| {
            let directories = count(list, "directory", "directories");
            format!("{} {directories}", verb("listing", "listed"))
        }),
    ];
    let called = servers.into_iter().map(|(server, n)| {
        let times = match n {
            0 | 1 => String::new(),
            _ => format!(" {n} times"),
        };
        format!("{} {server}{times}", verb("calling", "called"))
    });
    let parts: Vec<String> = counted.into_iter().flatten().chain(called).collect();
    let text = parts.join(", ");
    let mut chars = text.chars();
    let head: String = chars
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    format!("{head}{}{}", chars.as_str(), if active { "…" } else { "" })
}

pub fn summary(name: &str, input: &str, naming: Naming) -> String {
    let Some(obj) = parse_input(input) else {
        return String::new();
    };
    let f = |key| field(&obj, key);
    match name {
        "Bash" | "BashOutput" => command_summary(&shell_command(&obj, naming)),
        "Read" | "Write" | "NotebookEdit" => {
            first_non_empty([f("file_path"), f("path"), f("notebook_path")])
        }
        "Edit" | "MultiEdit" => f("file_path"),
        "Glob" => {
            let path = f("path");
            let at = if path.is_empty() {
                String::new()
            } else {
                format!("  ({})", relative_path(&path, naming.cwd))
            };
            format!("{}{at}", f("pattern"))
        }
        "Grep" => {
            let path = relative_path(&f("path"), naming.cwd);
            if path.is_empty() {
                f("pattern")
            } else {
                format!("{}  in {path}", f("pattern"))
            }
        }
        "Task" | "Agent" => first_non_empty([f("description"), f("subagent_type")]),
        "Workflow" => first_non_empty([workflow_label(&f("script")), f("description")]),
        "Skill" => {
            let args = first_line(&f("args"));
            if args.is_empty() {
                f("skill")
            } else {
                format!("{}  {args}", f("skill"))
            }
        }
        "WebFetch" => f("url"),
        "WebSearch" => f("query"),
        "TodoWrite" => match obj.get("todos") {
            Some(Value::Array(todos)) => format!("{} items", todos.len()),
            _ => String::new(),
        },
        "AskUserQuestion" => {
            let questions = match obj.get("questions") {
                Some(Value::Array(q)) => q.as_slice(),
                _ => &[],
            };
            let first = first_line(&text(questions.first().and_then(|q| q.get("question"))));
            if questions.len() > 1 {
                format!("{first} (+{} more)", questions.len() - 1)
            } else {
                first
            }
        }
        "KillBash" => f("shell_id"),
        _ => args_summary(&obj),
    }
}

static WORKFLOW_DESC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bdescription\s*:\s*(?:'([^']*)'|"([^"]*)")"#).expect("a valid pattern")
});
static WORKFLOW_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bname\s*:\s*(?:'([^']*)'|"([^"]*)")"#).expect("a valid pattern")
});

fn workflow_label(script: &str) -> String {
    let head = clip(script, 600);
    let find = |re: &Regex| {
        re.captures(&head)
            .and_then(|c| c.get(1).or_else(|| c.get(2)))
            .map(|m| m.as_str().to_string())
            .unwrap_or_default()
    };
    first_non_empty([find(&WORKFLOW_DESC), find(&WORKFLOW_NAME)])
}

pub fn subagent_type(name: &str, input: &str) -> String {
    if name != "Agent" && name != "Task" {
        return String::new();
    }
    parse_input(input).map_or_else(String::new, |o| field(&o, "subagent_type"))
}

pub fn file_path(name: &str, input: &str) -> Option<String> {
    if !["Read", "Write", "Edit", "MultiEdit", "NotebookEdit"].contains(&name) {
        return None;
    }
    let obj = parse_input(input)?;
    let path = first_non_empty([
        field(&obj, "file_path"),
        field(&obj, "path"),
        field(&obj, "notebook_path"),
    ]);
    (!path.is_empty()).then_some(path)
}

const MAX_ENTRIES: usize = 200;

/// `WrittenDocs`: file name to indexed path, oldest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WrittenDocs(Vec<(String, String)>);

impl WrittenDocs {
    pub const EMPTY: WrittenDocs = WrittenDocs(Vec::new());

    pub fn get(&self, name: &str) -> Option<&str> {
        (self.0.iter())
            .find(|(n, _)| n == name)
            .map(|(_, path)| path.as_str())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(n, _)| n.as_str())
    }

    pub(super) fn record(&mut self, id: &str) {
        let name = base_name(id).to_string();
        self.0.retain(|(n, _)| *n != name);
        self.0.push((name, id.to_string()));
        let over = self.0.len().saturating_sub(MAX_ENTRIES);
        self.0.drain(..over);
    }

    pub(super) fn forget(&mut self, id: &str) -> bool {
        let before = self.0.len();
        self.0.retain(|(_, path)| path != id);
        self.0.len() != before
    }
}

/// `docKindForPath`: which doc a markdown path is, by its directory.
pub fn doc_kind_for_path(path: &str) -> Option<DocType> {
    let path = path.replace('\\', "/");
    if !path.ends_with(".md") {
        None
    } else if path.contains("/research/") {
        Some(DocType::Research)
    } else if is_plan_path(&path) {
        Some(DocType::Plan)
    } else if path.contains("/handoffs/") || path.contains("/handoff/") {
        Some(DocType::Handoff)
    } else {
        None
    }
}

static MD_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:'([^']+\.md)'|"([^"]+\.md)"|([^\s'"<>|;&()]+\.md))"#)
        .expect("a valid pattern")
});

fn md_word(text: &str) -> Option<String> {
    let c = MD_WORD.captures(text.trim_start())?;
    c.get(1)
        .or_else(|| c.get(2))
        .or_else(|| c.get(3))
        .map(|m| m.as_str().to_string())
}

// No lookbehind in `regex`: a `<<` right after another `<` (a here-string) is skipped by hand.
static HEREDOC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<<(-?)\s*(?:'([^'\n]+)'|"([^"\n]+)"|\\?([A-Za-z0-9_.-]+))"#)
        .expect("a valid pattern")
});

/// The first heredoc header: whether it strips tabs, its delimiter and where the header ends.
fn heredoc_start(text: &str) -> Option<(bool, &str, usize)> {
    let mut from = 0;
    loop {
        let c = HEREDOC.captures_at(text, from)?;
        let whole = c.get(0)?;
        if text[..whole.start()].ends_with('<') {
            from = whole.start() + 1;
            continue;
        }
        let delim = c.get(2).or_else(|| c.get(3)).or_else(|| c.get(4))?;
        return Some((&c[1] == "-", delim.as_str(), whole.end()));
    }
}

/// Where the body after its terminator line resumes.
fn heredoc_end(body: &str, dash: bool, delim: &str) -> Option<usize> {
    body.split_inclusive('\n')
        .scan(0, |at, line| {
            let start = *at;
            *at += line.len();
            Some((start, line))
        })
        .find(|(_, line)| {
            let line = line.strip_suffix('\n').unwrap_or(line);
            let line = if dash {
                line.trim_start_matches('\t')
            } else {
                line
            };
            line == delim
        })
        .map(|(start, line)| start + line.len())
}

/// The command with each heredoc's body cut, so a path its text mentions is never a target.
fn strip_heredoc_bodies(command: &str) -> String {
    let mut out = String::new();
    let mut rest = command;
    loop {
        let Some((dash, delim, header_end)) = heredoc_start(rest) else {
            return out + rest;
        };
        let Some(nl) = rest[header_end..].find('\n').map(|i| header_end + i) else {
            return out + rest;
        };
        out.push_str(&rest[..=nl]);
        let body = &rest[nl + 1..];
        match heredoc_end(body, dash, delim) {
            Some(after) => rest = &body[after..],
            None => return out,
        }
    }
}

/// `>` and `>>` targets; an fd redirect (`2>`, `&>`, `2>>`) writes no doc.
fn redirect_targets(simple: &str) -> Vec<String> {
    let bytes = simple.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        let fd = i > 0 && matches!(bytes[i - 1], b'0'..=b'9' | b'&' | b'>');
        if bytes[i] != b'>' || fd {
            i += 1;
            continue;
        }
        let end = if bytes.get(i + 1) == Some(&b'>') {
            i + 2
        } else {
            i + 1
        };
        out.extend(md_word(&simple[end..]));
        i = end;
    }
    out
}

static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([A-Za-z_][A-Za-z0-9_]*)=(\S+)\s*$").expect("a valid pattern")
});
static VAR_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{?([A-Za-z_][A-Za-z0-9_]*)").expect("a valid pattern"));
static SIMPLE_SEPARATOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r";|&&|\|\||\||\n").expect("a valid pattern"));

fn simple_command_targets(simple: &str, script_vars: &HashSet<&str>) -> Vec<String> {
    let tokens: Vec<&str> = TOKEN.find_iter(simple).map(|m| m.as_str()).collect();
    let operands: Vec<&str> = (tokens.iter().skip(1))
        .filter(|t| !t.starts_with('-'))
        .copied()
        .collect();
    let named: Vec<String> = match tokens.first().map(|t| command_name(t)) {
        Some("tee") => operands.iter().filter_map(|o| md_word(o)).collect(),
        Some("cp" | "mv" | "install" | "rsync") => operands
            .last()
            .and_then(|o| md_word(o))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    };
    let assigned = (ASSIGN.captures(simple))
        .filter(|c| script_vars.contains(&c[1]))
        .and_then(|c| md_word(&c[2]));
    (redirect_targets(simple).into_iter())
        .chain(named)
        .chain(assigned)
        .collect()
}

/// `shellWriteTargets`: the `.md` words a command writes, by redirect, `tee`, `cp`/`mv`'s
/// destination, or a variable a heredoc script reads.
fn shell_write_targets(command: &str) -> Vec<String> {
    let stripped = strip_heredoc_bodies(command);
    let script_vars: HashSet<&str> = if stripped.contains("<<") {
        (VAR_REF.captures_iter(&stripped))
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect()
    } else {
        HashSet::new()
    };
    (SIMPLE_SEPARATOR.split(&stripped))
        .flat_map(|simple| simple_command_targets(simple, &script_vars))
        .collect()
}

fn doc_tail(path: &str) -> Vec<&str> {
    let parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    parts[parts.len().saturating_sub(3)..].to_vec()
}

/// `canonicalDocPath`: a path written through a worktree's thoughts symlink, as the index has it.
pub fn canonical_doc_path(path: &str, written: &WrittenDocs) -> String {
    (written.get(base_name(path)))
        .filter(|indexed| doc_tail(indexed) == doc_tail(path))
        .unwrap_or(path)
        .to_string()
}

/// `docFromTool`: the doc an edit tool wrote, or one a shell command wrote that the index proves.
pub fn doc_from_tool(name: &str, input: &str, written: &WrittenDocs) -> Option<(String, DocType)> {
    match name {
        "Write" | "Edit" | "MultiEdit" => {
            let path = field(&parse_input(input)?, "file_path");
            doc_kind_for_path(&path).map(|kind| (canonical_doc_path(&path, written), kind))
        }
        // Only an indexed name can match, so most commands skip the parse.
        "Bash" if written.names().any(|n| input.contains(n)) => {
            shell_write_targets(&field(&parse_input(input)?, "command"))
                .iter()
                .filter_map(|target| written.get(base_name(target)))
                .find_map(|path| doc_kind_for_path(path).map(|kind| (path.to_string(), kind)))
        }
        _ => None,
    }
}

/// `detectHandoffDoc`: the latest handoff doc the session wrote, unless dismissed.
pub fn detect_handoff_doc(
    items: &[TranscriptItem],
    written: &WrittenDocs,
    dismissed: &HashSet<String>,
) -> Option<String> {
    (items.iter().rev())
        .filter_map(|item| match &item.kind {
            ItemKind::Tool { name, input, .. } => doc_from_tool(name, input, written),
            _ => None,
        })
        .find(|(path, kind)| *kind == DocType::Handoff && !dismissed.contains(path))
        .map(|(path, _)| path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffKind {
    Add,
    Del,
    Hunk,
    Context,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EditDiff {
    pub lines: Vec<DiffLine>,
    pub additions: usize,
    pub deletions: usize,
}

const LCS_CELL_LIMIT: usize = 250_000;

/// `diffStrings`: a line LCS; past the cell limit, every old line out and every new line in.
fn diff_strings(old: &str, new: &str) -> Vec<DiffLine> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    let (n, m) = (a.len(), b.len());
    let line = |kind, sign: char, text: &str| DiffLine {
        kind,
        text: format!("{sign}{text}"),
    };
    if n * m > LCS_CELL_LIMIT {
        return a
            .iter()
            .map(|t| line(DiffKind::Del, '-', t))
            .chain(b.iter().map(|t| line(DiffKind::Add, '+', t)))
            .collect();
    }
    let stride = m + 1;
    let mut dp = vec![0u32; (n + 1) * stride];
    for i in (0..n).rev() {
        let row = i * stride;
        let next = (i + 1) * stride;
        for j in (0..m).rev() {
            dp[row + j] = if a[i] == b[j] {
                dp[next + j + 1] + 1
            } else {
                dp[next + j].max(dp[row + j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::with_capacity(n + m));
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(line(DiffKind::Context, ' ', a[i]));
            (i, j) = (i + 1, j + 1);
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + j + 1] {
            out.push(line(DiffKind::Del, '-', a[i]));
            i += 1;
        } else {
            out.push(line(DiffKind::Add, '+', b[j]));
            j += 1;
        }
    }
    out.extend(a[i..].iter().map(|t| line(DiffKind::Del, '-', t)));
    out.extend(b[j..].iter().map(|t| line(DiffKind::Add, '+', t)));
    out
}

/// Whether `edit_diff(name, input)` would produce a diff, without running the LCS.
pub fn has_edit_diff(name: &str, input: &str) -> bool {
    match name {
        "Edit" => parse_input(input).is_some(),
        "MultiEdit" => parse_input(input)
            .and_then(|o| o.get("edits").and_then(Value::as_array).cloned())
            .is_some_and(|edits| edits.iter().any(Value::is_object)),
        _ => false,
    }
}

fn input_hash(input: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    input.hash(&mut hasher);
    hasher.finish()
}

/// Lazy, per-`(tool_use_id, input_hash)` cache for `Edit`/`MultiEdit` diffs.
#[derive(Default)]
pub struct DiffCache {
    entries: HashMap<(String, u64), Option<EditDiff>>,
    computations: usize,
}

impl DiffCache {
    pub fn get_or_compute(
        &mut self,
        tool_use_id: &str,
        name: &str,
        input: &str,
    ) -> Option<EditDiff> {
        let key = (tool_use_id.to_string(), input_hash(input));
        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }
        self.computations += 1;
        let diff = edit_diff(name, input);
        self.entries.insert(key, diff.clone());
        diff
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.entries.retain(|(id, _), _| keep(id));
    }

    #[cfg(test)]
    pub fn computations(&self) -> usize {
        self.computations
    }
}

#[cfg(test)]
thread_local! {
    static EDIT_DIFF_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn edit_diff_calls() -> usize {
    EDIT_DIFF_CALLS.with(std::cell::Cell::get)
}

/// `editDiffFromTool`: an Edit's or a MultiEdit's pairs, hunks between pairs.
pub fn edit_diff(name: &str, input: &str) -> Option<EditDiff> {
    if !matches!(name, "Edit" | "MultiEdit") {
        return None;
    }
    #[cfg(test)]
    EDIT_DIFF_CALLS.with(|c| c.set(c.get() + 1));
    let obj = parse_input(input)?;
    let pair = |o: &Map<String, Value>| (field(o, "old_string"), field(o, "new_string"));
    let pairs: Vec<(String, String)> = match name {
        "Edit" => vec![pair(&obj)],
        "MultiEdit" => obj
            .get("edits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .map(pair)
            .collect(),
        _ => return None,
    };
    let lines: Vec<DiffLine> = pairs
        .iter()
        .enumerate()
        .flat_map(|(i, (old, new))| {
            let hunk = (i > 0).then(|| DiffLine {
                kind: DiffKind::Hunk,
                text: "@@".into(),
            });
            hunk.into_iter().chain(diff_strings(old, new))
        })
        .collect();
    let count = |kind| lines.iter().filter(|l| l.kind == kind).count();
    let (additions, deletions) = (count(DiffKind::Add), count(DiffKind::Del));
    (!lines.is_empty()).then_some(EditDiff {
        lines,
        additions,
        deletions,
    })
}

pub fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let cut = trimmed.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let base = &trimmed[cut..];
    if base.is_empty() {
        trimmed
    } else {
        base
    }
}

fn result_preview(content: &str, is_error: bool) -> String {
    let fallback = if is_error { "(error)" } else { "(no output)" };
    let Some(line) = content.split('\n').find(|l| !l.trim().is_empty()) else {
        return fallback.into();
    };
    static LINE_NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*\d+\t").expect("a valid pattern"));
    let cleaned = LINE_NUMBER.replace(line, "");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        fallback.into()
    } else {
        cleaned.into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResultLine {
    pub text: String,
    pub more: usize,
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

// claude appends pagination and truncation notes in brackets or parens after the matches.
fn is_listing(line: &str) -> bool {
    let t = line.trim_start();
    !line.trim().is_empty() && !t.starts_with(['[', '('])
}

/// The `⎿` line under a tool call, summarized the way Claude Code's own transcript does.
pub fn result_line(name: &str, input: &str, content: &str, is_error: bool) -> ResultLine {
    let lines: Vec<&str> = content
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .collect();
    if !is_error {
        match name {
            "Bash"
                if parse_input(input)
                    .is_some_and(|o| o.get("run_in_background") == Some(&Value::Bool(true))) =>
            {
                return ResultLine {
                    text: "Running in the background".into(),
                    more: 0,
                };
            }
            "Glob"
                if lines
                    .first()
                    .is_some_and(|l| !l.starts_with("No files found")) =>
            {
                let n = lines.iter().filter(|l| is_listing(l)).count();
                return ResultLine {
                    text: format!("Found {}", plural(n, "file")),
                    more: 0,
                };
            }
            "Grep" => {
                let output_mode = parse_input(input).map(|o| field(&o, "output_mode"));
                let matches = output_mode.as_deref() == Some("content")
                    && !lines
                        .first()
                        .is_some_and(|l| l.starts_with("No matches found"));
                let text = if matches {
                    let n = lines.iter().filter(|l| is_listing(l)).count();
                    format!("Found {}", plural(n, "line"))
                } else {
                    result_preview(content, false)
                };
                return ResultLine { text, more: 0 };
            }
            _ => {}
        }
    }
    let content = content
        .replace("<tool_use_error>", "")
        .replace("</tool_use_error>", "");
    ResultLine {
        text: result_preview(&content, is_error),
        more: lines.len().saturating_sub(1),
    }
}

fn display_script(script: &str) -> String {
    script
        .lines()
        .map(|line| line.trim_end().replace('\t', "    "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_string()
}

pub fn pretty_input(name: &str, input: &str, naming: Naming) -> String {
    let value = serde_json::from_str::<Value>(input).ok();
    value
        .as_ref()
        .and_then(Value::as_object)
        .filter(|_| name == "Bash" && codex(naming))
        .map(|obj| display_script(&shell_command(obj, naming)))
        .filter(|script| !script.is_empty())
        .or_else(|| {
            value
                .as_ref()
                .and_then(|v| serde_json::to_string_pretty(v).ok())
        })
        .unwrap_or_else(|| input.to_string())
}

/// `docKindForPath(path) === "plan"`: the file's own directory is `plans/` or `plan/`.
pub fn is_plan_path(path: &str) -> bool {
    let mut dirs = path.rsplit(['/', '\\']).skip(1);
    path.ends_with(".md") && matches!(dirs.next(), Some("plans" | "plan"))
}

pub use crate::format::doc_title;

fn truthy(id: &Option<String>) -> bool {
    id.as_deref().is_some_and(|s| !s.is_empty())
}

fn file_verb(name: &str) -> Option<&'static str> {
    match name {
        "Read" => Some("reading"),
        "Write" => Some("writing"),
        "Edit" | "MultiEdit" | "NotebookEdit" => Some("editing"),
        _ => None,
    }
}

pub fn tool_line(name: &str, input: &str, naming: Naming) -> String {
    let summary = summary(name, input, naming);
    if let Some(verb) = file_verb(name) {
        return if summary.is_empty() {
            verb.to_string()
        } else {
            format!("{verb} {}", base_name(&summary))
        };
    }
    match name {
        "Bash" | "BashOutput" if summary.is_empty() => "running a command".into(),
        "Bash" | "BashOutput" => summary,
        "Task" | "Agent" => {
            let kind = subagent_type(name, input);
            match (kind.is_empty(), summary.is_empty()) {
                (false, _) if summary != kind => format!("{kind}: {summary}"),
                (false, _) => format!("running {kind}"),
                (true, false) => format!("subagent: {summary}"),
                (true, true) => "running a subagent".into(),
            }
        }
        _ => {
            let label = display_name(name, naming);
            if summary.is_empty() {
                label
            } else {
                format!("{label} · {summary}")
            }
        }
    }
}

/// `workingLine`: this turn's last top-level tool call, or thinking.
pub fn working_line(
    items: &[hyprlayer_client::session::transcript::TranscriptItem],
    naming: Naming,
) -> String {
    use hyprlayer_client::session::transcript::ItemKind;
    items
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            ItemKind::Tool {
                name,
                input,
                parent_id,
                result,
                ..
            } if !truthy(parent_id)
                && !is_hidden(name, result.as_ref().is_some_and(|r| r.is_error)) =>
            {
                Some(Some(tool_line(name, input, naming)))
            }
            ItemKind::User { .. } => Some(None),
            _ => None,
        })
        .flatten()
        .unwrap_or_else(|| "thinking…".into())
}

/// How `entry`'s tools are named in its lines.
pub fn naming(entry: &super::store::SessionEntry) -> Naming<'_> {
    Naming {
        harness: entry.harness,
        mcp_servers: &entry.view.mcp_servers,
        cwd: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_plan_path, pretty_input, summary, Harness, Naming};

    #[test]
    fn a_codex_script_previews_on_one_line_and_expands_with_its_lines() {
        let naming = Naming {
            harness: Some(Harness::Codex),
            ..Naming::default()
        };
        let command = "/usr/bin/bash -lc 'if true; then \t\n\techo\tone\r\n\nfi\n'";
        let input = serde_json::json!({ "command": command, "cwd": "/repo" }).to_string();
        assert_eq!(
            summary("Bash", &input, naming),
            "if true; then ⏎ echo one ⏎ fi"
        );
        assert_eq!(
            pretty_input("Bash", &input, naming),
            "if true; then\n    echo    one\n\nfi"
        );
    }

    #[test]
    fn a_claude_command_row_reads_as_before() {
        let input = r#"{"command":"git status"}"#;
        let naming = Naming {
            harness: Some(Harness::Claude),
            ..Naming::default()
        };
        assert_eq!(summary("Bash", input, naming), "git status");
        assert_eq!(
            pretty_input("Bash", input, naming),
            "{\n  \"command\": \"git status\"\n}"
        );
    }

    #[test]
    fn a_plan_sits_directly_in_plans() {
        assert!(is_plan_path("/t/shared/plans/2026-06-15-x.md"));
        assert!(is_plan_path(r"C:\t\shared\plan\x.md"));
        assert!(!is_plan_path(
            "/t/shared/plans/assets/2026-11-30-live/README.md"
        ));
        assert!(!is_plan_path(r"C:\t\shared\plans\assets\live\README.md"));
        assert!(!is_plan_path("/t/shared/plans/x.txt"));
    }

    #[test]
    fn edit_diff_flat_dp_and_cache_compute_only_on_demand() {
        use super::{has_edit_diff, DiffCache, DiffKind};

        let edit_input = serde_json::json!({
            "file_path": "/repo/src/lib.rs",
            "old_string": "fn a() {}\nfn b() {}\nfn c() {}",
            "new_string": "fn a() {}\nfn b_new() {}\nfn c() {}\nfn d() {}"
        })
        .to_string();
        assert!(has_edit_diff("Edit", &edit_input));
        assert!(!has_edit_diff("Read", &edit_input));

        let mut cache = DiffCache::default();
        assert_eq!(cache.computations(), 0);

        let diff = cache
            .get_or_compute("tu-1", "Edit", &edit_input)
            .expect("an edit diff");
        assert_eq!(cache.computations(), 1);
        assert_eq!(diff.additions, 2);
        assert_eq!(diff.deletions, 1);
        assert!(diff
            .lines
            .iter()
            .any(|l| l.kind == DiffKind::Context && l.text == " fn a() {}"));
        assert!(diff
            .lines
            .iter()
            .any(|l| l.kind == DiffKind::Del && l.text == "-fn b() {}"));
        assert!(diff
            .lines
            .iter()
            .any(|l| l.kind == DiffKind::Add && l.text == "+fn b_new() {}"));

        // Second lookup hits the cache without recomputing.
        let again = cache.get_or_compute("tu-1", "Edit", &edit_input);
        assert_eq!(again, Some(diff));
        assert_eq!(cache.computations(), 1);

        // Updated input for the same tool_use_id recomputes instead of serving a stale diff.
        let updated_input = serde_json::json!({
            "file_path": "/repo/src/lib.rs",
            "old_string": "fn a() {}",
            "new_string": "fn a_v2() {}\nfn b_v2() {}"
        })
        .to_string();
        let updated = cache
            .get_or_compute("tu-1", "Edit", &updated_input)
            .expect("recomputed diff");
        assert_eq!(cache.computations(), 2);
        assert_eq!(updated.additions, 2);
        assert_eq!(updated.deletions, 1);

        let multi_input = serde_json::json!({
            "file_path": "/repo/src/lib.rs",
            "edits": [
                { "old_string": "one", "new_string": "ONE" },
                { "old_string": "two", "new_string": "TWO" }
            ]
        })
        .to_string();
        assert!(has_edit_diff("MultiEdit", &multi_input));
        let multi = cache
            .get_or_compute("tu-2", "MultiEdit", &multi_input)
            .expect("a multi-edit diff");
        assert_eq!(cache.computations(), 3);
        assert_eq!(multi.additions, 2);
        assert_eq!(multi.deletions, 2);
        assert!(multi.lines.iter().any(|l| l.kind == DiffKind::Hunk));
    }
}
