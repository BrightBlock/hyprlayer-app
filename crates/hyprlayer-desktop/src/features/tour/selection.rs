//! `selection.ts` and `actions.ts`' `cardContent`, over the steps this client can run.

use std::cmp::Ordering;

use super::steps::{self, Step, TourPath, PRE_TOUR_VERSION};
use super::store::Status;

/// Semver precedence, so `0.10.0-rc.1 < 0.10.0-rc.2 < 0.10.0`; build metadata never orders.
/// Anything that isn't semver falls back to a numeric dotted compare that ignores a suffix.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => a.cmp_precedence(&b),
        _ => compare_dotted(a, b),
    }
}

fn compare_dotted(a: &str, b: &str) -> Ordering {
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

/// A new install with no projects owes first run; what's new is the release notes card.
pub fn owes_first_run(stored: bool, has_projects: bool) -> bool {
    !stored && !has_projects
}

/// An owed first run starts once a project exists, unless Help already ran the tour.
pub fn starts_owed_first_run(owed: bool, has_projects: bool, status: Status) -> bool {
    owed && has_projects && status == Status::New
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_candidates_order_below_their_release() {
        let ordered = [
            "0.9.3",
            "0.10.0-rc.1",
            "0.10.0-rc.2",
            "0.10.0-rc.10",
            "0.10.0",
            "0.10.1",
        ];
        for pair in ordered.windows(2) {
            assert_eq!(
                compare_versions(pair[0], pair[1]),
                Ordering::Less,
                "{pair:?}"
            );
            assert_eq!(
                compare_versions(pair[1], pair[0]),
                Ordering::Greater,
                "{pair:?}"
            );
        }
        assert_eq!(
            compare_versions("0.10.0+abc", "0.10.0+def"),
            Ordering::Equal
        );
        assert_eq!(max_version(ordered), Some("0.10.1"));
    }

    #[test]
    fn a_version_that_is_not_semver_still_compares_by_its_numbers() {
        assert_eq!(compare_versions("0.9", "0.9.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.2", "1.10"), Ordering::Less);
    }
}
