//! Cross-feature registration seams wired at shell startup so features never form import cycles.

use std::rc::Rc;

use gpui::{AnyElement, App, Context, Entity, Global, Hsla, Subscription, Window};
use hyprlayer_core::models::Workstream;
use serde_json::Value;

use crate::navigation::Navigation;
use crate::plan_doc::tracker::Tracked;
use crate::services::Services;
use crate::tabs::kinds::TabPlace;

pub type FolderPick = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type BrowseFolder =
    Rc<dyn Fn(&'static str, Option<String>, Entity<Navigation>, FolderPick, &mut Window, &mut App)>;

/// Where another surface sends the review: `openReview`'s file and line, and
/// `requestSubmitPopover`.
#[derive(Clone, Debug, Default)]
pub struct ReviewGoto {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub submit: bool,
}

pub type OpenReviewTab = Rc<dyn Fn(&mut Navigation, &mut Context<Navigation>)>;
pub type RequestOpenReview = Rc<dyn Fn(&Workstream, ReviewGoto, &mut App)>;

/// The plan header's lifecycle chip: its label on `color`, and the line beside it.
#[derive(Clone, Debug)]
pub struct PlanStageBadge {
    pub label: &'static str,
    pub color: Hsla,
    pub detail: Option<String>,
}

/// Lifecycle slot mounted in a plan aside by `features::review`.
pub trait PlanLifecycle {
    fn mounted(&self, cx: &App) -> bool;
    fn badge(&self, tracked: &Tracked, cx: &App) -> Option<PlanStageBadge>;
    fn render_body(&self, tracked: &Tracked, cx: &mut App) -> Vec<AnyElement>;
    fn dump(&self, tracked: &Tracked, cx: &App) -> Value;
    fn observe(&self, on_change: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Subscription;
}

pub type PlanLifecycleFactory =
    Rc<dyn Fn(Services, TabPlace, String, &mut App) -> Box<dyn PlanLifecycle>>;

#[derive(Default, Clone)]
pub struct Seams {
    pub browse_folder: Option<BrowseFolder>,
    pub open_review_tab: Option<OpenReviewTab>,
    pub request_open_review: Option<RequestOpenReview>,
    pub plan_lifecycle: Option<PlanLifecycleFactory>,
}

impl Global for Seams {}

pub fn register_browse_folder(f: BrowseFolder, cx: &mut App) {
    cx.default_global::<Seams>().browse_folder = Some(f);
}

pub fn register_open_review_tab(f: OpenReviewTab, cx: &mut App) {
    cx.default_global::<Seams>().open_review_tab = Some(f);
}

pub fn register_request_open_review(f: RequestOpenReview, cx: &mut App) {
    cx.default_global::<Seams>().request_open_review = Some(f);
}

pub fn register_plan_lifecycle(f: PlanLifecycleFactory, cx: &mut App) {
    cx.default_global::<Seams>().plan_lifecycle = Some(f);
}

pub fn browse_folder(
    title: &'static str,
    start: Option<String>,
    nav: Entity<Navigation>,
    pick: FolderPick,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(open) = cx
        .try_global::<Seams>()
        .and_then(|s| s.browse_folder.clone())
    {
        open(title, start, nav, pick, window, cx);
    }
}

pub fn open_review_tab(nav: &mut Navigation, cx: &mut Context<Navigation>) {
    if let Some(open) = cx
        .try_global::<Seams>()
        .and_then(|s| s.open_review_tab.clone())
    {
        open(nav, cx);
    }
}

pub fn request_open_review(workstream: &Workstream, goto: ReviewGoto, cx: &mut App) {
    if let Some(open) = cx
        .try_global::<Seams>()
        .and_then(|s| s.request_open_review.clone())
    {
        open(workstream, goto, cx);
    }
}

pub fn new_plan_lifecycle(
    services: Services,
    place: TabPlace,
    path: String,
    cx: &mut App,
) -> Option<Box<dyn PlanLifecycle>> {
    let make = cx
        .try_global::<Seams>()
        .and_then(|s| s.plan_lifecycle.clone())?;
    Some(make(services, place, path, cx))
}
