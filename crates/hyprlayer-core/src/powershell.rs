//! WHY: codex on Windows runs the Lead's commands in PowerShell, whose ways to write can't be
//! listed, so this reads only an allowlist and refuses the rest. codex's `exec_command` may run
//! the same text under cmd and the hook sees only the text, so it must mean the same there too.

const READS: [(&str, &[&str]); 18] = [
    ("get-childitem", &["gci", "ls", "dir"]),
    ("get-content", &["gc", "cat", "type"]),
    ("get-item", &["gi"]),
    ("select-string", &["sls"]),
    ("test-path", &[]),
    ("resolve-path", &[]),
    ("measure-object", &["measure"]),
    ("sort-object", &["sort"]),
    ("select-object", &["select"]),
    ("where-object", &["where", "?"]),
    ("foreach-object", &["foreach"]),
    ("format-table", &["ft"]),
    ("format-list", &["fl"]),
    ("format-wide", &["fw"]),
    ("out-string", &[]),
    ("out-null", &[]),
    ("write-output", &["echo", "write"]),
    ("write-host", &[]),
];
const NATIVES: [&str; 4] = ["git", "gh", "rg", "cargo"];
const BLOCK_OPERATORS: [&str; 22] = [
    "-eq",
    "-ne",
    "-gt",
    "-ge",
    "-lt",
    "-le",
    "-like",
    "-notlike",
    "-match",
    "-notmatch",
    "-contains",
    "-notcontains",
    "-in",
    "-notin",
    "-not",
    "-and",
    "-or",
    "-ieq",
    "-ceq",
    "-ilike",
    "-clike",
    "-imatch",
];
const ALLOWED: &str = "the Lead's PowerShell runs only allowlisted read cmdlets, `git`, `gh`, \
`rg`, `cargo` and the checkout's scripts with literal arguments, and Set-Content, Add-Content, \
New-Item, Remove-Item, Copy-Item and Move-Item on literal paths in its own worktree or scratch";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    SetContent,
    AddContent,
    NewItem,
    Remove,
    Copy,
    Move,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    pub verb: Verb,
    pub path: String,
    pub destination: Option<String>,
    pub recurse: bool,
    pub directory: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Native(Vec<String>),
    Script(String),
    Write(Write),
}

#[derive(Debug, Clone)]
struct Word {
    text: String,
    quoted: bool,
    single: bool,
}

#[derive(Debug, Clone)]
enum Tok {
    Word(Word),
    Var(String),
    Block(Vec<Tok>),
    Comma,
    Pipe,
    End,
    Merge,
}

pub fn read(text: &str) -> Result<Vec<Step>, String> {
    plain(text)?;
    let (toks, ops) = lex(text)?;
    cmd_agrees(text, &ops)?;
    toks.split(|tok| matches!(tok, Tok::End))
        .filter(|statement| !statement.is_empty())
        .map(statement)
        .collect::<Result<Vec<_>, _>>()
        .map(|steps| steps.into_iter().flatten().collect())
}

fn refuse<T>(what: &str, instead: &str) -> Result<T, String> {
    Err(format!("{what}: {ALLOWED}, so {instead}"))
}

fn plain(text: &str) -> Result<(), String> {
    let bytes = text.as_bytes();
    let odd = bytes.iter().enumerate().any(|(i, &b)| match b {
        b' ' | b'\t' | b'\n' | 0x21..=0x7e => false,
        b'\r' => bytes.get(i + 1) != Some(&b'\n'),
        _ => true,
    });
    if odd {
        return refuse(
            "a non-ASCII character, lone carriage return or control character",
            "write the command in plain ASCII",
        );
    }
    let slashed = text.replace('/', "\\");
    match ["\\\\?\\", "\\??\\", "\\\\.\\"]
        .iter()
        .any(|prefix| slashed.contains(prefix))
    {
        true => refuse(
            "a `\\\\?\\`, `\\??\\` or `\\\\.\\` path",
            "name the file by its plain drive path",
        ),
        false => Ok(()),
    }
}

// WHY: `"` is cmd's only quote; each `|`, `>` or `&` cmd reads must be one PowerShell reads.
fn cmd_agrees(text: &str, ops: &[usize]) -> Result<(), String> {
    let mut quoted = false;
    for (i, b) in text.bytes().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            b'!' if pair(text, i, '!') => {
                return refuse(
                    "a `!name!` pair, which cmd may expand",
                    "put a space between the two `!`",
                );
            }
            b'^' if !quoted => {
                return refuse(
                    "an unquoted `^`, cmd's escape",
                    "put the argument in double quotes, as in `\"HEAD^\"`",
                );
            }
            b'%' if !quoted => {
                return refuse(
                    "an unquoted `%`, which cmd expands",
                    "put it in double quotes, as in `--format=\"%H\"`",
                );
            }
            b'%' => {
                if pair(text, i, '%') {
                    return refuse(
                        "a `%name%` pair, which cmd expands",
                        "write the value in place, or keep a space or other mark between \
placeholders, as in `--format=\"%h %s\"` or `\"%h %x09 %s\"`",
                    );
                }
            }
            b'|' | b'&' | b'<' | b'>' if !quoted && !ops.contains(&i) => {
                return refuse(
                    &format!("a `{}` that cmd reads as an operator", b as char),
                    "put it in double quotes",
                );
            }
            _ => {}
        }
    }
    Ok(())
}

// WHY: cmd expands `%name%` (and `!name!` when delayed expansion is on) inside quotes too.
fn pair(text: &str, at: usize, mark: char) -> bool {
    let name = text[at + 1..].split([mark, '"']).next().unwrap_or("");
    !name.is_empty() && !name.contains(' ') && text[at + 1 + name.len()..].starts_with(mark)
}

fn lex(text: &str) -> Result<(Vec<Tok>, Vec<usize>), String> {
    let b = text.as_bytes();
    let mut frames: Vec<Vec<Tok>> = vec![Vec::new()];
    let mut ops = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let tok = match b[i] {
            b' ' | b'\t' => {
                i += 1;
                continue;
            }
            b'\r' | b'\n' | b';' => {
                i += 1;
                Tok::End
            }
            b'|' if b.get(i + 1) == Some(&b'|') => {
                return refuse("`||`", "run one command per line");
            }
            b'|' => {
                ops.push(i);
                i += 1;
                Tok::Pipe
            }
            b',' => {
                i += 1;
                Tok::Comma
            }
            b'{' => {
                frames.push(Vec::new());
                i += 1;
                continue;
            }
            b'}' => {
                let block = frames.pop().filter(|_| !frames.is_empty());
                let Some(block) = block else {
                    return refuse("an unmatched `}`", "close each block it opens");
                };
                i += 1;
                Tok::Block(block)
            }
            b'2' if text[i..].starts_with("2>&1") => {
                ops.extend([i + 1, i + 2]);
                i += 4;
                Tok::Merge
            }
            c if c == b'>' || (b.get(i + 1) == Some(&b'>') && matches!(c, b'1'..=b'6' | b'*')) => {
                return refuse(
                    "a redirect",
                    "drop output with `| Out-Null`, merge errors with `2>&1`, and write files \
with Set-Content -Path <file> -Value <text>",
                );
            }
            b'<' => return refuse("`<`", "pass the file as an argument"),
            b'&' => return refuse("`&`", "run each program by name, one command per line"),
            b'#' => return refuse("a comment", "leave it out"),
            b'`' => return refuse("a backtick escape", "quote the argument instead"),
            b'@' => {
                return refuse(
                    "`@` (a splat, array, hashtable or here-string)",
                    "write each argument in place",
                );
            }
            b'(' | b')' => {
                return refuse(
                    "parentheses (a subexpression, grouping or method call)",
                    "pipe the output into an allowlisted cmdlet instead",
                );
            }
            b'[' => return refuse("a type literal", "use an allowlisted cmdlet instead"),
            b'$' => {
                let (var, end) = variable(text, i)?;
                i = end;
                Tok::Var(var)
            }
            _ => {
                let (word, end) = word(text, i)?;
                i = end;
                if word.text == "--%" && !word.quoted {
                    return refuse("`--%`", "write the arguments plainly");
                }
                Tok::Word(word)
            }
        };
        frames.last_mut().expect("the outer frame").push(tok);
    }
    match frames.pop() {
        Some(toks) if frames.is_empty() => Ok((toks, ops)),
        _ => refuse("an unclosed `{`", "close each block it opens"),
    }
}

fn variable(text: &str, start: usize) -> Result<(String, usize), String> {
    let b = text.as_bytes();
    let name_char = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let member = |at: usize| b[at] == b'.' && b.get(at + 1).is_some_and(u8::is_ascii_alphabetic);
    let mut end = start + 1;
    while end < b.len() && (name_char(b[end]) || member(end)) {
        end += 1;
    }
    let var = &text[start + 1..end];
    let opens = b.get(end).is_some_and(|c| b":{[(".contains(c));
    match var.is_empty() || opens {
        true => refuse("a variable", "write the value in place"),
        false => Ok((var.to_string(), end)),
    }
}

