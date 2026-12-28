use gpui::{Context, IntoElement, Window, div};

use super::Onboarding;
use super::view::Shell;

impl Onboarding {
    pub(super) fn thoughts_step(&self, _window: &Window, _cx: &mut Context<Self>) -> Shell {
        Shell {
            title: "Thoughts repository",
            body: div().into_any_element(),
            back: self.back_visible(),
            next: None,
            footer: None,
            show_hint: false,
        }
    }
}
