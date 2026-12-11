//! The argument of a code-mode `tools.update_plan(…)` call read as data. codex records only the
//! script, and its scripts pass JavaScript literals (unquoted keys, single quotes, trailing
//! commas), sometimes naming a `const` the same script declared. Anything computed is no literal
//! and reads as `None`.

use serde_json::{Map, Number, Value};

/// How deep a named binding may lead to another before the read gives up.
const BINDING_DEPTH: u8 = 4;

/// The literal at the start of `text`, with `script` naming the bindings an identifier may refer to.
pub(crate) fn parse(script: &str, text: &str) -> Option<Value> {
    Reader {
        script,
        text: text.as_bytes(),
        at: 0,
        depth: 0,
    }
    .value()
}

struct Reader<'a> {
    script: &'a str,
    text: &'a [u8],
    at: usize,
    depth: u8,
}

impl<'a> Reader<'a> {
    fn value(&mut self) -> Option<Value> {
        self.skip();
        match *self.text.get(self.at)? {
            b'{' => self.object(),
            b'[' => self.array(),
            quote @ (b'"' | b'\'' | b'`') => self.string(quote).map(Value::String),
            b'-' | b'0'..=b'9' => self.number(),
            _ => match self.identifier()? {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                "null" => Some(Value::Null),
                name => self.binding(name),
            },
        }
    }

    fn object(&mut self) -> Option<Value> {
        self.at += 1;
        let mut map = Map::new();
        loop {
            self.skip();
            match *self.text.get(self.at)? {
                b'}' => {
                    self.at += 1;
                    return Some(Value::Object(map));
                }
                quote @ (b'"' | b'\'') => {
                    let key = self.string(quote)?;
                    map.insert(key, self.member()?);
                }
                _ => {
                    let key = self.identifier()?.to_string();
                    map.insert(key, self.member()?);
                }
            }
            self.separator(b'}')?;
        }
    }

    /// `: value` after a key.
    fn member(&mut self) -> Option<Value> {
        self.skip();
        (self.text.get(self.at) == Some(&b':')).then_some(())?;
        self.at += 1;
        self.value()
    }

    fn array(&mut self) -> Option<Value> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.skip();
            if self.text.get(self.at) == Some(&b']') {
                self.at += 1;
                return Some(Value::Array(items));
            }
            items.push(self.value()?);
            self.separator(b']')?;
        }
    }

    /// A `,` or the closing bracket, which the caller then reads.
    fn separator(&mut self, close: u8) -> Option<()> {
        self.skip();
        match *self.text.get(self.at)? {
            b',' => {
                self.at += 1;
                Some(())
            }
            c if c == close => Some(()),
            _ => None,
        }
    }

    fn string(&mut self, quote: u8) -> Option<String> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let c = *self.text.get(self.at)?;
            self.at += 1;
            match c {
                c if c == quote => return String::from_utf8(out).ok(),
                // A template's `${…}` is computed.
                b'$' if quote == b'`' && self.text.get(self.at) == Some(&b'{') => return None,
                b'\\' => {
                    let escaped = *self.text.get(self.at)?;
                    self.at += 1;
                    match escaped {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'u' => {
                            let hex =
                                std::str::from_utf8(self.text.get(self.at..self.at + 4)?).ok()?;
                            let ch = char::from_u32(u32::from_str_radix(hex, 16).ok()?)?;
                            self.at += 4;
                            out.extend_from_slice(ch.to_string().as_bytes());
                        }
                        other => out.push(other),
                    }
                }
                c => out.push(c),
            }
        }
    }

    fn number(&mut self) -> Option<Value> {
        let start = self.at;
        while self
            .text
            .get(self.at)
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.at += 1;
        }
        let raw = std::str::from_utf8(&self.text[start..self.at]).ok()?;
        raw.parse::<i64>()
            .ok()
            .map(Number::from)
            .or_else(|| raw.parse::<f64>().ok().and_then(Number::from_f64))
            .map(Value::Number)
    }

    fn identifier(&mut self) -> Option<&'a str> {
        let text: &'a [u8] = self.text;
        let start = self.at;
        while self
            .text
            .get(self.at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
        {
            self.at += 1;
        }
        (self.at > start)
            .then(|| std::str::from_utf8(&text[start..self.at]).ok())
            .flatten()
    }

    /// The literal a `const`, `let` or `var` in the script gave `name`: its last such declaration.
    fn binding(&self, name: &str) -> Option<Value> {
        (self.depth < BINDING_DEPTH).then_some(())?;
        let script = self.script;
        let start = ["const", "let", "var"]
            .iter()
            .filter_map(|kw| declared_at(script, kw, name))
            .max()?;
        Reader {
            script,
            text: script.as_bytes(),
            at: start,
            depth: self.depth + 1,
        }
        .value()
    }

    /// Whitespace and comments.
    fn skip(&mut self) {
        loop {
            while self.text.get(self.at).is_some_and(u8::is_ascii_whitespace) {
                self.at += 1;
            }
            match self.text.get(self.at..self.at + 2) {
                Some(b"//") => {
                    while self.text.get(self.at).is_some_and(|c| *c != b'\n') {
                        self.at += 1;
                    }
                }
                Some(b"/*") => {
                    self.at += 2;
                    while self
                        .text
                        .get(self.at..self.at + 2)
                        .is_some_and(|w| w != b"*/")
                    {
                        self.at += 1;
                    }
                    self.at = (self.at + 2).min(self.text.len());
                }
                _ => return,
            }
        }
    }
}

