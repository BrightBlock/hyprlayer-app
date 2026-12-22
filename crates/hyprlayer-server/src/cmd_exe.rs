use crate::shell::{Command, Item, Part, Script, Simple, Word};

const NO_WRITES: [&str; 22] = [
    "echo", "type", "dir", "set", "ver", "vol", "where", "findstr", "find", "more", "title", "cls",
    "prompt", "path", "setlocal", "endlocal", "exit", "color", "chcp", "pause", "verify", "tree",
];
const UNREAD: [&str; 7] = ["for", "if", "call", "goto", "start", "shift", "assoc"];

pub(crate) fn parse(text: &str) -> Script {
    let chars: Vec<char> = text.chars().collect();
    let mut items = Vec::new();
    let mut pipeline = 0;
    let mut segment = Vec::new();
    let mut quoted = false;
    let mut i = 0;
    let mut after_pipe = false;
    let mut end = |segment: &mut Vec<char>, pipeline: &mut usize, piped: bool| {
        let command = lower(segment);
        segment.clear();
        items.push(Item {
            command,
            pipeline: *pipeline,
            forked: piped || after_pipe,
        });
        after_pipe = piped;
        if !piped {
            *pipeline += 1;
        }
    };
    while let Some(&c) = chars.get(i) {
        match (c, chars.get(i + 1).copied()) {
            ('"', _) => {
                quoted = !quoted;
                segment.push(c);
            }
            ('^', Some(next)) if !quoted => {
                segment.extend(['^', next]);
                i += 1;
            }
            ('&' | '|', Some(n)) if !quoted && n == c => {
                end(&mut segment, &mut pipeline, false);
                i += 1;
            }
            ('&', _) if !quoted => end(&mut segment, &mut pipeline, false),
            ('|', _) if !quoted => end(&mut segment, &mut pipeline, true),
            ('\n', _) => end(&mut segment, &mut pipeline, false),
            ('(' | ')', _) if !quoted => {
                segment.clear();
                items.push(Item {
                    command: Command::Unreadable("a `cmd` group in parentheses".into()),
                    pipeline,
                    forked: true,
                });
                return Script(items);
            }
            _ => segment.push(c),
        }
        i += 1;
    }
    end(&mut segment, &mut pipeline, false);
    Script(items)
}

fn is_delimiter(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | ',' | ';' | '=')
}

enum Tok {
    Word(Word),
    Write(Word),
}

fn tokens(chars: &[char]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_delimiter(c) {
            i += 1;
            continue;
        }
        let redirect = match (c, chars.get(i + 1)) {
            ('>', _) => Some(1),
            ('0'..='9', Some('>')) => Some(2),
            ('<', _) => Some(1),
            _ => None,
        };
        if let Some(skip) = redirect {
            let input = c == '<';
            i += skip;
            if chars.get(i) == Some(&'>') {
                i += 1;
            }
            if chars.get(i) == Some(&'&') {
                i += 2;
                continue;
            }
            while chars.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
                i += 1;
            }
            let (word, next) = word(chars, i, true);
            i = next;
            let nul = word
                .literal()
                .is_some_and(|w| w.eq_ignore_ascii_case("nul"));
            if !input && !nul {
                out.push(Tok::Write(word));
            }
            continue;
        }
        let (word, next) = word(chars, i, false);
        i = next.max(i + 1);
        out.push(Tok::Word(word));
    }
    out
}

