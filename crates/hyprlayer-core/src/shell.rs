use std::mem::take;

pub fn toml_literal(value: &str) -> Option<String> {
    if value
        .chars()
        .any(|c| matches!(c, '\0'..='\x08' | '\n'..='\x1f' | '\x7f'))
        || (cfg!(windows) && value.contains('"'))
    {
        return None;
    }
    if !value.contains('\'') {
        return Some(format!("'{value}'"));
    }
    (!value.contains("'''") && !value.starts_with("''") && !value.ends_with('\''))
        .then(|| format!("'''{value}'''"))
}

pub const KEYWORDS: [&str; 10] = [
    "!", "if", "then", "else", "elif", "do", "while", "until", "{", "}",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Script(pub Vec<Item>);

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub command: Command,
    pub pipeline: usize,
    pub forked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Simple(Simple),
    Subshell(Script),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Simple {
    pub words: Vec<Word>,
    pub writes: Vec<Word>,
    pub stdin: Vec<Word>,
    pub other: Vec<Word>,
}

impl Simple {
    fn is_empty(&self) -> bool {
        self.words.is_empty()
            && self.writes.is_empty()
            && self.stdin.is_empty()
            && self.other.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Word {
    pub parts: Vec<Part>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Lit { text: String, quoted: bool },
    Tilde(String),
    Var(String),
    Digits,
    Opaque(Script),
    Sub(Script),
}

impl Word {
    pub fn literal(&self) -> Option<String> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Lit { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    pub fn subs(&self) -> impl Iterator<Item = &Script> {
        self.parts.iter().filter_map(|part| match part {
            Part::Sub(script) | Part::Opaque(script) => Some(script),
            _ => None,
        })
    }

    fn is_fd(&self) -> bool {
        matches!(self.parts.as_slice(), [Part::Lit { text, quoted: false }] if text.chars().all(|c| c.is_ascii_digit()))
    }
}

pub fn parse(text: &str) -> Script {
    let chars: Vec<char> = text.chars().collect();
    Lexer {
        chars: &chars,
        pos: 0,
    }
    .script(false)
}

fn heredoc_word(body: &str) -> Word {
    let chars: Vec<char> = body.chars().collect();
    let parts = Lexer {
        chars: &chars,
        pos: 0,
    }
    .double_quoted(None);
    Word {
        parts,
        text: body.to_string(),
    }
}

#[derive(Clone, Copy)]
enum End {
    Sequence,
    Pipe,
    Background,
}

struct Heredoc {
    item: usize,
    delimiter: String,
    strip_tabs: bool,
    quoted: bool,
}

#[derive(Default)]
struct Builder {
    items: Vec<Item>,
    current: Simple,
    pipeline: usize,
    after_pipe: bool,
    heredocs: Vec<Heredoc>,
}

impl Builder {
    fn end(&mut self, end: End) {
        let forked = self.after_pipe || matches!(end, End::Pipe | End::Background);
        let simple = take(&mut self.current);
        if !simple.is_empty() || self.heredocs.iter().any(|h| h.item == self.items.len()) {
            self.items.push(Item {
                command: Command::Simple(simple),
                pipeline: self.pipeline,
                forked,
            });
        }
        self.after_pipe = matches!(end, End::Pipe);
        if !matches!(end, End::Pipe) {
            self.pipeline += 1;
        }
    }

    fn starts_test(&self) -> bool {
        self.current
            .words
            .iter()
            .all(|w| w.literal().is_some_and(|l| KEYWORDS.contains(&l.as_str())))
    }
}

struct Lexer<'a> {
    chars: &'a [char],
    pos: usize,
}

impl Lexer<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.pos + ahead).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        self.pos += usize::from(found);
        found
    }

    fn skip_blanks(&mut self) {
        loop {
            match (self.peek(), self.at(1)) {
                (Some(' ' | '\t'), _) => self.pos += 1,
                (Some('\\'), Some('\n')) => self.pos += 2,
                _ => return,
            }
        }
    }

    fn script(&mut self, nested: bool) -> Script {
        let mut b = Builder::default();
        loop {
            self.skip_blanks();
            let Some(c) = self.peek() else { break };
            match (c, self.at(1)) {
                ('\n', _) => {
                    self.pos += 1;
                    b.end(End::Sequence);
                    self.heredoc_bodies(&mut b);
                }
                ('#', _) => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.pos += 1;
                    }
                }
                (';', _) => {
                    self.pos += 1;
                    self.eat(';');
                    self.eat('&');
                    b.end(End::Sequence);
                }
                ('&', Some('&')) | ('|', Some('|')) => {
                    self.pos += 2;
                    b.end(End::Sequence);
                }
                ('&', Some('>')) => {
                    self.pos += 2;
                    self.eat('>');
                    let target = self.target();
                    b.current.writes.push(target);
                }
                ('&', _) => {
                    self.pos += 1;
                    b.end(End::Background);
                }
                ('|', _) => {
                    self.pos += 1;
                    self.eat('&');
                    b.end(End::Pipe);
                }
                ('(', Some('(')) => self.skip_arithmetic(),
                ('(', _) => {
                    self.pos += 1;
                    let inner = self.script(true);
                    b.items.push(Item {
                        command: Command::Subshell(inner),
                        pipeline: b.pipeline,
                        forked: true,
                    });
                }
                (')', _) => {
                    self.pos += 1;
                    if nested {
                        break;
                    }
                    b.end(End::Sequence);
                }
                ('<' | '>', _) => self.redirect(&mut b),
                _ => {
                    let start = self.pos;
                    let word = self.word();
                    if self.pos == start {
                        self.pos += 1;
                        continue;
                    }
                    if word.is_fd() && matches!(self.peek(), Some('<' | '>')) {
                        continue;
                    }
                    let test = word.literal().as_deref() == Some("[[") && b.starts_test();
                    b.current.words.push(word);
                    if test {
                        self.test_words(&mut b.current);
                    }
                }
            }
        }
        b.end(End::Sequence);
        Script(b.items)
    }

    fn test_words(&mut self, simple: &mut Simple) {
        loop {
            self.skip_blanks();
            match self.peek() {
                None | Some(';') => return,
                Some('<' | '>' | '(' | ')' | '!' | '&' | '|' | '\n') => self.pos += 1,
                Some(_) => {
                    let start = self.pos;
                    let word = self.word();
                    if self.pos == start {
                        self.pos += 1;
                    }
                    let closed = word.literal().as_deref() == Some("]]");
                    simple.words.push(word);
                    if closed {
                        return;
                    }
                }
            }
        }
    }

    fn skip_arithmetic(&mut self) {
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn redirect(&mut self, b: &mut Builder) {
        let op: String = self.chars[self.pos..].iter().take(3).collect();
        let next = |n: &str| op.starts_with(n);
        if next(">(") || next("<(") {
            self.pos += 2;
            let inner = self.script(true);
            b.current.words.push(Word {
                parts: vec![Part::Sub(inner)],
                text: String::new(),
            });
        } else if next("<<<") {
            self.pos += 3;
            let word = self.target();
            b.current.stdin.push(word);
        } else if next("<<") {
            self.pos += 2;
            let strip_tabs = self.eat('-');
            let word = self.target();
            b.heredocs.push(Heredoc {
                item: b.items.len(),
                delimiter: word
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Lit { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect(),
                strip_tabs,
                quoted: word
                    .parts
                    .iter()
                    .any(|p| matches!(p, Part::Lit { quoted: true, .. })),
            });
        } else if next(">&") || next("<&") {
            self.pos += 2;
            let word = self.target();
            let dup = word
                .literal()
                .is_some_and(|l| l.trim_end_matches('-').chars().all(|c| c.is_ascii_digit()));
            match op.starts_with('>') && !dup {
                true => b.current.writes.push(word),
                false => b.current.other.push(word),
            }
        } else if next(">>") || next(">|") || next("<>") {
            self.pos += 2;
            let word = self.target();
            b.current.writes.push(word);
        } else {
            self.pos += 1;
            let word = self.target();
            match op.starts_with('>') {
                true => b.current.writes.push(word),
                false => b.current.other.push(word),
            }
        }
    }

    fn target(&mut self) -> Word {
        self.skip_blanks();
        self.word()
    }

    fn heredoc_bodies(&mut self, b: &mut Builder) {
        for heredoc in take(&mut b.heredocs) {
            let mut body = String::new();
            while self.pos < self.chars.len() {
                let line: String = self.chars[self.pos..]
                    .iter()
                    .take_while(|&&c| c != '\n')
                    .collect();
                self.pos += line.chars().count() + 1;
                let line = match heredoc.strip_tabs {
                    true => line.trim_start_matches('\t'),
                    false => line.as_str(),
                };
                if line == heredoc.delimiter {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            self.pos = self.pos.min(self.chars.len());
            let word = match heredoc.quoted {
                true => Word {
                    parts: vec![Part::Lit {
                        text: body.clone(),
                        quoted: true,
                    }],
                    text: body,
                },
                false => heredoc_word(&body),
            };
            if let Some(Item {
                command: Command::Simple(simple),
                ..
            }) = b.items.get_mut(heredoc.item)
            {
                simple.stdin.push(word);
            }
        }
    }

    fn word(&mut self) -> Word {
        let start = self.pos;
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            match c {
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')' => break,
                '\'' => {
                    self.pos += 1;
                    let text = self.until('\'');
                    push_lit(&mut parts, &text, true);
                }
                '"' => {
                    self.pos += 1;
                    let quoted = self.double_quoted(Some('"'));
                    parts.extend(quoted);
                }
                '\\' => {
                    self.pos += 1;
                    match self.peek() {
                        Some('\n') => self.pos += 1,
                        Some(c) => {
                            self.pos += 1;
                            push_lit(&mut parts, &c.to_string(), true);
                        }
                        None => {}
                    }
                }
                '$' => self.dollar(&mut parts, false),
                '`' => {
                    let sub = self.backtick();
                    parts.push(sub);
                }
                '~' if tilde_starts(&parts) => {
                    self.pos += 1;
                    let mut user = String::new();
                    while let Some(c) = self
                        .peek()
                        .filter(|c| c.is_alphanumeric() || "_-.".contains(*c))
                    {
                        user.push(c);
                        self.pos += 1;
                    }
                    parts.push(Part::Tilde(user));
                }
                c => {
                    self.pos += 1;
                    push_lit(&mut parts, &c.to_string(), false);
                }
            }
        }
        Word {
            parts,
            text: self.chars[start..self.pos].iter().collect(),
        }
    }

    fn until(&mut self, end: char) -> String {
        let text: String = self.chars[self.pos..]
            .iter()
            .take_while(|&&c| c != end)
            .collect();
        self.pos = (self.pos + text.chars().count() + 1).min(self.chars.len());
        text
    }

    fn double_quoted(&mut self, end: Option<char>) -> Vec<Part> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            match c {
                c if Some(c) == end => {
                    self.pos += 1;
                    break;
                }
                '\\' => match self.at(1) {
                    Some('\n') => self.pos += 2,
                    Some(n) if "$`\"\\".contains(n) => {
                        self.pos += 2;
                        push_lit(&mut parts, &n.to_string(), true);
                    }
                    _ => {
                        self.pos += 1;
                        push_lit(&mut parts, "\\", true);
                    }
                },
                '$' => self.dollar(&mut parts, true),
                '`' => {
                    let sub = self.backtick();
                    parts.push(sub);
                }
                c => {
                    self.pos += 1;
                    push_lit(&mut parts, &c.to_string(), true);
                }
            }
        }
        parts
    }

    fn dollar(&mut self, parts: &mut Vec<Part>, quoted: bool) {
        let digits =
            |name: &str| ["RANDOM", "PPID", "BASHPID", "SECONDS", "LINENO"].contains(&name);
        match self.at(1) {
            Some('(') if self.at(2) == Some('(') => {
                self.pos += 1;
                self.skip_arithmetic();
                parts.push(Part::Opaque(Script::default()));
            }
            Some('(') => {
                self.pos += 2;
                let inner = self.script(true);
                parts.push(Part::Sub(inner));
            }
            Some('{') => {
                self.pos += 2;
                let mut depth = 1usize;
                let mut inner = String::new();
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    depth = match c {
                        '{' => depth + 1,
                        '}' => depth - 1,
                        _ => depth,
                    };
                    if depth == 0 {
                        break;
                    }
                    inner.push(c);
                }
                // WHY: `${X:?}` is `$X`, or stops the shell.
                let name = (inner.split_once('?'))
                    .filter(|(_, message)| !message.contains(['$', '`']))
                    .map(|(name, _)| name.strip_suffix(':').unwrap_or(name))
                    .filter(|name| is_name(name));
                parts.push(match name.unwrap_or(&inner) {
                    "$" | "!" | "#" | "?" => Part::Digits,
                    name if digits(name) => Part::Digits,
                    name if is_name(name) => Part::Var(name.to_string()),
                    _ => Part::Opaque(parse(&inner)),
                });
            }
            Some('\'') if !quoted => {
                self.pos += 2;
                let mut text = String::new();
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    match c {
                        '\'' => break,
                        '\\' => {
                            text.extend(self.peek());
                            self.pos += 1;
                        }
                        c => text.push(c),
                    }
                }
                self.pos = self.pos.min(self.chars.len());
                push_lit(parts, &text, true);
            }
            Some('"') if !quoted => self.pos += 1,
            Some('$' | '!' | '#' | '?') => {
                self.pos += 2;
                parts.push(Part::Digits);
            }
            Some(c) if c.is_ascii_digit() || "@*-".contains(c) => {
                self.pos += 2;
                parts.push(Part::Opaque(Script::default()));
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                self.pos += 1;
                let name: String = self.chars[self.pos..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                    .collect();
                self.pos += name.len();
                parts.push(match digits(&name) {
                    true => Part::Digits,
                    false => Part::Var(name),
                });
            }
            _ => {
                self.pos += 1;
                push_lit(parts, "$", quoted);
            }
        }
    }

    fn backtick(&mut self) -> Part {
        self.pos += 1;
        let mut body = String::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            match (c, self.peek()) {
                ('`', _) => break,
                ('\\', Some(n @ ('`' | '\\' | '$'))) => {
                    self.pos += 1;
                    body.push(n);
                }
                (c, _) => body.push(c),
            }
        }
        Part::Sub(parse(&body))
    }
}