/// Where the value of the last `<keyword> <name> =` in `script` starts.
fn declared_at(script: &str, keyword: &str, name: &str) -> Option<usize> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    script
        .match_indices(keyword)
        .filter(|(at, _)| !script[..*at].ends_with(ident))
        .filter_map(|(at, _)| {
            let rest = &script[at + keyword.len()..];
            let after_kw = rest.strip_prefix(char::is_whitespace)?.trim_start();
            let after_name = after_kw.strip_prefix(name)?;
            (!after_name.starts_with(ident)).then_some(())?;
            let eq = after_name.trim_start().strip_prefix('=')?;
            (!eq.starts_with('=')).then(|| script.len() - eq.len())
        })
        .last()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(text: &str) -> Option<Value> {
        parse(text, text)
    }

    #[test]
    fn reads_javascript_literals_as_json() {
        assert_eq!(
            read(
                r#"{plan:[{step:"a",status:'done',},], n: -1.5, ok: true, x: null, /* c */ 'q': `t`}"#
            ),
            Some(
                json!({"plan":[{"step":"a","status":"done"}],"n":-1.5,"ok":true,"x":null,"q":"t"})
            )
        );
        assert_eq!(read(r#"{"a":"é\n\"x\""}"#), Some(json!({"a":"é\n\"x\""})));
    }

    #[test]
    fn a_name_reads_its_declared_literal_and_anything_computed_reads_as_none() {
        let script =
            "const steps = [{step:'a'}];\nlet plan = steps;\nawait tools.update_plan({ plan })";
        let at = script.find("{ plan }").unwrap();
        assert_eq!(
            parse(script, "{ plan: plan }"),
            Some(json!({"plan":[{"step":"a"}]}))
        );
        assert_eq!(parse(script, &script[at..]), None, "shorthand is not read");
        assert_eq!(parse("", "{ plan: steps }"), None, "an undeclared name");
        assert_eq!(read("{ plan: f() }"), None);
        assert_eq!(read("{ plan: `a ${b}` }"), None);
        assert_eq!(read("{ plan: [1, 2"), None, "cut off");
        let looped = "const a = b; const b = a;";
        assert_eq!(
            parse(looped, "{ x: a }"),
            None,
            "a cycle ends at the depth bound"
        );
    }
}
