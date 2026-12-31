use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::parts::strict_error;
use super::vocab::DocType;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Frontmatter {
    pub title: Option<String>,
    #[serde(rename = "type")]
    pub doc_type: Option<String>,
    pub date: Option<String>,
    pub status: Option<String>,
    pub ticket: Option<String>,
    pub project: Option<String>,
    pub scope: Option<String>,
    pub tags: Vec<String>,
    pub author: Option<String>,
    pub related: Vec<String>,
    pub extra: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedDoc {
    pub fm: Frontmatter,
    pub warnings: Vec<String>,
    pub body_offset: usize,
}

pub fn parse(content: &str) -> ParsedDoc {
    let Some((block, body_offset)) = extract_block(content) else {
        return ParsedDoc {
            fm: Frontmatter::default(),
            warnings: vec!["no frontmatter block".into()],
            body_offset: bom_len(content),
        };
    };

    match serde_yaml::from_str::<serde_yaml::Value>(block) {
        Ok(value) => {
            let mut warnings = Vec::new();
            let fm = from_yaml_value(&value, &mut warnings);
            ParsedDoc {
                fm,
                warnings,
                body_offset,
            }
        }
        Err(e) => {
            let mut warnings = vec![format!("frontmatter YAML error: {e}")];
            let fm = loose_recover(block, &mut warnings);
            ParsedDoc {
                fm,
                warnings,
                body_offset,
            }
        }
    }
}

pub(crate) fn loose_recover_mapping(block: &str) -> Option<serde_yaml::Mapping> {
    if has_foreign_line(block) {
        return None;
    }
    let mut warnings = Vec::new();
    let map = loose_recover_entries(block, &mut warnings);
    let has_content = block.lines().any(|raw| {
        let trimmed = raw.trim();
        !trimmed.is_empty() && !trimmed.starts_with('#')
    });
    if map.is_empty() && has_content {
        return None;
    }
    Some(map)
}

fn loose_recover(block: &str, warnings: &mut Vec<String>) -> Frontmatter {
    let map = loose_recover_entries(block, warnings);
    from_yaml_value(&serde_yaml::Value::Mapping(map), warnings)
}

fn block_base_indent(block: &str) -> &str {
    let candidate = block
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .map(|l| {
            let n = l.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
            &l[..n]
        })
        .min_by_key(|s| s.len())
        .unwrap_or("");
    if candidate.is_empty() {
        return "";
    }
    let all_share = block
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .all(|l| l.starts_with(candidate));
    if all_share { candidate } else { "" }
}

#[derive(Clone, Copy)]
enum BlockStyle {
    Literal,
    Folded,
}

struct ActiveBlock {
    entry: usize,
    style: BlockStyle,
    indent: Option<usize>,
    lines: Vec<String>,
    pending_blanks: usize,
}

fn parse_block_scalar_header(rest: &str) -> Option<(BlockStyle, Option<usize>)> {
    let mut chars = rest.chars();
    let style = match chars.next()? {
        '|' => BlockStyle::Literal,
        '>' => BlockStyle::Folded,
        _ => return None,
    };
    let tail = chars.as_str();
    let header = match tail.find('#') {
        Some(i) if i == 0 || tail[..i].ends_with(|c: char| c.is_whitespace()) => tail[..i].trim(),
        _ => tail.trim(),
    };
    let mut chomp = false;
    let mut indent: Option<usize> = None;
    for ch in header.chars() {
        match ch {
            '-' | '+' if !chomp => chomp = true,
            '1'..='9' if indent.is_none() => indent = Some((ch as u8 - b'0') as usize),
            _ => return None,
        }
    }
    Some((style, indent))
}

fn finish_block_scalar(style: BlockStyle, lines: &[String]) -> String {
    match style {
        BlockStyle::Literal => lines.join("\n"),
        BlockStyle::Folded => {
            let mut out = String::new();
            let mut prev_blank = false;
            for line in lines {
                if line.is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    prev_blank = true;
                } else {
                    if !prev_blank && !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(line);
                    prev_blank = false;
                }
            }
            out
        }
    }
}

