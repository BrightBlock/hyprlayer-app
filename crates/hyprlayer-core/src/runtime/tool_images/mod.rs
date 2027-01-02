use std::time::Duration;

use serde_json::Value;

use crate::agent;
use crate::contract::tool_images::{Place, ReadCall, Wanted};

use super::image_paths;

const LATE: Duration = Duration::from_secs(1);

pub(super) struct Kept(Vec<Place>);

// WHY: a harness reports a tool's result shortly before its own log has the line.
pub(super) fn line_due_within(wanted: &Wanted, now: f64) -> Duration {
    match agent::support(wanted.harness).tool_images {
        None => Duration::ZERO,
        Some(_) => {
            let age = wanted
                .read
                .landed
                .map_or(0., |landed| (now - landed).max(0.));
            LATE.saturating_sub(Duration::from_secs_f64(age / 1000.))
        }
    }
}

pub(super) fn is_result(event: &Value, call: &str) -> bool {
    event["kind"] == "toolResult" && event["toolUseId"] == call
}

pub(super) fn read_call(event: &Value, call: &str, asked: Option<&str>) -> Option<ReadCall> {
    if event["kind"] != "toolUse" || event["id"] != call || event["name"] != "Read" {
        return None;
    }
    let input: Value = serde_json::from_str(event["input"].as_str()?).ok()?;
    let path = input["file_path"].as_str()?;
    let wanted = image_paths::is_image_path(path) && asked.is_none_or(|asked| asked == path);
    wanted.then(|| ReadCall {
        path: path.to_string(),
        nested: event["parentId"].is_string(),
        landed: None,
    })
}

impl Kept {
    fn at(places: Vec<Place>) -> Option<Self> {
        (!places.is_empty()).then_some(Self(places))
    }

    pub fn cost(&self) -> u64 {
        self.0.iter().map(Place::cost).sum()
    }

    // WHY: a harness repeats a call's line when it forks or resumes, and some model servers reuse ids, so copies must agree.
    pub fn read(&self) -> Option<Vec<u8>> {
        let mut images = self.0.iter().filter_map(Place::read);
        let first = images.next()?;
        images.all(|image| image == first).then_some(first)
    }
}

pub(super) fn find(wanted: &Wanted) -> Option<Kept> {
    let find = agent::support(wanted.harness).tool_images?;
    Kept::at(find(wanted))
}
