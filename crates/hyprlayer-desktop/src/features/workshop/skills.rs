//! The skill library (`SkillLibrary.tsx` and its install, detail and browse views).

use gpui::{div, px, AnyElement, App, Context, IntoElement, Render, Styled as _, Window};
use hyprlayer_ui::track::tracked;
use serde_json::{json, Value};

use super::chrome::{frame, list_header};
use super::Scope;
use crate::services::Services;

pub struct SkillLibrary {
    pub services: Services,
    pub scope: Scope,
}

impl SkillLibrary {
    pub fn new(
        services: Services,
        scope: Scope,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self { services, scope }
    }

    /// The Workshop's scope changed; `scope.skills` is the new scope's read.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        cx.notify();
    }

    /// `WorkshopNav`'s `action` slot.
    pub fn nav_action(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    /// `WorkshopNav`'s `filters` slot.
    pub fn nav_filters(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    pub fn dump(&self, _cx: &App) -> Value {
        json!({ "kind": "skills", "project": self.scope.project })
    }
}

impl Render for SkillLibrary {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tracked(
            "skill-library",
            frame(list_header("All skills", None, cx), div().p(px(16.0)), cx).relative(),
        )
    }
}
