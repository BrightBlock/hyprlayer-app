//! The argument of a code-mode `tools.update_plan(…)` call read as data. codex records only the
//! script, and its scripts pass JavaScript literals (unquoted keys, single quotes, trailing
//! commas), sometimes naming a `const` the same script declared. Anything computed is no literal
//! and reads as `None`, and so does anything past the read's bounds.

use std::collections::HashMap;
use std::sync::LazyLock;

use memchr::memmem;
use regex::Regex;
use serde_json::{Map, Number, Value};

/// How deep brackets and hops to a named binding may nest, together.
const MAX_DEPTH: u16 = 64;
/// How many values one read may produce, counting a binding each time it is read.
const MAX_VALUES: usize = 10_000;
/// How many string bytes one read may produce, per byte of script.
const STRING_BYTES_PER_SCRIPT_BYTE: usize = 2;

static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^\w$])(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=")
        .expect("a valid pattern")
});

/// The literal starting at byte `at` of `script`; an identifier names a binding the script declared.
pub(crate) fn parse(script: &str, at: usize) -> Option<Value> {
    Reader {
        text: script.as_bytes(),
        at,
        depth: 0,
        values: MAX_VALUES,
        string_bytes: script.len().saturating_mul(STRING_BYTES_PER_SCRIPT_BYTE),
        bindings: bindings(script),
    }
    .value()
}

/// Where the value of each name's last `const`, `let` or `var` declaration starts.
fn bindings(script: &str) -> HashMap<&str, usize> {
    DECLARATION
        .captures_iter(script)
        .filter_map(|caps| {
            let (name, end) = (caps.get(1)?.as_str(), caps.get(0)?.end());
            (script.as_bytes().get(end) != Some(&b'=')).then_some((name, end))
        })
        .collect()
}

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
    depth: u16,
    values: usize,
    string_bytes: usize,
    bindings: HashMap<&'a str, usize>,
}

impl<'a> Reader<'a> {
    fn value(&mut self) -> Option<Value> {
        self.values = self.values.checked_sub(1)?;
        self.skip();
        match *self.text.get(self.at)? {
            b'{' => self.nested(Self::object),
            b'[' => self.nested(Self::array),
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

    /// `read` one level deeper, or `None` past the depth bound.
    fn nested(&mut self, read: impl FnOnce(&mut Self) -> Option<Value>) -> Option<Value> {
        (self.depth < MAX_DEPTH).then_some(())?;
        self.depth += 1;
        let value = read(self);
        self.depth -= 1;
        value
    }

    /// The literal the script's last declaration of `name` gave it.
    fn binding(&mut self, name: &str) -> Option<Value> {
        let start = *self.bindings.get(name)?;
        let resume = std::mem::replace(&mut self.at, start);
        let value = self.nested(Self::value);
        self.at = resume;
        value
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
                c if c == quote => {
                    self.string_bytes = self.string_bytes.checked_sub(out.len())?;
                    return String::from_utf8(out).ok();
                }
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

    /// Whitespace and comments; an unclosed comment runs to the end.
    fn skip(&mut self) {
        loop {
            while self.text.get(self.at).is_some_and(u8::is_ascii_whitespace) {
                self.at += 1;
            }
            let rest = self.text.get(self.at..).unwrap_or_default();
            let comment = match rest.get(..2) {
                Some(b"//") => memchr::memchr(b'\n', rest).unwrap_or(rest.len()),
                Some(b"/*") => memmem::find(&rest[2..], b"*/").map_or(rest.len(), |end| end + 4),
                _ => return,
            };
            self.at += comment;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn read(text: &str) -> Option<Value> {
        parse(text, 0)
    }

    /// The literal after `marker` in `script`.
    fn read_after(script: &str, marker: &str) -> Option<Value> {
        parse(script, script.rfind(marker).unwrap() + marker.len())
    }

    fn timed(script: &str, marker: &str) -> (Option<Value>, Duration) {
        let start = Instant::now();
        let value = read_after(script, marker);
        (value, start.elapsed())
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
        let script = "const steps = [{step:'a'}];\nlet plan = steps;\nconst x = 1;\nconst x = 2;\n\
                      await tools.update_plan({ plan }); f({ plan: plan, x })";
        assert_eq!(read_after(script, "f("), None, "shorthand is not read");
        assert_eq!(
            parse(
                &format!("{script} {{ plan: plan, n: x }}"),
                script.len() + 1
            ),
            Some(json!({"plan":[{"step":"a"}],"n":2})),
            "a name reads its last declaration"
        );
        assert_eq!(read("{ plan: steps }"), None, "an undeclared name");
        assert_eq!(read("{ plan: f() }"), None);
        assert_eq!(read("{ plan: `a ${b}` }"), None);
        assert_eq!(read("{ plan: [1, 2"), None, "cut off");
        assert_eq!(read("{ plan: /* never closed"), None);
        assert_eq!(
            read_after("const a = b; const b = a; (", "("),
            None,
            "a cycle ends at the depth bound"
        );
    }

    #[test]
    fn names_that_fan_out_stop_at_the_value_bound() {
        let row = |name: &str| vec![name; 64].join(",");
        let script = format!(
            "const d = {{step:'s',status:'pending'}}; const c = [{}]; const b = [{}]; \
             const a = [{}]; tools.update_plan({{plan:[{}]}})",
            row("d"),
            row("c"),
            row("b"),
            row("a"),
        );
        let (value, took) = timed(&script, "update_plan(");
        assert_eq!(value, None);
        assert!(took < Duration::from_millis(200), "took {took:?}");
    }

    #[test]
    fn deep_brackets_stop_at_the_depth_bound_without_overflowing() {
        let script = format!("tools.update_plan({})", "[".repeat(100_000));
        let closed = format!(
            "tools.update_plan({}{})",
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        let reads = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || [&script, &closed].map(|s| read_after(s, "update_plan(")))
            .unwrap()
            .join()
            .expect("no stack overflow");
        assert_eq!(reads, [None, None]);
    }

    #[test]
    fn a_megabyte_of_names_reads_in_linear_time() {
        let refs = "x,".repeat(500_000);
        for script in [
            format!("tools.update_plan({{plan:[{refs}]}})"),
            format!("const x = 1;\ntools.update_plan({{plan:[{refs}]}})"),
            format!("{}tools.update_plan(1)", "const x = 1; /* ".repeat(60_000)),
        ] {
            let (_, took) = timed(&script, "update_plan(");
            assert!(took < Duration::from_secs(1), "took {took:?}");
        }
    }
}
