use serde::{Deserialize, Serialize};

use super::frontmatter::{patch_frontmatter, FmPatch, FmValue};
use super::vocab::DocType;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct DocTemplate {
    pub title: String,
    #[serde(rename = "type")]
    pub doc_type: String,
    pub date: String,
    pub ticket: Option<String>,
    pub project: Option<String>,
    pub scope: String,
    pub author: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct NewDoc {
    pub file_name: String,
    pub content: String,
}

pub fn new_doc(t: &DocTemplate) -> NewDoc {
    let mut file_name = t.date.clone();
    if let Some(ticket) = t.ticket.as_deref() {
        let ticket = sanitize_ticket(ticket);
        if !ticket.is_empty() {
            file_name.push('-');
            file_name.push_str(&ticket);
        }
    }
    file_name.push('-');
    file_name.push_str(&slugify(&t.title));
    file_name.push_str(".md");

    let body = match DocType::try_parse(&t.doc_type) {
        Some(DocType::Plan) => "\n## Overview\n\n## Phases\n",
        Some(DocType::Research) => "\n## Question\n\n## Findings\n",
        Some(DocType::Handoff) => "\n## Context\n\n## Next steps\n",
        Some(DocType::Pr) => "\n## Summary\n",
        Some(DocType::Note) | None => "",
    };

    let mut set: Vec<(String, FmValue)> = Vec::new();
    let mut push_scalar = |key: &str, value: &str| {
        if !value.is_empty() {
            set.push((key.to_string(), FmValue::Str(value.to_string())));
        }
    };
    push_scalar("title", &t.title);
    push_scalar("type", &t.doc_type);
    push_scalar("date", &t.date);
    push_scalar("status", "draft");
    push_scalar("ticket", t.ticket.as_deref().unwrap_or_default());
    push_scalar("project", t.project.as_deref().unwrap_or_default());
    push_scalar("scope", &t.scope);
    push_scalar("author", &t.author);
    if !t.tags.is_empty() {
        set.push(("tags".to_string(), FmValue::List(t.tags.clone())));
    }

    let patch = FmPatch {
        set,
        remove: Vec::new(),
    };
    let content =
        patch_frontmatter(body, &patch).expect("template frontmatter must render and validate");

    NewDoc { file_name, content }
}

fn slugify(title: &str) -> String {
    const MAX: usize = 60;
    let mut out = String::new();
    let mut pending_dash = false;
    for c in title.chars() {
        if c.is_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        } else {
            pending_dash = true;
        }
        if out.len() >= MAX {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "untitled".to_string()
    } else {
        out
    }
}

fn sanitize_ticket(ticket: &str) -> String {
    ticket
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect()
}