fn push_lit(parts: &mut Vec<Part>, add: &str, quoted: bool) {
    match parts.last_mut() {
        Some(Part::Lit { text, quoted: q }) if *q == quoted => text.push_str(add),
        _ => parts.push(Part::Lit {
            text: add.to_string(),
            quoted,
        }),
    }
}

fn tilde_starts(parts: &[Part]) -> bool {
    match parts {
        [] => true,
        [
            Part::Lit {
                text,
                quoted: false,
            },
        ] => text.strip_suffix('=').is_some_and(is_name),
        _ => false,
    }
}

pub fn is_name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

const WALK_SHELL_DEPTH: usize = 8;
pub const PREFIXES: [&str; 11] = [
    "env", "command", "exec", "nohup", "time", "builtin", "timeout", "gtimeout", "nice", "stdbuf",
    "sudo",
];
pub const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "dash", "ksh"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellDialect {
    Posix,
    PowerShell,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub plain_for_allow: bool,
    pub plain_args_literal: Vec<bool>,
    pub plain_args_splittable: Vec<bool>,
    pub has_splat: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandAnalysis {
    pub commands: Vec<AnalyzedCommand>,
    pub has_writes: bool,
    pub ununderstood: bool,
    pub unknown_command: bool,
    pub unknown_reason: Option<String>,
    pub depth_exceeded: bool,
    pub simple_windows_shape: bool,
}

impl CommandAnalysis {
    fn mark_unknown(&mut self, reason: impl Into<String>) {
        self.unknown_command = true;
        if self.unknown_reason.is_none() {
            self.unknown_reason = Some(reason.into());
        }
    }
}

pub fn analyze_commands(command: &str) -> CommandAnalysis {
    analyze_shell_command(command, cfg!(windows))
}

pub fn analyze_shell_command(command: &str, windows_shell: bool) -> CommandAnalysis {
    let dialect = if windows_shell {
        ShellDialect::PowerShell
    } else {
        ShellDialect::Posix
    };
    analyze_shell_command_with_dialect(command, dialect)
}

pub fn analyze_shell_command_with_dialect(command: &str, dialect: ShellDialect) -> CommandAnalysis {
    analyze_shell_command_for_dialect(command, dialect, false)
}

pub fn analyze_shell_command_for_dialect(
    command: &str,
    dialect: ShellDialect,
    may_be_cmd: bool,
) -> CommandAnalysis {
    let mut out = CommandAnalysis::default();
    match dialect {
        ShellDialect::PowerShell => analyze_windows_shell_depth(command, 0, may_be_cmd, &mut out),
        ShellDialect::Posix => {
            if has_unclosed_syntax(command) {
                out.ununderstood = true;
                out.mark_unknown("unclosed quotes or parentheses");
            }
            analyze_raw_shell(command, 0, &mut out);
        }
    }
    out
}

fn rule_base_name(program: &str) -> String {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_uppercase()
        .to_lowercase();
    [".exe", ".com", ".bat", ".cmd"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext))
        .map_or_else(|| name.clone(), str::to_string)
}