fn loose_recover_entries(block: &str, warnings: &mut Vec<String>) -> serde_yaml::Mapping {
    let base_indent = block_base_indent(block);
    let mut entries: Vec<(String, serde_yaml::Value)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut active_block: Option<ActiveBlock> = None;

    let flush_block = |entries: &mut [(String, serde_yaml::Value)],
                       active: &mut Option<ActiveBlock>| {
        if let Some(block) = active.take() {
            entries[block.entry].1 =
                serde_yaml::Value::String(finish_block_scalar(block.style, &block.lines));
        }
    };

    for raw in block.lines() {
        let full = raw.trim_end_matches('\r');
        let line = full.strip_prefix(base_indent).unwrap_or(full);
        let trimmed = line.trim();

        if let Some(block) = active_block.as_mut() {
            if trimmed.is_empty() {
                block.pending_blanks += 1;
                continue;
            }
            let leading = line
                .bytes()
                .take_while(|b| *b == b' ' || *b == b'\t')
                .count();
            if leading > 0 {
                let strip = *block.indent.get_or_insert(leading);
                for _ in 0..block.pending_blanks {
                    block.lines.push(String::new());
                }
                block.pending_blanks = 0;
                let cut = strip.min(leading);
                block.lines.push(line[cut..].to_string());
                continue;
            }
            flush_block(&mut entries, &mut active_block);
        }

        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let indented = line.starts_with(' ') || line.starts_with('\t');
        let list_item = trimmed
            .strip_prefix("- ")
            .map(str::trim)
            .or_else(|| (trimmed == "-").then_some(""));

        if indented || list_item.is_some() {
            if let (Some(item), Some(idx)) = (list_item, current) {
                let slot = &mut entries[idx].1;
                if slot.is_null() {
                    *slot = serde_yaml::Value::Sequence(Vec::new());
                }
                if let serde_yaml::Value::Sequence(seq) = slot {
                    seq.push(loose_scalar(item));
                    continue;
                }
            }
            warnings.push(format!("frontmatter recovery skipped line: {trimmed}"));
            continue;
        }

        let key_colon = find_key_colon(line);
        let key = key_colon.map(|i| unquote_key(line[..i].trim()));
        match (key_colon, key) {
            (Some(colon), Some(key)) if !key.is_empty() => {
                let rest = line[colon + 1..].trim();
                let block_header = parse_block_scalar_header(rest);
                let value = if rest.is_empty() || block_header.is_some() {
                    serde_yaml::Value::Null
                } else {
                    loose_scalar(rest)
                };
                let idx = if let Some(idx) = entries.iter().position(|(k, _)| *k == key) {
                    warnings.push(format!(
                        "duplicate frontmatter key `{key}`: last value wins"
                    ));
                    entries[idx].1 = value;
                    idx
                } else {
                    entries.push((key, value));
                    entries.len() - 1
                };
                current = Some(idx);
                if let Some((style, indent)) = block_header {
                    active_block = Some(ActiveBlock {
                        entry: idx,
                        style,
                        indent,
                        lines: Vec::new(),
                        pending_blanks: 0,
                    });
                }
            }
            _ => {
                current = None;
                warnings.push(format!("frontmatter recovery skipped line: {trimmed}"));
            }
        }
    }

    flush_block(&mut entries, &mut active_block);

    let mut map = serde_yaml::Mapping::new();
    for (k, v) in entries {
        map.insert(serde_yaml::Value::String(k), v);
    }
    map
}

fn loose_scalar(s: &str) -> serde_yaml::Value {
    match serde_yaml::from_str::<serde_yaml::Value>(s) {
        Ok(v)
            if !matches!(
                v,
                serde_yaml::Value::Mapping(_) | serde_yaml::Value::Tagged(_)
            ) =>
        {
            v
        }
        _ => serde_yaml::Value::String(s.to_string()),
    }
}

fn find_key_colon(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    (0..bytes.len()).find(|&i| {
        bytes[i] == b':' && (i + 1 == bytes.len() || bytes[i + 1] == b' ' || bytes[i + 1] == b'\t')
    })
}

fn unquote_key(key: &str) -> String {
    let stripped = key
        .strip_prefix('"')
        .and_then(|k| k.strip_suffix('"'))
        .or_else(|| key.strip_prefix('\'').and_then(|k| k.strip_suffix('\'')));
    stripped.unwrap_or(key).to_string()
}

