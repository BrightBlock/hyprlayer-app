use gpui::{Context, IntoElement, div};

use super::Onboarding;
use super::view::Shell;

impl Onboarding {
    pub(super) fn lead_step(&self, _cx: &mut Context<Self>) -> Shell {
        Shell {
            title: "Choose your Lead",
            body: div().into_any_element(),
            back: self.back_visible(),
            next: Some((self.can_continue(_cx), self.lead_next_label())),
            footer: None,
            show_hint: self.can_continue(_cx),
        }
    }
}
