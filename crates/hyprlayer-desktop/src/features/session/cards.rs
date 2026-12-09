//! Registration seams for the session transcript's review and goal-handoff cards.
//! `features::review` registers both factories at shell startup so `session` stays free of
//! `review` imports.

use std::rc::Rc;

use gpui::{AnyView, App, Entity, Global, Subscription, Window};
use hyprlayer_client::session::transcript::TranscriptItem;
use hyprlayer_core::models::Workstream;
use hyprlayer_core::runtime::sessions::ActiveSession;
use serde_json::Value;

use super::model::SessionModel;
use crate::connection::Connection;
use crate::features::goals::session_goal::SessionGoal;
use crate::io::Io;

/// What the session around a goal handoff card does for it: the composer is the session view's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalCardEvent {
    /// Reply and resume: focus the composer, and resume `goal` once the next send has gone.
    Reply(String),
    TakeOver,
}

/// The implement-session ready/validate card shown inside a transcript.
pub trait ReadyCard {
    fn shows(&self, cx: &App) -> bool;
    fn card_json(&self, cx: &App) -> Value;
    fn phase_json(&self, cx: &App) -> Value;
    fn held(&self, cx: &App) -> bool;
    fn view(&self) -> AnyView;
    fn observe(&self, on_change: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Subscription;
}

/// The finished/paused goal handoff card shown inside a transcript.
pub trait GoalCardSlot {
    fn source(&self, cx: &App) -> Entity<SessionGoal>;
    fn shown(&self, cx: &App) -> bool;
    fn anchor(&self, items: &[TranscriptItem], cx: &App) -> Option<String>;
    fn dump(&self, before: Option<&str>, cx: &App) -> Value;
    fn view(&self) -> AnyView;
    fn observe(&self, on_change: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Subscription;
}

pub type ReadyFactory = Rc<
    dyn Fn(
        Entity<SessionModel>,
        Workstream,
        Entity<Connection>,
        Io,
        &mut App,
    ) -> Box<dyn ReadyCard>,
>;

pub type GoalCardEventHandler = Rc<dyn Fn(&GoalCardEvent, &mut Window, &mut App)>;

pub type GoalCardFactory = Rc<
    dyn Fn(
        &ActiveSession,
        GoalCardEventHandler,
        &mut Window,
        &mut App,
    ) -> Option<(Box<dyn GoalCardSlot>, Subscription)>,
>;

#[derive(Default, Clone)]
struct Cards {
    ready: Option<ReadyFactory>,
    goal_card: Option<GoalCardFactory>,
}

impl Global for Cards {}

pub fn register_ready(f: ReadyFactory, cx: &mut App) {
    cx.default_global::<Cards>().ready = Some(f);
}

pub fn register_goal_card(f: GoalCardFactory, cx: &mut App) {
    cx.default_global::<Cards>().goal_card = Some(f);
}

pub fn new_ready(
    model: Entity<SessionModel>,
    workstream: Workstream,
    connection: Entity<Connection>,
    io: Io,
    cx: &mut App,
) -> Option<Box<dyn ReadyCard>> {
    let make = cx.try_global::<Cards>().and_then(|c| c.ready.clone())?;
    Some(make(model, workstream, connection, io, cx))
}

pub fn new_goal_card(
    row: &ActiveSession,
    on_event: GoalCardEventHandler,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Box<dyn GoalCardSlot>, Subscription)> {
    let make = cx.try_global::<Cards>().and_then(|c| c.goal_card.clone())?;
    make(row, on_event, window, cx)
}
