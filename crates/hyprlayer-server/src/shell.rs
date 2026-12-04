//! Just enough of bash's grammar for the Lead's guard to read a command line: words with their
//! quoting and expansions, redirects, heredocs, pipelines, subshells and the commands that
//! substitutions run. It expands and runs nothing itself.

use std::mem::take;

/// Words that open or join a compound command rather than name a program.
pub(crate) const KEYWORDS: [&str; 10] = [
    "!", "if", "then", "else", "elif", "do", "while", "until", "{", "}",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Script(pub(crate) Vec<Item>);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item {
    pub(crate) command: Command,
    /// Items with the same id are one pipeline, each reading the one before.
    pub(crate) pipeline: usize,
    /// Runs in a subshell of its own (a pipe or `&`), so a `cd` there does not last.
    pub(crate) forked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Command {
    Simple(Simple),
    Subshell(Script),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Simple {
    pub(crate) words: Vec<Word>,
    /// The files its redirects open for writing.
    pub(crate) writes: Vec<Word>,
    /// Heredoc bodies and here-strings: data, unless a shell reads them.
    pub(crate) stdin: Vec<Word>,
    /// Input redirects and duplicated descriptors, read only for what their substitutions run.
    pub(crate) other: Vec<Word>,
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
pub(crate) struct Word {
    pub(crate) parts: Vec<Part>,
    /// The source text, for messages.
    pub(crate) text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Part {
    Lit {
        text: String,
        quoted: bool,
    },
    /// `~` or `~user` at the start of a word or of an assignment's value.
    Tilde(String),
    Var(String),
    /// `$$`, `$!`, `$RANDOM` and the like: digits, never part of a path's shape.
    Digits,
    /// An expansion whose value can't be known (`$1`, `${x:-y}`, `$((…))`), with any commands
    /// its own substitutions run.
    Opaque(Script),
    /// `$(…)`, `` `…` ``, `<(…)` or `>(…)`.
    Sub(Script),
}

impl Word {
    /// Its text when it has no expansions.
    pub(crate) fn literal(&self) -> Option<String> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Lit { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The commands its substitutions run.
    pub(crate) fn subs(&self) -> impl Iterator<Item = &Script> {
        self.parts.iter().filter_map(|part| match part {
            Part::Sub(script) | Part::Opaque(script) => Some(script),
            _ => None,
        })
    }

    fn is_fd(&self) -> bool {
        matches!(self.parts.as_slice(), [Part::Lit { text, quoted: false }] if text.chars().all(|c| c.is_ascii_digit()))
    }
}

pub(crate) fn parse(text: &str) -> Script {
    let chars: Vec<char> = text.chars().collect();
    Lexer {
        chars: &chars,
        pos: 0,
    }
    .script(false)
}

/// What a heredoc body is to bash: text in which `$…` and backticks still expand.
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

    /// Up to an unmatched `)` when `nested`, else to the end.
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
                    // The `2` of `2>` belongs to the redirect.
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

    /// The words of `[[ … ]]`, where `<`, `>` and `(` compare and group.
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

    /// `((…))` and `$((…))`, from the first `(`: arithmetic, whose `>` compares.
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

    /// Text up to `end`, which it consumes.
    fn until(&mut self, end: char) -> String {
        let text: String = self.chars[self.pos..]
            .iter()
            .take_while(|&&c| c != end)
            .collect();
        self.pos = (self.pos + text.chars().count() + 1).min(self.chars.len());
        text
    }

    /// The inside of `"…"`, or a whole heredoc body when `end` is `None`.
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
                parts.push(match inner.as_str() {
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

/// `~` expands at a word's start and right after an assignment's `=`.
fn tilde_starts(parts: &[Part]) -> bool {
    match parts {
        [] => true,
        [Part::Lit {
            text,
            quoted: false,
        }] => text.strip_suffix('=').is_some_and(is_name),
        _ => false,
    }
}

pub(crate) fn is_name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simples(script: &Script) -> Vec<&Simple> {
        script
            .0
            .iter()
            .filter_map(|item| match &item.command {
                Command::Simple(simple) => Some(simple),
                Command::Subshell(_) => None,
            })
            .collect()
    }

    fn words(simple: &Simple) -> Vec<String> {
        simple
            .words
            .iter()
            .map(|w| w.literal().unwrap_or_default())
            .collect()
    }

    #[test]
    fn quoted_operators_stay_inside_their_word() {
        let script = parse("rg 'a|rm -rf' src; git log --format='%h -> %s' \"x > y\" a\\>b");
        let all = simples(&script);
        assert_eq!(words(all[0]), ["rg", "a|rm -rf", "src"]);
        assert_eq!(
            words(all[1]),
            ["git", "log", "--format=%h -> %s", "x > y", "a>b"]
        );
        assert!(all.iter().all(|s| s.writes.is_empty()));
    }

    #[test]
    fn redirects_split_from_words() {
        let script = parse("echo hi 2>&1 >out 2>err &>both <in >&file");
        let simple = simples(&script)[0];
        assert_eq!(words(simple), ["echo", "hi"]);
        let writes: Vec<_> = simple.writes.iter().map(|w| w.literal().unwrap()).collect();
        assert_eq!(writes, ["out", "err", "both", "file"]);
    }

    #[test]
    fn heredoc_bodies_are_stdin_and_comments_vanish() {
        let script = parse("cat <<'EOF' > /tmp/x # a > comment\nrm -rf / > y\nEOF\necho done");
        let all = simples(&script);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].stdin[0].literal().unwrap(), "rm -rf / > y\n");
        assert_eq!(words(all[1]), ["echo", "done"]);
    }

    #[test]
    fn substitutions_nest() {
        let script = parse("x=$(git commit -m \"$(date)\") `touch y`");
        let simple = simples(&script)[0];
        let subs: Vec<_> = simple.words.iter().flat_map(Word::subs).collect();
        assert_eq!(subs.len(), 2);
        assert_eq!(words(simples(subs[0])[0]), ["git", "commit", "-m", ""]);
        assert_eq!(words(simples(subs[1])[0]), ["touch", "y"]);
    }
}
