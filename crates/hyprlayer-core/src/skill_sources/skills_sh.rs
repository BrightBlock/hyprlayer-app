use std::collections::{BTreeMap, BTreeSet};
use std::sync::Once;

pub use hyprlayer_models::SkillsShTopic;
use serde::{Deserialize, Serialize};

use crate::env::{RuntimeEnvironment, https_or_loopback_http};
use crate::error::{CoreError, Result};

use super::github::parse_owner_repo;

pub const DEFAULT_API: &str = "https://skills.sh";
const API_VAR: &str = "HYPRLAYER_SKILLS_API_URL";
const TOPIC_MAX_ROWS: usize = 500;
const OFFICIAL_MAX_ROWS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSearchResult {
    pub name: String,
    pub source: String,
    pub skill_id: String,
    pub installs: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_official: bool,
}

/// The skills.sh leaderboards its own site pages through (`/api/skills/{view}/{page}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkillsShView {
    AllTime,
    Trending,
    Hot,
}

impl SkillsShView {
    pub fn as_str(self) -> &'static str {
        match self {
            SkillsShView::AllTime => "all-time",
            SkillsShView::Trending => "trending",
            SkillsShView::Hot => "hot",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillLeaderboardPage {
    pub skills: Vec<SkillSearchResult>,
    pub has_more: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    skills: Vec<Row>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    name: String,
    source: String,
    skill_id: String,
    #[serde(default)]
    installs: Option<f64>,
    #[serde(default)]
    is_official: Option<bool>,
}

/// The test knob accepts `https://` or loopback `http://`; anything else is ignored.
pub fn api_base(env: &RuntimeEnvironment) -> String {
    static WARNED: Once = Once::new();
    let Some(raw) = env.var(API_VAR).and_then(|v| v.to_str()) else {
        return DEFAULT_API.to_string();
    };
    WARNED.call_once(|| tracing::warn!("{API_VAR} is set; skills.sh searches go to {raw}"));
    if https_or_loopback_http(raw) {
        return raw.trim_end_matches('/').to_string();
    }
    tracing::warn!("{API_VAR} must be https:// or loopback http://; ignoring it");
    DEFAULT_API.to_string()
}

fn is_valid_owner(s: &str) -> bool {
    (1..=39).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn valid_owner(raw: &str) -> Option<&str> {
    let owner = raw.trim();
    is_valid_owner(owner).then_some(owner)
}

pub fn search_url(base: &str, query: &str, limit: u32) -> Result<String> {
    let url = reqwest::Url::parse_with_params(
        &format!("{}/api/search", base.trim_end_matches('/')),
        [("q", query), ("limit", &limit.to_string())],
    )
    .map_err(|e| CoreError::SkillFetchFailed {
        detail: e.to_string(),
    })?;
    Ok(url.to_string())
}

pub fn search_owner_url(base: &str, query: &str, owner: &str, limit: u32) -> Result<String> {
    let url = reqwest::Url::parse_with_params(
        &format!("{}/api/search", base.trim_end_matches('/')),
        [
            ("q", query),
            ("owner", owner),
            ("limit", &limit.to_string()),
        ],
    )
    .map_err(|e| CoreError::SkillFetchFailed {
        detail: e.to_string(),
    })?;
    Ok(url.to_string())
}

pub fn leaderboard_url(base: &str, view: SkillsShView, page: u32) -> String {
    format!(
        "{}/api/skills/{}/{page}",
        base.trim_end_matches('/'),
        view.as_str()
    )
}

pub fn topic_url(base: &str, topic: SkillsShTopic) -> String {
    format!("{}/topic/{}", base.trim_end_matches('/'), topic.as_str())
}

pub fn official_url(base: &str) -> String {
    format!("{}/official", base.trim_end_matches('/'))
}

pub fn parse_search(body: &str) -> Result<Vec<SkillSearchResult>> {
    Ok(parse(body)?.skills)
}

pub fn parse_owner_search(body: &str, owner: &str) -> Result<Vec<SkillSearchResult>> {
    Ok(parse(body)?
        .skills
        .into_iter()
        .filter(|row| {
            row.source
                .split_once('/')
                .is_some_and(|(o, _)| o.eq_ignore_ascii_case(owner))
        })
        .collect())
}

pub fn parse_leaderboard(body: &str) -> Result<SkillLeaderboardPage> {
    parse(body)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfficialPayload {
    owners: Vec<OfficialOwner>,
    total_skills: usize,
}

#[derive(Deserialize)]
struct OfficialOwner {
    owner: String,
    repos: Vec<OfficialRepo>,
}

#[derive(Deserialize)]
struct OfficialRepo {
    repo: String,
    skills: Vec<OfficialSkill>,
}

#[derive(Deserialize)]
struct OfficialSkill {
    name: String,
    #[serde(default)]
    installs: Option<f64>,
}

pub fn parse_official_page(body: &str) -> Result<Vec<SkillSearchResult>> {
    let flight = extract_next_flight(body);
    let payload =
        extract_official_payload(&flight).ok_or_else(|| CoreError::SkillSourceUnreadable {
            detail: "official page held no readable skill catalog".into(),
        })?;
    let mut seen: usize = 0;
    let mut by_key: BTreeMap<(String, String), SkillSearchResult> = BTreeMap::new();
    'walk: for owner_entry in payload.owners {
        let owner_ok = is_valid_owner(&owner_entry.owner);
        for repo_entry in owner_entry.repos {
            let source = owner_ok
                .then(|| parse_owner_repo(&repo_entry.repo))
                .flatten()
                .filter(|src| {
                    src.split_once('/')
                        .is_some_and(|(o, _)| o.eq_ignore_ascii_case(&owner_entry.owner))
                });
            for skill in repo_entry.skills {
                if seen >= OFFICIAL_MAX_ROWS {
                    break 'walk;
                }
                seen += 1;
                let Some(source) = source.as_ref() else {
                    continue;
                };
                if !is_valid_official_name(&skill.name)
                    || skill.installs.is_some_and(|n| !n.is_finite() || n < 0.0)
                {
                    continue;
                }
                let key = (source.clone(), skill.name.clone());
                match by_key.get_mut(&key) {
                    Some(existing) => {
                        if skill.installs.unwrap_or(0.0) > existing.installs.unwrap_or(0.0) {
                            existing.installs = skill.installs;
                        }
                    }
                    None => {
                        by_key.insert(
                            key,
                            SkillSearchResult {
                                name: skill.name.clone(),
                                source: source.clone(),
                                skill_id: skill.name,
                                installs: skill.installs,
                                is_official: true,
                            },
                        );
                    }
                }
            }
        }
    }
    if seen < payload.total_skills || by_key.is_empty() {
        return Err(CoreError::SkillSourceUnreadable {
            detail: "official page skill catalog was incomplete".into(),
        });
    }
    let mut rows: Vec<SkillSearchResult> = by_key.into_values().collect();
    rows.sort_by(|a, b| {
        b.installs
            .unwrap_or(0.0)
            .total_cmp(&a.installs.unwrap_or(0.0))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(rows)
}

fn extract_next_flight(body: &str) -> String {
    const MARKER: &str = "self.__next_f.push(";
    let bytes = body.as_bytes();
    let mut out = String::new();
    let mut pos = 0;
    while let Some(rel) = body[pos..].find(MARKER) {
        let mut i = pos + rel + MARKER.len();
        i = skip_ws(bytes, i);
        if bytes.get(i) != Some(&b'[') {
            pos = i;
            continue;
        }
        i = skip_ws(bytes, i + 1);
        if bytes.get(i) != Some(&b'1') {
            pos = i;
            continue;
        }
        i = skip_ws(bytes, i + 1);
        if bytes.get(i) != Some(&b',') {
            pos = i;
            continue;
        }
        i = skip_ws(bytes, i + 1);
        if bytes.get(i) != Some(&b'"') {
            pos = i;
            continue;
        }
        let Some(end) = find_json_string_end(bytes, i) else {
            break;
        };
        if let Ok(chunk) = serde_json::from_str::<String>(&body[i..=end]) {
            out.push_str(&chunk);
        }
        pos = end + 1;
    }
    out
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn find_json_string_end(bytes: &[u8], open_quote: usize) -> Option<usize> {
    let mut i = open_quote + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn extract_official_payload(flight: &str) -> Option<OfficialPayload> {
    let bytes = flight.as_bytes();
    for (idx, _) in flight.match_indices("\"owners\":") {
        let line_start = bytes[..idx]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |p| p + 1);
        let mut checked = 0usize;
        let mut cur = idx;
        while cur > line_start && checked < 16 {
            let Some(rel) = bytes[line_start..cur].iter().rposition(|&b| b == b'{') else {
                break;
            };
            let brace = line_start + rel;
            checked += 1;
            if let Some(Ok(payload)) = serde_json::Deserializer::from_str(&flight[brace..])
                .into_iter::<OfficialPayload>()
                .next()
            {
                return Some(payload);
            }
            cur = brace;
        }
    }
    None
}

fn is_valid_official_name(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed.len() == s.len()
        && s.len() <= 128
        && !s.starts_with('.')
        && !s.contains("..")
        && !s.chars().any(char::is_control)
}

pub fn parse_topic_page(body: &str) -> Result<Vec<SkillSearchResult>> {
    let bytes = body.as_bytes();
    let mut i = 0;
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    while i < bytes.len() && rows.len() < TOPIC_MAX_ROWS {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        i += rel;
        if bytes[i..].starts_with(b"<!--") {
            i = skip_comment(bytes, i);
            continue;
        }
        if starts_open_tag(bytes, i, b"script") {
            i = skip_raw_element(bytes, i, b"script");
            continue;
        }
        if starts_open_tag(bytes, i, b"style") {
            i = skip_raw_element(bytes, i, b"style");
            continue;
        }
        if bytes
            .get(i + 1)
            .is_some_and(|b| b.eq_ignore_ascii_case(&b'a'))
            && bytes.get(i + 2).is_some_and(u8::is_ascii_whitespace)
        {
            let (href, next) = parse_anchor_href(bytes, i + 2);
            i = next;
            if let Some((source, skill)) = href.and_then(parse_topic_href)
                && seen.insert((source.clone(), skill.clone()))
            {
                rows.push(SkillSearchResult {
                    name: skill.clone(),
                    source,
                    skill_id: skill,
                    installs: None,
                    is_official: false,
                });
            }
            continue;
        }
        i += 1;
    }
    if rows.is_empty() {
        return Err(CoreError::SkillSourceUnreadable {
            detail: "topic page held no skill links".into(),
        });
    }
    Ok(rows)
}

fn starts_open_tag(bytes: &[u8], at: usize, tag: &[u8]) -> bool {
    let end = at + 1 + tag.len();
    bytes
        .get(at + 1..end)
        .is_some_and(|slice| slice.eq_ignore_ascii_case(tag))
        && bytes
            .get(end)
            .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
}

fn skip_comment(bytes: &[u8], start: usize) -> usize {
    let from = start + 4;
    bytes
        .get(from..)
        .and_then(|rest| rest.windows(3).position(|w| w == b"-->"))
        .map_or(bytes.len(), |off| from + off + 3)
}

fn skip_raw_element(bytes: &[u8], start: usize, tag: &[u8]) -> usize {
    let mut i = start + 1 + tag.len();
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            return bytes.len();
        };
        i += rel;
        let name_start = i + 2;
        let name_end = name_start + tag.len();
        if bytes.get(i + 1) == Some(&b'/')
            && bytes
                .get(name_start..name_end)
                .is_some_and(|slice| slice.eq_ignore_ascii_case(tag))
            && bytes
                .get(name_end)
                .is_some_and(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
        {
            return bytes[name_end..]
                .iter()
                .position(|&b| b == b'>')
                .map_or(bytes.len(), |gt| name_end + gt + 1);
        }
        i += 1;
    }
    bytes.len()
}

fn parse_anchor_href(bytes: &[u8], start: usize) -> (Option<&str>, usize) {
    let mut pos = start;
    let mut found = None;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b'>' {
            pos += 1;
            break;
        }
        if bytes[pos] == b'/' {
            pos += 1;
            continue;
        }
        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && !matches!(bytes[pos], b'=' | b'>' | b'/')
        {
            pos += 1;
        }
        if pos == name_start {
            pos += 1;
            continue;
        }
        let name = &bytes[name_start..pos];
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'=' {
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            let val = if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
                let quote = bytes[pos];
                pos += 1;
                let v_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }
                let slice = &bytes[v_start..pos];
                if pos < bytes.len() {
                    pos += 1;
                }
                slice
            } else {
                let v_start = pos;
                while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() && bytes[pos] != b'>' {
                    pos += 1;
                }
                &bytes[v_start..pos]
            };
            if found.is_none() && name.eq_ignore_ascii_case(b"href") {
                found = std::str::from_utf8(val).ok();
            }
        }
    }
    (found, pos)
}

fn is_valid_skill_segment(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && !s.starts_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn parse_topic_href(href: &str) -> Option<(String, String)> {
    let rest = href.strip_prefix('/')?;
    let mut parts = rest.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    let skill = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if !is_valid_owner(owner) || !is_valid_skill_segment(skill) {
        return None;
    }
    let source = parse_owner_repo(&format!("{owner}/{repo}"))?;
    Some((source, skill.to_string()))
}

/// Rows whose `source` isn't `owner/repo` can't be cloned from GitHub and drop out.
fn parse(body: &str) -> Result<SkillLeaderboardPage> {
    let parsed: Response = serde_json::from_str(body).map_err(|_| CoreError::SkillFetchFailed {
        detail: "skills.sh sent an unreadable answer.".into(),
    })?;
    Ok(SkillLeaderboardPage {
        skills: parsed
            .skills
            .into_iter()
            .filter(|row| parse_owner_repo(&row.source).is_some())
            .map(|row| SkillSearchResult {
                name: row.name,
                source: row.source,
                skill_id: row.skill_id,
                installs: row.installs,
                is_official: row.is_official.unwrap_or(false),
            })
            .collect(),
        has_more: parsed.has_more,
    })
}
