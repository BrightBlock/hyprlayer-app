//! The Library's state as data (`libraryBoxes.ts`, `librarySearch.ts`, `DocFilters.tsx`,
//! `mailDates.ts`, `libraryScope.ts`): what the page shows is a `Search`, and every read is built
//! from it.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, TimeZone};
use hyprlayer_core::docs::vocab::{DocStatus, DocType};
use hyprlayer_core::index::indexer::{DocMeta, SortKey, TagMode, ThoughtQuery};
use hyprlayer_core::index::DocCounts;
use hyprlayer_models::Harness;
use hyprlayer_ui::icon::Key;
use serde::{Deserialize, Serialize};

pub const PAGE: u32 = 50;
/// `MIN_DOC_TEXT_QUERY`: shorter text doesn't search.
const MIN_TEXT: usize = 3;
pub const NAV_W: f32 = 208.0;
pub const LIST_W: f32 = 344.0;
/// `SIDE_PANEL_MIN`: the list's fixed width in the narrow layout.
pub const SIDE_PANEL_MIN: f32 = 220.0;
pub const LIST_MIN: f32 = 280.0;
pub const LIST_MAX: f32 = 480.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Smart,
    Types,
    Status,
}

/// The dimension a box filters on; it wins over the list filter on that dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owns {
    Nothing,
    Unread,
    Type(DocType),
    Status(DocStatus),
}

#[derive(Debug, PartialEq, Eq)]
pub struct LibraryBox {
    pub key: &'static str,
    pub label: &'static str,
    pub icon: Key,
    pub group: Group,
    pub owns: Owns,
}

const fn type_box(t: DocType, key: &'static str, label: &'static str, icon: Key) -> LibraryBox {
    LibraryBox {
        key,
        label,
        icon,
        group: Group::Types,
        owns: Owns::Type(t),
    }
}

/// `LIBRARY_BOXES`, in nav order.
pub const BOXES: [LibraryBox; 10] = [
    LibraryBox {
        key: "all",
        label: "All thoughts",
        icon: Key::Inbox,
        group: Group::Smart,
        owns: Owns::Nothing,
    },
    LibraryBox {
        key: "new",
        label: "New",
        icon: Key::Unread,
        group: Group::Smart,
        owns: Owns::Unread,
    },
    LibraryBox {
        key: "drafts",
        label: "Drafts",
        icon: Key::Draft,
        group: Group::Smart,
        owns: Owns::Status(DocStatus::Draft),
    },
    type_box(DocType::Plan, "plan", "Plans", Key::Tasks),
    type_box(DocType::Research, "research", "Research", Key::Research),
    type_box(DocType::Handoff, "handoff", "Handoffs", Key::Handoff),
    type_box(DocType::Note, "note", "Notes", Key::Note),
    type_box(DocType::Pr, "pr", "PRs", Key::PullRequest),
    LibraryBox {
        key: "implemented",
        label: "Implemented",
        icon: Key::Validate,
        group: Group::Status,
        owns: Owns::Status(DocStatus::Implemented),
    },
    LibraryBox {
        key: "archived",
        label: "Archived",
        icon: Key::Archive,
        group: Group::Status,
        owns: Owns::Status(DocStatus::Archived),
    },
];

/// `asLibraryBox`.
pub fn library_box(key: &str) -> &'static LibraryBox {
    BOXES.iter().find(|b| b.key == key).unwrap_or(&BOXES[0])
}

impl LibraryBox {
    /// `boxCount`.
    pub fn count(&self, counts: &DocCounts) -> u32 {
        match self.owns {
            Owns::Nothing => counts.total,
            Owns::Unread => counts.unread,
            Owns::Status(s) => counts
                .statuses
                .iter()
                .find(|c| c.status == s)
                .map_or(0, |c| c.count),
            Owns::Type(t) => counts
                .types
                .iter()
                .find(|c| c.doc_type == t)
                .map_or(0, |c| c.count),
        }
    }
}

/// `DOC_TYPE_META`'s singular labels and icons.
pub fn type_label(t: DocType) -> &'static str {
    match t {
        DocType::Plan => "Plan",
        DocType::Research => "Research",
        DocType::Handoff => "Handoff",
        DocType::Note => "Note",
        DocType::Pr => "PR",
    }
}

/// `docTypeIcon`.
pub fn type_icon(t: Option<&str>) -> Key {
    match t {
        Some("external") => Key::External,
        _ => t
            .and_then(DocType::try_parse)
            .and_then(|t| BOXES.iter().find(|b| b.owns == Owns::Type(t)))
            .map_or(Key::DocText, |b| b.icon),
    }
}