fn word(chars: &[char], start: usize, target: bool) -> (Word, usize) {
    let mut parts: Vec<Part> = Vec::new();
    let mut quoted = false;
    let mut i = start;
    let push = |parts: &mut Vec<Part>, c: char| match parts.last_mut() {
        Some(Part::Lit { text, .. }) => text.push(c),
        _ => parts.push(Part::Lit {
            text: c.to_string(),
            quoted: false,
        }),
    };
    while let Some(&c) = chars.get(i) {
        match c {
            '"' => quoted = !quoted,
            '^' if !quoted => {
                i += 1;
                if let Some(&next) = chars.get(i) {
                    push(&mut parts, next);
                }
            }
            '%' => {
                let name: String = chars[i + 1..].iter().take_while(|c| **c != '%').collect();
                let closed = chars.get(i + 1 + name.chars().count()) == Some(&'%');
                match closed && !name.is_empty() && !name.contains([' ', ':', '~']) {
                    true => {
                        parts.push(Part::Var(match cfg!(windows) {
                            true => name.to_ascii_uppercase(),
                            false => name.clone(),
                        }));
                        i += name.chars().count() + 1;
                    }
                    false => parts.push(Part::Opaque(Script::default())),
                }
            }
            c if !quoted && (is_delimiter(c) || c == '>' || c == '<') => break,
            c if !quoted && target && c == '&' => break,
            c => push(&mut parts, c),
        }
        i += 1;
    }
    let text = chars[start..i.min(chars.len())].iter().collect();
    (Word { parts, text }, i)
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

fn is_flag(word: &Word) -> bool {
    word.text.starts_with('/')
}

fn lower(segment: &[char]) -> Command {
    let toks = tokens(segment);
    let mut writes = Vec::new();
    let mut words = Vec::new();
    for tok in toks {
        match tok {
            Tok::Word(word) => words.push(word),
            Tok::Write(word) => writes.push(word),
        }
    }
    let Some((head, args)) = words.split_first() else {
        return Command::Simple(Simple {
            writes,
            ..Simple::default()
        });
    };
    let raw = head.literal().unwrap_or_default();
    let raw = raw.trim_start_matches('@').to_ascii_lowercase();
    let (name, rest) = match raw.find(['.', '\\', '/', ':', '+']) {
        Some(at) if at > 0 && raw[..at].chars().all(|c| c.is_ascii_alphabetic()) => {
            (raw[..at].to_string(), Some(lit(&raw[at..])))
        }
        _ => (raw.clone(), None),
    };
    let args: Vec<Word> = rest.into_iter().chain(args.iter().cloned()).collect();
    let paths: Vec<Word> = args.iter().filter(|a| !is_flag(a)).cloned().collect();
    let flag = |f: &str| args.iter().any(|a| a.text.eq_ignore_ascii_case(f));
    let simple = |words: Vec<Word>, targets: Vec<Word>| {
        Command::Simple(Simple {
            words,
            writes: writes.clone(),
            targets,
            ..Simple::default()
        })
    };
    if name == "rem" || raw.starts_with("::") {
        return simple(Vec::new(), Vec::new());
    }
    match name.as_str() {
        "cd" | "chdir" | "pushd" => {
            let verb = match name.as_str() {
                "pushd" => "pushd",
                _ => "cd",
            };
            match paths.first() {
                Some(dir) => simple(vec![lit(verb), dir.clone()], Vec::new()),
                None => simple(Vec::new(), Vec::new()),
            }
        }
        "popd" => simple(vec![lit("popd")], Vec::new()),
        "del" | "erase" | "rd" | "rmdir" | "md" | "mkdir" => simple(vec![lit(&name)], paths),
        "copy" | "xcopy" => {
            let target = match paths.len() {
                0 | 1 => lit("."),
                _ => paths[paths.len() - 1].clone(),
            };
            simple(vec![lit(&name)], vec![target])
        }
        "move" => {
            let mut targets = paths.clone();
            if targets.len() == 1 {
                targets.push(lit("."));
            }
            simple(vec![lit(&name)], targets)
        }
        "ren" | "rename" => simple(vec![lit(&name)], paths.into_iter().take(1).collect()),
        "mklink" => {
            let link: Vec<Word> = paths.iter().take(1).cloned().collect();
            match (flag("/h"), paths.as_slice()) {
                (true, [link, target, ..]) => simple(
                    vec![lit("ln"), target.clone(), link.clone()],
                    vec![link.clone()],
                ),
                _ => simple(vec![lit(&name)], link),
            }
        }
        n if NO_WRITES.contains(&n) => simple(vec![lit(n)], Vec::new()),
        n if UNREAD.contains(&n) => Command::Unreadable(format!("`{n}` in `cmd`")),
        _ => simple(words.clone(), Vec::new()),
    }
}