/// 3 if `s` starts with a UTF-8 BOM, 0 otherwise. Both `extract_block` and
/// `body_offset_bytes` skip this before matching the `---` opener, and count
/// it into the `body_offset` they return.
pub fn bom_len(s: &str) -> usize {
    if s.starts_with('\u{FEFF}') { 3 } else { 0 }
}

pub(crate) fn first_eol(s: &str) -> &'static str {
    match s.find('\n') {
        Some(i) if s[..i].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

pub fn extract_block(content: &str) -> Option<(&str, usize)> {
    let bom = bom_len(content);
    let rest = &content[bom..];
    let after_open = rest
        .strip_prefix("---\r\n")
        .or_else(|| rest.strip_prefix("---\n"))?;
    let open_len = rest.len() - after_open.len();

    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" || trimmed == "..." {
            let block = &after_open[..offset];
            let body_offset = bom + open_len + offset + line.len();
            return Some((block, body_offset));
        }
        offset += line.len();
    }
    None
}

pub fn body_offset_bytes(content: &[u8]) -> usize {
    let bom = if content.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let rest = &content[bom..];
    let after_open = if let Some(r) = rest.strip_prefix(b"---\r\n") {
        r
    } else if let Some(r) = rest.strip_prefix(b"---\n") {
        r
    } else {
        return bom;
    };
    let open_len = rest.len() - after_open.len();

    let mut offset = 0usize;
    for line in after_open.split_inclusive(|&b| b == b'\n') {
        let trimmed = trim_end_cr_lf(line);
        if trimmed == b"---" || trimmed == b"..." {
            return bom + open_len + offset + line.len();
        }
        offset += line.len();
    }
    bom
}

fn trim_end_cr_lf(mut line: &[u8]) -> &[u8] {
    while let Some((&last, rest)) = line.split_last() {
        if last == b'\r' || last == b'\n' {
            line = rest;
        } else {
            break;
        }
    }
    line
}

