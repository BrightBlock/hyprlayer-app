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
pub(crate) enum Verb {
    SetContent,
    AddContent,
    NewItem,
    Remove,
    Copy,
    Move,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Write {
    pub(crate) verb: Verb,
    pub(crate) path: String,
    pub(crate) destination: Option<String>,
    pub(crate) recurse: bool,
    pub(crate) directory: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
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

pub(crate) fn read(text: &str) -> Result<Vec<Step>, String> {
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
