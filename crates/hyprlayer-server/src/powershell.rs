//! WHY: codex runs its shell commands through PowerShell on Windows, where bash rules misread them.

use crate::shell::{Command, Item, Part, Script, Simple, Word};

pub(crate) fn parse(text: &str) -> Script {
    let chars: Vec<char> = text.chars().collect();
    Ps {
        chars: &chars,
        pos: 0,
    }
    .script(None)
}

const SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
const DOUBLE_QUOTES: [char; 4] = ['"', '\u{201C}', '\u{201D}', '\u{201E}'];
const DASHES: [char; 4] = ['-', '\u{2013}', '\u{2014}', '\u{2015}'];
const CONTROL: [&str; 18] = [
    "if", "elseif", "else", "while", "for", "foreach", "switch", "do", "until", "try", "catch",
    "finally", "trap", "param", "begin", "process", "end", "clean",
];
const EXITS: [&str; 5] = ["return", "throw", "exit", "break", "continue"];
const DEFINES: [&str; 3] = ["function", "filter", "workflow"];
const UNREAD_KEYWORDS: [&str; 6] = [
    "class",
    "enum",
    "using",
    "configuration",
    "data",
    "dynamicparam",
];

const WRITE_METHODS: [&str; 21] = [
    "delete",
    "moveto",
    "copyto",
    "create",
    "createtext",
    "createsubdirectory",
    "appendtext",
    "open",
    "openwrite",
    "save",
    "writealltext",
    "writeallbytes",
    "writealllines",
    "appendalltext",
    "appendalllines",
    "downloadfile",
    "extracttodirectory",
    "createfromdirectory",
    "encrypt",
    "decrypt",
    "setaccesscontrol",
];
const PURE_TYPES: [&str; 22] = [
    "math",
    "string",
    "char",
    "int",
    "int32",
    "int64",
    "double",
    "decimal",
    "bool",
    "datetime",
    "timespan",
    "guid",
    "convert",
    "regex",
    "text.regularexpressions.regex",
    "text.encoding",
    "io.path",
    "environment",
    "uri",
    "version",
    "bitconverter",
    "console",
];
const PURE_OBJECTS: [&str; 6] = [
    "psobject",
    "pscustomobject",
    "collections.",
    "text.stringbuilder",
    "management.automation.psobject",
    "datetime",
];
const READ_VERBS: [&str; 23] = [
    "get",
    "select",
    "where",
    "sort",
    "measure",
    "format",
    "test",
    "resolve",
    "split",
    "join",
    "compare",
    "convertto",
    "convertfrom",
    "convert",
    "write",
    "group",
    "find",
    "search",
    "show",
    "read",
    "wait",
    "trace",
    "out",
];
const WRITE_VERBS: [&str; 75] = [
    "add",
    "approve",
    "assert",
    "backup",
    "block",
    "build",
    "checkpoint",
    "clear",
    "close",
    "complete",
    "compress",
    "confirm",
    "connect",
    "copy",
    "debug",
    "deny",
    "deploy",
    "disable",
    "disconnect",
    "dismount",
    "edit",
    "enable",
    "enter",
    "exit",
    "expand",
    "export",
    "grant",
    "hide",
    "import",
    "initialize",
    "install",
    "invoke",
    "limit",
    "lock",
    "merge",
    "mount",
    "move",
    "new",
    "open",
    "optimize",
    "ping",
    "pop",
    "protect",
    "publish",
    "push",
    "receive",
    "redo",
    "register",
    "remove",
    "rename",
    "repair",
    "request",
    "reset",
    "resize",
    "restart",
    "restore",
    "resume",
    "revoke",
    "save",
    "send",
    "set",
    "skip",
    "start",
    "step",
    "stop",
    "submit",
    "suspend",
    "switch",
    "sync",
    "unblock",
    "undo",
    "uninstall",
    "unlock",
    "update",
    "use",
];
const READ_MEMBERS: [&str; 5] = ["read", "get", "exists", "openread", "enumerate"];
const READS: [&str; 11] = [
    "start-sleep",
    "new-guid",
    "new-timespan",
    "new-temporaryfile",
    "clear-host",
    "add-member",
    "set-strictmode",
    "import-csv",
    "import-clixml",
    "import-powershelldatafile",
    "set-variable",
];
const ALIASES: [(&str, &str); 83] = [
    ("sc", "set-content"),
    ("ac", "add-content"),
    ("clc", "clear-content"),
    ("ni", "new-item"),
    ("mkdir", "new-item"),
    ("md", "new-item"),
    ("rm", "remove-item"),
    ("ri", "remove-item"),
    ("del", "remove-item"),
    ("erase", "remove-item"),
    ("rd", "remove-item"),
    ("rmdir", "remove-item"),
    ("cp", "copy-item"),
    ("cpi", "copy-item"),
    ("copy", "copy-item"),
    ("mv", "move-item"),
    ("mi", "move-item"),
    ("move", "move-item"),
    ("ren", "rename-item"),
    ("rni", "rename-item"),
    ("tee", "tee-object"),
    ("epcsv", "export-csv"),
    ("cd", "set-location"),
    ("chdir", "set-location"),
    ("sl", "set-location"),
    ("pushd", "push-location"),
    ("popd", "pop-location"),
    ("iwr", "invoke-webrequest"),
    ("irm", "invoke-restmethod"),
    ("iex", "invoke-expression"),
    ("icm", "invoke-command"),
    ("saps", "start-process"),
    ("start", "start-process"),
    ("%", "foreach-object"),
    ("foreach", "foreach-object"),
    ("?", "where-object"),
    ("where", "where-object"),
    ("gc", "get-content"),
    ("cat", "get-content"),
    ("type", "get-content"),
    ("echo", "write-output"),
    ("write", "write-output"),
    ("ls", "get-childitem"),
    ("dir", "get-childitem"),
    ("gci", "get-childitem"),
    ("sls", "select-string"),
    ("select", "select-object"),
    ("sort", "sort-object"),
    ("measure", "measure-object"),
    ("pwd", "get-location"),
    ("sal", "set-alias"),
    ("nal", "new-alias"),
    ("ndr", "new-psdrive"),
    ("mount", "new-psdrive"),
    ("si", "set-item"),
    ("cli", "clear-item"),
    ("sp", "set-itemproperty"),
    ("clp", "clear-itemproperty"),
    ("rp", "remove-itemproperty"),
    ("rnp", "rename-itemproperty"),
    ("cpp", "copy-itemproperty"),
    ("mp", "move-itemproperty"),
    ("ii", "invoke-item"),
    ("ipmo", "import-module"),
    ("sajb", "start-job"),
    ("sv", "set-variable"),
    ("set", "set-variable"),
    ("nv", "new-variable"),
    ("ihy", "invoke-history"),
    ("r", "invoke-history"),
    ("ipal", "import-alias"),
    ("nmo", "new-module"),
    ("nsn", "new-pssession"),
    ("etsn", "enter-pssession"),
    ("ipcsv", "import-csv"),
    ("gi", "get-item"),
    ("gl", "get-location"),
    ("rvpa", "resolve-path"),
    ("ft", "format-table"),
    ("fl", "format-list"),
    ("group", "group-object"),
    ("diff", "compare-object"),
    ("compare", "compare-object"),
];