fn yaml_scalar_to_string(v: &serde_yaml::Value) -> Option<String> {
    match v {
        serde_yaml::Value::String(s) => Some(s.clone()),
        serde_yaml::Value::Number(n) => Some(n.to_string()),
        serde_yaml::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn yaml_string_or_seq(v: &serde_yaml::Value, key: &str, warnings: &mut Vec<String>) -> Vec<String> {
    match v {
        serde_yaml::Value::Sequence(seq) => seq
            .iter()
            .filter_map(|item| {
                let s = yaml_scalar_to_string(item);
                if s.is_none() {
                    warnings.push(format!("{key}: ignored non-scalar list item"));
                }
                s
            })
            .collect(),
        other => match yaml_scalar_to_string(other) {
            Some(s) if !s.is_empty() => vec![s],
            _ => {
                warnings.push(format!("{key}: expected string or list"));
                Vec::new()
            }
        },
    }
}

fn from_yaml_value(value: &serde_yaml::Value, warnings: &mut Vec<String>) -> Frontmatter {
    let serde_yaml::Value::Mapping(map) = value else {
        if !value.is_null() {
            warnings.push("frontmatter is not a mapping".into());
        }
        return Frontmatter::default();
    };

    let mut fm = Frontmatter::default();
    for (k, v) in map {
        let Some(key) = k.as_str() else {
            warnings.push("ignored non-string frontmatter key".into());
            continue;
        };
        match key {
            "title" => fm.title = yaml_scalar_to_string(v),
            "type" => fm.doc_type = yaml_scalar_to_string(v),
            "date" => fm.date = yaml_scalar_to_string(v),
            "status" => fm.status = yaml_scalar_to_string(v),
            "ticket" => fm.ticket = yaml_scalar_to_string(v),
            "project" => fm.project = yaml_scalar_to_string(v),
            "scope" => fm.scope = yaml_scalar_to_string(v),
            "author" => fm.author = yaml_scalar_to_string(v),
            "tags" => fm.tags = yaml_string_or_seq(v, "tags", warnings),
            "related" => fm.related = yaml_string_or_seq(v, "related", warnings),
            other => {
                fm.extra.insert(other.to_string(), yaml_value_display(v));
            }
        }
    }
    fm
}

pub(crate) fn yaml_value_display(v: &serde_yaml::Value) -> String {
    match v {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Null => String::new(),
        other => serde_json::to_value(other)
            .ok()
            .and_then(|j| serde_json::to_string(&j).ok())
            .unwrap_or_default(),
    }
}

pub fn apply_path_fallbacks(fm: &mut Frontmatter, abs_path: &Path) {
    let stem = abs_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();

    if fm.date.is_none()
        && let Some(date) = leading_date(stem)
    {
        fm.date = Some(date.to_string());
    }

    if fm.title.is_none() && !stem.is_empty() {
        let mut rest = stem;
        if let Some(date) = leading_date(stem) {
            rest = stem[date.len()..].trim_start_matches('-');
        }
        let title = rest.replace(['-', '_'], " ").trim().to_string();
        fm.title = Some(if title.is_empty() {
            stem.to_string()
        } else {
            title
        });
    }

    if fm.doc_type.is_none() {
        let parent = abs_path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        fm.doc_type = DocType::from_dir_name(parent).map(|t| t.as_str().into());
    }
}

fn leading_date(stem: &str) -> Option<&str> {
    let bytes = stem.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let ok = bytes[..10].iter().enumerate().all(|(i, b)| match i {
        4 | 7 => *b == b'-',
        _ => b.is_ascii_digit(),
    });
    if ok { Some(&stem[..10]) } else { None }
}

const SCHEMA_KEYS: [&str; 10] = [
    "title", "type", "date", "status", "ticket", "project", "scope", "tags", "author", "related",
];

fn schema_pos(key: &str) -> Option<usize> {
    SCHEMA_KEYS.iter().position(|k| *k == key)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FmValue {
    Str(String),
    List(Vec<String>),
    Null,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FmPatch {
    pub set: Vec<(String, FmValue)>,
    pub remove: Vec<String>,
}

#[derive(thiserror::Error, Debug)]
pub enum FmError {
    #[error(
        "invalid frontmatter key `{0}` (keys must be non-empty, without whitespace, `:`, `#`, or quotes)"
    )]
    InvalidKey(String),
    #[error("failed to render YAML value for key `{key}`: {source}")]
    Render {
        key: String,
        #[source]
        source: serde_yaml::Error,
    },
    #[error("patched frontmatter failed validation: {0}")]
    Validation(String),
    #[error("frontmatter YAML is malformed; replace it as raw text")]
    Malformed,
    #[error("raw frontmatter is not a YAML mapping: {0}")]
    InvalidRaw(String),
}

pub fn patch_frontmatter(original: &str, patch: &FmPatch) -> Result<String, FmError> {
    for (key, _) in &patch.set {
        validate_key(key)?;
    }
    let eol = first_eol(original);

    let result = match extract_block(original) {
        None => {
            if patch.set.is_empty() {
                original.to_string()
            } else {
                synthesize_block(original, &patch.set, eol)?
            }
        }
        Some((block, body_offset)) => {
            let out = patch_block(original, block, body_offset, patch)?;
            if out != original && has_foreign_line(block) && strict_error(block).is_some() {
                return Err(FmError::Malformed);
            }
            out
        }
    };

    validate_patch(&result, patch)?;
    Ok(result)
}

fn validate_key(key: &str) -> Result<(), FmError> {
    let ok = !key.is_empty()
        && !key.contains(|c: char| c.is_whitespace() || matches!(c, ':' | '#' | '\'' | '"'))
        && !key.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(FmError::InvalidKey(key.to_string()))
    }
}

struct Span {
    key: String,
    lead_start: usize,
    key_start: usize,
    end: usize,
}

/// The span keys `tokenize_block` finds, in file order.
pub(crate) fn tokenize_keys(block: &str) -> Vec<String> {
    tokenize_block(block).0.into_iter().map(|s| s.key).collect()
}

fn tokenize_block(block: &str) -> (Vec<Span>, usize) {
    let base_indent = block_base_indent(block);
    let mut spans: Vec<Span> = Vec::new();
    let mut pending_start: Option<usize> = None;
    let mut offset = 0usize;

    for line in block.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let raw_no_eol = line.trim_end_matches(['\r', '\n']);
        let no_eol = raw_no_eol.strip_prefix(base_indent).unwrap_or(raw_no_eol);
        let trimmed = no_eol.trim();

        if trimmed.is_empty() || trimmed.starts_with('#') {
            pending_start.get_or_insert(start);
            continue;
        }

        let indented = no_eol.starts_with(' ') || no_eol.starts_with('\t');
        let list_item = trimmed.starts_with("- ") || trimmed == "-";

        if !indented
            && !list_item
            && let Some(colon) = find_key_colon(no_eol)
        {
            let key = unquote_key(no_eol[..colon].trim());
            if !key.is_empty() {
                spans.push(Span {
                    key,
                    lead_start: pending_start.take().unwrap_or(start),
                    key_start: start,
                    end: offset,
                });
                continue;
            }
        }

        if let Some(last) = spans.last_mut() {
            pending_start = None;
            last.end = offset;
        } else {
            pending_start.get_or_insert(start);
        }
    }

    let tail_start = pending_start.unwrap_or(block.len());
    (spans, tail_start)
}

