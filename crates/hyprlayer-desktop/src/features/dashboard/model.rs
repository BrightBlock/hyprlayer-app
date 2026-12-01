//! What the Home page shows (`Dashboard.tsx`, `Observatory.tsx`, `graph.ts`'s `buildGraph`), as
//! one value the renderer paints and the drive dump reads. GPUI-free.

use std::collections::{HashMap, HashSet};

use chrono::{Local, TimeZone as _, Timelike as _};
use hyprlayer_core::index::indexer::{DocMeta, QueryResult};
use hyprlayer_core::runtime::projects::{ConfigSummary, ProjectView};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::workstreams::ArchivedPr;
use hyprlayer_models::{PtyAgent, Stage};
use hyprlayer_server::rpc::{ArchivedWorkstreamView, WorkstreamView};
use serde::Serialize;

use super::fleet::{self, Activity, Counts, FleetItem, Picked};

const RECENT_LIMIT: usize = 5;
const PIN_SLOTS: usize = 3;
const WEEK_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const TOPIC_GROUP_MAX: usize = 6;

/// A dot, pill or border colour, named rather than resolved so the dump can read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tone {
    Edge,
    Accent,
    Attention,
    Ok,
    Bad,
    Stage(Stage),
}

#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub tone: Tone,
    pub pulse: bool,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pills {
    pub documents: u32,
    pub links: usize,
    pub projects: usize,
    pub agents_live: usize,
    pub week: usize,
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pin {
    pub id: String,
    pub project_path: String,
    pub session_id: Option<String>,
    pub label: String,
    pub tone: Tone,
    pub pulse: bool,
    /// `None` is the edge border.
    pub border: Option<Tone>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    Diff {
        additions: u32,
        deletions: u32,
        files: u32,
    },
    Text(String),
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Badge {
    Stage(Stage),
    State(Activity),
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub id: String,
    pub project_path: String,
    pub session_id: Option<String>,
    pub title: String,
    pub activity: Activity,
    pub stage: Stage,
    pub tone: Tone,
    pub pulse: bool,
    pub detail: Detail,
    pub badge: Option<Badge>,
    pub elapsed: Option<String>,
    /// The bar's width in percent.
    pub meter: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub project_path: String,
    pub title: String,
    pub project: String,
    /// `Some(merged)` for an archived row.
    pub archived: Option<bool>,
    pub tone: Tone,
    pub age: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Shipped {
    pub title: String,
    pub pr: u32,
    pub ago: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Panels {
    pub live: Vec<Card>,
    pub empty_hint: String,
    pub shipped: Option<Shipped>,
    /// The project "Start an agent" opens.
    pub start: Option<String>,
    pub recent: Vec<Row>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Home {
    pub hour: u32,
    pub date: String,
    pub greeting: String,
    pub status: Status,
    /// Thoughts aren't configured: the search sits centred, with "Get set up" below.
    pub setup: bool,
    pub documents: u32,
    pub pills: Option<Pills>,
    pub no_docs: bool,
    pub scrim: bool,
    pub pins: Vec<Pin>,
    pub panels: Option<Panels>,
}

/// `FirstRunBlank`: Home while there are no projects.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstRun {
    /// The eyebrow, `Hyprlayer <version>`.
    pub version: String,
    /// `project.open` and `nav.settings`, as the hint shows them; `None` when unbound.
    pub open_chord: Option<String>,
    pub settings_chord: Option<String>,
    /// Thoughts aren't configured, so "Finish setup" shows.
    pub finish_setup: bool,
}

pub struct Inputs<'a> {
    pub now: f64,
    /// `None` until the bootstrap is read.
    pub config: Option<&'a ConfigSummary>,
    pub projects: &'a [ProjectView],
    /// `None` while loading.
    pub workstreams: Option<&'a [WorkstreamView]>,
    pub archived: &'a [ArchivedWorkstreamView],
    pub docs: Option<&'a QueryResult>,
    pub graph: &'a Graph,
    pub open: &'a HashMap<String, Picked>,
    pub ptys: &'a [PtyAgent],
    pub registry: &'a [ActiveSession],
}

/// Thoughts aren't configured yet: `firstRun`, which also hands the graph `EMPTY_GRAPH`.
pub fn setup(config: Option<&ConfigSummary>) -> bool {
    config.is_some_and(|c| {
        !matches!(
            c,
            ConfigSummary::Ready {
                configured: true,
                ..
            }
        )
    })
}

pub fn build(i: &Inputs) -> Home {
    let local = Local
        .timestamp_millis_opt(i.now as i64)
        .single()
        .unwrap_or_else(Local::now);
    let hour = local.hour();
    let ready = match i.config {
        Some(ConfigSummary::Ready {
            user, configured, ..
        }) => Some((user.as_str(), *configured)),
        _ => None,
    };
    let setup = setup(i.config);
    let has_projects = !i.projects.is_empty();
    let views = i.workstreams.unwrap_or(&[]);
    let fleet = fleet::fold(views, i.open, i.ptys, i.registry);
    let loading = has_projects && i.workstreams.is_none();
    let status = hero_status(
        fleet.counts,
        setup || has_projects,
        loading,
        &running_stages(&fleet.live),
    );
    let project = |path: &str| project_name(i.projects, path);
    let docs = i.docs.map_or(&[][..], |d| d.items.as_slice());
    let documents = i.docs.map_or(0, |d| d.total);
    let pills = Pills {
        documents,
        links: i.graph.edges.len(),
        projects: i.projects.len(),
        agents_live: fleet.counts.running,
        week: week_count(views, i.archived, i.now),
        hint: (!docs.is_empty()).then(|| {
            let linked = i.graph.nodes.iter().filter(|n| n.degree > 0).count();
            format!(
                "The graph shows the {linked} linked of the {} most-recent documents",
                docs.len()
            )
        }),
    };
    let empty_hint = if !has_projects {
        "Add a repo to start dispatching agents."
    } else if loading {
        "Loading workstreams…"
    } else {
        "Nothing running."
    };
    let panels = Panels {
        live: fleet
            .live
            .iter()
            .map(|item| card(item, &project, i.now))
            .collect(),
        empty_hint: empty_hint.into(),
        shipped: last_shipped(i.archived, i.now),
        start: start_target(views, i.projects),
        recent: recent(&fleet.idle, i.archived, &project, i.now),
    };
    Home {
        hour,
        date: local.format("%A · %B %-d").to_string(),
        greeting: greeting(hour, ready.map(|(user, _)| user)),
        status,
        setup,
        documents,
        pills: (!setup).then_some(pills),
        no_docs: !setup && i.docs.is_some() && docs.is_empty(),
        scrim: !setup && has_projects,
        pins: if setup {
            Vec::new()
        } else {
            pins(&fleet.live, &fleet.idle)
        },
        panels: (!setup && has_projects).then_some(panels),
    }
}

/// `greetingFor`: morning from 5, afternoon from 12, evening from 18.
pub fn greeting(hour: u32, user: Option<&str>) -> String {
    let day = match hour {
        5..=11 => "morning",
        12..=17 => "afternoon",
        _ => "evening",
    };
    match user.and_then(capitalized) {
        Some(name) => format!("Good {day}, {name}"),
        None => format!("Good {day}"),
    }
}

fn capitalized(user: &str) -> Option<String> {
    let mut chars = user.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

/// `heroStatus`.
fn hero_status(counts: Counts, has_projects: bool, loading: bool, stages: &[&str]) -> Status {
    let status = |tone, pulse, text: String| Status { tone, pulse, text };
    if !has_projects {
        return status(
            Tone::Edge,
            false,
            "Add a repo to start dispatching agents".into(),
        );
    }
    if loading {
        return status(Tone::Edge, false, "Loading workstreams…".into());
    }
    let agents = |n: usize| format!("{n} agent{}", if n == 1 { "" } else { "s" });
    let tail: Vec<String> = [
        (counts.errors, "errored"),
        (counts.review, "in review"),
        (counts.queued, "queued"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    let joined = |head: Vec<String>| {
        head.into_iter()
            .chain(tail.clone())
            .collect::<Vec<_>>()
            .join(" · ")
    };
    if counts.needs_you > 0 {
        let running = (counts.running > 0).then(|| format!("{} running", counts.running));
        let head = [
            Some(format!("{} waiting on you", agents(counts.needs_you))),
            running,
        ];
        return status(
            Tone::Attention,
            true,
            joined(head.into_iter().flatten().collect()),
        );
    }
    if counts.running > 0 {
        let stages = if stages.is_empty() {
            String::new()
        } else {
            format!(", {}", stages.join(" · "))
        };
        let head = format!("{} running{stages}", agents(counts.running));
        return status(Tone::Accent, true, joined(vec![head]));
    }
    if !tail.is_empty() {
        let tone = if counts.errors > 0 {
            Tone::Bad
        } else {
            Tone::Ok
        };
        return status(tone, false, tail.join(" · "));
    }
    status(Tone::Ok, false, "All quiet. No agents running".into())
}

fn running_stages<'a>(live: &[FleetItem<'a>]) -> Vec<&'a str> {
    live.iter()
        .filter(|l| l.activity.running())
        .map(|l| l.view.item.stage.as_str())
        .fold(Vec::new(), |mut out, stage| {
            if !out.contains(&stage) {
                out.push(stage);
            }
            out
        })
}

fn project_name(projects: &[ProjectView], path: &str) -> String {
    projects
        .iter()
        .find(|p| p.path == path)
        .map(|p| p.mapped_name.clone())
        .or_else(|| path.rsplit(['/', '\\']).next().map(str::to_string))
        .unwrap_or_else(|| path.to_string())
}

/// `liveTone`: (dot, pulse, border).
fn live_tone(item: &FleetItem) -> (Tone, bool, Tone) {
    match item.activity {
        Activity::NeedsYou => (Tone::Attention, true, Tone::Attention),
        Activity::Error => (Tone::Bad, false, Tone::Bad),
        Activity::Review => (Tone::Ok, false, Tone::Ok),
        Activity::Working | Activity::Background => {
            let stage = Tone::Stage(item.view.item.stage);
            (stage, true, stage)
        }
    }
}

fn card(item: &FleetItem, project: &dyn Fn(&str) -> String, now: f64) -> Card {
    let w = &item.view.item;
    let git = &item.view.git;
    let running = item.activity.running();
    let (tone, pulse, _) = live_tone(item);
    let detail = if item.activity == Activity::Review && git.dirty > 0 {
        Detail::Diff {
            additions: git.additions,
            deletions: git.deletions,
            files: git.dirty,
        }
    } else {
        let line = item.line.clone().unwrap_or_else(|| {
            if item.activity == Activity::Review {
                "turn finished, ready for review".into()
            } else {
                w.branch.clone()
            }
        });
        let queued = if item.queued > 0 {
            format!(" · +{} queued", item.queued)
        } else {
            String::new()
        };
        Detail::Text(format!("{} · {line}{queued}", project(&w.project_path)))
    };
    let badge = if running {
        Some(Badge::Stage(w.stage))
    } else {
        matches!(
            item.activity,
            Activity::NeedsYou | Activity::Error | Activity::Review
        )
        .then_some(Badge::State(item.activity))
    };
    Card {
        id: w.id.clone(),
        project_path: w.project_path.clone(),
        session_id: item.session_id.clone(),
        title: w.title.clone(),
        activity: item.activity,
        stage: w.stage,
        tone,
        pulse,
        detail,
        badge,
        elapsed: item
            .since
            .filter(|_| running)
            .map(|since| short_elapsed(now - since)),
        meter: item
            .meter
            .filter(|_| running)
            .map(|m| ((m.fraction * 100.0).round() as u32).max(2)),
    }
}

fn pins(live: &[FleetItem], idle: &[&WorkstreamView]) -> Vec<Pin> {
    let lit = live.iter().take(PIN_SLOTS).map(|item| {
        let w = &item.view.item;
        let (tone, pulse, border) = live_tone(item);
        let pr = w
            .pr_number
            .map(|n| format!(" → PR #{n}"))
            .unwrap_or_default();
        let what = if item.activity.running() {
            w.stage.as_str().to_string()
        } else {
            item.activity.as_str().replacen('-', " ", 1)
        };
        Pin {
            id: w.id.clone(),
            project_path: w.project_path.clone(),
            session_id: item.session_id.clone(),
            label: format!("{}{pr} · {what}", w.title),
            tone,
            pulse,
            border: Some(border),
        }
    });
    let mut quiet = idle.to_vec();
    quiet.sort_by(|a, b| b.item.updated_at.total_cmp(&a.item.updated_at));
    let quiet = quiet.into_iter().map(|v| Pin {
        id: v.item.id.clone(),
        project_path: v.item.project_path.clone(),
        session_id: None,
        label: v.item.title.clone(),
        tone: Tone::Stage(v.item.stage),
        pulse: false,
        border: None,
    });
    lit.chain(quiet).take(PIN_SLOTS).collect()
}

fn recent(
    idle: &[&WorkstreamView],
    archived: &[ArchivedWorkstreamView],
    project: &dyn Fn(&str) -> String,
    now: f64,
) -> Vec<Row> {
    let active = idle.iter().map(|v| {
        (
            v.item.updated_at,
            Row {
                id: v.item.id.clone(),
                project_path: v.item.project_path.clone(),
                title: v.item.title.clone(),
                project: project(&v.item.project_path),
                archived: None,
                tone: Tone::Stage(v.item.stage),
                age: String::new(),
            },
        )
    });
    let gone = archived.iter().map(|a| {
        let merged = matches!(a.info.pr, ArchivedPr::Merged { .. });
        (
            a.item.archived_at.unwrap_or(a.item.updated_at),
            Row {
                id: a.item.id.clone(),
                project_path: a.item.project_path.clone(),
                title: a.item.title.clone(),
                project: project(&a.item.project_path),
                archived: Some(merged),
                tone: if merged { Tone::Ok } else { Tone::Edge },
                age: String::new(),
            },
        )
    });
    let mut rows: Vec<(f64, Row)> = active.chain(gone).collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    rows.into_iter()
        .take(RECENT_LIMIT)
        .map(|(at, row)| Row {
            age: relative_time(at, now).replace(" ago", ""),
            ..row
        })
        .collect()
}

/// The first archived workstream with a PR, in the server's order.
fn last_shipped(archived: &[ArchivedWorkstreamView], now: f64) -> Option<Shipped> {
    archived.iter().find_map(|a| {
        let pr = a.item.pr_number?;
        Some(Shipped {
            title: a.item.title.clone(),
            pr,
            ago: relative_time(a.item.archived_at.unwrap_or(a.item.updated_at), now),
        })
    })
}

fn week_count(views: &[WorkstreamView], archived: &[ArchivedWorkstreamView], now: f64) -> usize {
    let cutoff = now - WEEK_MS;
    let touched = views.iter().filter(|v| v.item.updated_at >= cutoff).count();
    let retired = archived
        .iter()
        .filter(|a| a.item.archived_at.unwrap_or(0.0) >= cutoff)
        .count();
    touched + retired
}

/// The most recently updated workstream's project, else the first project.
fn start_target(views: &[WorkstreamView], projects: &[ProjectView]) -> Option<String> {
    views
        .iter()
        .reduce(|a, b| {
            if b.item.updated_at > a.item.updated_at {
                b
            } else {
                a
            }
        })
        .map(|v| v.item.project_path.clone())
        .or_else(|| projects.first().map(|p| p.path.clone()))
}

fn age_token(minutes: u64) -> String {
    let hours = minutes / 60;
    let days = hours / 24;
    let weeks = days / 7;
    if minutes < 60 {
        format!("{minutes}m")
    } else if hours < 24 {
        format!("{hours}h")
    } else if days < 7 {
        format!("{days}d")
    } else if weeks < 5 {
        format!("{weeks}w")
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    }
}

/// `formatCompactAge`.
pub fn compact_age(at: f64, now: f64) -> String {
    age_token(((now - at) / 60_000.0).floor().max(0.0) as u64)
}

/// `formatRelativeTime`.
pub fn relative_time(at: f64, now: f64) -> String {
    let seconds = ((now - at) / 1000.0).floor().max(0.0) as u64;
    match seconds {
        0..10 => "just now".into(),
        10..60 => format!("{seconds}s ago"),
        _ => format!("{} ago", age_token(seconds / 60)),
    }
}

/// `formatElapsed`.
pub fn format_elapsed(ms: f64) -> String {
    let secs = ms.max(0.0) / 1000.0;
    if secs < 60.0 {
        return format!("{secs:.1}s");
    }
    let mins = (secs / 60.0).floor() as u64;
    if mins < 60 {
        return format!("{mins}m {:02}s", (secs % 60.0).floor() as u64);
    }
    format!("{}h {:02}m", mins / 60, mins % 60)
}

/// `shortElapsed`.
fn short_elapsed(ms: f64) -> String {
    match (ms / 60_000.0).floor() {
        m if m < 1.0 => "<1m".into(),
        m if m < 60.0 => format!("{m}m"),
        _ => format_elapsed(ms),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub degree: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    Ref,
    Topic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub source: String,
    pub target: String,
    pub kind: EdgeKind,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

/// `docTitle`.
fn doc_title(doc: &DocMeta) -> String {
    doc.fm
        .title
        .clone()
        .unwrap_or_else(|| base(&doc.rel_path).to_string())
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn strip_md(name: &str) -> &str {
    let cut = name.len().saturating_sub(3);
    match name.get(cut..) {
        Some(ext) if ext.eq_ignore_ascii_case(".md") => &name[..cut],
        _ => name,
    }
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    values.into_iter().fold(Vec::new(), |mut out, v| {
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
        out
    })
}

fn doc_keys(doc: &DocMeta) -> Vec<String> {
    let name = base(&doc.rel_path);
    unique([
        doc.id.to_lowercase(),
        doc.rel_path.to_lowercase(),
        name.to_lowercase(),
        strip_md(name).to_lowercase(),
        doc_title(doc).to_lowercase(),
    ])
}

fn related_candidates(related: &str) -> Vec<String> {
    let lower = related.trim().to_lowercase();
    let n = lower.strip_prefix("[[").unwrap_or(&lower);
    let n = n.strip_suffix("]]").unwrap_or(n);
    let name = base(n);
    unique([n.to_string(), name.to_string(), strip_md(name).to_string()])
}

/// `buildGraph`: `related` refs resolved by id, path, filename or title (an ambiguous key resolves
/// nothing), then topic edges between docs sharing a ticket or tag, in groups of 2 to 6.
pub fn build_graph(docs: &[DocMeta]) -> Graph {
    let (key_to_id, ambiguous) = docs.iter().fold(
        (HashMap::<String, &str>::new(), HashSet::<String>::new()),
        |(mut keys, mut ambiguous), doc| {
            for key in doc_keys(doc) {
                match keys.get(&key) {
                    None => {
                        keys.insert(key, &doc.id);
                    }
                    Some(id) if *id != doc.id => {
                        ambiguous.insert(key);
                    }
                    Some(_) => {}
                }
            }
            (keys, ambiguous)
        },
    );
    let resolve = |key: &String| {
        (!ambiguous.contains(key))
            .then(|| key_to_id.get(key).copied())
            .flatten()
    };
    let refs = docs.iter().flat_map(|doc| {
        doc.fm.related.iter().filter_map(|related| {
            related_candidates(related)
                .iter()
                .find_map(resolve)
                .map(|target| (doc.id.as_str(), target, EdgeKind::Ref))
        })
    });
    let buckets = docs
        .iter()
        .fold(Vec::<(String, Vec<&str>)>::new(), |mut buckets, doc| {
            let ticket = doc
                .fm
                .ticket
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| format!("ticket:{}", t.to_lowercase()));
            let tags = doc
                .fm
                .tags
                .iter()
                .map(|t| t.trim().to_lowercase())
                .filter(|t| !t.is_empty())
                .map(|t| format!("tag:{t}"));
            for key in ticket.into_iter().chain(tags) {
                match buckets.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, ids)) => ids.push(&doc.id),
                    None => buckets.push((key, vec![&doc.id])),
                }
            }
            buckets
        });
    let topics = buckets
        .iter()
        .filter(|(_, ids)| (2..=TOPIC_GROUP_MAX).contains(&ids.len()))
        .flat_map(|(_, ids)| {
            ids.iter()
                .enumerate()
                .flat_map(move |(i, a)| ids[i + 1..].iter().map(move |b| (*a, *b, EdgeKind::Topic)))
        });
    let mut seen = HashSet::new();
    let edges: Vec<Edge> = refs
        .chain(topics)
        .filter(|(a, b, _)| a != b && seen.insert(if a < b { (*a, *b) } else { (*b, *a) }))
        .map(|(a, b, kind)| Edge {
            source: a.to_string(),
            target: b.to_string(),
            kind,
        })
        .collect();
    let degree = edges
        .iter()
        .fold(HashMap::<&str, usize>::new(), |mut d, e| {
            *d.entry(e.source.as_str()).or_default() += 1;
            *d.entry(e.target.as_str()).or_default() += 1;
            d
        });
    let nodes = docs
        .iter()
        .map(|doc| Node {
            id: doc.id.clone(),
            title: doc_title(doc),
            kind: doc
                .fm
                .doc_type
                .clone()
                .unwrap_or_else(|| "other".into())
                .to_lowercase(),
            degree: degree.get(doc.id.as_str()).copied().unwrap_or(0),
        })
        .collect();
    Graph { nodes, edges }
}
