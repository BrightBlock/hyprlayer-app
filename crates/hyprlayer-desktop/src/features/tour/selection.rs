//! `selection.ts` and `actions.ts`' `cardContent`, over the steps this client can run.

use std::cmp::Ordering;

use super::steps::{self, Step, TourPath};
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

pub fn path_steps(path: TourPath) -> Vec<&'static Step> {
    steps::built().filter(|s| s.path == path).collect()
}

/// A new install with no projects owes first run; what's new is the release notes card.
pub fn owes_first_run(stored: bool, has_projects: bool) -> bool {
    !stored && !has_projects
}

/// An owed first run starts once a project exists, unless Help already ran the tour.
pub fn starts_owed_first_run(owed: bool, has_projects: bool, status: Status) -> bool {
    owed && has_projects && status == Status::New
}
