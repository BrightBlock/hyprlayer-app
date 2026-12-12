//! Persisted Library search, filter, sort, and per-host memory state (`HostState::library`).

use std::collections::BTreeMap;

use hyprlayer_core::index::indexer::{SortKey, TagMode, ThoughtQuery};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Mtime,
    Date,
    Title,
}

impl Sort {
    pub const ALL: [(Sort, &'static str); 3] = [
        (Sort::Mtime, "Modified"),
        (Sort::Date, "Date"),
        (Sort::Title, "Title"),
    ];

    pub fn key(self) -> &'static str {
        match self {
            Sort::Mtime => "mtime",
            Sort::Date => "date",
            Sort::Title => "title",
        }
    }

    pub fn sort_key(self) -> SortKey {
        match self {
            Sort::Mtime => SortKey::Mtime,
            Sort::Date => SortKey::Date,
            Sort::Title => SortKey::Title,
        }
    }
}

/// The list filters (`ListFilterPopover`); one value each, the tag a comma list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub doc_type: Option<String>,
    pub status: Option<String>,
    pub scope: Option<String>,
    pub author: Option<String>,
    pub tag: Option<String>,
}

fn split(value: &Option<String>) -> Vec<String> {
    value
        .iter()
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

impl Filters {
    /// `listFiltersActive`.
    pub fn active(&self) -> bool {
        [
            &self.doc_type,
            &self.status,
            &self.scope,
            &self.author,
            &self.tag,
        ]
        .iter()
        .any(|v| v.is_some())
    }

    pub fn query(&self) -> ThoughtQuery {
        ThoughtQuery {
            types: split(&self.doc_type),
            statuses: split(&self.status),
            scopes: split(&self.scope),
            authors: split(&self.author),
            tags: split(&self.tag),
            tag_mode: TagMode::Or,
            ..ThoughtQuery::default()
        }
    }
}

/// `LibrarySearch`: what the page shows. `project` is a thoughts project name.
/// Older builds saved a folder project's missing scope as `""`, which matches no thoughts.
fn scope<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(d).map(|s| s.filter(|s| !s.is_empty()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Search {
    #[serde(deserialize_with = "scope")]
    pub project: Option<String>,
    #[serde(rename = "box")]
    pub boxed: Option<String>,
    pub sort: Sort,
    pub filters: Filters,
    pub q: String,
}

/// `useLibraryScope` and the Library's `uiStore` sizes, kept per host in `HostState`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    #[serde(deserialize_with = "scope")]
    pub last_project: Option<String>,
    pub last_search: Option<Search>,
    pub by_project: BTreeMap<String, Search>,
    /// Thoughts project names, in pin order.
    pub pinned: Vec<String>,
    pub list_width: Option<f32>,
    pub nav_collapsed: bool,
    /// The open doc, with the last search and with each project's.
    pub last_doc: Option<String>,
    pub doc_by_project: BTreeMap<String, String>,
    /// `docWide` off.
    pub doc_narrow: bool,
    /// `docRailOpen` off.
    pub rail_hidden: bool,
    pub rail_width: Option<f32>,
    pub contents_collapsed: bool,
    pub properties_collapsed: bool,
}