struct WorkItem<'a> {
    key: String,
    lead: &'a str,
    body: WorkBody<'a>,
}

enum WorkBody<'a> {
    Original(&'a str),
    Rendered(String),
}

impl WorkBody<'_> {
    fn text(&self) -> &str {
        match self {
            WorkBody::Original(s) => s,
            WorkBody::Rendered(s) => s,
        }
    }
}

fn has_foreign_line(block: &str) -> bool {
    let base_indent = block_base_indent(block);
    block.lines().any(|raw| {
        let line = raw.strip_prefix(base_indent).unwrap_or(raw);
        let trimmed = line.trim();
        !(trimmed.is_empty()
            || trimmed.starts_with('#')
            || line.starts_with([' ', '\t'])
            || trimmed.starts_with("- ")
            || trimmed == "-"
            || find_key_colon(line).is_some())
    })
}

fn last_eol(s: &str) -> &'static str {
    if s.ends_with("\r\n") { "\r\n" } else { "\n" }
}

fn patch_block(
    original: &str,
    block: &str,
    body_offset: usize,
    patch: &FmPatch,
) -> Result<String, FmError> {
    let bom = bom_len(original);
    let open_len = if original[bom..].starts_with("---\r\n") {
        5
    } else {
        4
    };
    let head = &original[..bom];
    let opening = &original[bom..bom + open_len];
    let closing = &original[bom + open_len + block.len()..body_offset];
    let body = &original[body_offset..];

    let base_indent = block_base_indent(block);
    let (spans, tail_start) = tokenize_block(block);
    let tail = &block[tail_start..];

    let mut items: Vec<WorkItem<'_>> = spans
        .into_iter()
        .map(|s| WorkItem {
            lead: &block[s.lead_start..s.key_start],
            body: WorkBody::Original(&block[s.key_start..s.end]),
            key: s.key,
        })
        .collect();

    items.retain(|item| !patch.remove.contains(&item.key));

    for (key, value) in &patch.set {
        if let Some(item) = items.iter_mut().rev().find(|item| item.key == *key) {
            let rendered = render_span(key, value, first_eol(item.body.text()), base_indent)?;
            item.body = WorkBody::Rendered(rendered);
            continue;
        }
        let idx = insertion_index(&items, key);
        let before = idx.checked_sub(1).map_or(opening, |i| items[i].body.text());
        let rendered = render_span(key, value, last_eol(before), base_indent)?;
        items.insert(
            idx,
            WorkItem {
                key: key.clone(),
                lead: "",
                body: WorkBody::Rendered(rendered),
            },
        );
    }

    let mut out = String::with_capacity(original.len() + 64);
    out.push_str(head);
    out.push_str(opening);
    for item in &items {
        out.push_str(item.lead);
        out.push_str(item.body.text());
    }
    out.push_str(tail);
    out.push_str(closing);
    out.push_str(body);
    Ok(out)
}