fn word(text: &str, start: usize) -> Result<(Word, usize), String> {
    let b = text.as_bytes();
    let mut out = Word {
        text: String::new(),
        quoted: false,
        single: false,
    };
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b',' | b'&' | b'<' | b'>' | b'}' => break,
            b'\'' => {
                out.quoted = true;
                out.single = true;
                i += 1;
                loop {
                    match b.get(i) {
                        None => return refuse("an unclosed `'`", "close the quote"),
                        Some(b'\'') if b.get(i + 1) == Some(&b'\'') => {
                            out.text.push('\'');
                            i += 2;
                        }
                        Some(b'\'') => {
                            i += 1;
                            break;
                        }
                        Some(b'"') => {
                            return refuse(
                                "a `\"` inside single quotes",
                                "quote that argument with double quotes",
                            );
                        }
                        Some(&c) => {
                            out.text.push(c as char);
                            i += 1;
                        }
                    }
                }
            }
            b'"' => {
                out.quoted = true;
                i += 1;
                loop {
                    match b.get(i) {
                        None => return refuse("an unclosed `\"`", "close the quote"),
                        Some(b'"') if b.get(i + 1) == Some(&b'"') => {
                            return refuse("a doubled `\"\"`", "leave the inner quotes out");
                        }
                        Some(b'"') => {
                            i += 1;
                            break;
                        }
                        Some(b'$') if matches!(b.get(i + 1), Some(b'"' | b' ' | b'\t')) => {
                            out.text.push('$');
                            i += 1;
                        }
                        Some(b'$') => {
                            return refuse("a variable in a string", "write the value in place");
                        }
                        Some(b'`') => {
                            return refuse("a backtick escape", "write the text plainly");
                        }
                        Some(&c) => {
                            out.text.push(c as char);
                            i += 1;
                        }
                    }
                }
            }
            b'$' if i > start && b.get(i + 1).is_none_or(|c| b" \t\r\n;|,&<>}".contains(c)) => {
                out.text.push('$');
                i += 1;
            }
            b'$' => return refuse("a variable", "write the value in place"),
            b'`' => return refuse("a backtick escape", "quote the argument instead"),
            b'#' => return refuse("a `#` in a word", "quote the argument"),
            b'(' | b')' | b'{' => {
                return refuse("a parenthesis or brace in a word", "quote the argument");
            }
            c => {
                out.text.push(c as char);
                i += 1;
            }
        }
    }
    Ok((out, i))
}

fn statement(toks: &[Tok]) -> Result<Vec<Step>, String> {
    toks.split(|tok| matches!(tok, Tok::Pipe))
        .enumerate()
        .map(|(at, element)| command(element, at))
        .filter_map(Result::transpose)
        .collect()
}

fn command(toks: &[Tok], at: usize) -> Result<Option<Step>, String> {
    let Some((first, args)) = toks.split_first() else {
        return refuse("an empty pipeline element", "remove the extra `|`");
    };
    let first = match first {
        Tok::Word(word) if !word.quoted => word,
        Tok::Word(_) => {
            return refuse(
                "a quoted command or literal value",
                "print text with Write-Output",
            );
        }
        Tok::Var(_) => return refuse("a variable", "write the value in place"),
        Tok::Block(_) => {
            return refuse(
                "a script block outside Where-Object or ForEach-Object",
                "run the command directly",
            );
        }
        _ => {
            return refuse(
                "an operator where a command belongs",
                "start with a command",
            );
        }
    };
    let name = first.text.to_ascii_lowercase();
    if let Some(cmdlet) = read_cmdlet(&name) {
        if at == 0 && name == "foreach" {
            return refuse("a `foreach` loop", "pipe into ForEach-Object");
        }
        return read_args(cmdlet, args).map(|()| None);
    }
    if let Some(verb) = write_verb(&name) {
        if at > 0 {
            return refuse(
                &format!("`{name}` reading the pipeline"),
                "pass -Path and -Value instead",
            );
        }
        return write(verb, args).map(|w| Some(Step::Write(w)));
    }
    let native = NATIVES.contains(&name.as_str());
    let script = name.contains(['\\', '/']) && name.ends_with(".ps1");
    if !native && !script {
        return refuse(
            &format!(
                "`{name}`, which isn't on the allowlist (full cmdlet names, no other aliases, \
programs or shells)"
            ),
            "use an allowlisted cmdlet or `git`, `gh`, `rg` or `cargo`",
        );
    }
    if at > 0 {
        return refuse(
            &format!("`{name}` reading the pipeline"),
            "pass its input as arguments",
        );
    }
    let words = native_args(&name, args)?;
    Ok(Some(match native {
        true => Step::Native(std::iter::once(name).chain(words).collect()),
        false => Step::Script(first.text.clone()),
    }))
}

fn read_cmdlet(name: &str) -> Option<&'static str> {
    READS
        .iter()
        .find(|(full, aliases)| *full == name || aliases.contains(&name))
        .map(|(full, _)| *full)
}

fn write_verb(name: &str) -> Option<Verb> {
    match name {
        "set-content" => Some(Verb::SetContent),
        "add-content" => Some(Verb::AddContent),
        "new-item" => Some(Verb::NewItem),
        "remove-item" => Some(Verb::Remove),
        "copy-item" => Some(Verb::Copy),
        "move-item" => Some(Verb::Move),
        _ => None,
    }
}

fn is_flag(tok: &Tok, name: &str) -> bool {
    matches!(tok, Tok::Word(w) if !w.quoted && w.text.eq_ignore_ascii_case(name))
}

fn read_args(cmdlet: &str, args: &[Tok]) -> Result<(), String> {
    if args.iter().any(|tok| matches!(tok, Tok::Var(_))) {
        return refuse("a variable", "write the value in place");
    }
    let blocks: Vec<&Vec<Tok>> = args
        .iter()
        .filter_map(|tok| match tok {
            Tok::Block(block) => Some(block),
            _ => None,
        })
        .collect();
    let rest = |flag: &str| {
        args.iter()
            .filter(|tok| !matches!(tok, Tok::Block(_) | Tok::Merge) && !is_flag(tok, flag))
            .count()
    };
    match (cmdlet, blocks.as_slice()) {
        ("foreach-object", [block]) if rest("-process") == 0 => block_reads(block),
        ("foreach-object", _) => refuse(
            "ForEach-Object without exactly one script block (a member name calls methods)",
            "write `ForEach-Object { $_.Name }`",
        ),
        ("where-object", []) => Ok(()),
        ("where-object", [block]) if rest("-filterscript") == 0 => block_reads(block),
        ("where-object", _) => refuse(
            "Where-Object with a script block and other arguments",
            "write `Where-Object { $_.Length -gt 0 }`",
        ),
        (_, []) => Ok(()),
        _ => refuse(
            &format!("a script block passed to {cmdlet}"),
            "pass property names instead",
        ),
    }
}

fn block_reads(block: &[Tok]) -> Result<(), String> {
    block.iter().try_for_each(|tok| match tok {
        Tok::Var(var) => {
            let name = var.split('.').next().unwrap_or("").to_ascii_lowercase();
            match name.as_str() {
                "_" | "psitem" => Ok(()),
                "true" | "false" | "null" if !var.contains('.') => Ok(()),
                _ => refuse(
                    &format!("`${var}` in a script block"),
                    "use only `$_` and its properties there",
                ),
            }
        }
        Tok::Word(word)
            if word.quoted
                || word.text.chars().all(|c| c.is_ascii_digit())
                || BLOCK_OPERATORS.contains(&word.text.to_ascii_lowercase().as_str()) =>
        {
            Ok(())
        }
        Tok::Comma => Ok(()),
        _ => refuse(
            "a command, statement or nested block inside a script block",
            "filter with `$_` properties and comparison operators only",
        ),
    })
}

fn native_args(name: &str, args: &[Tok]) -> Result<Vec<String>, String> {
    args.iter()
        .filter(|tok| !matches!(tok, Tok::Merge))
        .map(|tok| match tok {
            Tok::Word(word) if word.single => refuse(
                &format!("a single-quoted argument to `{name}`, which cmd reads differently"),
                "use double quotes",
            ),
            Tok::Word(word) => Ok(word.text.clone()),
            Tok::Comma => refuse(
                &format!("a comma in `{name}`'s arguments"),
                "quote the argument",
            ),
            Tok::Var(_) => refuse("a variable", "write the value in place"),
            _ => refuse(
                &format!("a script block passed to `{name}`"),
                "pass literal arguments",
            ),
        })
        .collect()
}

struct Spec {
    valued: &'static [&'static str],
    switches: &'static [&'static str],
    positional: &'static [&'static str],
}

fn spec(verb: Verb) -> Spec {
    match verb {
        Verb::SetContent | Verb::AddContent => Spec {
            valued: &["-path", "-literalpath", "-value", "-encoding"],
            switches: &["-force", "-nonewline"],
            positional: &["-path", "-value"],
        },
        Verb::NewItem => Spec {
            valued: &["-path", "-name", "-itemtype", "-value"],
            switches: &["-force"],
            positional: &["-path"],
        },
        Verb::Remove => Spec {
            valued: &["-path", "-literalpath"],
            switches: &["-recurse", "-force"],
            positional: &["-path"],
        },
        Verb::Copy => Spec {
            valued: &["-path", "-literalpath", "-destination"],
            switches: &["-force"],
            positional: &["-path", "-destination"],
        },
        Verb::Move => Spec {
            valued: &["-path", "-literalpath", "-destination"],
            switches: &["-force"],
            positional: &["-path", "-destination"],
        },
    }
}