fn windows_dynamic_runner_reason(base: &str) -> Option<&'static str> {
    match base {
        "invoke-expression" | "iex" => Some("dynamic execution (`Invoke-Expression` / `iex`)"),
        "invoke-command" | "icm" => Some("dynamic execution (`Invoke-Command` / `icm`)"),
        "start-process" | "saps" | "start" => {
            Some("a process launcher (`Start-Process` / `saps` / `start`)")
        }
        "start-job" | "sajb" | "start-threadjob" => Some("a background job launcher"),
        "invoke-item" | "ii" => Some("an indirect launcher (`Invoke-Item`)"),
        "invoke-history" | "ihy" | "r" => Some("history re-execution (`Invoke-History`)"),
        "invoke-cimmethod" | "invoke-wmimethod" | "iwmi" => Some("a WMI/CIM method invocation"),
        "set-alias" | "sal" | "new-alias" | "nal" | "import-alias" | "ipal" => {
            Some("defining a shell alias")
        }
        "register-scheduledjob"
        | "register-objectevent"
        | "register-engineevent"
        | "register-wmievent"
        | "register-cimindicationevent" => Some("registering a background PowerShell action"),
        "add-type" | "new-object" => Some("dynamic .NET execution"),
        "call" => Some("cmd `call` indirection"),
        "wscript" | "cscript" | "mshta" | "rundll32" | "regsvr32" | "forfiles" | "pcalua"
        | "wt" | "conhost" | "wmic" | "runas" => Some("an indirect Windows launcher"),
        "eval" | "exec" => Some("dynamic shell execution"),
        "switch" | "function" | "filter" | "workflow" | "class" | "trap" => {
            Some("a PowerShell declaration or switch block")
        }
        _ => None,
    }
}

fn is_ps_encoded_flag(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-').or_else(|| arg.strip_prefix('/')) else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    lower == "e"
        || lower == "ec"
        || (lower.starts_with("en") && "encodedcommand".starts_with(&lower))
}

fn is_ps_command_flag(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-').or_else(|| arg.strip_prefix('/')) else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    !lower.is_empty() && "command".starts_with(&lower)
}

fn quote_cmd_arg(arg: &str) -> String {
    if arg.is_empty()
        || (arg.bytes().any(|b| matches!(b, b' ' | b'\t'))
            && !(arg.starts_with('"') && arg.ends_with('"')))
    {
        format!("\"{arg}\"")
    } else {
        arg.to_string()
    }
}

