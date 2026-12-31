//! `tourStore.ts`: where each tour stands, profile-wide in its own file, saved on every change.

use std::path::Path;

use hyprlayer_client::client_identity::LEGACY_CLIENT_ID;
use serde::{Deserialize, Serialize};

use super::steps::{self, Step, TourPath};
use crate::io::Io;
use crate::persist::{self, Writer};

const FILE: &str = "native-tour.json";
const EXCLUDE_KEPT: usize = 50;

fn keep_recent(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let unique = ids
        .into_iter()
        .fold(Vec::new(), |mut kept: Vec<String>, id| {
            if !kept.contains(&id) {
                kept.push(id);
            }
            kept
        });
    unique[unique.len().saturating_sub(EXCLUDE_KEPT)..].to_vec()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Active,
    Paused,
    Done,
    Skipped,
    /// Also a newer build's status, so the rest of the store still loads.
    #[default]
    #[serde(other)]
    New,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Progress {
    pub status: Status,
    pub step_ids: Vec<String>,
    pub index: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Persisted {
    pub last_seen_version: Option<String>,
    /// Features whose step was finished or skipped.
    pub seen: Vec<String>,
    pub first_run: Progress,
    pub merge_queue: Progress,
    /// The project the tour last pointed at, so a later step finds it.
    pub project_path: Option<String>,
    /// The workstream the first-run task made.
    pub tour_workstream_id: Option<String>,
    /// When the first-run task reached the Lead: the Lead's children made after it are the tour's.
    pub task_sent_at: Option<i64>,
    /// Workstreams that can't be this run's task: an earlier run's, and those there at the send.
    pub task_exclude: Vec<String>,
    /// A new install's first run, waiting for its first project.
    pub first_run_owed: bool,
}

pub struct ActiveTour {
    pub path: TourPath,
    pub steps: Vec<&'static Step>,
    pub index: usize,
    pub step: &'static Step,
}

pub struct TourStore {
    pub state: Persisted,
    /// A readable store was there before this launch.
    pub stored_at_launch: bool,
    writer: Writer,
}

fn steps_of(p: &Progress) -> Vec<&'static Step> {
    p.step_ids
        .iter()
        .filter_map(|id| steps::by_id(id))
        .collect()
}

impl TourStore {
    /// Written back at once, as the webview's store persists on every launch: a relaunch
    /// mid-setup then counts as stored.
    pub fn load(config_dir: &Path, release_version: &str, io: &Io) -> Self {
        let path = config_dir.join(FILE);
        let (mut state, stored_at_launch) = persist::load::<Persisted>(&path);
        if state.merge_queue.status == Status::Active {
            state.merge_queue.status = Status::Paused;
        }
        let upgraded = stored_at_launch || config_dir.join(LEGACY_CLIENT_ID).exists();
        if !upgraded && state.last_seen_version.is_none() {
            state.last_seen_version = Some(release_version.to_string());
        }
        let store = Self {
            state,
            stored_at_launch,
            writer: Writer::new(path, io),
        };
        store.save();
        store
    }

    fn save(&self) {
        self.writer.save(&self.state);
    }

    pub fn progress(&self, path: TourPath) -> &Progress {
        match path {
            TourPath::FirstRun => &self.state.first_run,
            TourPath::MergeQueue | TourPath::WhatsNew => &self.state.merge_queue,
        }
    }

    fn progress_mut(&mut self, path: TourPath) -> &mut Progress {
        match path {
            TourPath::FirstRun => &mut self.state.first_run,
            TourPath::MergeQueue | TourPath::WhatsNew => &mut self.state.merge_queue,
        }
    }

    fn find(&self, status: Status) -> Option<ActiveTour> {
        TourPath::ALL.into_iter().find_map(|path| {
            let p = Some(self.progress(path)).filter(|p| p.status == status)?;
            let steps = steps_of(p);
            let step = *steps.get(p.index)?;
            Some(ActiveTour {
                path,
                index: p.index,
                step,
                steps,
            })
        })
    }

    pub fn active(&self) -> Option<ActiveTour> {
        self.find(Status::Active)
    }

    pub fn paused(&self) -> Option<ActiveTour> {
        self.find(Status::Paused)
    }

    /// One tour at a time: the other one waits, paused where it was.
    pub fn start(&mut self, path: TourPath, steps: &[&'static Step], start_at: Option<&str>) {
        if steps.is_empty() {
            return;
        }
        let index = start_at
            .and_then(|id| steps.iter().position(|s| s.id == id))
            .unwrap_or(0);
        *self.progress_mut(path) = Progress {
            status: Status::Active,
            step_ids: steps.iter().map(|s| s.id.to_string()).collect(),
            index,
        };
        let other = self.progress_mut(path.other());
        if other.status == Status::Active {
            other.status = Status::Paused;
        }
        // A new first run sends a new task; the last run's workstream would complete its steps at once.
        if path == TourPath::FirstRun {
            let last = self.state.tour_workstream_id.take();
            self.state.task_sent_at = None;
            self.state.task_exclude = keep_recent(
                std::mem::take(&mut self.state.task_exclude)
                    .into_iter()
                    .chain(last),
            );
        }
        self.save();
    }

    pub fn set_tour_workstream(&mut self, id: String) {
        self.state.tour_workstream_id = Some(id);
        self.save();
    }

    /// `present`: the workstreams already there at the send, which can't be the one it makes.
    pub fn set_task_sent_at(&mut self, at: i64, present: Vec<String>) {
        self.state.task_sent_at = Some(at);
        self.state.tour_workstream_id = None;
        self.state.task_exclude = keep_recent(
            std::mem::take(&mut self.state.task_exclude)
                .into_iter()
                .chain(present),
        );
        self.save();
    }

    pub fn is_seen(&self, feature: &str) -> bool {
        self.state.seen.iter().any(|f| f == feature)
    }

    pub fn mark_feature_seen(&mut self, feature: &'static str) {
        if !self.is_seen(feature) {
            self.state.seen.push(feature.to_string());
            self.save();
        }
    }

    fn mark_seen(&mut self, features: impl IntoIterator<Item = &'static str>) {
        for feature in features {
            if !self.state.seen.iter().any(|f| f == feature) {
                self.state.seen.push(feature.to_string());
            }
        }
    }

    fn finish(&mut self, path: TourPath, status: Status) {
        let steps = steps_of(self.progress(path));
        self.mark_seen(steps.iter().map(|s| s.feature));
        self.progress_mut(path).status = status;
        self.save();
    }

    fn step(&mut self, delta: isize, mark_seen: bool) {
        let Some(t) = self.active() else {
            return;
        };
        if mark_seen {
            self.mark_seen([t.step.feature]);
        }
        let index = t.index as isize + delta;
        if index >= t.steps.len() as isize {
            self.finish(t.path, Status::Done);
            return;
        }
        self.progress_mut(t.path).index = index.max(0) as usize;
        self.save();
    }

    pub fn next(&mut self) {
        self.step(1, true);
    }

    pub fn prev(&mut self) {
        self.step(-1, false);
    }

    /// Back to step `id` of the active tour, when it has one.
    pub fn go_to(&mut self, id: &str) {
        let Some(t) = self.active() else {
            return;
        };
        if let Some(index) = t.steps.iter().position(|s| s.id == id) {
            self.progress_mut(t.path).index = index;
            self.save();
        }
    }

    /// Esc, the ✕, or Skip: the place is kept for Resume.
    pub fn pause(&mut self) {
        let Some(t) = self.active() else {
            return;
        };
        self.progress_mut(t.path).status = Status::Paused;
        self.save();
    }

    pub fn resume(&mut self) {
        let Some(t) = self.paused() else {
            return;
        };
        self.resume_path(t.path);
    }

    pub fn resume_path(&mut self, path: TourPath) {
        if self.progress(path).status != Status::Paused {
            return;
        }
        let steps = steps_of(self.progress(path));
        if steps.get(self.progress(path).index).is_none() {
            return;
        }
        self.progress_mut(path).status = Status::Active;
        let other = self.progress_mut(path.other());
        if other.status == Status::Active {
            other.status = Status::Paused;
        }
        self.save();
    }

    pub fn paused_for(&self, path: TourPath) -> Option<ActiveTour> {
        let p = Some(self.progress(path)).filter(|p| p.status == Status::Paused)?;
        let steps = steps_of(p);
        let step = *steps.get(p.index)?;
        Some(ActiveTour {
            path,
            index: p.index,
            step,
            steps,
        })
    }

    /// Skip tour: the path ends and its features count as seen.
    pub fn end(&mut self, path: Option<TourPath>) {
        let path = path.or_else(|| self.active().or_else(|| self.paused()).map(|t| t.path));
        if let Some(path) = path {
            self.finish(path, Status::Skipped);
        }
    }

    pub fn owe_first_run(&mut self, owed: bool) {
        if self.state.first_run_owed != owed {
            self.state.first_run_owed = owed;
            self.save();
        }
    }
}