fn write(verb: Verb, args: &[Tok]) -> Result<Write, String> {
    let spec = spec(verb);
    let form = "pass -Path <file> and -Value <text> (or -Destination), with full parameter names";
    let mut slots: Vec<(&'static str, String)> = Vec::new();
    let mut switches: Vec<&'static str> = Vec::new();
    let mut loose: Vec<String> = Vec::new();
    let mut toks = args.iter().filter(|tok| !matches!(tok, Tok::Merge));
    while let Some(tok) = toks.next() {
        let word = match tok {
            Tok::Word(word) => word,
            Tok::Comma => return refuse("a list of paths", "write one path per command"),
            Tok::Var(_) => return refuse("a variable", "write the value in place"),
            _ => return refuse("a script block in a write", "pass literal arguments"),
        };
        if word.quoted || !word.text.starts_with('-') {
            loose.push(word.text.clone());
            continue;
        }
        let param = word.text.to_ascii_lowercase();
        if let Some(name) = spec.valued.iter().find(|p| **p == param) {
            let Some(Tok::Word(value)) = toks.next() else {
                return refuse(&format!("`{param}` without a literal value"), form);
            };
            let slot = match *name {
                "-literalpath" => "-path",
                other => other,
            };
            slots.push((slot, value.text.clone()));
        } else if let Some(name) = spec.switches.iter().find(|p| **p == param) {
            switches.push(name);
        } else {
            return refuse(
                &format!("`{}`, a parameter the guard doesn't allow here", word.text),
                form,
            );
        }
    }
    let named: Vec<&str> = slots.iter().map(|(name, _)| *name).collect();
    let free: Vec<&'static str> = (spec.positional.iter())
        .filter(|slot| !named.contains(slot))
        .copied()
        .collect();
    if loose.len() > free.len() {
        return refuse(&format!("the extra argument `{}`", loose[free.len()]), form);
    }
    slots.extend(free.into_iter().zip(loose));
    let get = |name: &str| -> Result<Option<String>, String> {
        let mut found = slots.iter().filter(|(n, _)| *n == name);
        match (found.next(), found.next()) {
            (_, Some(_)) => refuse(&format!("`{name}` given twice"), form),
            (found, None) => Ok(found.map(|(_, v)| v.clone())),
        }
    };
    let Some(path) = get("-path")? else {
        return refuse("a write without -Path", form);
    };
    let path = match get("-name")? {
        Some(name) => format!("{}\\{name}", path.trim_end_matches(['\\', '/'])),
        None => path,
    };
    let directory = match get("-itemtype")?.map(|t| t.to_ascii_lowercase()).as_deref() {
        None | Some("file") => false,
        Some("directory") => true,
        Some(kind) => {
            return refuse(
                &format!("`-ItemType {kind}`"),
                "create only `-ItemType File` or `-ItemType Directory`",
            );
        }
    };
    let destination = get("-destination")?;
    if matches!(verb, Verb::Copy | Verb::Move) && destination.is_none() {
        return refuse(
            "a copy or move without -Destination",
            "name the destination",
        );
    }
    if std::iter::once(&path)
        .chain(&destination)
        .any(|p| p.contains(['*', '?', '[', ']']))
    {
        return refuse("a wildcard in a write's path", "name each file literally");
    }
    Ok(Write {
        verb,
        path,
        destination,
        recurse: switches.contains(&"-recurse"),
        directory,
    })
}

const RULE_SUB_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleArg {
    pub text: String,
    pub literal: bool,
    pub splittable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleCommand {
    pub program: String,
    pub args: Vec<RuleArg>,
    pub via_call_op: bool,
    pub quoted_program: bool,
    pub has_comma_split: bool,
    pub has_splat: bool,
    pub has_block_arg: bool,
    pub has_non_block_arg: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleScript {
    pub commands: Vec<RuleCommand>,
    pub has_writes: bool,
    pub has_assignments: bool,
    pub depth_exceeded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteKind {
    Unquoted,
    FullQuoted,
    PartialQuoted,
}

#[derive(Debug, Clone)]
struct RuleWord {
    text: String,
    quote_kind: QuoteKind,
    literal: bool,
    subs: Vec<RuleScript>,
}

#[derive(Debug, Clone)]
enum RuleTok {
    Word(RuleWord),
    HereString {
        text: String,
        literal: bool,
        subs: Vec<RuleScript>,
    },
    Var {
        name: String,
        subs: Vec<RuleScript>,
    },
    Value {
        subs: Vec<RuleScript>,
    },
    Splat(String),
    Sub {
        script: RuleScript,
        subs: Vec<RuleScript>,
    },
    Group {
        script: RuleScript,
        subs: Vec<RuleScript>,
    },
    ForeachHeader {
        script: RuleScript,
    },
    Block(RuleScript),
    CallOp,
    Eq,
    Comma,
    Pipe,
    End,
    Merge,
}

const SAFE_STATIC_TYPES: [&str; 24] = [
    "io.path",
    "string",
    "char",
    "math",
    "convert",
    "guid",
    "datetime",
    "datetimeoffset",
    "timespan",
    "version",
    "uri",
    "bitconverter",
    "array",
    "enum",
    "int",
    "int32",
    "int64",
    "double",
    "decimal",
    "boolean",
    "bool",
    "text.encoding",
    "text.regularexpressions.regex",
    "regex",
];

const SAFE_IO_FILE_READ_METHODS: [&str; 13] = [
    "exists",
    "readalltext",
    "readalllines",
    "readallbytes",
    "getattributes",
    "getcreationtime",
    "getcreationtimeutc",
    "getlastaccesstime",
    "getlastaccesstimeutc",
    "getlastwritetime",
    "getlastwritetimeutc",
    "openread",
    "opentext",
];

const SAFE_IO_DIR_READ_METHODS: [&str; 17] = [
    "exists",
    "getfiles",
    "getdirectories",
    "getfilesystementries",
    "enumeratefiles",
    "enumeratedirectories",
    "enumeratefilesystementries",
    "getcurrentdirectory",
    "getdirectoryroot",
    "getlogicaldrives",
    "getparent",
    "getcreationtime",
    "getcreationtimeutc",
    "getlastaccesstime",
    "getlastaccesstimeutc",
    "getlastwritetime",
    "getlastwritetimeutc",
];

const SAFE_ENV_METHODS: [&str; 12] = [
    "getenvironmentvariable",
    "getenvironmentvariables",
    "getfolderpath",
    "expandenvironmentvariables",
    "currentdirectory",
    "newline",
    "machinename",
    "username",
    "osversion",
    "processorcount",
    "commandline",
    "tickcount",
];

const SAFE_INSTANCE_METHODS: [&str; 22] = [
    "trim",
    "trimstart",
    "trimend",
    "tolower",
    "tolowerinvariant",
    "toupper",
    "toupperinvariant",
    "startswith",
    "endswith",
    "contains",
    "replace",
    "split",
    "substring",
    "indexof",
    "lastindexof",
    "tostring",
    "length",
    "count",
    "equals",
    "padleft",
    "padright",
    "join",
];

const PS_EXPR_OPERATORS: [&str; 48] = [
    "-eq",
    "-ne",
    "-gt",
    "-ge",
    "-lt",
    "-le",
    "-like",
    "-notlike",
    "-match",
    "-notmatch",
    "-contains",
    "-notcontains",
    "-in",
    "-notin",
    "-not",
    "-and",
    "-or",
    "-xor",
    "-is",
    "-isnot",
    "-as",
    "-band",
    "-bor",
    "-bxor",
    "-bnot",
    "-ieq",
    "-ine",
    "-igt",
    "-ige",
    "-ilt",
    "-ile",
    "-ilike",
    "-inotlike",
    "-imatch",
    "-inotmatch",
    "-ceq",
    "-cne",
    "-cgt",
    "-cge",
    "-clt",
    "-cle",
    "-clike",
    "-cnotlike",
    "-cmatch",
    "-cnotmatch",
    "-replace",
    "-split",
    "-join",
];

struct LexedRules {
    toks: Vec<RuleTok>,
    ops: Vec<usize>,
    skip_ranges: Vec<(usize, usize)>,
    has_writes: bool,
}

pub fn read_for_rules(text: &str) -> Result<RuleScript, String> {
    read_for_rules_depth(text, 0)
}

fn read_for_rules_depth(text: &str, depth: usize) -> Result<RuleScript, String> {
    if depth > RULE_SUB_DEPTH {
        return Ok(RuleScript {
            depth_exceeded: true,
            ..Default::default()
        });
    }
    rules_plain(text)?;
    let lexed = rules_lex(text, depth)?;
    rules_cmd_agrees(text, &lexed.ops, &lexed.skip_ranges)?;
    let mut out = RuleScript {
        has_writes: lexed.has_writes,
        ..Default::default()
    };
    for stmt in lexed.toks.split(|tok| matches!(tok, RuleTok::End)) {
        if stmt.is_empty() {
            continue;
        }
        rules_statement(stmt, &mut out)?;
    }
    Ok(out)
}

fn is_ps_unicode_syntax(c: char) -> bool {
    matches!(
        c,
        '\u{2013}'..='\u{2015}'
            | '\u{2018}'..='\u{201f}'
            | '\u{2032}'..='\u{2037}'
            | '\u{2212}'
    ) || (!c.is_ascii() && (c.is_whitespace() || c.is_control()))
}

fn rules_plain(text: &str) -> Result<(), String> {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let bad = match b {
            b' ' | b'\t' | b'\n' | 0x21..=0x7e => false,
            b'\r' => bytes.get(i + 1) != Some(&b'\n'),
            0x80..=0xff => false,
            _ => true,
        };
        if bad {
            return Err("a control character or lone carriage return".into());
        }
    }
    if text.chars().any(is_ps_unicode_syntax) {
        return Err("a Unicode quote, dash, or control character".into());
    }
    let slashed = text.replace('/', "\\");
    if ["\\\\?\\", "\\??\\", "\\\\.\\"]
        .iter()
        .any(|prefix| slashed.contains(prefix))
    {
        return Err("a Windows device path (`\\\\?\\`, `\\??\\`, or `\\\\.\\`)".into());
    }
    Ok(())
}

// WHY: Codex's `exec_command` may run the same text under cmd.exe, where `"` is the only quote
// and `%VAR%`, `!VAR!`, `^`, and unquoted operators are interpreted before PowerShell sees them.
fn rules_cmd_agrees(
    text: &str,
    ops: &[usize],
    skip_ranges: &[(usize, usize)],
) -> Result<(), String> {
    let mut quoted = false;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(&(_, end)) = skip_ranges.iter().find(|&&(s, e)| i >= s && i < e) {
            i = end;
            continue;
        }
        match bytes[i] {
            b'"' => quoted = !quoted,
            b'!' if pair(text, i, '!') => {
                return Err("a `!VAR!` expansion that cmd.exe may evaluate".into());
            }
            b'^' if !quoted => {
                return Err("an unquoted `^` escape that cmd.exe evaluates".into());
            }
            b'%' if !quoted => {
                return Err("an unquoted `%` that cmd.exe may expand".into());
            }
            b'%' if pair(text, i, '%') => {
                return Err("a `%VAR%` expansion that cmd.exe evaluates".into());
            }
            b'|' | b'&' | b'<' | b'>' if !quoted && !ops.contains(&i) => {
                return Err(format!(
                    "a `{}` that cmd.exe reads as an operator",
                    bytes[i] as char
                ));
            }
            _ => {}
        }
        i += 1;
    }
    Ok(())
}

fn is_ps_delim(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b',' | b'&' | b'<' | b'>'
    )
}

fn is_redirect_start(b: &[u8], i: usize) -> Option<(usize, bool, Vec<usize>)> {
    if b[i] == b'>' {
        let append = b.get(i + 1) == Some(&b'>');
        let mut ops = vec![i];
        let len = if append {
            ops.push(i + 1);
            2
        } else {
            1
        };
        return Some((len, true, ops));
    }
    if b[i] == b'<' && b.get(i + 1) != Some(&b'#') {
        return Some((1, false, vec![i]));
    }
    if matches!(b[i], b'1'..=b'6' | b'*') && b.get(i + 1) == Some(&b'>') {
        let append = b.get(i + 2) == Some(&b'>');
        let mut ops = vec![i + 1];
        let len = if append {
            ops.push(i + 2);
            3
        } else {
            2
        };
        return Some((len, true, ops));
    }
    None
}

fn is_stream_merge(b: &[u8], i: usize) -> Option<(usize, Vec<usize>)> {
    let valid_src = matches!(b[i], b'1'..=b'6' | b'*');
    if valid_src
        && b.get(i + 1) == Some(&b'>')
        && b.get(i + 2) == Some(&b'&')
        && b.get(i + 3).is_some_and(|c| matches!(c, b'1'..=b'6'))
        && b.get(i + 4).is_none_or(|&c| is_ps_delim(c))
    {
        return Some((4, vec![i + 1, i + 2]));
    }
    if b[i] == b'>'
        && b.get(i + 1) == Some(&b'&')
        && b.get(i + 2).is_some_and(|c| matches!(c, b'1'..=b'6'))
        && b.get(i + 3).is_none_or(|&c| is_ps_delim(c))
    {
        return Some((3, vec![i, i + 1]));
    }
    None
}

fn rules_lex(text: &str, depth: usize) -> Result<LexedRules, String> {
    let b = text.as_bytes();
    let mut toks = Vec::new();
    let mut ops = Vec::new();
    let mut skip_ranges = Vec::new();
    let mut has_writes = false;
    let mut i = 0;

    while i < b.len() {
        if matches!(b[i], b' ' | b'\t') {
            i += 1;
            continue;
        }
        if matches!(b[i], b'\r' | b'\n' | b';') {
            i += 1;
            toks.push(RuleTok::End);
            continue;
        }
        if b[i] == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'<' && b.get(i + 1) == Some(&b'#') {
            ops.push(i);
            let close = text[i + 2..]
                .find("#>")
                .ok_or_else(|| "an unclosed PowerShell block comment".to_string())?;
            let end_gt = i + 2 + close + 1;
            ops.push(end_gt);
            i = end_gt + 1;
            continue;
        }
        if b[i] == b'&' && b.get(i + 1) == Some(&b'&') {
            ops.extend([i, i + 1]);
            i += 2;
            toks.push(RuleTok::End);
            continue;
        }
        if b[i] == b'&' {
            ops.push(i);
            i += 1;
            let at_stmt_start = toks
                .last()
                .is_none_or(|t| matches!(t, RuleTok::End | RuleTok::Pipe | RuleTok::Eq));
            if at_stmt_start {
                toks.push(RuleTok::CallOp);
            } else {
                toks.push(RuleTok::End);
            }
            continue;
        }
        if b[i] == b'|' && b.get(i + 1) == Some(&b'|') {
            ops.extend([i, i + 1]);
            i += 2;
            toks.push(RuleTok::End);
            continue;
        }
        if b[i] == b'|' {
            ops.push(i);
            i += 1;
            toks.push(RuleTok::Pipe);
            continue;
        }
        if b[i] == b',' {
            i += 1;
            toks.push(RuleTok::Comma);
            continue;
        }
        if let Some((len, merge_ops)) = is_stream_merge(b, i) {
            ops.extend(merge_ops);
            i += len;
            toks.push(RuleTok::Merge);
            continue;
        }
        if let Some((len, is_write, redir_ops)) = is_redirect_start(b, i) {
            ops.extend(redir_ops);
            if is_write {
                has_writes = true;
            }
            i += len;
            while i < b.len() && matches!(b[i], b' ' | b'\t') {
                i += 1;
            }
            if i >= b.len() || matches!(b[i], b'\r' | b'\n' | b';' | b'|' | b'&') {
                return Err("a redirect without a target".into());
            }
            if b[i] == b'$' {
                if b.get(i + 1) == Some(&b'(') {
                    let (sub, end) = rules_subexpr(text, i, depth)?;
                    skip_ranges.push((i, end));
                    i = end;
                    toks.push(RuleTok::Sub {
                        script: sub,
                        subs: Vec::new(),
                    });
                } else {
                    let (_, end) = rules_var_name(text, i)?;
                    let (chain_subs, chain_end) =
                        rules_member_chain(text, end, depth, &mut skip_ranges)?;
                    i = chain_end;
                    for sub in chain_subs {
                        toks.push(RuleTok::Sub {
                            script: sub,
                            subs: Vec::new(),
                        });
                    }
                }
            } else {
                let (word, end) = rules_word(text, i, depth, &mut skip_ranges)?;
                i = end;
                for sub in word.subs {
                    toks.push(RuleTok::Sub {
                        script: sub,
                        subs: Vec::new(),
                    });
                }
            }
            continue;
        }
        if b[i] == b'`' {
            return Err("a backtick escape".into());
        }
        if b[i] == b')' || b[i] == b'}' || b[i] == b']' {
            return Err(format!("an unmatched `{}`", b[i] as char));
        }
        if b[i] == b'(' {
            let after_foreach = matches!(
                toks.last(),
                Some(RuleTok::Word(w))
                    if w.quote_kind == QuoteKind::Unquoted
                        && w.text.eq_ignore_ascii_case("foreach")
            );
            let close = rules_balanced(text, i + 1, b'(', b')', depth)?;
            let inner = &text[i + 1..close];
            let end = close + 1;
            skip_ranges.push((i, end));
            if after_foreach {
                let iter_script = parse_foreach_header(inner, depth + 1)?;
                i = end;
                toks.push(RuleTok::ForeachHeader {
                    script: iter_script,
                });
            } else {
                let script = read_for_rules_depth(inner, depth + 1)?;
                let (chain_subs, chain_end) =
                    rules_member_chain(text, end, depth, &mut skip_ranges)?;
                i = chain_end;
                toks.push(RuleTok::Group {
                    script,
                    subs: chain_subs,
                });
            }
            continue;
        }
        if b[i] == b'{' {
            let close = rules_balanced(text, i + 1, b'{', b'}', depth)?;
            let inner = &text[i + 1..close];
            let end = close + 1;
            skip_ranges.push((i, end));
            let script = read_for_rules_depth(inner, depth + 1)?;
            let (chain_subs, chain_end) = rules_member_chain(text, end, depth, &mut skip_ranges)?;
            i = chain_end;
            if chain_subs.is_empty() && chain_end == end {
                toks.push(RuleTok::Block(script));
            } else {
                toks.push(RuleTok::Group {
                    script,
                    subs: chain_subs,
                });
            }
            continue;
        }
        if b[i] == b'[' {
            let (subs, writes, end) = rules_type_expr(text, i, depth, &mut skip_ranges)?;
            has_writes |= writes;
            i = end;
            toks.push(RuleTok::Value { subs });
            continue;
        }
        if b[i] == b'@' {
            if b.get(i + 1) == Some(&b'(') {
                let close = rules_balanced(text, i + 2, b'(', b')', depth)?;
                let inner = &text[i + 2..close];
                let end = close + 1;
                skip_ranges.push((i, end));
                let script = read_for_rules_depth(inner, depth + 1)?;
                let (chain_subs, chain_end) =
                    rules_member_chain(text, end, depth, &mut skip_ranges)?;
                i = chain_end;
                toks.push(RuleTok::Group {
                    script,
                    subs: chain_subs,
                });
                continue;
            }
            if matches!(b.get(i + 1), Some(b'\'' | b'"')) {
                let (tok, end) = rules_herestring(text, i, depth)?;
                skip_ranges.push((i, end));
                i = end;
                toks.push(tok);
                continue;
            }
            if b.get(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
            {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
                    end += 1;
                }
                if b.get(end).is_none_or(|&c| is_ps_delim(c)) {
                    toks.push(RuleTok::Splat(text[start..end].to_string()));
                    i = end;
                    continue;
                }
            }
            return Err("`@` (a hashtable or malformed splat/here-string)".into());
        }
        if b[i] == b'$' {
            if b.get(i + 1) == Some(&b'(') {
                let (sub, end) = rules_subexpr(text, i, depth)?;
                skip_ranges.push((i, end));
                let (chain_subs, chain_end) =
                    rules_member_chain(text, end, depth, &mut skip_ranges)?;
                i = chain_end;
                toks.push(RuleTok::Sub {
                    script: sub,
                    subs: chain_subs,
                });
                continue;
            }
            let (var, end) = rules_var_name(text, i)?;
            let (chain_subs, chain_end) = rules_member_chain(text, end, depth, &mut skip_ranges)?;
            let has_chain = chain_end > end;
            i = chain_end;
            toks.push(RuleTok::Var {
                name: var,
                subs: chain_subs,
            });
            if !has_chain && b.get(i) == Some(&b'=') {
                i += 1;
                toks.push(RuleTok::Eq);
            }
            continue;
        }
        if b[i] == b'!' && b.get(i + 1).is_some_and(|&c| matches!(c, b'(' | b'$')) {
            i += 1;
            toks.push(RuleTok::Word(RuleWord {
                text: "!".into(),
                quote_kind: QuoteKind::Unquoted,
                literal: true,
                subs: Vec::new(),
            }));
            continue;
        }
        if b[i] == b'=' && b.get(i + 1).is_none_or(|&c| is_ps_delim(c)) {
            i += 1;
            toks.push(RuleTok::Eq);
            continue;
        }
        let at_stmt_start = toks
            .last()
            .is_none_or(|t| matches!(t, RuleTok::End | RuleTok::Pipe | RuleTok::Eq));
        if at_stmt_start
            && b[i] == b'.'
            && b.get(i + 1)
                .is_some_and(|&c| matches!(c, b' ' | b'\t' | b'"' | b'\'' | b'{' | b'(' | b'$'))
        {
            i += 1;
            toks.push(RuleTok::CallOp);
            continue;
        }
        let (word, end) = rules_word(text, i, depth, &mut skip_ranges)?;
        i = end;
        if word.quote_kind == QuoteKind::Unquoted && word.text == "--%" {
            return Err("the PowerShell `--%` stop-parsing token".into());
        }
        toks.push(RuleTok::Word(word));
    }

    Ok(LexedRules {
        toks,
        ops,
        skip_ranges,
        has_writes,
    })
}

fn rules_var_name(text: &str, start: usize) -> Result<(String, usize), String> {
    let b = text.as_bytes();
    let mut end = start + 1;
    if b.get(end) == Some(&b'?') {
        end += 1;
        if b.get(end)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            return Err("a dynamic variable expression".into());
        }
        return Ok(("?".into(), end));
    }
    if text[end..]
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("env:"))
    {
        end += 4;
        let name_start = end;
        while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
            end += 1;
        }
        if end == name_start {
            return Err("a malformed `$env:` variable".into());
        }
    } else {
        while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
            end += 1;
        }
        if end == start + 1 {
            return Err("a dynamic variable expression".into());
        }
    }
    if b.get(end).is_some_and(|c| matches!(c, b'{' | b'(')) {
        return Err("a dynamic variable expression".into());
    }
    if b.get(end) == Some(&b':') && b.get(end + 1) != Some(&b':') {
        return Err("a scoped or drive-qualified variable expression".into());
    }
    Ok((text[start + 1..end].to_string(), end))
}