const COMMON_VALUED: [&str; 10] = [
    "erroraction",
    "warningaction",
    "informationaction",
    "errorvariable",
    "warningvariable",
    "informationvariable",
    "outvariable",
    "outbuffer",
    "pipelinevariable",
    "progressaction",
];
const COMMON_SWITCHES: [&str; 5] = ["verbose", "debug", "whatif", "confirm", "usetransaction"];
const COMMON_ALIASES: [(&str, &str); 15] = [
    ("ea", "erroraction"),
    ("wa", "warningaction"),
    ("infa", "informationaction"),
    ("ev", "errorvariable"),
    ("wv", "warningvariable"),
    ("iv", "informationvariable"),
    ("ov", "outvariable"),
    ("ob", "outbuffer"),
    ("pv", "pipelinevariable"),
    ("proga", "progressaction"),
    ("vb", "verbose"),
    ("db", "debug"),
    ("wi", "whatif"),
    ("cf", "confirm"),
    ("usetx", "usetransaction"),
];
const LITERAL: [(&str, &str); 2] = [("pspath", "literalpath"), ("lp", "literalpath")];
const FILE_LITERAL: [(&str, &str); 3] = [
    ("path", "filepath"),
    ("pspath", "literalpath"),
    ("lp", "literalpath"),
];

#[derive(Clone, Copy, PartialEq)]
enum Missing {
    Refuse,
    Here,
    Nothing,
}

struct Spec {
    name: &'static str,
    params: &'static [&'static str],
    switches: &'static [&'static str],
    aliases: &'static [(&'static str, &'static str)],
    positional: &'static [&'static str],
    writes: &'static [&'static str],
    missing: Missing,
}

const CONTENT: [&str; 9] = [
    "path",
    "literalpath",
    "value",
    "filter",
    "include",
    "exclude",
    "credential",
    "encoding",
    "stream",
];
const ITEM: [&str; 7] = [
    "path",
    "literalpath",
    "filter",
    "include",
    "exclude",
    "credential",
    "stream",
];
const PATHS: [&str; 2] = ["path", "literalpath"];

