//! The published changelog, read here because its URL redirects without CORS
//! headers, which a webview fetch cannot follow.

use std::time::Duration;

use serde::Deserialize;

use crate::env::RuntimeEnvironment;
use crate::models::ReleaseNotes;
use crate::runtime::ports::ProviderHttpRequest;

use super::HyprlayerRuntime;

const CHANGELOG_URL: &str = "https://www.hyprlayer.dev/updates/changelog.json";

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// The whole file is ~100 KB and grows a few KB per release.
const MAX_BYTES: usize = 2 * 1024 * 1024;

/// Enough to cover a skipped release or two; the desktop reads one entry.
const KEPT: usize = 10;

#[derive(Deserialize)]
struct Changelog {
    #[serde(default)]
    versions: Vec<Entry>,
}

/// The published file may leave a field out; the wire type always carries it.
#[derive(Deserialize)]
struct Entry {
    version: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    notes: Vec<String>,
    #[serde(default)]
    headline: String,
    #[serde(default)]
    accent: String,
    #[serde(default)]
    improvements: Vec<String>,
    #[serde(default)]
    fixes: Vec<String>,
}

impl From<Entry> for ReleaseNotes {
    fn from(e: Entry) -> Self {
        Self {
            version: e.version,
            date: e.date,
            summary: e.summary,
            notes: e.notes,
            headline: e.headline,
            accent: e.accent,
            improvements: e.improvements,
            fixes: e.fixes,
        }
    }
}

#[cfg(debug_assertions)]
fn changelog_url(env: &RuntimeEnvironment) -> String {
    match env
        .var("HYPRLAYER_RELEASE_NOTES_URL")
        .and_then(|v| v.to_str())
    {
        Some(raw) if crate::env::https_or_loopback_http(raw) => raw.to_string(),
        Some(_) => {
            tracing::warn!(
                "HYPRLAYER_RELEASE_NOTES_URL must be https:// or loopback http://; ignoring it"
            );
            CHANGELOG_URL.to_string()
        }
        None => CHANGELOG_URL.to_string(),
    }
}

#[cfg(not(debug_assertions))]
fn changelog_url(_env: &RuntimeEnvironment) -> String {
    CHANGELOG_URL.to_string()
}

pub struct ReleaseNotesService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn release_notes(&self) -> ReleaseNotesService<'_> {
        ReleaseNotesService { runtime: self }
    }
}

impl ReleaseNotesService<'_> {
    /// The newest releases first, as the changelog lists them; empty when it
    /// can't be read, so the caller falls back to its own copy.
    pub async fn latest(&self) -> Vec<ReleaseNotes> {
        let request = ProviderHttpRequest::new(changelog_url(&self.runtime.environment))
            .header("Cache-Control", "no-cache")
            .timeout(FETCH_TIMEOUT)
            .max_bytes(MAX_BYTES);
        let read = match self.runtime.provider_http.get(request).await {
            Ok(response) if response.status == 200 => parse(&response.body),
            Ok(response) => Err(format!("HTTP {}", response.status)),
            Err(e) => Err(e.to_string()),
        };
        read.unwrap_or_else(|e| {
            tracing::warn!("changelog fetch failed: {e}");
            Vec::new()
        })
    }
}

/// The newest entries of a `changelog.json` body.
pub fn parse(body: &str) -> Result<Vec<ReleaseNotes>, String> {
    serde_json::from_str::<Changelog>(body)
        .map(|changelog| {
            changelog
                .versions
                .into_iter()
                .take(KEPT)
                .map(ReleaseNotes::from)
                .collect()
        })
        .map_err(|e| format!("not a changelog: {e}"))
}
