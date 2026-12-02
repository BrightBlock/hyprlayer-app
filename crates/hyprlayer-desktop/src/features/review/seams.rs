//! What the review and ship surfaces (G10) register for these steps to call: opening the review,
//! shipping, and resending an undelivered review round. Unregistered, their buttons show disabled.

use std::rc::Rc;

use gpui::{App, Global, Window};

use crate::tabs::kinds::TabPlace;

/// The workstream's review, at `file` when given.
pub type OpenReview = Rc<dyn Fn(&TabPlace, Option<String>, &mut App)>;
pub type Ship = Rc<dyn Fn(&TabPlace, &mut Window, &mut App)>;
/// `useReviewDelivery`'s `deliver`: the round's number, its message and comment count.
pub type Resend = Rc<dyn Fn(&TabPlace, u32, String, usize, &mut App)>;

#[derive(Default, Clone)]
pub struct Seams {
    pub open_review: Option<OpenReview>,
    pub ship: Option<Ship>,
    pub resend: Option<Resend>,
}

impl Global for Seams {}

pub fn register_open_review(f: OpenReview, cx: &mut App) {
    cx.default_global::<Seams>().open_review = Some(f);
}

pub fn register_ship(f: Ship, cx: &mut App) {
    cx.default_global::<Seams>().ship = Some(f);
}

pub fn register_resend(f: Resend, cx: &mut App) {
    cx.default_global::<Seams>().resend = Some(f);
}

pub fn get(cx: &App) -> Seams {
    cx.try_global::<Seams>().cloned().unwrap_or_default()
}
