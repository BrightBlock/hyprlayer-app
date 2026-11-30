//! `selection.ts` and `actions.ts`' `cardContent`, over the steps this client can run.

use std::cmp::Ordering;

use super::steps::{self, Step, TourPath, PRE_TOUR_VERSION};
use super::store::Status;

/// Numeric dotted compare; a pre-release or build suffix is ignored.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parts = |v: &str| -> Vec<u64> {
        let core = v.split(['-', '+']).next().unwrap_or_default();
        core.split('.')
            .map(|n| {
                let digits: String = n.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().unwrap_or(0)
            })
            .collect()
    };
    let (x, y) = (parts(a), parts(b));
    (0..x.len().max(y.len()))
        .map(|i| x.get(i).unwrap_or(&0).cmp(y.get(i).unwrap_or(&0)))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

pub fn max_version<'a>(versions: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    versions.into_iter().fold(None, |m, v| match m {
        Some(m) if compare_versions(v, m).is_le() => Some(m),
        _ => Some(v),
    })
}

pub fn path_steps(path: TourPath) -> Vec<&'static Step> {
    steps::built().filter(|s| s.path == path).collect()
}

/// What's new since `last_seen`: steps that shipped after it, minus features already seen.
pub fn whats_new_steps(last_seen: &str, seen: &[String]) -> Vec<&'static Step> {
    path_steps(TourPath::WhatsNew)
        .into_iter()
        .filter(|s| {
            compare_versions(s.since, last_seen).is_gt() && !seen.iter().any(|f| f == s.feature)
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    FirstRun,
    WhatsNew,
}

/// What opens on its own at launch. An upgrade from before the tour has projects but no store,
/// and counts as having seen `PRE_TOUR_VERSION`.
pub fn launch_plan(
    stored: bool,
    last_seen: Option<&str>,
    seen: &[String],
    has_projects: bool,
    first_run: Status,
) -> Option<Launch> {
    match (stored || has_projects, first_run) {
        (false, _) => Some(Launch::FirstRun),
        (true, Status::Active | Status::Paused) => None,
        (true, _) => {
            let steps = whats_new_steps(last_seen.unwrap_or(PRE_TOUR_VERSION), seen);
            (!steps.is_empty()).then_some(Launch::WhatsNew)
        }
    }
}

/// The version a finished what's-new run records, so the same steps don't come back.
pub fn seen_through(current: &str, shown: &[&Step]) -> String {
    max_version(std::iter::once(current).chain(shown.iter().map(|s| s.since)))
        .unwrap_or(current)
        .to_string()
}

pub struct CardContent {
    pub steps: Vec<&'static Step>,
    pub since: String,
    pub replay: bool,
}

pub fn card_content(last_seen: Option<&str>, seen: &[String]) -> CardContent {
    let since = last_seen.unwrap_or(PRE_TOUR_VERSION);
    let fresh = whats_new_steps(since, seen);
    if fresh.is_empty() {
        let all = path_steps(TourPath::WhatsNew);
        let latest = max_version(all.iter().map(|s| s.since))
            .unwrap_or(since)
            .to_string();
        CardContent {
            steps: all
                .into_iter()
                .filter(|s| compare_versions(s.since, &latest).is_eq())
                .collect(),
            since: latest,
            replay: true,
        }
    } else {
        CardContent {
            steps: fresh,
            since: since.to_string(),
            replay: false,
        }
    }
}