fn extract_cmd_payload(rest: &[String]) -> Option<(usize, String)> {
    for (idx, arg) in rest.iter().enumerate() {
        let Some(flag) = arg.strip_prefix('/') else {
            continue;
        };
        if flag.eq_ignore_ascii_case("c")
            || flag.eq_ignore_ascii_case("k")
            || flag.eq_ignore_ascii_case("r")
        {
            let tail = &rest[idx + 1..];
            if tail.len() == 1 {
                return Some((idx, tail[0].clone()));
            }
            if !tail.is_empty() {
                let joined = tail
                    .iter()
                    .map(|a| quote_cmd_arg(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                return Some((idx, joined));
            }
            return None;
        }
        if flag.len() > 1 && matches!(flag.as_bytes()[0], b'c' | b'C' | b'k' | b'K' | b'r' | b'R') {
            let first = &flag[1..];
            let tail = &rest[idx + 1..];
            if tail.is_empty() {
                return Some((idx, first.to_string()));
            }
            let mut joined = quote_cmd_arg(first);
            for extra in tail {
                joined.push(' ');
                joined.push_str(&quote_cmd_arg(extra));
            }
            return Some((idx, joined));
        }
    }
    None
}

fn analyze_windows_shell_depth(
    command: &str,
    depth: usize,
    may_be_cmd: bool,
    out: &mut CommandAnalysis,
) {
    if depth > WALK_SHELL_DEPTH {
        out.depth_exceeded = true;
        out.ununderstood = true;
        out.simple_windows_shape = false;
        return;
    }
    match crate::powershell::read_for_rules_with_cmd(command, may_be_cmd) {
        Ok(script) => {
            if script.depth_exceeded {
                out.depth_exceeded = true;
                out.ununderstood = true;
                out.simple_windows_shape = false;
                return;
            }
            if depth == 0 {
                out.simple_windows_shape = script.simple_shape;
            } else {
                out.simple_windows_shape = false;
            }
            if let Some(why) = script.cmd_discrepancy {
                out.ununderstood = true;
                out.simple_windows_shape = false;
                out.mark_unknown(why);
            }
            out.has_writes |= script.has_writes;
            let has_backslash_quote = script.has_backslash_quote;
            for cmd in script.commands {
                analyze_windows_command(cmd, script.has_assignments, depth, out);
            }
            if has_backslash_quote {
                let before = out.commands.len();
                analyze_raw_shell(command, depth, out);
                for cmd in &mut out.commands[before..] {
                    cmd.plain_for_allow = false;
                }
            }
        }
        Err(why) => {
            out.ununderstood = true;
            out.simple_windows_shape = false;
            out.mark_unknown(why);
            let before = out.commands.len();
            analyze_raw_shell(command, depth, out);
            for cmd in &mut out.commands[before..] {
                cmd.plain_for_allow = false;
            }
        }
    }
}

fn is_readonly_provider_cmdlet(base: &str) -> bool {
    matches!(
        base,
        "get-item"
            | "gi"
            | "get-childitem"
            | "gci"
            | "dir"
            | "ls"
            | "get-content"
            | "gc"
            | "cat"
            | "type"
            | "test-path"
            | "get-alias"
            | "gal"
            | "get-command"
            | "gcm"
            | "select-string"
            | "sls"
            | "echo"
            | "write-output"
            | "write-host"
    )
}

fn analyze_windows_command(
    cmd: crate::powershell::RuleCommand,
    has_assignments: bool,
    depth: usize,
    out: &mut CommandAnalysis,
) {
    if depth > WALK_SHELL_DEPTH {
        out.depth_exceeded = true;
        out.ununderstood = true;
        out.simple_windows_shape = false;
        out.mark_unknown("shell nesting depth exceeded");
        return;
    }
    let rest: Vec<String> = cmd.args.iter().map(|a| a.text.clone()).collect();
    let plain_args_literal: Vec<bool> = cmd.args.iter().map(|a| a.literal).collect();
    let plain_args_splittable: Vec<bool> = cmd.args.iter().map(|a| a.splittable).collect();
    let base = rule_base_name(&cmd.program);
    let foreach_member_call = matches!(base.as_str(), "foreach-object" | "foreach" | "%")
        && (!cmd.has_block_arg
            || cmd.has_non_block_arg
            || rest.iter().any(|a| a.eq_ignore_ascii_case("-membername")));
    let has_exec_provider_arg = rest
        .iter()
        .any(|a| crate::powershell::references_exec_provider(a));
    let provider_def_call = has_exec_provider_arg && !is_readonly_provider_cmdlet(&base);
    let dynamic_reason = windows_dynamic_runner_reason(&base)
        .or_else(|| {
            foreach_member_call
                .then_some("`ForEach-Object` member invocation without a script block")
        })
        .or_else(|| {
            provider_def_call
                .then_some("modifying or entering the `alias:` or `function:` provider drive")
        });
    let is_meta_runner = dynamic_reason.is_some()
        || matches!(
            base.as_str(),
            "xargs" | "cmd" | "powershell" | "pwsh" | "wsl"
        )
        || SHELLS.contains(&base.as_str())
        || (base == "find"
            && rest
                .iter()
                .any(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")));
    if is_meta_runner || has_exec_provider_arg {
        out.simple_windows_shape = false;
    }
    let plain_for_allow = depth == 0
        && !has_assignments
        && !cmd.via_call_op
        && !cmd.quoted_program
        && !cmd.has_comma_split
        && !cmd.has_splat
        && !cmd.has_block_arg
        && !is_meta_runner;
    out.commands.push(AnalyzedCommand {
        program: cmd.program,
        args: rest.clone(),
        plain_for_allow,
        plain_args_literal: plain_args_literal.clone(),
        plain_args_splittable,
        has_splat: cmd.has_splat,
    });
    if base == "git" && !cmd.has_splat {
        let mut git_why = git_unknown_subcommand_reason(&rest, &plain_args_literal);
        if git_why.is_none()
            && let Some(pos) = rest.iter().position(|a| a == "--")
        {
            let mut stripped_args = rest.clone();
            let mut stripped_lits = plain_args_literal.clone();
            stripped_args.remove(pos);
            stripped_lits.remove(pos);
            git_why = git_unknown_subcommand_reason(&stripped_args, &stripped_lits);
        }
        if let Some(why) = git_why {
            out.mark_unknown(why);
        }
    }
    if let Some(why) = dynamic_reason {
        out.ununderstood = true;
        out.mark_unknown(why);
    }
    analyze_nested_runner(&base, &rest, &plain_args_literal, None, false, depth, out);
}

fn has_unclosed_syntax(command: &str) -> bool {
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    let mut paren_depth = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if c == '\\' {
            if i + 1 >= chars.len() {
                return true;
            }
            i += 2;
            continue;
        }
        if in_double {
            match (c, chars.get(i + 1).copied()) {
                ('"', _) => in_double = false,
                ('$', Some('(')) => {
                    paren_depth += 1;
                    i += 1;
                }
                ('(', _) if paren_depth > 0 => paren_depth += 1,
                (')', _) if paren_depth > 0 => paren_depth -= 1,
                ('`', _) => in_backtick = !in_backtick,
                _ => {}
            }
            i += 1;
            continue;
        }
        match (c, chars.get(i + 1).copied()) {
            ('\'', _) => in_single = true,
            ('"', _) => in_double = true,
            ('`', _) => in_backtick = !in_backtick,
            ('$', Some('(')) => {
                paren_depth += 1;
                i += 1;
            }
            ('(', _) => paren_depth += 1,
            (')', _) => {
                if paren_depth == 0 {
                    return true;
                }
                paren_depth -= 1;
            }
            ('#', _) if i == 0 || chars[i - 1].is_whitespace() => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    in_single || in_double || in_backtick || paren_depth != 0
}

fn analyze_raw_shell(command: &str, depth: usize, out: &mut CommandAnalysis) {
    if depth > WALK_SHELL_DEPTH {
        out.depth_exceeded = true;
        out.ununderstood = true;
        return;
    }
    analyze_script(&parse(command), depth, out);
}

fn is_literal_stdin_feeder(item: &Item) -> bool {
    let Command::Simple(simple) = &item.command else {
        return false;
    };
    let words: Vec<String> = simple.words.iter().map(walk_word_text).collect();
    let start = program_start(&words);
    let Some(prog) = words.get(start) else {
        return false;
    };
    rule_base_name(prog) == "echo"
        && !words[start + 1..]
            .iter()
            .any(|w| w.starts_with('-') || w.contains('\\'))
}

fn word_has_unquoted_expansion(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < b.len() {
        if in_single {
            if b[i] == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            match b[i] {
                b'\\' => i += 2,
                b'"' => {
                    in_double = false;
                    i += 1;
                }
                b'$' if b.get(i + 1) == Some(&b'(') => {
                    i += 2;
                    let mut nest = 1usize;
                    while i < b.len() && nest > 0 {
                        match b[i] {
                            b'(' => nest += 1,
                            b')' => nest -= 1,
                            b'\\' => i += 1,
                            _ => {}
                        }
                        i += 1;
                    }
                }
                _ => i += 1,
            }
            continue;
        }
        match b[i] {
            b'\\' => i += 2,
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'$' | b'`' => return true,
            _ => i += 1,
        }
    }
    false
}

fn has_file_stdin_redirect(simple: &Simple) -> bool {
    simple.other.iter().any(|w| {
        !w.literal()
            .is_some_and(|l| l.trim_end_matches('-').chars().all(|c| c.is_ascii_digit()))
    })
}

fn analyze_script(script: &Script, depth: usize, out: &mut CommandAnalysis) {
    if depth > WALK_SHELL_DEPTH {
        out.depth_exceeded = true;
        out.ununderstood = true;
        return;
    }
    let fed: Vec<usize> = script
        .0
        .iter()
        .filter(|item| reads_script_from_stdin(&item.command))
        .map(|item| item.pipeline)
        .collect();
    for (idx, item) in script.0.iter().enumerate() {
        let in_fed_pipeline = fed.contains(&item.pipeline);
        match &item.command {
            Command::Subshell(inner) => analyze_script(inner, depth + 1, out),
            Command::Simple(simple) => {
                let shell_stdin_verified = if reads_script_from_stdin(&item.command) {
                    let earlier_in_pipe: Vec<&Item> = script.0[..idx]
                        .iter()
                        .filter(|prev| prev.pipeline == item.pipeline)
                        .collect();
                    let fed_by_echo = !earlier_in_pipe.is_empty()
                        && earlier_in_pipe
                            .iter()
                            .all(|prev| is_literal_stdin_feeder(prev));
                    let fed_by_heredoc =
                        !simple.stdin.is_empty() && !has_file_stdin_redirect(simple);
                    (fed_by_echo && !has_file_stdin_redirect(simple)) || fed_by_heredoc
                } else {
                    in_fed_pipeline
                };
                analyze_simple(simple, in_fed_pipeline, shell_stdin_verified, depth, out);
            }
        }
    }
}

fn analyze_simple(
    simple: &Simple,
    fed: bool,
    shell_stdin_verified: bool,
    depth: usize,
    out: &mut CommandAnalysis,
) {
    if !simple.writes.is_empty() {
        out.has_writes = true;
    }
    for word in simple
        .words
        .iter()
        .chain(&simple.writes)
        .chain(&simple.stdin)
        .chain(&simple.other)
    {
        for part in &word.parts {
            match part {
                Part::Opaque(sub) => {
                    out.ununderstood = true;
                    analyze_script(sub, depth + 1, out);
                }
                Part::Sub(sub) => {
                    if sub.0.is_empty() {
                        out.ununderstood = true;
                    }
                    analyze_script(sub, depth + 1, out);
                }
                _ => {}
            }
        }
    }
    if fed {
        for body in &simple.stdin {
            if body.literal().is_none() {
                out.ununderstood = true;
                out.mark_unknown("a non-literal script piped to a shell");
            }
            analyze_raw_shell(&walk_word_text(body), depth + 1, out);
        }
    }
    let words: Vec<String> = simple.words.iter().map(walk_word_text).collect();
    analyze_words(
        &words,
        Some(&simple.words),
        fed,
        shell_stdin_verified,
        depth,
        out,
    );
}

fn analyze_words(
    words: &[String],
    raw_words: Option<&[Word]>,
    fed: bool,
    shell_stdin_verified: bool,
    depth: usize,
    out: &mut CommandAnalysis,
) {
    if depth > WALK_SHELL_DEPTH {
        out.depth_exceeded = true;
        out.ununderstood = true;
        out.mark_unknown("shell nesting depth exceeded");
        return;
    }
    let start = program_start(words);
    if let Some(env_pos) = words[..start]
        .iter()
        .rposition(|word| prefix_name(word) == Some("env"))
    {
        let (_, options) = env_options(&words[env_pos + 1..]);
        if let Some((_, split)) = options.iter().rfind(|(flag, _)| *flag == 'S') {
            if raw_words.is_some_and(|rw| {
                rw.get(env_pos + 1..start)
                    .is_some_and(|slice| slice.iter().any(|w| w.literal().is_none()))
            }) {
                out.ununderstood = true;
                out.mark_unknown("non-literal arguments to `env -S`");
            }
            analyze_raw_shell(split, depth + 1, out);
        }
    }
    let Some((program, rest)) = words.get(start..).and_then(|s| s.split_first()) else {
        return;
    };
    let program_is_literal = raw_words
        .and_then(|rw| rw.get(start))
        .is_none_or(|w| w.literal().is_some());
    if !program_is_literal {
        out.ununderstood = true;
        out.mark_unknown("a variable or substitution as the command");
    }
    let plain_args_literal: Vec<bool> = match raw_words.and_then(|rw| rw.get(start + 1..)) {
        Some(slice) => slice.iter().map(|w| w.literal().is_some()).collect(),
        None => vec![true; rest.len()],
    };
    let plain_args_splittable: Vec<bool> = match raw_words.and_then(|rw| rw.get(start + 1..)) {
        Some(slice) => slice
            .iter()
            .map(|w| w.literal().is_none() && word_has_unquoted_expansion(&w.text))
            .collect(),
        None => vec![false; rest.len()],
    };
    let base = rule_base_name(program);
    let is_meta_runner = matches!(
        base.as_str(),
        "eval" | "xargs" | "cmd" | "powershell" | "pwsh" | "wsl"
    ) || SHELLS.contains(&base.as_str())
        || (base == "find"
            && rest
                .iter()
                .any(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")));
    let plain_for_allow = depth == 0 && start == 0 && program_is_literal && !is_meta_runner;
    out.commands.push(AnalyzedCommand {
        program: program.clone(),
        args: rest.to_vec(),
        plain_for_allow,
        plain_args_literal: plain_args_literal.clone(),
        plain_args_splittable,
        has_splat: false,
    });
    if base == "git"
        && let Some(why) = git_unknown_subcommand_reason(rest, &plain_args_literal)
    {
        out.mark_unknown(why);
    }
    let rest_has_non_literal = plain_args_literal.iter().any(|&lit| !lit);
    if fed && base == "echo" && !rest.iter().any(|a| a.starts_with('-') || a.contains('\\')) {
        if rest_has_non_literal {
            out.ununderstood = true;
            out.mark_unknown("a non-literal script piped to a shell");
        }
        analyze_raw_shell(&rest.join(" "), depth + 1, out);
    }
    let rest_raw = raw_words.and_then(|rw| rw.get(start + 1..));
    analyze_nested_runner(
        &base,
        rest,
        &plain_args_literal,
        rest_raw,
        shell_stdin_verified,
        depth,
        out,
    );
}

fn analyze_nested_runner(
    base: &str,
    rest: &[String],
    plain_args_literal: &[bool],
    rest_raw: Option<&[Word]>,
    shell_stdin_verified: bool,
    depth: usize,
    out: &mut CommandAnalysis,
) {
    let rest_has_non_literal = plain_args_literal.iter().any(|&lit| !lit);
    match base {
        "eval" => {
            if rest.is_empty() || rest_has_non_literal {
                out.ununderstood = true;
                out.mark_unknown("dynamic `eval` arguments");
            }
            if !rest.is_empty() {
                analyze_raw_shell(&rest.join(" "), depth + 1, out);
            }
        }
        "xargs" => {
            let (taken, _) = xargs_options(rest);
            if taken >= rest.len() {
                out.ununderstood = true;
                out.mark_unknown("`xargs` without an explicit command");
            } else {
                let tail_raw = rest_raw.and_then(|rw| rw.get(taken..));
                analyze_words(&rest[taken..], tail_raw, false, false, depth + 1, out);
            }
        }
        "find" => {
            let mut idx = 0;
            while idx < rest.len() {
                if matches!(rest[idx].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    let cmd_start = idx + 1;
                    let mut end = cmd_start;
                    while end < rest.len() && !matches!(rest[end].as_str(), ";" | "+") {
                        end += 1;
                    }
                    if cmd_start >= end {
                        out.ununderstood = true;
                        out.mark_unknown("`find -exec` without a command");
                    } else {
                        let sub_raw = rest_raw.and_then(|rw| rw.get(cmd_start..end));
                        analyze_words(&rest[cmd_start..end], sub_raw, false, false, depth + 1, out);
                    }
                    idx = end + 1;
                } else {
                    idx += 1;
                }
            }
        }
        sh if SHELLS.contains(&sh) => match shell_command(rest) {
            Some(inner) => {
                if rest_has_non_literal {
                    out.ununderstood = true;
                    out.mark_unknown(format!("a nested shell (`{sh}`) with dynamic arguments"));
                }
                analyze_raw_shell(inner, depth + 1, out);
            }
            None => {
                if !shell_stdin_verified {
                    out.ununderstood = true;
                    out.mark_unknown(format!("a nested shell (`{sh}`) without `-c`"));
                }
            }
        },
        "cmd" => match extract_cmd_payload(rest) {
            Some((_, payload)) => {
                if rest_has_non_literal {
                    out.ununderstood = true;
                    out.mark_unknown("a nested shell (`cmd`) with dynamic arguments");
                }
                analyze_windows_shell_depth(&payload, depth + 1, true, out);
            }
            None => {
                out.ununderstood = true;
                out.mark_unknown("a nested shell (`cmd`) without `/c`");
            }
        },
        "powershell" | "pwsh" => {
            if rest.iter().any(|a| is_ps_encoded_flag(a)) {
                out.ununderstood = true;
                out.mark_unknown("an encoded PowerShell command");
                return;
            }
            let flag = rest.iter().position(|a| is_ps_command_flag(a));
            match flag {
                Some(idx) if idx + 1 < rest.len() && rest[idx + 1] != "-" => {
                    if plain_args_literal[idx + 1..].iter().any(|&lit| !lit) {
                        out.ununderstood = true;
                        out.mark_unknown(format!(
                            "a nested shell (`{base}`) with dynamic arguments"
                        ));
                    }
                    analyze_windows_shell_depth(&rest[idx + 1..].join(" "), depth + 1, false, out);
                }
                _ => {
                    out.ununderstood = true;
                    out.mark_unknown(format!("a nested shell (`{base}`) without `-Command`"));
                }
            }
        }
        "wsl" => {
            out.ununderstood = true;
            out.mark_unknown("a nested shell (`wsl`)");
            if let Some(pos) = rest
                .iter()
                .position(|a| matches!(a.as_str(), "-e" | "--exec" | "--"))
                && pos + 1 < rest.len()
            {
                analyze_raw_shell(&rest[pos + 1..].join(" "), depth + 1, out);
            }
        }
        _ => {}
    }
}

fn is_safe_git_config_override(spec: &str) -> bool {
    let Some((raw_key, raw_val)) = spec.split_once('=') else {
        return false;
    };
    let key = raw_key.trim().to_ascii_lowercase();
    let val = raw_val.trim();
    if key.starts_with("pager.") {
        return val.eq_ignore_ascii_case("false") || val == "0";
    }
    key.starts_with("color.")
        || key.starts_with("advice.")
        || key.starts_with("status.")
        || key.starts_with("format.")
        || key.starts_with("i18n.")
        || key.starts_with("column.")
        || matches!(
            key.as_str(),
            "user.name"
                | "user.email"
                | "core.quotepath"
                | "core.abbrev"
                | "diff.algorithm"
                | "diff.renames"
                | "diff.noprefix"
                | "diff.colormoved"
                | "log.date"
                | "log.decorate"
                | "branch.sort"
                | "tag.sort"
        )
}

fn git_unknown_subcommand_reason(args: &[String], literal: &[bool]) -> Option<&'static str> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--config-env"
            || arg.starts_with("--config-env=")
            || arg == "--exec-path"
            || arg.starts_with("--exec-path=")
        {
            return Some(
                "a `git` flag (`--config-env` / `--exec-path`) that can redirect commands",
            );
        }
        if arg == "-c" {
            let Some(spec) = args.get(i + 1) else {
                return Some("an incomplete `git -c` override");
            };
            if literal.get(i + 1).copied() != Some(true) || !is_safe_git_config_override(spec) {
                return Some("a `git -c` override that can alias or run commands");
            }
            i += 2;
            continue;
        }
        if let Some(spec) = arg.strip_prefix("-c") {
            if literal.get(i).copied() != Some(true) || !is_safe_git_config_override(spec) {
                return Some("a `git -c` override that can alias or run commands");
            }
            i += 1;
            continue;
        }
        if matches!(
            arg,
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        if literal.get(i).copied() == Some(false) {
            return Some("a non-literal `git` subcommand");
        }
        return None;
    }
    None
}

pub fn walk_commands<T>(
    command: &str,
    check: &mut impl FnMut(&str, &[&str]) -> Option<T>,
) -> Option<T> {
    walk_raw_shell(command, 0, check)
}

fn walk_raw_shell<T>(
    command: &str,
    depth: usize,
    check: &mut impl FnMut(&str, &[&str]) -> Option<T>,
) -> Option<T> {
    if depth > WALK_SHELL_DEPTH {
        return None;
    }
    if let Some(hit) = walk_script(&parse(command), depth, check) {
        return Some(hit);
    }
    if cfg!(windows)
        && let Ok(script) = crate::powershell::read_for_rules(command)
    {
        for cmd in script.commands {
            let words: Vec<String> = std::iter::once(cmd.program)
                .chain(cmd.args.into_iter().map(|a| a.text))
                .collect();
            if let Some(hit) = walk_words(&words, false, depth + 1, check) {
                return Some(hit);
            }
        }
    }
    None
}

fn walk_script<T>(
    script: &Script,
    depth: usize,
    check: &mut impl FnMut(&str, &[&str]) -> Option<T>,
) -> Option<T> {
    if depth > WALK_SHELL_DEPTH {
        return None;
    }
    let fed: Vec<usize> = script
        .0
        .iter()
        .filter(|item| reads_script_from_stdin(&item.command))
        .map(|item| item.pipeline)
        .collect();
    script.0.iter().find_map(|item| match &item.command {
        Command::Subshell(inner) => walk_script(inner, depth + 1, check),
        Command::Simple(simple) => walk_simple(simple, fed.contains(&item.pipeline), depth, check),
    })
}

fn walk_simple<T>(
    simple: &Simple,
    fed: bool,
    depth: usize,
    check: &mut impl FnMut(&str, &[&str]) -> Option<T>,
) -> Option<T> {
    let all = simple
        .words
        .iter()
        .chain(&simple.writes)
        .chain(&simple.stdin)
        .chain(&simple.other);
    if let Some(hit) = all
        .flat_map(Word::subs)
        .find_map(|sub| walk_script(sub, depth + 1, check))
    {
        return Some(hit);
    }
    if fed
        && let Some(hit) = simple
            .stdin
            .iter()
            .find_map(|body| walk_raw_shell(&walk_word_text(body), depth + 1, check))
    {
        return Some(hit);
    }
    let words: Vec<String> = simple.words.iter().map(walk_word_text).collect();
    walk_words(&words, fed, depth, check)
}

fn walk_words<T>(
    words: &[String],
    fed: bool,
    depth: usize,
    check: &mut impl FnMut(&str, &[&str]) -> Option<T>,
) -> Option<T> {
    if depth > WALK_SHELL_DEPTH {
        return None;
    }
    let start = program_start(words);
    if let Some(env_pos) = words[..start]
        .iter()
        .rposition(|word| prefix_name(word) == Some("env"))
    {
        let (_, options) = env_options(&words[env_pos + 1..]);
        if let Some((_, split)) = options.iter().rfind(|(flag, _)| *flag == 'S')
            && let Some(hit) = walk_raw_shell(split, depth + 1, check)
        {
            return Some(hit);
        }
    }
    let (program, rest) = words.get(start..)?.split_first()?;
    let refs: Vec<&str> = rest.iter().map(String::as_str).collect();
    if let Some(hit) = check(program, &refs) {
        return Some(hit);
    }
    let base = base_name(program);
    if fed && matches!(base.as_str(), "echo" | "printf") {
        let joined = rest.join(" ");
        if let Some(hit) = walk_raw_shell(&joined, depth + 1, check) {
            return Some(hit);
        }
    }
    match base.as_str() {
        "eval" => walk_raw_shell(&rest.join(" "), depth + 1, check),
        "xargs" => {
            let (taken, _) = xargs_options(rest);
            walk_words(&rest[taken..], false, depth + 1, check)
        }
        sh if SHELLS.contains(&sh) => {
            shell_command(rest).and_then(|inner| walk_raw_shell(inner, depth + 1, check))
        }
        "cmd" => {
            let flag = rest
                .iter()
                .position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"))?;
            let tail = &rest[flag + 1..];
            (!tail.is_empty())
                .then(|| walk_raw_shell(&tail.join(" "), depth + 1, check))
                .flatten()
        }
        "powershell" | "pwsh" => {
            let flag = rest.iter().position(|a| {
                a.eq_ignore_ascii_case("-c")
                    || a.eq_ignore_ascii_case("-command")
                    || a.eq_ignore_ascii_case("/c")
                    || a.eq_ignore_ascii_case("/command")
            })?;
            let tail = &rest[flag + 1..];
            (!tail.is_empty())
                .then(|| walk_raw_shell(&tail.join(" "), depth + 1, check))
                .flatten()
        }
        _ => None,
    }
}

fn walk_word_text(word: &Word) -> String {
    word.parts
        .iter()
        .map(|part| match part {
            Part::Lit { text, .. } => text.clone(),
            Part::Tilde(user) => format!("~{user}"),
            Part::Var(name) => format!("${name}"),
            Part::Digits => "0".into(),
            Part::Opaque(_) | Part::Sub(_) => String::new(),
        })
        .collect()
}

pub fn base_name(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    // WHY: macOS finds `git` for `GIT` and `sh` for `ſh`; upper then lower case covers every such spelling.
    let name = name.to_uppercase().to_lowercase();
    let extensions: &[&str] = match cfg!(windows) {
        true => &[".exe", ".com", ".bat", ".cmd"],
        false => &[".exe", ".com"],
    };
    extensions
        .iter()
        .find_map(|ext| name.strip_suffix(ext))
        .map_or_else(|| name.clone(), str::to_string)
}

pub fn program_start(words: &[String]) -> usize {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        let assignment = word.split_once('=').is_some_and(|(name, _)| is_name(name));
        let after = i.checked_sub(1).and_then(|idx| prefix_name(&words[idx]));
        if let Some(taken) = prefix_name(word).and_then(|name| wrapper_args(name, &words[i + 1..]))
        {
            i += 1 + taken;
        } else if assignment || prefix_name(word).is_some() || KEYWORDS.contains(&word.as_str()) {
            i += 1;
        } else if (after, word.as_str()) == (Some("exec"), "-a") {
            i += 2;
        } else if word.starts_with('-') && after.is_some() {
            i += 1;
        } else {
            break;
        }
    }
    i.min(words.len())
}

pub fn wrapper_args(name: &str, args: &[String]) -> Option<usize> {
    let (valued, long): (_, &[(&str, char)]) = match name {
        "env" => {
            let (taken, options) = env_options(args);
            // WHY: a separate `-S` value starts the command.
            let split = (args[..taken].last())
                .is_some_and(|word| options.last() == Some(&('S', word.as_str())));
            return Some(taken - usize::from(split));
        }
        "timeout" | "gtimeout" => ("ks", &[("kill-after", 'k'), ("signal", 's')]),
        "nice" => ("n", &[("adjustment", 'n')]),
        "stdbuf" => ("ioe", &[("input", 'i'), ("output", 'o'), ("error", 'e')]),
        "sudo" => (
            "CDRTUghprtu",
            &[
                ("chdir", 'D'),
                ("chroot", 'R'),
                ("close-from", 'C'),
                ("command-timeout", 'T'),
                ("group", 'g'),
                ("host", 'h'),
                ("other-user", 'U'),
                ("prompt", 'p'),
                ("user", 'u'),
            ],
        ),
        _ => return None,
    };
    let duration = usize::from(name.ends_with("timeout"));
    Some(leading_options(args, valued, "", long, None).0 + duration)
}

pub fn env_options(args: &[String]) -> (usize, Vec<(char, &str)>) {
    let long = [("chdir", 'C'), ("split-string", 'S'), ("unset", 'u')];
    leading_options(args, "CSuP", "", &long, Some('S'))
}

pub fn xargs_options(args: &[String]) -> (usize, Vec<(char, &str)>) {
    let long = [
        ("replace", 'i'),
        ("arg-file", 'a'),
        ("delimiter", 'd'),
        ("max-args", 'n'),
        ("max-chars", 's'),
        ("max-procs", 'P'),
    ];
    leading_options(args, "EIJLPRSadns", "iel", &long, None)
}

pub fn leading_options<'a>(
    args: &'a [String],
    valued: &str,
    glued: &str,
    long: &[(&str, char)],
    last: Option<char>,
) -> (usize, Vec<(char, &'a str)>) {
    let mut found = Vec::new();
    let mut i = 0;
    while args.get(i).is_some_and(|arg| arg.starts_with('-')) {
        let (taken, option) = option_at(&args[i..], valued, glued, long);
        i += taken;
        found.extend(option);
        if option.is_some_and(|(flag, _)| Some(flag) == last) {
            break;
        }
    }
    (i, found)
}

pub fn all_options<'a>(
    args: &'a [String],
    valued: &str,
    glued: &str,
    long: &[(&str, char)],
) -> (Vec<(char, &'a str)>, Vec<&'a str>) {
    let (mut found, mut others) = (Vec::new(), Vec::new());
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            others.extend(args[i + 1..].iter().map(String::as_str));
            break;
        }
        if arg == "-" || !arg.starts_with('-') {
            others.push(arg.as_str());
            i += 1;
            continue;
        }
        let (taken, option) = option_at(&args[i..], valued, glued, long);
        i += taken;
        found.extend(option);
    }
    (found, others)
}

pub fn option_at<'a>(
    args: &'a [String],
    valued: &str,
    glued: &str,
    long: &[(&str, char)],
) -> (usize, Option<(char, &'a str)>) {
    let arg = args[0].trim_start_matches('-');
    let option = match args[0].starts_with("--") {
        true => {
            let (name, value) = arg
                .split_once('=')
                .map_or((arg, None), |(name, value)| (name, Some(value)));
            // WHY: GNU takes any start of a long option's name.
            let known = long
                .iter()
                .find(|(full, _)| !name.is_empty() && full.starts_with(name));
            known.map(|(_, flag)| (*flag, value))
        }
        false => (arg.char_indices())
            .find(|(_, c)| valued.contains(*c) || glued.contains(*c))
            .map(|(at, flag)| {
                (
                    flag,
                    Some(&arg[at + flag.len_utf8()..]).filter(|v| !v.is_empty()),
                )
            }),
    };
    let Some((flag, value)) = option else {
        return (1, None);
    };
    let next = args
        .get(1)
        .filter(|_| value.is_none() && valued.contains(flag));
    let value = value.or(next.map(String::as_str)).unwrap_or_default();
    (1 + usize::from(next.is_some()), Some((flag, value)))
}

pub fn prefix_name(word: &str) -> Option<&'static str> {
    let name = (!word.contains('=')).then(|| base_name(word))?;
    PREFIXES.into_iter().find(|prefix| *prefix == name)
}

pub fn is_command_flag(arg: &str) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c')
}

pub fn shell_command(args: &[String]) -> Option<&str> {
    let flag = args.iter().position(|arg| is_command_flag(arg))?;
    args[flag + 1..]
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str)
}

pub fn reads_script_from_stdin(command: &Command) -> bool {
    let Command::Simple(simple) = command else {
        return false;
    };
    let words: Vec<String> = simple
        .words
        .iter()
        .map(|w| w.literal().unwrap_or_default())
        .collect();
    let words = &words[program_start(&words)..];
    words.split_first().is_some_and(|(program, args)| {
        SHELLS.contains(&base_name(program).as_str())
            && args
                .iter()
                .all(|arg| arg.starts_with('-') && !is_command_flag(arg))
    })
}

pub fn command_base_name(program: &str) -> String {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let stripped = [".exe", ".com", ".bat", ".cmd"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext))
        .map(str::to_string);
    stripped.unwrap_or(name)
}

pub fn git_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut i = 0;
    while let Some(&arg) = args.get(i) {
        if arg == "--" {
            return args.get(i + 1).copied();
        }
        if !arg.starts_with('-') {
            return Some(arg);
        }
        if matches!(
            arg,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--config-env"
        ) {
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}