const SPECS: [Spec; 17] = [
    Spec {
        name: "set-content",
        params: &CONTENT,
        switches: &["passthru", "force", "nonewline", "asbytestream"],
        aliases: &LITERAL,
        positional: &["path", "value"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "add-content",
        params: &CONTENT,
        switches: &["passthru", "force", "nonewline", "asbytestream"],
        aliases: &LITERAL,
        positional: &["path", "value"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "clear-content",
        params: &ITEM,
        switches: &["force"],
        aliases: &LITERAL,
        positional: &["path"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "out-file",
        params: &[
            "filepath",
            "literalpath",
            "encoding",
            "width",
            "inputobject",
        ],
        switches: &["append", "force", "noclobber", "nonewline"],
        aliases: &FILE_LITERAL,
        positional: &["filepath", "encoding"],
        writes: &["filepath", "literalpath"],
        missing: Missing::Refuse,
    },
    Spec {
        name: "tee-object",
        params: &[
            "filepath",
            "literalpath",
            "variable",
            "inputobject",
            "encoding",
        ],
        switches: &["append"],
        aliases: &FILE_LITERAL,
        positional: &["filepath"],
        writes: &["filepath", "literalpath"],
        missing: Missing::Nothing,
    },
    Spec {
        name: "new-item",
        params: &["path", "name", "itemtype", "value", "credential"],
        switches: &["force"],
        aliases: &[("type", "itemtype"), ("target", "value")],
        positional: &["path"],
        writes: &[],
        missing: Missing::Refuse,
    },
    Spec {
        name: "remove-item",
        params: &ITEM,
        switches: &["recurse", "force"],
        aliases: &LITERAL,
        positional: &["path", "filter"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "copy-item",
        params: &[
            "path",
            "literalpath",
            "destination",
            "filter",
            "include",
            "exclude",
            "credential",
            "tosession",
            "fromsession",
        ],
        switches: &["container", "force", "recurse", "passthru"],
        aliases: &LITERAL,
        positional: &["path", "destination"],
        writes: &["destination"],
        missing: Missing::Here,
    },
    Spec {
        name: "move-item",
        params: &[
            "path",
            "literalpath",
            "destination",
            "filter",
            "include",
            "exclude",
            "credential",
        ],
        switches: &["force", "passthru"],
        aliases: &LITERAL,
        positional: &["path", "destination"],
        writes: &["path", "literalpath", "destination"],
        missing: Missing::Refuse,
    },
    Spec {
        name: "rename-item",
        params: &["path", "literalpath", "newname", "credential"],
        switches: &["force", "passthru"],
        aliases: &LITERAL,
        positional: &["path", "newname"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "export-csv",
        params: &[
            "path",
            "literalpath",
            "inputobject",
            "delimiter",
            "encoding",
            "usequotes",
            "quotefields",
        ],
        switches: &[
            "append",
            "force",
            "noclobber",
            "notypeinformation",
            "includetypeinformation",
            "useculture",
        ],
        aliases: &[
            ("pspath", "literalpath"),
            ("lp", "literalpath"),
            ("nti", "notypeinformation"),
        ],
        positional: &["path", "delimiter"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "export-clixml",
        params: &["path", "literalpath", "depth", "inputobject", "encoding"],
        switches: &["force", "noclobber"],
        aliases: &LITERAL,
        positional: &["path"],
        writes: &PATHS,
        missing: Missing::Refuse,
    },
    Spec {
        name: "expand-archive",
        params: &["path", "literalpath", "destinationpath"],
        switches: &["force", "passthru"],
        aliases: &LITERAL,
        positional: &["path", "destinationpath"],
        writes: &["destinationpath"],
        missing: Missing::Here,
    },
    Spec {
        name: "compress-archive",
        params: &["path", "literalpath", "destinationpath", "compressionlevel"],
        switches: &["update", "force", "passthru"],
        aliases: &LITERAL,
        positional: &["path", "destinationpath"],
        writes: &["destinationpath"],
        missing: Missing::Refuse,
    },
    Spec {
        name: "start-transcript",
        params: &["path", "literalpath", "outputdirectory"],
        switches: &[
            "append",
            "force",
            "noclobber",
            "includeinvocationheader",
            "useminimalheader",
        ],
        aliases: &LITERAL,
        positional: &["path"],
        writes: &["path", "literalpath", "outputdirectory"],
        missing: Missing::Nothing,
    },
    Spec {
        name: "set-location",
        params: &["path", "literalpath", "stackname"],
        switches: &["passthru"],
        aliases: &LITERAL,
        positional: &["path"],
        writes: &[],
        missing: Missing::Nothing,
    },
    Spec {
        name: "push-location",
        params: &["path", "literalpath", "stackname"],
        switches: &["passthru"],
        aliases: &LITERAL,
        positional: &["path"],
        writes: &[],
        missing: Missing::Nothing,
    },
];

#[derive(Debug, Clone)]
enum Tok {
    Word(Word),
    Param {
        name: String,
        raw: String,
        value: Option<Word>,
    },
    Redirect(Option<Word>),
    Comma,
    Splat,
    Block(Script),
    Group {
        script: Script,
        adjacent: bool,
    },
    Call,
    Stop(Vec<Word>),
    Bad(String),
}

fn lit(text: &str) -> Word {
    Word {
        parts: vec![Part::Lit {
            text: text.into(),
            quoted: false,
        }],
        text: text.into(),
    }
}

fn unknown(text: &str) -> Word {
    Word {
        parts: vec![Part::Opaque(Script::default())],
        text: text.into(),
    }
}

fn nested(script: Script) -> Word {
    Word {
        parts: vec![Part::Sub(script)],
        text: String::new(),
    }
}

fn simple(simple: Simple) -> Command {
    Command::Simple(simple)
}

fn unreadable(what: String) -> Command {
    Command::Unreadable(what)
}

fn moved_somewhere() -> Command {
    simple(Simple {
        words: vec![lit("cd"), unknown("…")],
        ..Simple::default()
    })
}

fn after_blocks<'s>(scripts: impl IntoIterator<Item = &'s Script>) -> Vec<Command> {
    let scripts: Vec<&Script> = scripts.into_iter().collect();
    let assigned: Vec<Word> = scripts
        .iter()
        .flat_map(|script| &script.0)
        .filter_map(|item| match &item.command {
            Command::Simple(simple) => match simple.words.as_slice() {
                [word] => match word.parts.first() {
                    Some(Part::Lit {
                        text,
                        quoted: false,
                    }) if text.ends_with('=') && crate::shell::is_name(&text[..text.len() - 1]) => {
                        Some(Word {
                            parts: vec![
                                Part::Lit {
                                    text: text.clone(),
                                    quoted: false,
                                },
                                Part::Opaque(Script::default()),
                            ],
                            text: text.clone(),
                        })
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .collect();
    let moved = scripts.iter().any(|script| moves(script));
    (moved.then(moved_somewhere).into_iter())
        .chain(assigned.into_iter().map(|word| {
            simple(Simple {
                words: vec![word],
                ..Simple::default()
            })
        }))
        .collect()
}

fn moves(script: &Script) -> bool {
    script.0.iter().any(|item| match &item.command {
        Command::Simple(simple) => simple
            .words
            .first()
            .and_then(Word::literal)
            .is_some_and(|w| matches!(w.as_str(), "cd" | "pushd" | "popd")),
        _ => false,
    })
}

fn deferred(script: Script) -> Script {
    Script(
        std::iter::once(Item {
            command: moved_somewhere(),
            pipeline: usize::MAX,
            forked: false,
        })
        .chain(script.0)
        .collect(),
    )
}

fn home() -> Part {
    Part::Var(
        match cfg!(windows) {
            true => "USERPROFILE",
            false => "HOME",
        }
        .into(),
    )
}

fn env_name(name: &str) -> String {
    match cfg!(windows) {
        true => name.to_ascii_uppercase(),
        false => name.to_string(),
    }
}

fn ps_var(name: &str) -> Part {
    match name.to_ascii_lowercase().as_str() {
        "home" => home(),
        lower if lower.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
            Part::Var(format!("__ps_{lower}"))
        }
        _ => Part::Opaque(Script::default()),
    }
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

struct Ps<'a> {
    chars: &'a [char],
    pos: usize,
}

impl Ps<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn at(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.pos + ahead).copied()
    }

    fn text(&self, from: usize) -> String {
        self.chars[from..self.pos.min(self.chars.len())]
            .iter()
            .collect()
    }

    fn skip_space(&mut self, lines: bool) -> bool {
        let start = self.pos;
        loop {
            match (self.peek(), self.at(1)) {
                (Some(' ' | '\t' | '\r' | '\u{a0}'), _) => self.pos += 1,
                (Some('\n'), _) if lines => self.pos += 1,
                (Some('`'), Some('\n')) => self.pos += 2,
                (Some('`'), Some('\r')) if self.at(2) == Some('\n') => self.pos += 3,
                (Some('<'), Some('#')) => {
                    self.pos += 2;
                    while self.pos < self.chars.len()
                        && !(self.peek() == Some('#') && self.at(1) == Some('>'))
                    {
                        self.pos += 1;
                    }
                    self.pos = (self.pos + 2).min(self.chars.len());
                }
                (Some('#'), _) => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.pos += 1;
                    }
                }
                _ => return self.pos != start,
            }
        }
    }

    fn at_end(&self, close: Option<char>) -> bool {
        match self.peek() {
            None | Some('\n' | ';' | ')' | '}') => true,
            Some(c) => Some(c) == close,
        }
    }

    fn script(&mut self, close: Option<char>) -> Script {
        let mut items = Vec::new();
        let mut pipeline = 0;
        loop {
            self.skip_space(true);
            match (self.peek(), self.at(1)) {
                (None, _) => break,
                (Some(c), _) if Some(c) == close => {
                    self.pos += 1;
                    break;
                }
                (Some(';'), _) => self.pos += 1,
                (Some('&'), Some('&')) | (Some('|'), Some('|')) => self.pos += 2,
                (Some(')' | '}'), _) => {
                    self.pos += 1;
                    items.push(Item {
                        command: unreadable("an unmatched bracket".into()),
                        pipeline,
                        forked: false,
                    });
                }
                _ => {
                    let start = self.pos;
                    let commands = self.statement(close);
                    items.extend(commands.into_iter().map(|command| Item {
                        command,
                        pipeline,
                        forked: false,
                    }));
                    pipeline += 1;
                    if self.pos == start {
                        self.pos += 1;
                    }
                }
            }
        }
        Script(items)
    }

    fn keyword(&self) -> Option<String> {
        let word: String = self.chars[self.pos..]
            .iter()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        let next = self.chars.get(self.pos + word.len()).copied();
        let ends = next.is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '{' | ';'));
        (!word.is_empty() && ends).then(|| word.to_ascii_lowercase())
    }

    fn statement(&mut self, close: Option<char>) -> Vec<Command> {
        let keyword = self.keyword();
        let kw = keyword.as_deref().unwrap_or_default();
        if DEFINES.contains(&kw) {
            self.pos += kw.len();
            return vec![Command::Subshell(deferred(self.body(close)))];
        }
        if UNREAD_KEYWORDS.contains(&kw) {
            self.skip_statement(close);
            return vec![unreadable(format!("`{kw}`"))];
        }
        if CONTROL.contains(&kw) {
            self.pos += kw.len();
            return self.control(close);
        }
        if EXITS.contains(&kw) {
            self.pos += kw.len();
        }
        self.pipeline(close)
    }

    fn body(&mut self, close: Option<char>) -> Script {
        loop {
            self.skip_space(true);
            match self.peek() {
                Some('{') => {
                    self.pos += 1;
                    return self.script(Some('}'));
                }
                Some('(') => {
                    self.pos += 1;
                    let _ = self.script(Some(')'));
                }
                Some(c) if Some(c) != close => self.pos += 1,
                _ => {
                    return Script(vec![Item {
                        command: unreadable("a `function` without a body".into()),
                        pipeline: 0,
                        forked: false,
                    }]);
                }
            }
        }
    }

    fn skip_statement(&mut self, close: Option<char>) {
        while !self.at_end(close) {
            match self.peek() {
                Some('(') => {
                    self.pos += 1;
                    let _ = self.script(Some(')'));
                }
                Some('{') => {
                    self.pos += 1;
                    let _ = self.script(Some('}'));
                }
                _ => {
                    let _ = self.tokens(close);
                    if !self.at_end(close) {
                        self.pos += 1;
                    }
                }
            }
        }
    }

    fn control(&mut self, close: Option<char>) -> Vec<Command> {
        let mut parts = Vec::new();
        loop {
            self.skip_space(false);
            if self.at_end(close) {
                break;
            }
            match self.peek() {
                Some('(') => {
                    self.pos += 1;
                    parts.push(self.script(Some(')')));
                }
                Some('{') => {
                    self.pos += 1;
                    parts.push(self.script(Some('}')));
                }
                Some('|' | '&') => break,
                _ => {
                    let start = self.pos;
                    let tokens = self.tokens(close);
                    parts.extend(tokens.into_iter().filter_map(|tok| match tok {
                        Tok::Word(word) => Some(Script(vec![Item {
                            command: simple(Simple {
                                other: vec![word],
                                ..Simple::default()
                            }),
                            pipeline: 0,
                            forked: false,
                        }])),
                        Tok::Group { script, .. } | Tok::Block(script) => Some(script),
                        Tok::Redirect(Some(word)) => Some(Script(vec![Item {
                            command: simple(Simple {
                                writes: vec![word],
                                ..Simple::default()
                            }),
                            pipeline: 0,
                            forked: false,
                        }])),
                        Tok::Bad(what) => Some(Script(vec![Item {
                            command: unreadable(what),
                            pipeline: 0,
                            forked: false,
                        }])),
                        _ => None,
                    }));
                    if self.pos == start {
                        self.pos += 1;
                    }
                }
            }
        }
        let after = after_blocks(&parts);
        let body = simple(Simple {
            other: parts.into_iter().map(nested).collect(),
            ..Simple::default()
        });
        std::iter::once(body).chain(after).collect()
    }

    fn pipeline(&mut self, close: Option<char>) -> Vec<Command> {
        let mut commands = Vec::new();
        let mut index = 0;
        loop {
            self.skip_space(false);
            let assigned = match index {
                0 => self.assignment(close),
                _ => None,
            };
            match assigned {
                Some(assigned) => commands.extend(assigned),
                None => {
                    let tokens = self.tokens(close);
                    commands.extend(lower(tokens, index > 0));
                }
            }
            self.skip_space(false);
            match (self.peek(), self.at(1)) {
                (Some('|'), next) if next != Some('|') => {
                    self.pos += 1;
                    self.skip_space(true);
                    index += 1;
                }
                (Some('&'), next) if next != Some('&') => {
                    self.pos += 1;
                    return commands;
                }
                _ => return commands,
            }
        }
    }

    fn assignment(&mut self, close: Option<char>) -> Option<Vec<Command>> {
        let start = self.pos;
        while self.peek() == Some('[') {
            self.brackets();
            self.skip_space(false);
        }
        if self.peek() != Some('$') {
            self.pos = start;
            return None;
        }
        let target = self.assigned();
        self.skip_space(false);
        let op: String = self.chars[self.pos..].iter().take(3).collect();
        let len = ["??=", "+=", "-=", "*=", "/=", "%=", "="]
            .iter()
            .find(|op_| op.starts_with(**op_) && !op.starts_with("=="))
            .map(|op_| op_.chars().count());
        let Some(len) = len else {
            self.pos = start;
            return None;
        };
        self.pos += len;
        self.skip_space(false);
        let (mut commands, value) = match self.lone_value(close) {
            Some(value) => (Vec::new(), value),
            None => {
                let commands = self.pipeline(close);
                let value = match temp_file(&commands) {
                    true => Word {
                        parts: vec![
                            Part::Var("TEMP".into()),
                            Part::Lit {
                                text: std::path::MAIN_SEPARATOR.to_string(),
                                quoted: false,
                            },
                            Part::Opaque(Script::default()),
                        ],
                        text: "New-TemporaryFile".into(),
                    },
                    false => unknown("…"),
                };
                (commands, value)
            }
        };
        commands.push(match target {
            Assigned::Var(name) => simple(Simple {
                words: vec![Word {
                    parts: std::iter::once(Part::Lit {
                        text: format!("{name}="),
                        quoted: false,
                    })
                    .chain(value.parts)
                    .collect(),
                    text: value.text,
                }],
                ..Simple::default()
            }),
            Assigned::File(path) => simple(Simple {
                words: vec![lit("${…}")],
                targets: vec![path],
                ..Simple::default()
            }),
            Assigned::Code(drive) => unreadable(format!("an assignment to `{drive}:`")),
            Assigned::Other => simple(Simple::default()),
        });
        Some(commands)
    }

    fn brackets(&mut self) {
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                '[' => depth += 1,
                ']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn assigned(&mut self) -> Assigned {
        self.pos += 1;
        let target = match self.peek() {
            Some('{') => {
                self.pos += 1;
                let name: String = self.chars[self.pos..]
                    .iter()
                    .take_while(|c| **c != '}')
                    .collect();
                self.pos = (self.pos + name.chars().count() + 1).min(self.chars.len());
                braced_target(&name)
            }
            _ => {
                let from = self.pos;
                while self.peek().is_some_and(|c| is_ident(c) || c == ':') {
                    self.pos += 1;
                }
                let name = self.text(from);
                match name.split_once(':') {
                    Some((scope, var)) if scope.eq_ignore_ascii_case("env") => {
                        Assigned::Var(env_name(var))
                    }
                    Some((scope, var)) if SCOPES.contains(&scope.to_ascii_lowercase().as_str()) => {
                        var_target(var)
                    }
                    Some((drive, _)) => Assigned::Code(drive.to_string()),
                    None => var_target(&name),
                }
            }
        };
        match self.peek() {
            Some('.' | '[' | ',') => {
                while !self.at_end(None)
                    && !matches!(self.peek(), Some('=' | '+' | '-' | '*' | '/' | '%' | '?'))
                {
                    self.pos += 1;
                }
                Assigned::Other
            }
            _ => target,
        }
    }

    fn lone_value(&mut self, close: Option<char>) -> Option<Word> {
        let start = self.pos;
        let first = self.peek()?;
        let value = (SINGLE_QUOTES.contains(&first)
            || DOUBLE_QUOTES.contains(&first)
            || first == '$'
            || (first == '@'
                && self
                    .at(1)
                    .is_some_and(|c| SINGLE_QUOTES.contains(&c) || DOUBLE_QUOTES.contains(&c))))
        .then(|| self.word());
        self.skip_space(false);
        match value {
            Some(word) if self.at_end(close) && !word.parts.is_empty() => Some(word),
            _ => {
                self.pos = start;
                None
            }
        }
    }

    fn tokens(&mut self, close: Option<char>) -> Vec<Tok> {
        let mut tokens = Vec::new();
        loop {
            let spaced = self.skip_space(false);
            let adjacent = !spaced && !tokens.is_empty();
            let (Some(c), next) = (self.peek(), self.at(1)) else {
                break;
            };
            if Some(c) == close {
                break;
            }
            match (c, next) {
                ('\n' | ';' | ')' | '}' | '|', _) => break,
                ('&', Some('&')) => break,
                ('&', _) if tokens.is_empty() => {
                    self.pos += 1;
                    tokens.push(Tok::Call);
                }
                ('&', _) => break,
                ('.', Some(' ' | '\t' | '{' | '\'' | '"' | '$')) if tokens.is_empty() => {
                    self.pos += 1;
                    tokens.push(Tok::Call);
                }
                ('>', _) => tokens.push(self.redirect()),
                ('*' | '1'..='6', Some('>')) if !adjacent => tokens.push(self.redirect()),
                ('<', _) => {
                    self.pos += 1;
                    tokens.push(Tok::Bad("`<`".into()));
                }
                (',', _) => {
                    self.pos += 1;
                    tokens.push(Tok::Comma);
                }
                ('@', Some('(')) => {
                    self.pos += 2;
                    let script = self.script(Some(')'));
                    tokens.push(Tok::Group { script, adjacent });
                }
                ('@', Some('{')) => {
                    self.pos += 2;
                    tokens.push(Tok::Block(self.script(Some('}'))));
                }
                ('@', Some(n)) if is_ident(n) => {
                    self.pos += 1;
                    while self.peek().is_some_and(is_ident) {
                        self.pos += 1;
                    }
                    tokens.push(Tok::Splat);
                }
                ('(', _) => {
                    self.pos += 1;
                    let script = self.script(Some(')'));
                    tokens.push(Tok::Group { script, adjacent });
                }
                ('{', _) => {
                    self.pos += 1;
                    tokens.push(Tok::Block(self.script(Some('}'))));
                }
                ('-', Some('-')) if self.at(2) == Some('%') => {
                    self.pos += 3;
                    tokens.push(Tok::Stop(self.raw_rest()));
                    break;
                }
                (d, Some(n))
                    if DASHES.contains(&d) && (n.is_alphabetic() || n == '_' || n == '?') =>
                {
                    tokens.push(self.param());
                }
                _ => {
                    let start = self.pos;
                    let word = self.word();
                    if self.pos == start {
                        self.pos += 1;
                        continue;
                    }
                    tokens.push(Tok::Word(word));
                }
            }
        }
        tokens
    }

    fn raw_rest(&mut self) -> Vec<Word> {
        let from = self.pos;
        while self.peek().is_some_and(|c| !matches!(c, '\n' | '|')) {
            self.pos += 1;
        }
        self.text(from).split_whitespace().map(lit).collect()
    }

    fn redirect(&mut self) -> Tok {
        if self.peek() != Some('>') {
            self.pos += 1;
        }
        self.pos += 1;
        if self.peek() == Some('>') {
            self.pos += 1;
        }
        if self.peek() == Some('&') {
            self.pos += 1;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
            return Tok::Redirect(None);
        }
        self.skip_space(false);
        let from = self.pos;
        let word = self.word();
        let raw = self.text(from);
        match raw.to_ascii_lowercase().as_str() {
            "" => Tok::Bad("a redirect without a file".into()),
            "$null" | "nul" => Tok::Redirect(None),
            _ => Tok::Redirect(Some(word)),
        }
    }

    fn param(&mut self) -> Tok {
        let from = self.pos;
        self.pos += 1;
        while self
            .peek()
            .is_some_and(|c| is_ident(c) || c == '-' || c == '?')
        {
            self.pos += 1;
        }
        let raw = self.text(from);
        let name: String = raw.chars().skip(1).collect::<String>().to_lowercase();
        let value = match self.peek() {
            Some(':') => {
                self.pos += 1;
                self.skip_space(false);
                Some(self.value_word())
            }
            _ => None,
        };
        Tok::Param { name, raw, value }
    }

    fn value_word(&mut self) -> Word {
        match self.peek() {
            Some('(') => {
                self.pos += 1;
                nested(self.script(Some(')')))
            }
            Some('{') => {
                self.pos += 1;
                nested(self.script(Some('}')))
            }
            _ => self.word(),
        }
    }

    fn word(&mut self) -> Word {
        let from = self.pos;
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            match c {
                ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '(' | ')' | '{' | '}' | ',' | '>'
                | '<' => break,
                '`' => {
                    if matches!(self.at(1), Some('\n' | '\r') | None) {
                        break;
                    }
                    self.pos += 1;
                    let escaped = self.escape();
                    parts.push(escaped);
                }
                '@' if self.pos == from
                    && self.at(1).is_some_and(|q| {
                        SINGLE_QUOTES.contains(&q) || DOUBLE_QUOTES.contains(&q)
                    }) =>
                {
                    self.pos += 1;
                    parts.extend(self.here_string());
                }
                q if SINGLE_QUOTES.contains(&q) => {
                    self.pos += 1;
                    let text = self.single_quoted();
                    push_lit(&mut parts, &text);
                }
                q if DOUBLE_QUOTES.contains(&q) => {
                    self.pos += 1;
                    parts.extend(self.double_quoted(None));
                }
                '$' => parts.push(self.variable(true)),
                '~' if self.pos == from
                    && self
                        .at(1)
                        .is_none_or(|n| matches!(n, '\\' | '/' | ' ' | '\t' | ';' | ')')) =>
                {
                    self.pos += 1;
                    parts.push(home());
                }
                c => {
                    self.pos += 1;
                    push_lit(&mut parts, &c.to_string());
                }
            }
        }
        Word {
            parts,
            text: self.text(from),
        }
    }

    fn escape(&mut self) -> Part {
        let c = self.peek().unwrap_or('`');
        self.pos += 1;
        let text = match c {
            'n' => "\n".to_string(),
            't' => "\t".to_string(),
            'r' => "\r".to_string(),
            '0' | 'u' => return Part::Opaque(Script::default()),
            c => c.to_string(),
        };
        Part::Lit {
            text,
            quoted: false,
        }
    }

    fn single_quoted(&mut self) -> String {
        let mut text = String::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            if SINGLE_QUOTES.contains(&c) {
                match self.peek() {
                    Some(n) if SINGLE_QUOTES.contains(&n) => {
                        self.pos += 1;
                        text.push(n);
                    }
                    _ => return text,
                }
            } else {
                text.push(c);
            }
        }
        text
    }

    fn double_quoted(&mut self, here: Option<()>) -> Vec<Part> {
        let mut parts = Vec::new();
        while let Some(c) = self.peek() {
            match c {
                q if DOUBLE_QUOTES.contains(&q) && here.is_some() => {
                    if self.at(1) == Some('@') && self.line_start() {
                        self.pos += 2;
                        return parts;
                    }
                    self.pos += 1;
                    push_lit(&mut parts, &q.to_string());
                }
                q if DOUBLE_QUOTES.contains(&q) => {
                    self.pos += 1;
                    match self.peek() {
                        Some(n) if DOUBLE_QUOTES.contains(&n) => {
                            self.pos += 1;
                            push_lit(&mut parts, &n.to_string());
                        }
                        _ => return parts,
                    }
                }
                '`' => {
                    self.pos += 1;
                    parts.push(self.escape());
                }
                '$' => parts.push(self.variable(false)),
                c => {
                    self.pos += 1;
                    push_lit(&mut parts, &c.to_string());
                }
            }
        }
        parts
    }

    fn line_start(&self) -> bool {
        self.chars[..self.pos]
            .iter()
            .rev()
            .take_while(|c| **c != '\n')
            .all(|c| *c == ' ' || *c == '\t')
    }

    fn here_string(&mut self) -> Vec<Part> {
        let quote = self.peek().unwrap_or('"');
        self.pos += 1;
        while self.peek().is_some_and(|c| c != '\n') {
            self.pos += 1;
        }
        self.pos += 1;
        match SINGLE_QUOTES.contains(&quote) {
            true => {
                let from = self.pos;
                while self.pos < self.chars.len()
                    && !(SINGLE_QUOTES.contains(&self.chars[self.pos])
                        && self.at(1) == Some('@')
                        && self.line_start())
                {
                    self.pos += 1;
                }
                let text = self.text(from);
                self.pos = (self.pos + 2).min(self.chars.len());
                vec![Part::Lit {
                    text,
                    quoted: false,
                }]
            }
            false => self.double_quoted(Some(())),
        }
    }

    fn variable(&mut self, argument: bool) -> Part {
        self.pos += 1;
        let part = match self.peek() {
            Some('(') => {
                self.pos += 1;
                return Part::Sub(self.script(Some(')')));
            }
            Some('{') => {
                self.pos += 1;
                let name: String = self.chars[self.pos..]
                    .iter()
                    .take_while(|c| **c != '}')
                    .collect();
                self.pos = (self.pos + name.chars().count() + 1).min(self.chars.len());
                match name.split_once(':') {
                    Some((scope, var)) if scope.eq_ignore_ascii_case("env") => {
                        Part::Var(env_name(var))
                    }
                    Some((scope, var)) if SCOPES.contains(&scope.to_ascii_lowercase().as_str()) => {
                        ps_var(var)
                    }
                    Some(_) => Part::Opaque(Script::default()),
                    None => ps_var(&name),
                }
            }
            Some(c) if is_ident(c) => {
                let from = self.pos;
                while self.peek().is_some_and(is_ident) {
                    self.pos += 1;
                }
                if self.peek() == Some(':') && self.at(1).is_some_and(is_ident) {
                    self.pos += 1;
                    while self.peek().is_some_and(is_ident) {
                        self.pos += 1;
                    }
                }
                let name = self.text(from);
                match name.split_once(':') {
                    Some((scope, var)) if scope.eq_ignore_ascii_case("env") => {
                        Part::Var(env_name(var))
                    }
                    Some((scope, var)) if SCOPES.contains(&scope.to_ascii_lowercase().as_str()) => {
                        ps_var(var)
                    }
                    Some(_) => Part::Opaque(Script::default()),
                    None => ps_var(&name),
                }
            }
            Some('_' | '?' | '^' | '$') => {
                self.pos += 1;
                Part::Opaque(Script::default())
            }
            _ => {
                return Part::Lit {
                    text: "$".into(),
                    quoted: false,
                };
            }
        };
        match (argument, self.peek(), self.at(1)) {
            (true, Some('.'), Some(n)) if is_ident(n) || n == '$' || SINGLE_QUOTES.contains(&n) => {
                Part::Opaque(Script::default())
            }
            (true, Some('['), _) => Part::Opaque(Script::default()),
            _ => part,
        }
    }
}

const SCOPES: [&str; 6] = ["global", "script", "local", "private", "using", "variable"];

enum Assigned {
    Var(String),
    File(Word),
    Code(String),
    Other,
}

fn var_target(name: &str) -> Assigned {
    match ps_var(name) {
        Part::Var(var) => Assigned::Var(var),
        _ => Assigned::Other,
    }
}

fn braced_target(name: &str) -> Assigned {
    match name.split_once(':') {
        Some((scope, var)) if scope.eq_ignore_ascii_case("env") => Assigned::Var(env_name(var)),
        Some((scope, var)) if SCOPES.contains(&scope.to_ascii_lowercase().as_str()) => {
            var_target(var)
        }
        Some((drive, _)) if drive.chars().count() == 1 => Assigned::File(Word {
            parts: vec![Part::Lit {
                text: name.into(),
                quoted: true,
            }],
            text: name.into(),
        }),
        Some((drive, _)) => Assigned::Code(drive.into()),
        None => var_target(name),
    }
}

fn push_lit(parts: &mut Vec<Part>, add: &str) {
    match parts.last_mut() {
        Some(Part::Lit {
            text,
            quoted: false,
        }) => text.push_str(add),
        _ => parts.push(Part::Lit {
            text: add.into(),
            quoted: false,
        }),
    }
}

fn temp_file(commands: &[Command]) -> bool {
    matches!(commands, [Command::Simple(simple)]
        if simple.words.first().and_then(Word::literal).as_deref() == Some("new-temporaryfile"))
}

fn method_refusal(tokens: &[Tok]) -> Option<String> {
    tokens.windows(2).find_map(|pair| {
        let [Tok::Word(word), Tok::Group { adjacent: true, .. }] = pair else {
            return None;
        };
        let text = word.text.as_str();
        let (head, member) = match (text.rfind("::"), text.rfind('.')) {
            (Some(at), dot) if dot.is_none_or(|dot| dot < at) => (&text[..at], &text[at + 2..]),
            (_, Some(dot)) => (&text[..dot], &text[dot + 1..]),
            _ => return None,
        };
        let member = member
            .trim_matches(|c| SINGLE_QUOTES.contains(&c) || DOUBLE_QUOTES.contains(&c))
            .to_ascii_lowercase();
        if !member.chars().all(is_ident) || member.is_empty() {
            return Some(format!("`{text}(…)`, a method the guard can't name"));
        }
        if WRITE_METHODS.contains(&member.as_str()) {
            return Some(format!("`{text}(…)`"));
        }
        let reads = READ_MEMBERS.iter().any(|m| member.starts_with(m));
        let static_type = text.contains("::").then(|| type_name(head));
        static_type
            .filter(|ty| !PURE_TYPES.contains(&ty.as_str()) && !reads)
            .map(|_| format!("`{text}(…)`"))
    })
}

fn type_name(text: &str) -> String {
    let inner = text.trim().trim_start_matches('[').trim_end_matches(']');
    let lower = inner.to_ascii_lowercase();
    lower.strip_prefix("system.").unwrap_or(&lower).to_string()
}

fn lower(tokens: Vec<Tok>, piped: bool) -> Vec<Command> {
    if let Some(what) = method_refusal(&tokens) {
        return vec![unreadable(what)];
    }
    if let Some(what) = tokens.iter().find_map(|tok| match tok {
        Tok::Bad(what) => Some(what.clone()),
        _ => None,
    }) {
        return vec![unreadable(what)];
    }
    let (redirects, tokens): (Vec<Tok>, Vec<Tok>) = tokens
        .into_iter()
        .partition(|tok| matches!(tok, Tok::Redirect(_)));
    let writes: Vec<Word> = redirects
        .into_iter()
        .filter_map(|tok| match tok {
            Tok::Redirect(word) => word,
            _ => None,
        })
        .collect();
    let blocks: Vec<&Script> = tokens
        .iter()
        .filter_map(|tok| match tok {
            Tok::Group { script, .. } | Tok::Block(script) => Some(script),
            _ => None,
        })
        .collect();
    let after = after_blocks(blocks);
    let lowered = match tokens.first() {
        Some(Tok::Call) => call(&tokens[1..], writes, piped),
        Some(Tok::Word(word)) if is_command_name(word) => {
            command(word, &tokens[1..], writes, piped)
        }
        _ => expression(&tokens, writes),
    };
    lowered.into_iter().chain(after).collect()
}

fn is_command_name(word: &Word) -> bool {
    let first = word.text.chars().next();
    match first {
        None => false,
        Some(c) if c.is_ascii_digit() => false,
        Some('$' | '@' | '[' | '!' | '+') => false,
        Some(c) if SINGLE_QUOTES.contains(&c) || DOUBLE_QUOTES.contains(&c) => false,
        Some(_) => true,
    }
}

fn expression(tokens: &[Tok], writes: Vec<Word>) -> Vec<Command> {
    let other = tokens
        .iter()
        .filter_map(|tok| match tok {
            Tok::Word(word) => Some(word.clone()),
            Tok::Param { value, .. } => value.clone(),
            Tok::Group { script, .. } => Some(nested(script.clone())),
            Tok::Block(script) => Some(nested(deferred(script.clone()))),
            _ => None,
        })
        .collect();
    vec![simple(Simple {
        writes,
        other,
        ..Simple::default()
    })]
}

fn call(tokens: &[Tok], writes: Vec<Word>, piped: bool) -> Vec<Command> {
    match tokens.first() {
        Some(Tok::Word(word)) if word.literal().or_else(|| known_tail(word)).is_some() => {
            command(word, &tokens[1..], writes, piped)
        }
        Some(Tok::Block(script)) => vec![
            Command::Simple(Simple {
                writes,
                other: args_words(&tokens[1..]),
                ..Simple::default()
            }),
            Command::Subshell(script.clone()),
        ]
        .into_iter()
        .chain(after_blocks([script]))
        .collect(),
        _ => vec![unreadable("`&` on a command the guard can't name".into())],
    }
}

fn known_tail(word: &Word) -> Option<String> {
    match word.parts.last()? {
        Part::Lit { text, .. } => text.rfind(['\\', '/']).map(|at| text[at..].to_string()),
        _ => None,
    }
}

fn args_words(tokens: &[Tok]) -> Vec<Word> {
    tokens
        .iter()
        .filter_map(|tok| match tok {
            Tok::Word(word) => Some(word.clone()),
            Tok::Param { value, .. } => value.clone(),
            Tok::Group { script, .. } | Tok::Block(script) => Some(nested(script.clone())),
            _ => None,
        })
        .collect()
}

fn command_name(raw: &str) -> (String, bool) {
    let last = raw.rsplit(['\\', '/']).next().unwrap_or(raw).to_lowercase();
    let stripped = [".exe", ".com", ".cmd", ".bat"]
        .iter()
        .find_map(|ext| last.strip_suffix(ext))
        .map(str::to_string);
    let qualified_cmdlet = raw.contains('\\') && last.contains('-') && !raw.contains(':');
    let explicit = stripped.is_some() || (raw.contains(['\\', '/']) && !qualified_cmdlet);
    (stripped.unwrap_or(last), explicit)
}

fn canonical(name: &str, explicit: bool) -> String {
    match explicit {
        true => name.to_string(),
        false => ALIASES
            .iter()
            .find(|(alias, _)| *alias == name)
            .map_or_else(|| name.to_string(), |(_, cmdlet)| cmdlet.to_string()),
    }
}

fn command(name_word: &Word, args: &[Tok], writes: Vec<Word>, piped: bool) -> Vec<Command> {
    let Some(raw) = name_word.literal().or_else(|| known_tail(name_word)) else {
        return vec![unreadable(format!(
            "`{}`, a command the guard can't name",
            name_word.text
        ))];
    };
    let (name, explicit) = command_name(&raw);
    let cmdlet = canonical(&name, explicit);
    let mkdir = !explicit && matches!(name.as_str(), "mkdir" | "md");
    let other = args_words(args);
    let plain = |targets: Vec<Word>| {
        vec![simple(Simple {
            words: vec![Word {
                text: raw.clone(),
                ..lit(&cmdlet)
            }],
            writes: writes.clone(),
            other: other.clone(),
            targets,
            ..Simple::default()
        })]
    };
    let refused = |what: String| vec![unreadable(what)];
    if let Some(spec) = SPECS.iter().find(|spec| spec.name == cmdlet) {
        let bound = match bind(spec, &raw, args) {
            Ok(bound) => bound,
            Err(what) => return refused(what),
        };
        return match spec.name {
            "set-location" | "push-location" => {
                let to = match piped {
                    true => Some(unknown("…")),
                    false => bound
                        .get("path")
                        .or_else(|| bound.get("literalpath"))
                        .map(|words| words.first().cloned().unwrap_or_else(|| unknown("…"))),
                };
                let verb = match spec.name {
                    "set-location" => "cd",
                    _ => "pushd",
                };
                vec![simple(Simple {
                    words: std::iter::once(lit(verb))
                        .chain(Some(to.unwrap_or_else(|| unknown("…"))))
                        .collect(),
                    writes,
                    other,
                    ..Simple::default()
                })]
            }
            "new-item" => new_item(&bound, mkdir, piped).map_or_else(refused, |(targets, link)| {
                let mut commands = plain(targets);
                commands.extend(link);
                commands
            }),
            "copy-item" if bound.has("tosession") || bound.has("fromsession") => {
                refused(format!("`{raw}` to or from another computer"))
            }
            _ => {
                let mut targets: Vec<Word> = spec
                    .writes
                    .iter()
                    .flat_map(|param| {
                        bound
                            .get(param)
                            .into_iter()
                            .flatten()
                            .cloned()
                            .map(|word| match *param {
                                "literalpath" => literal(word),
                                "outputdirectory" => in_dir(word),
                                _ => word,
                            })
                    })
                    .collect();
                let sources = PATHS.iter().any(|param| bound.has(param));
                if spec.name == "move-item" && !bound.has("destination") {
                    targets.push(lit("."));
                }
                match (
                    spec.missing,
                    targets.is_empty() || (spec.name == "move-item" && !sources),
                ) {
                    (Missing::Refuse, true) => {
                        refused(format!("`{raw}` with its path from the pipeline"))
                    }
                    (Missing::Here, true) => plain(vec![lit(".")]),
                    _ => plain(targets),
                }
            }
        };
    }
    match cmdlet.as_str() {
        "pop-location" => vec![simple(Simple {
            words: vec![lit("popd")],
            writes,
            other,
            ..Simple::default()
        })],
        "invoke-expression" => match args {
            [Tok::Word(word)] => match word.literal() {
                Some(text) => std::iter::once(simple(Simple {
                    writes,
                    ..Simple::default()
                }))
                .chain(parse(&text).0.into_iter().map(|item| item.command))
                .collect(),
                None => refused(format!("`{raw}` on a string the guard can't know")),
            },
            _ => refused(format!("`{raw}` on a string the guard can't know")),
        },
        "invoke-command" | "measure-command" => {
            let remote = args.iter().any(|tok| {
                matches!(tok, Tok::Param { name, .. }
                    if ["computername", "session", "cn", "vmname", "vmid", "containerid", "hostname", "filepath"]
                        .iter()
                        .any(|p| p.starts_with(name.as_str()) && name.len() >= 2))
            });
            match remote {
                true => refused(format!("`{raw}` elsewhere")),
                false => plain(Vec::new()),
            }
        }
        "foreach-object" => {
            let member = args.iter().enumerate().find_map(|(i, tok)| match tok {
                Tok::Word(word) => {
                    let named = matches!(args.get(i.wrapping_sub(1)), Some(Tok::Param { name, .. }) if name != "membername" && !"membername".starts_with(name.as_str()));
                    (!named).then(|| word.literal().unwrap_or_else(|| "$".into()))
                }
                _ => None,
            });
            match member {
                Some(member)
                    if member.starts_with('$')
                        || WRITE_METHODS.contains(&member.to_ascii_lowercase().as_str()) =>
                {
                    refused(format!("`{raw} {member}`"))
                }
                _ => plain(Vec::new()),
            }
        }
        "new-object" => {
            let comobject = args.iter().any(|tok| matches!(tok, Tok::Param { name, .. } if "comobject".starts_with(name.as_str()) && name.len() >= 2));
            let ty = args.iter().find_map(|tok| match tok {
                Tok::Word(word) => word.literal(),
                _ => None,
            });
            let pure = ty.is_some_and(|ty| {
                let ty = type_name(&ty);
                PURE_OBJECTS.iter().any(|p| ty.starts_with(p))
            });
            match pure && !comobject {
                true => plain(Vec::new()),
                false => refused(format!("`{raw}`")),
            }
        }
        "invoke-webrequest" | "invoke-restmethod" | "curl" | "wget" => plain(downloads(args)),
        "powershell" | "pwsh" | "cmd" | "bash" | "sh" | "wsl" if piped && !runs_argument(args) => {
            refused(format!("`{raw}` reading its commands from the pipeline"))
        }
        _ if READS.contains(&cmdlet.as_str()) => plain(Vec::new()),
        _ if explicit => native(name_word, &name, args, writes),
        _ => match cmdlet.split_once('-').map(|(verb, _)| verb) {
            Some(verb) if READ_VERBS.contains(&verb) => plain(Vec::new()),
            Some(verb) if WRITE_VERBS.contains(&verb) => refused(format!("`{raw}`")),
            _ => native(name_word, &name, args, writes),
        },
    }
}

fn runs_argument(args: &[Tok]) -> bool {
    args.iter().any(|tok| match tok {
        Tok::Param { name, .. } => ["c", "command", "file", "f"].contains(&name.as_str()),
        Tok::Word(word) => word
            .literal()
            .is_some_and(|w| matches!(w.to_ascii_lowercase().as_str(), "/c" | "/k" | "-c")),
        _ => false,
    })
}

fn native(name_word: &Word, name: &str, args: &[Tok], writes: Vec<Word>) -> Vec<Command> {
    let mut blocks = Vec::new();
    let words = std::iter::once(Word {
        parts: vec![Part::Lit {
            text: name.into(),
            quoted: true,
        }],
        text: name_word.text.clone(),
    })
    .chain(args.iter().flat_map(|tok| match tok {
        Tok::Word(word) => vec![word.clone()],
        Tok::Param { raw, value, .. } => match value {
            Some(value) => vec![Word {
                parts: std::iter::once(Part::Lit {
                    text: format!("{raw}:"),
                    quoted: false,
                })
                .chain(value.parts.clone())
                .collect(),
                text: format!("{raw}:{}", value.text),
            }],
            None => vec![lit(raw)],
        },
        Tok::Group { script, .. } => vec![nested(script.clone())],
        Tok::Block(script) => {
            blocks.push(nested(deferred(script.clone())));
            vec![unknown("{…}")]
        }
        Tok::Stop(words) => words.clone(),
        Tok::Splat => vec![unknown("@…")],
        _ => Vec::new(),
    }))
    .collect();
    vec![simple(Simple {
        words,
        writes,
        other: blocks,
        ..Simple::default()
    })]
}

fn downloads(args: &[Tok]) -> Vec<Word> {
    let next = |i: usize| match args.get(i + 1) {
        Some(Tok::Word(word)) => word.clone(),
        _ => unknown("…"),
    };
    args.iter()
        .enumerate()
        .filter_map(|(i, tok)| match tok {
            Tok::Param { name, raw, value } => {
                let out = (name.len() >= 2 && "outfile".starts_with(name.as_str())) || raw == "-o";
                match (out, raw.as_str()) {
                    (true, _) => Some(value.clone().unwrap_or_else(|| next(i))),
                    (false, "-O") => Some(lit(".")),
                    _ => None,
                }
            }
            Tok::Word(word) => match word.literal().as_deref() {
                Some("--output") => Some(next(i)),
                Some(w) if w.starts_with("--output=") => Some(lit(&w["--output=".len()..])),
                Some("--remote-name" | "--remote-name-all") => Some(lit(".")),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn literal(word: Word) -> Word {
    Word {
        parts: word
            .parts
            .into_iter()
            .map(|part| match part {
                Part::Lit { text, .. } => Part::Lit { text, quoted: true },
                other => other,
            })
            .collect(),
        text: word.text,
    }
}

fn in_dir(dir: Word) -> Word {
    Word {
        parts: dir
            .parts
            .into_iter()
            .chain([
                Part::Lit {
                    text: std::path::MAIN_SEPARATOR.to_string(),
                    quoted: false,
                },
                Part::Opaque(Script::default()),
            ])
            .collect(),
        text: dir.text,
    }
}

fn joined(dir: &Word, name: &Word) -> Word {
    Word {
        parts: dir
            .parts
            .iter()
            .cloned()
            .chain([Part::Lit {
                text: std::path::MAIN_SEPARATOR.to_string(),
                quoted: false,
            }])
            .chain(name.parts.iter().cloned())
            .collect(),
        text: format!("{}\\{}", dir.text, name.text),
    }
}

fn new_item(
    bound: &Bound,
    mkdir: bool,
    piped: bool,
) -> Result<(Vec<Word>, Option<Command>), String> {
    let name = bound.get("name").and_then(|n| n.first());
    let paths = match (bound.get("path"), name) {
        (Some(paths), _) => paths.clone(),
        (None, Some(_)) if !piped => vec![lit(".")],
        _ => return Err("`New-Item` with its path from the pipeline".into()),
    };
    let targets: Vec<Word> = paths
        .iter()
        .map(|path| name.map_or_else(|| path.clone(), |name| joined(path, name)))
        .collect();
    let kind = bound.get("itemtype").and_then(|k| k.first()).map(|k| {
        k.literal()
            .unwrap_or_else(|| "?".into())
            .to_ascii_lowercase()
    });
    let link = match (kind.as_deref(), mkdir) {
        (Some("hardlink"), _) => {
            let target = bound
                .get("value")
                .and_then(|v| v.first())
                .cloned()
                .unwrap_or_else(|| unknown("…"));
            Some(simple(Simple {
                words: vec![lit("ln"), target, targets[0].clone()],
                ..Simple::default()
            }))
        }
        (Some(k), _) if !k.chars().all(|c| c.is_ascii_alphabetic()) => {
            return Err("`New-Item` of a type the guard can't know".into());
        }
        _ => None,
    };
    Ok((targets, link))
}

struct Bound(Vec<(&'static str, Vec<Word>)>);

impl Bound {
    fn get(&self, param: &str) -> Option<&Vec<Word>> {
        self.0.iter().find(|(p, _)| *p == param).map(|(_, v)| v)
    }

    fn has(&self, param: &str) -> bool {
        self.get(param).is_some()
    }
}

fn resolve_param(spec: &Spec, flag: &str) -> Option<(&'static str, bool)> {
    let valued = spec
        .params
        .iter()
        .chain(&COMMON_VALUED)
        .map(|p| (*p, false));
    let switches = spec
        .switches
        .iter()
        .chain(&COMMON_SWITCHES)
        .map(|p| (*p, true));
    let all: Vec<(&'static str, bool)> = valued.chain(switches).collect();
    let by_name = |name: &str| all.iter().find(|(p, _)| *p == name).copied();
    if let Some(found) = by_name(flag) {
        return Some(found);
    }
    if let Some((_, target)) = spec
        .aliases
        .iter()
        .chain(&COMMON_ALIASES)
        .find(|(a, _)| *a == flag)
    {
        return by_name(target);
    }
    let mut prefixed = all.iter().filter(|(p, _)| p.starts_with(flag));
    match (prefixed.next(), prefixed.next()) {
        (Some(found), None) => Some(*found),
        _ => None,
    }
}

fn bind(spec: &Spec, raw: &str, args: &[Tok]) -> Result<Bound, String> {
    let mut bound = Vec::new();
    let mut unnamed = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        match arg {
            Tok::Param {
                name,
                raw: flag,
                value,
            } => {
                let (param, switch) = resolve_param(spec, name)
                    .ok_or_else(|| format!("`{raw} {flag}`, a parameter the guard can't place"))?;
                if switch {
                    continue;
                }
                let values = match value {
                    Some(value) => vec![value.clone()],
                    None => values(None, &mut args)
                        .ok_or_else(|| format!("`{raw} {flag}` without its value"))?,
                };
                bound.push((param, values));
            }
            Tok::Splat => return Err(format!("`{raw}` with splatted parameters")),
            Tok::Stop(_) => return Err(format!("`{raw} --%`")),
            first => {
                let values = values(Some(first), &mut args)
                    .ok_or_else(|| format!("`{raw}` with an argument the guard can't place"))?;
                unnamed.push(values);
            }
        }
    }
    let mut free = (spec.positional.iter()).filter(|p| !bound.iter().any(|(b, _)| b == *p));
    let positional: Vec<(&'static str, Vec<Word>)> = unnamed
        .into_iter()
        .map(|values| {
            free.next()
                .map(|param| (*param, values))
                .ok_or_else(|| format!("`{raw}` with more arguments than it takes"))
        })
        .collect::<Result<_, _>>()?;
    bound.extend(positional);
    Ok(Bound(bound))
}

fn values<'t>(
    first: Option<&'t Tok>,
    args: &mut std::iter::Peekable<std::slice::Iter<'t, Tok>>,
) -> Option<Vec<Word>> {
    let as_value = |tok: &Tok| match tok {
        Tok::Word(word) => Some(word.clone()),
        Tok::Group { .. } | Tok::Block(_) => Some(unknown("(…)")),
        _ => None,
    };
    let first = match first {
        Some(tok) => tok,
        None => args.next()?,
    };
    let mut out = vec![as_value(first)?];
    while matches!(args.peek(), Some(Tok::Comma)) {
        args.next();
        out.push(as_value(args.next()?)?);
    }
    Some(out)
}