fn rules_var(text: &str, start: usize) -> Result<(String, usize), String> {
    let (name, end) = rules_var_name(text, start)?;
    if text
        .as_bytes()
        .get(end)
        .is_some_and(|c| matches!(c, b':' | b'{' | b'[' | b'(' | b'.'))
    {
        return Err("a dynamic variable expression".into());
    }
    Ok((name, end))
}

fn rules_balanced(
    text: &str,
    start: usize,
    open: u8,
    close: u8,
    depth: usize,
) -> Result<usize, String> {
    if depth > RULE_SUB_DEPTH {
        return Err("shell nesting depth exceeded".into());
    }
    let b = text.as_bytes();
    let mut i = start;
    let mut nest = 1usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < b.len() {
        if in_single {
            if b[i] == b'\'' {
                if b.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            match b[i] {
                b'`' => return Err("a backtick escape inside a group".into()),
                b'"' => in_double = false,
                b'$' if b.get(i + 1) == Some(&b'(') => {
                    let close_sub = rules_balanced(text, i + 2, b'(', b')', depth + 1)?;
                    i = close_sub + 1;
                    continue;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        if b[i] == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'<' && b.get(i + 1) == Some(&b'#') {
            let end_comment = text[i + 2..]
                .find("#>")
                .ok_or_else(|| "an unclosed PowerShell block comment".to_string())?;
            i = i + 2 + end_comment + 2;
            continue;
        }
        if b[i] == b'@' && matches!(b.get(i + 1), Some(b'\'' | b'"')) {
            let (_, hs_end) = rules_herestring(text, i, depth + 1)?;
            i = hs_end;
            continue;
        }
        match b[i] {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'`' => return Err("a backtick escape inside a group".into()),
            c if c == open => nest += 1,
            c if c == close => {
                nest -= 1;
                if nest == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err(format!("an unclosed `{}`", open as char))
}

fn parse_foreach_header(inner: &str, depth: usize) -> Result<RuleScript, String> {
    let trimmed = inner.trim();
    if !trimmed.starts_with('$') {
        return Err("a malformed `foreach` header".into());
    }
    let (_, after_var) = rules_var_name(trimmed, 0)?;
    let rest = trimmed[after_var..].trim_start();
    let after_in = rest
        .get(..2)
        .filter(|kw| kw.eq_ignore_ascii_case("in"))
        .and_then(|_| rest.as_bytes().get(2).copied())
        .filter(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b'(' | b'@' | b'$'))
        .map(|_| rest[2..].trim_start())
        .ok_or_else(|| "a malformed `foreach` header".to_string())?;
    if after_in.is_empty() {
        return Err("a `foreach` header without a collection".into());
    }
    read_for_rules_depth(after_in, depth)
}

fn split_top_level_commas(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut paren = 0usize;
    let mut brace = 0usize;
    let mut bracket = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < b.len() {
        if in_single {
            if b[i] == b'\'' {
                if b.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b[i] == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b[i] {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b',' if paren == 0 && brace == 0 && bracket == 0 => {
                parts.push(text[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = text[start..].trim();
    if !tail.is_empty() || !parts.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_value_arg(arg: &str, depth: usize) -> Result<Vec<RuleScript>, String> {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        && !inner.contains('"')
        && !inner.replace("''", "").contains('\'')
    {
        return Ok(Vec::new());
    }
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        && !inner.contains('"')
    {
        let (_, subs) = scan_double_quoted_body(inner, depth)?;
        return Ok(subs);
    }
    Ok(vec![read_for_rules_depth(trimmed, depth)?])
}

fn parse_method_args(inner: &str, depth: usize) -> Result<Vec<RuleScript>, String> {
    let mut out = Vec::new();
    for arg in split_top_level_commas(inner) {
        out.extend(parse_value_arg(arg, depth)?);
    }
    Ok(out)
}

fn rules_member_chain(
    text: &str,
    start: usize,
    depth: usize,
    skip_ranges: &mut Vec<(usize, usize)>,
) -> Result<(Vec<RuleScript>, usize), String> {
    let b = text.as_bytes();
    let mut i = start;
    let mut subs = Vec::new();
    loop {
        if b.get(i) == Some(&b':') && b.get(i + 1) == Some(&b':') {
            return Err("a dynamic static-method call (`::`)".into());
        }
        if b.get(i) == Some(&b'+') && b.get(i + 1) == Some(&b'+')
            || b.get(i) == Some(&b'-') && b.get(i + 1) == Some(&b'-')
        {
            i += 2;
            continue;
        }
        if b.get(i) == Some(&b'.') {
            let name_start = i + 1;
            let mut name_end = name_start;
            while name_end < b.len() && (b[name_end].is_ascii_alphanumeric() || b[name_end] == b'_')
            {
                name_end += 1;
            }
            if name_end == name_start {
                return Err("a dynamic member access".into());
            }
            let member = &text[name_start..name_end];
            if b.get(name_end) == Some(&b'(') {
                let close = rules_balanced(text, name_end + 1, b'(', b')', depth)?;
                let arg_inner = &text[name_end + 1..close];
                skip_ranges.push((name_end, close + 1));
                let arg_subs = parse_method_args(arg_inner, depth + 1)?;
                subs.extend(arg_subs);
                if !SAFE_INSTANCE_METHODS.contains(&member.to_ascii_lowercase().as_str()) {
                    return Err(format!(
                        "a method call (`.{member}(...)`) that could run commands"
                    ));
                }
                i = close + 1;
                continue;
            }
            i = name_end;
            continue;
        }
        if b.get(i) == Some(&b'[') {
            let close = rules_balanced(text, i + 1, b'[', b']', depth)?;
            let idx_inner = text[i + 1..close].trim();
            skip_ranges.push((i, close + 1));
            if !idx_inner.is_empty() {
                subs.extend(parse_value_arg(idx_inner, depth + 1)?);
            }
            i = close + 1;
            continue;
        }
        break;
    }
    Ok((subs, i))
}

enum StaticCallSafety {
    SafeRead,
    SafeWrite,
    Unsafe,
}

fn static_call_safety(raw_type: &str, method: &str) -> StaticCallSafety {
    let lower_type = raw_type.trim().to_ascii_lowercase();
    let norm = lower_type.strip_prefix("system.").unwrap_or(&lower_type);
    if SAFE_STATIC_TYPES.contains(&norm) {
        return StaticCallSafety::SafeRead;
    }
    let lower_method = method.to_ascii_lowercase();
    match norm {
        "environment" if SAFE_ENV_METHODS.contains(&lower_method.as_str()) => {
            StaticCallSafety::SafeRead
        }
        "io.file" => {
            if SAFE_IO_FILE_READ_METHODS.contains(&lower_method.as_str()) {
                StaticCallSafety::SafeRead
            } else {
                StaticCallSafety::SafeWrite
            }
        }
        "io.directory" => {
            if SAFE_IO_DIR_READ_METHODS.contains(&lower_method.as_str()) {
                StaticCallSafety::SafeRead
            } else {
                StaticCallSafety::SafeWrite
            }
        }
        _ => StaticCallSafety::Unsafe,
    }
}

fn rules_type_expr(
    text: &str,
    start: usize,
    depth: usize,
    skip_ranges: &mut Vec<(usize, usize)>,
) -> Result<(Vec<RuleScript>, bool, usize), String> {
    let close = rules_balanced(text, start + 1, b'[', b']', depth)?;
    let type_name = text[start + 1..close].trim();
    if type_name.is_empty()
        || !type_name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'[' | b']' | b','))
    {
        return Err("a malformed type expression".into());
    }
    let b = text.as_bytes();
    let mut i = close + 1;
    let mut subs = Vec::new();
    let mut writes = false;
    if b.get(i) == Some(&b':') && b.get(i + 1) == Some(&b':') {
        let member_start = i + 2;
        let mut member_end = member_start;
        while member_end < b.len()
            && (b[member_end].is_ascii_alphanumeric() || b[member_end] == b'_')
        {
            member_end += 1;
        }
        if member_end == member_start {
            return Err("a dynamic static-member access".into());
        }
        let member = &text[member_start..member_end];
        if b.get(member_end) == Some(&b'(') {
            let arg_close = rules_balanced(text, member_end + 1, b'(', b')', depth)?;
            let arg_inner = &text[member_end + 1..arg_close];
            skip_ranges.push((member_end, arg_close + 1));
            let arg_subs = parse_method_args(arg_inner, depth + 1)?;
            subs.extend(arg_subs);
            match static_call_safety(type_name, member) {
                StaticCallSafety::SafeRead => {}
                StaticCallSafety::SafeWrite => writes = true,
                StaticCallSafety::Unsafe => {
                    return Err(format!(
                        "a static method call (`[{type_name}]::{member}(...)`) that could run commands"
                    ));
                }
            }
            i = arg_close + 1;
        } else {
            i = member_end;
        }
    }
    let (chain_subs, chain_end) = rules_member_chain(text, i, depth, skip_ranges)?;
    subs.extend(chain_subs);
    Ok((subs, writes, chain_end))
}

fn rules_subexpr(text: &str, start: usize, depth: usize) -> Result<(RuleScript, usize), String> {
    let close = rules_balanced(text, start + 2, b'(', b')', depth)?;
    let inner = &text[start + 2..close];
    let script = read_for_rules_depth(inner, depth + 1)?;
    Ok((script, close + 1))
}

fn rules_herestring(text: &str, start: usize, depth: usize) -> Result<(RuleTok, usize), String> {
    let b = text.as_bytes();
    let quote = b[start + 1];
    let mut i = start + 2;
    while i < b.len() && matches!(b[i], b' ' | b'\t') {
        i += 1;
    }
    if b.get(i) == Some(&b'\r') && b.get(i + 1) == Some(&b'\n') {
        i += 2;
    } else if b.get(i) == Some(&b'\n') {
        i += 1;
    } else {
        return Err("a malformed here-string".into());
    }
    let body_start = i;
    let mut body_end = None;
    let mut end = i;
    while i < b.len() {
        let line_start = i;
        while i < b.len() && b[i] != b'\n' {
            i += 1;
        }
        let line_end = if i > line_start && b[i - 1] == b'\r' {
            i - 1
        } else {
            i
        };
        let line = &b[line_start..line_end];
        if line.len() >= 2
            && line[0] == quote
            && line[1] == b'@'
            && (line.len() == 2 || is_ps_delim(line[2]))
        {
            body_end = Some(line_start);
            end = line_start + 2;
            break;
        }
        if i < b.len() {
            i += 1;
        }
    }
    let Some(body_end) = body_end else {
        return Err("an unclosed here-string".into());
    };
    let body = &text[body_start..body_end];
    if quote == b'\'' {
        return Ok((
            RuleTok::HereString {
                text: body.to_string(),
                literal: true,
                subs: Vec::new(),
            },
            end,
        ));
    }
    let (literal, subs) = scan_double_quoted_body(body, depth)?;
    Ok((
        RuleTok::HereString {
            text: body.to_string(),
            literal,
            subs,
        },
        end,
    ))
}

fn scan_double_quoted_body(body: &str, depth: usize) -> Result<(bool, Vec<RuleScript>), String> {
    let b = body.as_bytes();
    let mut literal = true;
    let mut subs = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'`' => return Err("a backtick escape in a double-quoted string".into()),
            b'$' => match b.get(i + 1) {
                None | Some(b'"' | b' ' | b'\t' | b'\r' | b'\n') => i += 1,
                Some(b'(') => {
                    literal = false;
                    let (sub, end) = rules_subexpr(body, i, depth)?;
                    subs.push(sub);
                    i = end;
                }
                Some(b'{') => return Err("a braced variable `${...}` inside a string".into()),
                _ => {
                    literal = false;
                    let (_, end) = rules_var(body, i)?;
                    i = end;
                }
            },
            _ => i += 1,
        }
    }
    Ok((literal, subs))
}

fn rules_word(
    text: &str,
    start: usize,
    depth: usize,
    skip_ranges: &mut Vec<(usize, usize)>,
) -> Result<(RuleWord, usize), String> {
    let b = text.as_bytes();
    let mut out = String::new();
    let mut literal = true;
    let mut subs = Vec::new();
    let mut segments = 0usize;
    let mut saw_quoted = false;
    let mut saw_unquoted = false;
    let mut i = start;

    while i < b.len() {
        if is_ps_delim(b[i]) {
            break;
        }
        match b[i] {
            b'\'' => {
                saw_quoted = true;
                segments += 1;
                i += 1;
                loop {
                    match b.get(i) {
                        None => return Err("an unclosed single quote".into()),
                        Some(b'\'') if b.get(i + 1) == Some(&b'\'') => {
                            out.push('\'');
                            i += 2;
                        }
                        Some(b'\'') => {
                            i += 1;
                            break;
                        }
                        Some(b'"') => return Err("a `\"` inside single quotes".into()),
                        Some(_) => {
                            let Some(ch) = text[i..].chars().next() else {
                                break;
                            };
                            out.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                }
            }
            b'"' => {
                saw_quoted = true;
                segments += 1;
                i += 1;
                let inner_start = i;
                let mut closed = false;
                while i < b.len() {
                    match b[i] {
                        b'"' if b.get(i + 1) == Some(&b'"') => {
                            return Err("a doubled `\"\"` inside a string".into());
                        }
                        b'"' => {
                            let inner = &text[inner_start..i];
                            let (lit, inner_subs) = scan_double_quoted_body(inner, depth)?;
                            if !lit {
                                literal = false;
                            }
                            subs.extend(inner_subs);
                            out.push_str(inner);
                            i += 1;
                            closed = true;
                            break;
                        }
                        b'`' => return Err("a backtick escape inside a string".into()),
                        b'$' if b.get(i + 1) == Some(&b'(') => {
                            let (_, end) = rules_subexpr(text, i, depth)?;
                            skip_ranges.push((i, end));
                            i = end;
                        }
                        _ => {
                            let Some(ch) = text[i..].chars().next() else {
                                break;
                            };
                            i += ch.len_utf8();
                        }
                    }
                }
                if !closed {
                    return Err("an unclosed double quote".into());
                }
            }
            b'`' => return Err("a backtick escape".into()),
            b'#' => return Err("a `#` inside an unquoted word".into()),
            b'(' | b')' => return Err("parentheses or grouping".into()),
            b'{' | b'}' => return Err("a script block".into()),
            b'[' | b']' => return Err("a type literal or bracket expression".into()),
            b'$' if b.get(i + 1) == Some(&b'(') => {
                saw_unquoted = true;
                literal = false;
                let (sub, end) = rules_subexpr(text, i, depth)?;
                skip_ranges.push((i, end));
                subs.push(sub);
                i = end;
            }
            b'$' if i > start && b.get(i + 1).is_none_or(|&c| is_ps_delim(c)) => {
                saw_unquoted = true;
                out.push('$');
                i += 1;
            }
            b'$' => {
                saw_unquoted = true;
                literal = false;
                let (var, end) = rules_var(text, i)?;
                out.push('$');
                out.push_str(&var);
                i = end;
            }
            c if !c.is_ascii() => return Err("a non-ASCII character outside quotes".into()),
            c => {
                saw_unquoted = true;
                out.push(c as char);
                i += 1;
            }
        }
    }

    let quote_kind = match (saw_quoted, saw_unquoted, segments) {
        (false, _, _) => QuoteKind::Unquoted,
        (true, false, 1) => QuoteKind::FullQuoted,
        _ => QuoteKind::PartialQuoted,
    };
    Ok((
        RuleWord {
            text: out,
            quote_kind,
            literal,
            subs,
        },
        i,
    ))
}

fn merge_sub_script(sub: RuleScript, out: &mut RuleScript) {
    out.commands.extend(sub.commands);
    out.has_writes |= sub.has_writes;
    out.has_assignments |= sub.has_assignments;
    out.depth_exceeded |= sub.depth_exceeded;
}

fn is_plain_numeric_literal(text: &str) -> bool {
    let s = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if s.is_empty() || !s.as_bytes()[0].is_ascii_digit() {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let base = ["kb", "mb", "gb", "tb", "pb"]
        .iter()
        .find_map(|suf| lower.strip_suffix(suf))
        .unwrap_or(&lower);
    if let Some(hex) = base.strip_prefix("0x") {
        return !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit());
    }
    base.bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'_'))
}

fn is_ps_expr_operator(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    PS_EXPR_OPERATORS.contains(&lower.as_str())
        || matches!(
            text,
            "!" | "+" | "-" | "*" | "/" | "%" | ".." | "++" | "--" | "-f"
        )
}

fn is_plain_value_tok(tok: &RuleTok) -> bool {
    match tok {
        RuleTok::Var { .. }
        | RuleTok::Value { .. }
        | RuleTok::Group { .. }
        | RuleTok::Sub { .. }
        | RuleTok::HereString { .. }
        | RuleTok::Comma => true,
        RuleTok::Word(w) => {
            w.quote_kind == QuoteKind::FullQuoted
                || (w.quote_kind == QuoteKind::Unquoted
                    && (is_plain_numeric_literal(&w.text) || is_ps_expr_operator(&w.text)))
        }
        _ => false,
    }
}

fn is_plain_value_expr(toks: &[RuleTok]) -> bool {
    if toks.is_empty() || !toks.iter().all(is_plain_value_tok) {
        return false;
    }
    if let [RuleTok::Word(w)] = toks
        && w.quote_kind == QuoteKind::FullQuoted
    {
        return false;
    }
    toks.iter().any(|t| {
        matches!(
            t,
            RuleTok::Var { .. }
                | RuleTok::Value { .. }
                | RuleTok::Group { .. }
                | RuleTok::Sub { .. }
                | RuleTok::HereString { .. }
                | RuleTok::Comma
        ) || matches!(
            t,
            RuleTok::Word(w)
                if w.quote_kind == QuoteKind::Unquoted
                    && (is_plain_numeric_literal(&w.text) || is_ps_expr_operator(&w.text))
        )
    })
}

fn collect_plain_value_expr(toks: &[RuleTok], out: &mut RuleScript) {
    for tok in toks {
        match tok {
            RuleTok::Word(w) => {
                for sub in &w.subs {
                    merge_sub_script(sub.clone(), out);
                }
            }
            RuleTok::HereString { subs, .. }
            | RuleTok::Var { subs, .. }
            | RuleTok::Value { subs } => {
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
            }
            RuleTok::Group { script, subs } | RuleTok::Sub { script, subs } => {
                merge_sub_script(script.clone(), out);
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
            }
            _ => {}
        }
    }
}

fn is_unquoted_kw(tok: &RuleTok, kw: &str) -> bool {
    matches!(
        tok,
        RuleTok::Word(w) if w.quote_kind == QuoteKind::Unquoted && w.text.eq_ignore_ascii_case(kw)
    )
}

fn try_rules_control_flow(stmt: &[RuleTok], out: &mut RuleScript) -> Result<bool, String> {
    let Some(first) = stmt.first() else {
        return Ok(false);
    };
    if is_unquoted_kw(first, "if") {
        let mut i = 0;
        let mut saw_else = false;
        while i < stmt.len() {
            if is_unquoted_kw(&stmt[i], "if") && i == 0
                || is_unquoted_kw(&stmt[i], "elseif") && i > 0 && !saw_else
            {
                let Some(RuleTok::Group { script: cond, subs }) = stmt.get(i + 1) else {
                    return Err("an `if`/`elseif` without a condition in parentheses".into());
                };
                let Some(RuleTok::Block(body)) = stmt.get(i + 2) else {
                    return Err("an `if`/`elseif` without a `{ ... }` body".into());
                };
                merge_sub_script(cond.clone(), out);
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
                merge_sub_script(body.clone(), out);
                i += 3;
            } else if is_unquoted_kw(&stmt[i], "else") && i > 0 && !saw_else {
                let Some(RuleTok::Block(body)) = stmt.get(i + 1) else {
                    return Err("an `else` without a `{ ... }` body".into());
                };
                merge_sub_script(body.clone(), out);
                saw_else = true;
                i += 2;
            } else {
                return Err("unexpected tokens after an `if` block".into());
            }
        }
        out.has_assignments = true;
        return Ok(true);
    }
    if is_unquoted_kw(first, "foreach")
        && let Some(RuleTok::ForeachHeader { script: iter }) = stmt.get(1)
    {
        let Some(RuleTok::Block(body)) = stmt.get(2) else {
            return Err("a `foreach` loop without a `{ ... }` body".into());
        };
        if stmt.len() != 3 {
            return Err("unexpected tokens after a `foreach` loop".into());
        }
        merge_sub_script(iter.clone(), out);
        merge_sub_script(body.clone(), out);
        out.has_assignments = true;
        return Ok(true);
    }
    if is_unquoted_kw(first, "while") || is_unquoted_kw(first, "for") {
        let Some(RuleTok::Group { script: cond, subs }) = stmt.get(1) else {
            return Err("a loop without a `( ... )` header".into());
        };
        let Some(RuleTok::Block(body)) = stmt.get(2) else {
            return Err("a loop without a `{ ... }` body".into());
        };
        if stmt.len() != 3 {
            return Err("unexpected tokens after a loop".into());
        }
        merge_sub_script(cond.clone(), out);
        for sub in subs {
            merge_sub_script(sub.clone(), out);
        }
        merge_sub_script(body.clone(), out);
        out.has_assignments = true;
        return Ok(true);
    }
    if is_unquoted_kw(first, "do") {
        let Some(RuleTok::Block(body)) = stmt.get(1) else {
            return Err("a `do` loop without a `{ ... }` body".into());
        };
        let cond_kw = stmt
            .get(2)
            .is_some_and(|t| is_unquoted_kw(t, "while") || is_unquoted_kw(t, "until"));
        let Some(RuleTok::Group { script: cond, subs }) = stmt.get(3) else {
            return Err("a `do` loop without `while`/`until (...)`".into());
        };
        if !cond_kw || stmt.len() != 4 {
            return Err("a malformed `do` loop".into());
        }
        merge_sub_script(body.clone(), out);
        merge_sub_script(cond.clone(), out);
        for sub in subs {
            merge_sub_script(sub.clone(), out);
        }
        out.has_assignments = true;
        return Ok(true);
    }
    if is_unquoted_kw(first, "try") {
        let Some(RuleTok::Block(body)) = stmt.get(1) else {
            return Err("a `try` without a `{ ... }` body".into());
        };
        merge_sub_script(body.clone(), out);
        let mut i = 2;
        while i < stmt.len() {
            if is_unquoted_kw(&stmt[i], "catch") {
                i += 1;
                while i < stmt.len() && matches!(stmt[i], RuleTok::Value { .. } | RuleTok::Comma) {
                    if let RuleTok::Value { subs } = &stmt[i] {
                        for sub in subs {
                            merge_sub_script(sub.clone(), out);
                        }
                    }
                    i += 1;
                }
                let Some(RuleTok::Block(catch_body)) = stmt.get(i) else {
                    return Err("a `catch` without a `{ ... }` body".into());
                };
                merge_sub_script(catch_body.clone(), out);
                i += 1;
            } else if is_unquoted_kw(&stmt[i], "finally") {
                let Some(RuleTok::Block(fin_body)) = stmt.get(i + 1) else {
                    return Err("a `finally` without a `{ ... }` body".into());
                };
                merge_sub_script(fin_body.clone(), out);
                i += 2;
                if i != stmt.len() {
                    return Err("unexpected tokens after `finally`".into());
                }
            } else {
                return Err("unexpected tokens in `try` block".into());
            }
        }
        out.has_assignments = true;
        return Ok(true);
    }
    Ok(false)
}

fn rules_statement(stmt: &[RuleTok], out: &mut RuleScript) -> Result<(), String> {
    if let [RuleTok::Var { subs, .. }, RuleTok::Eq, rhs @ ..] = stmt {
        if rhs.is_empty() {
            return Err("a variable assignment without a value".into());
        }
        for sub in subs {
            merge_sub_script(sub.clone(), out);
        }
        out.has_assignments = true;
        if let [RuleTok::Word(w)] = rhs
            && (w.quote_kind == QuoteKind::FullQuoted
                || (w.quote_kind == QuoteKind::Unquoted && is_plain_numeric_literal(&w.text)))
        {
            for sub in &w.subs {
                merge_sub_script(sub.clone(), out);
            }
            return Ok(());
        }
        if is_plain_value_expr(rhs) {
            collect_plain_value_expr(rhs, out);
            return Ok(());
        }
        return rules_pipeline(rhs, out);
    }
    if try_rules_control_flow(stmt, out)? {
        return Ok(());
    }
    rules_pipeline(stmt, out)
}

fn rules_pipeline(stmt: &[RuleTok], out: &mut RuleScript) -> Result<(), String> {
    for element in stmt.split(|tok| matches!(tok, RuleTok::Pipe)) {
        rules_command(element, out)?;
    }
    Ok(())
}

fn is_plain_drive_path(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/')
        && !text[2..].contains(':')
}

fn rules_command(toks: &[RuleTok], out: &mut RuleScript) -> Result<(), String> {
    let Some((first, mut rest)) = toks.split_first() else {
        return Err("an empty pipeline element".into());
    };
    let (via_call_op, head) = if matches!(first, RuleTok::CallOp) {
        let Some((cmd, tail)) = rest.split_first() else {
            return Err("`&` or `.` without a command".into());
        };
        rest = tail;
        (true, cmd)
    } else {
        (false, first)
    };

    if !via_call_op && is_plain_value_expr(toks) {
        collect_plain_value_expr(toks, out);
        out.has_assignments = true;
        return Ok(());
    }
    if let RuleTok::Block(inner) = head {
        if !rest.is_empty() {
            return Err("a script block with unexpected arguments".into());
        }
        merge_sub_script(inner.clone(), out);
        out.has_assignments = true;
        return Ok(());
    }

    let (program, quoted_program) = match head {
        RuleTok::HereString { .. } => return Err("a here-string as the command".into()),
        RuleTok::Var { subs, .. } => {
            for sub in subs {
                merge_sub_script(sub.clone(), out);
            }
            return Err("a variable as the command".into());
        }
        RuleTok::Value { subs } => {
            for sub in subs {
                merge_sub_script(sub.clone(), out);
            }
            return Err("a type expression as the command".into());
        }
        RuleTok::Sub { script, subs } => {
            merge_sub_script(script.clone(), out);
            for sub in subs {
                merge_sub_script(sub.clone(), out);
            }
            return Err("a subexpression as the command".into());
        }
        RuleTok::Group { script, subs } => {
            merge_sub_script(script.clone(), out);
            for sub in subs {
                merge_sub_script(sub.clone(), out);
            }
            return Err("a grouping expression as the command".into());
        }
        RuleTok::Splat(_) => return Err("a splatted variable as the command".into()),
        RuleTok::Word(w) => {
            for sub in &w.subs {
                merge_sub_script(sub.clone(), out);
            }
            if !w.literal {
                return Err("a dynamic expression in the command name".into());
            }
            match w.quote_kind {
                QuoteKind::PartialQuoted => return Err("quotes inside a command name".into()),
                QuoteKind::Unquoted => {
                    if w.text.contains('=') {
                        return Err("`=` inside a command name".into());
                    }
                    if w.text.contains(':') && !is_plain_drive_path(&w.text) {
                        return Err("a provider-qualified command name".into());
                    }
                    if w.text != "?" && w.text.contains(['*', '?']) {
                        return Err("a wildcard in a command name".into());
                    }
                    (w.text.clone(), false)
                }
                QuoteKind::FullQuoted => {
                    if w.text.is_empty() {
                        return Err("an empty quoted command name".into());
                    }
                    if w.text.contains(':') && !is_plain_drive_path(&w.text) {
                        return Err("a provider-qualified command name".into());
                    }
                    if w.text.contains(['*', '?', '[', ']']) {
                        return Err("a wildcard in a command name".into());
                    }
                    (w.text.clone(), true)
                }
            }
        }
        _ => return Err("an operator where a command belongs".into()),
    };

    let mut args = Vec::new();
    let mut has_comma_split = false;
    let mut has_splat = false;
    let mut has_block_arg = false;
    let mut has_non_block_arg = false;
    for tok in rest {
        match tok {
            RuleTok::Merge => {}
            RuleTok::Comma => has_comma_split = true,
            RuleTok::Word(w) => {
                for sub in &w.subs {
                    merge_sub_script(sub.clone(), out);
                }
                if !w.text.starts_with('-') {
                    has_non_block_arg = true;
                }
                args.push(RuleArg {
                    text: w.text.clone(),
                    literal: w.literal,
                    splittable: false,
                });
            }
            RuleTok::HereString {
                text,
                literal,
                subs,
            } => {
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
                has_non_block_arg = true;
                args.push(RuleArg {
                    text: text.clone(),
                    literal: *literal,
                    splittable: false,
                });
            }
            RuleTok::Var { name, subs, .. } => {
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
                has_non_block_arg = true;
                args.push(RuleArg {
                    text: format!("${name}"),
                    literal: false,
                    splittable: true,
                });
            }
            RuleTok::Value { subs } => {
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
                has_non_block_arg = true;
                args.push(RuleArg {
                    text: String::new(),
                    literal: false,
                    splittable: true,
                });
            }
            RuleTok::Splat(s) => {
                has_splat = true;
                has_non_block_arg = true;
                args.push(RuleArg {
                    text: format!("@{s}"),
                    literal: false,
                    splittable: true,
                });
            }
            RuleTok::Sub { script, subs } | RuleTok::Group { script, subs } => {
                merge_sub_script(script.clone(), out);
                for sub in subs {
                    merge_sub_script(sub.clone(), out);
                }
                has_non_block_arg = true;
                args.push(RuleArg {
                    text: String::new(),
                    literal: false,
                    splittable: true,
                });
            }
            RuleTok::Block(inner) => {
                has_block_arg = true;
                merge_sub_script(inner.clone(), out);
            }
            RuleTok::Eq => {
                has_non_block_arg = true;
                args.push(RuleArg {
                    text: "=".into(),
                    literal: true,
                    splittable: false,
                });
            }
            RuleTok::ForeachHeader { .. } | RuleTok::CallOp | RuleTok::Pipe | RuleTok::End => {
                return Err("an unexpected operator in arguments".into());
            }
        }
    }

    out.commands.push(RuleCommand {
        program,
        args,
        via_call_op,
        quoted_program,
        has_comma_split,
        has_splat,
        has_block_arg,
        has_non_block_arg,
    });
    Ok(())
}