fn insertion_index(items: &[WorkItem<'_>], key: &str) -> usize {
    let Some(pos) = schema_pos(key) else {
        return items.len();
    };
    if let Some(idx) = items
        .iter()
        .position(|item| schema_pos(&item.key).is_some_and(|q| q > pos))
    {
        return idx;
    }
    if let Some(idx) = items
        .iter()
        .rposition(|item| schema_pos(&item.key).is_some_and(|q| q <= pos))
    {
        return idx + 1;
    }
    0
}

fn render_span(key: &str, value: &FmValue, eol: &str, indent: &str) -> Result<String, FmError> {
    Ok(match value {
        FmValue::Null => format!("{indent}{key}:{eol}"),
        FmValue::Str(s) => {
            let scalar = render_scalar(key, s, eol, indent)?;
            format!("{indent}{key}: {scalar}{eol}")
        }
        FmValue::List(items) if items.is_empty() => format!("{indent}{key}: []{eol}"),
        FmValue::List(items) => {
            let mut out = format!("{indent}{key}:{eol}");
            let item_indent = format!("{indent}  ");
            for item in items {
                out.push_str(&format!(
                    "{item_indent}- {}{eol}",
                    render_scalar(key, item, eol, &item_indent)?
                ));
            }
            out
        }
    })
}

fn render_scalar(key: &str, s: &str, eol: &str, indent: &str) -> Result<String, FmError> {
    let rendered = serde_yaml::to_string(s).map_err(|source| FmError::Render {
        key: key.to_string(),
        source,
    })?;
    let rendered = rendered.trim_end_matches('\n');
    let with_eol = if eol == "\n" {
        rendered.to_string()
    } else {
        rendered.replace('\n', eol)
    };
    if indent.is_empty() || !with_eol.contains('\n') {
        return Ok(with_eol);
    }
    let sep = format!("{eol}{indent}");
    Ok(with_eol.replace(eol, &sep))
}

fn synthesize_block(
    original: &str,
    set: &[(String, FmValue)],
    eol: &str,
) -> Result<String, FmError> {
    let mut entries: Vec<(&str, &FmValue)> = Vec::new();
    for (key, value) in set {
        if let Some(entry) = entries.iter_mut().find(|(k, _)| *k == key) {
            entry.1 = value;
        } else {
            entries.push((key, value));
        }
    }
    entries.sort_by_key(|(k, _)| schema_pos(k).unwrap_or(usize::MAX));

    let bom = bom_len(original);
    let mut out = String::with_capacity(original.len() + 64);
    out.push_str(&original[..bom]);
    out.push_str(&format!("---{eol}"));
    for (key, value) in entries {
        out.push_str(&render_span(key, value, eol, "")?);
    }
    out.push_str("---");
    out.push_str(eol);
    out.push_str(&original[bom..]);
    Ok(out)
}

fn validate_patch(result: &str, patch: &FmPatch) -> Result<(), FmError> {
    if patch.set.is_empty() {
        return Ok(());
    }
    let parsed = parse(result);
    let mut last: BTreeMap<&str, &FmValue> = BTreeMap::new();
    for (key, value) in &patch.set {
        last.insert(key.as_str(), value);
    }
    for (key, expected) in last {
        let ok = match key {
            "title" => scalar_matches(&parsed.fm.title, expected),
            "type" => scalar_matches(&parsed.fm.doc_type, expected),
            "date" => scalar_matches(&parsed.fm.date, expected),
            "status" => scalar_matches(&parsed.fm.status, expected),
            "ticket" => scalar_matches(&parsed.fm.ticket, expected),
            "project" => scalar_matches(&parsed.fm.project, expected),
            "scope" => scalar_matches(&parsed.fm.scope, expected),
            "author" => scalar_matches(&parsed.fm.author, expected),
            "tags" => list_matches(&parsed.fm.tags, expected),
            "related" => list_matches(&parsed.fm.related, expected),
            other => extra_matches(parsed.fm.extra.get(other), expected),
        };
        if !ok {
            return Err(FmError::Validation(format!(
                "key `{key}` did not read back after patching"
            )));
        }
    }
    Ok(())
}

fn scalar_matches(actual: &Option<String>, expected: &FmValue) -> bool {
    match expected {
        FmValue::Str(s) => actual.as_deref() == Some(s.as_str()),
        FmValue::Null => actual.is_none(),
        FmValue::List(_) => false,
    }
}

fn list_matches(actual: &[String], expected: &FmValue) -> bool {
    match expected {
        FmValue::List(items) => actual == items.as_slice(),
        FmValue::Str(s) => actual.len() == 1 && actual[0] == *s,
        FmValue::Null => actual.is_empty(),
    }
}

fn extra_matches(actual: Option<&String>, expected: &FmValue) -> bool {
    match expected {
        FmValue::Str(s) => actual.is_some_and(|v| v == s),
        FmValue::List(items) => {
            let expected_json = serde_json::to_string(items).unwrap_or_default();
            actual.is_some_and(|v| *v == expected_json)
        }
        FmValue::Null => actual.is_none_or(|v| v.is_empty()),
    }
}