pub fn status_label(s: DocStatus) -> &'static str {
    match s {
        DocStatus::Draft => "Draft",
        DocStatus::Active => "Active",
        DocStatus::Implemented => "Implemented",
        DocStatus::Superseded => "Superseded",
        DocStatus::Archived => "Archived",
    }
}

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

    fn sort_key(self) -> SortKey {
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

    fn query(&self) -> ThoughtQuery {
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Search {
    pub project: Option<String>,
    #[serde(rename = "box")]
    pub boxed: Option<String>,
    pub sort: Sort,
    pub filters: Filters,
    pub q: String,
}

impl Search {
    pub fn library_box(&self) -> &'static LibraryBox {
        library_box(self.boxed.as_deref().unwrap_or("all"))
    }

    fn text(&self) -> Option<String> {
        (self.q.chars().count() >= MIN_TEXT).then(|| self.q.clone())
    }

    /// `libraryFiltersActive`: a box is a filter, so an empty New box isn't an empty library.
    pub fn narrowed(&self) -> bool {
        self.filters.active() || self.library_box().owns != Owns::Nothing || self.text().is_some()
    }

    /// `docQueryFromSearch` over `pages` pages from the top, so a re-read covers every page shown.
    pub fn list_query(&self, pages: u32) -> ThoughtQuery {
        let text = self.text();
        let base = ThoughtQuery {
            sort: if text.is_some() {
                SortKey::Relevance
            } else {
                self.sort.sort_key()
            },
            text,
            projects: self.project.iter().cloned().collect(),
            limit: Some(PAGE * pages.max(1)),
            ..self.filters.query()
        };
        match self.library_box().owns {
            Owns::Nothing => base,
            Owns::Unread => ThoughtQuery {
                unread_only: true,
                ..base
            },
            Owns::Type(t) => ThoughtQuery {
                types: vec![t.as_str().into()],
                ..base
            },
            Owns::Status(s) => ThoughtQuery {
                statuses: vec![s.as_str().into()],
                ..base
            },
        }
    }

    /// `countFiltersFromSearch`: the nav counts the list each box opens.
    pub fn count_filters(&self) -> Option<ThoughtQuery> {
        self.filters.active().then(|| self.filters.query())
    }

    /// Mtime and date lists group by day; relevance and title don't.
    pub fn grouped(&self) -> bool {
        self.text().is_none() && self.sort != Sort::Title
    }
}

/// `useLibraryScope` and the Library's `uiStore` sizes, kept per host in `HostState`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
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

/// `docTitle`.
pub fn doc_title(doc: &DocMeta) -> String {
    doc.fm.title.clone().unwrap_or_else(|| {
        doc.rel_path
            .rsplit('/')
            .next()
            .unwrap_or(&doc.rel_path)
            .to_string()
    })
}

pub fn harness_label(h: Harness) -> &'static str {
    match h {
        Harness::Claude => "Claude",
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
    }
}

/// `fromLabel`.
pub fn from_label(doc: &DocMeta) -> Option<String> {
    let agent = doc.agent.as_ref().map(|a| harness_label(a.harness));
    match (doc.fm.author.as_deref(), agent) {
        (Some(author), Some(agent)) => Some(format!("{author} with {agent}")),
        (author, agent) => agent.or(author).map(str::to_string),
    }
}

/// `ticketLabel`: a ticket URL shows its last path segment.
pub fn ticket_label(ticket: &str) -> String {
    let lower = ticket.to_ascii_lowercase();
    let rest = ["https://", "http://"]
        .iter()
        .find_map(|p| lower.starts_with(p).then(|| &ticket[p.len()..]));
    rest.and_then(|r| {
        let path = r.split(['?', '#']).next().unwrap_or(r);
        path.split('/').skip(1).filter(|s| !s.is_empty()).last()
    })
    .map_or_else(|| ticket.to_string(), str::to_string)
}

/// `initials`.
pub fn initials(handle: &str) -> Option<String> {
    let words: Vec<&str> = handle
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-'))
        .filter(|w| !w.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => return None,
        [one] => one.chars().take(2).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    Some(letters.to_uppercase())
}

pub fn plural(n: u32, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// A row's stamp: `(epoch ms, date only)`.
pub type Stamp = (f64, bool);

/// `parseDocDate`: `YYYY-MM-DD` is local midnight, not UTC.
fn parse_doc_date(date: Option<&str>) -> Option<Stamp> {
    let date = date?.trim();
    let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .filter(|_| date.len() == 10);
    match day {
        Some(d) => Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0)?)
            .earliest()
            .map(|t| (t.timestamp_millis() as f64, true)),
        None => DateTime::parse_from_rfc3339(date)
            .ok()
            .map(|t| t.timestamp_millis())
            .or_else(|| local_date_time(date))
            .map(|ms| (ms as f64, false)),
    }
}

/// `Date.parse` reads a date-time without an offset as local time.
fn local_date_time(date: &str) -> Option<i64> {
    [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(date, f).ok())
    .and_then(|t| Local.from_local_datetime(&t).earliest())
    .map(|t| t.timestamp_millis())
}

/// `rowStamp`.
pub fn row_stamp(doc: &DocMeta, sort: Sort) -> Stamp {
    (sort == Sort::Date)
        .then(|| parse_doc_date(doc.fm.date.as_deref()))
        .flatten()
        .unwrap_or((doc.mtime_ms, false))
}

fn local(ms: f64) -> DateTime<Local> {
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .unwrap_or_else(Local::now)
}

fn days_ago(ms: f64, now: DateTime<Local>) -> i64 {
    (now.date_naive() - local(ms).date_naive()).num_days()
}

/// `dateGroup`.
pub fn date_group(ms: f64, now: DateTime<Local>) -> &'static str {
    match days_ago(ms, now) {
        ..=0 => "Today",
        1 => "Yesterday",
        2..=6 => "This week",
        _ => "Earlier",
    }
}

/// `mailTime`: a date-only stamp has no time of day to show.
pub fn mail_time((ms, date_only): Stamp, now: DateTime<Local>) -> String {
    let at = local(ms);
    match days_ago(ms, now) {
        ..=0 if date_only => "Today".into(),
        ..=0 => at.format("%H:%M").to_string(),
        1 => "Yesterday".into(),
        _ if at.year() == now.year() => at.format("%b %-d").to_string(),
        _ => at.format("%b %-d, %Y").to_string(),
    }
}
