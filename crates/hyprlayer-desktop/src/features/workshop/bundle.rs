//! The agent bundle's footer under the Workshop nav (`BundleFooter.tsx`) and its update dialogs.

use gpui::{div, App, Context, IntoElement, ParentElement as _, Render, Styled as _, Window};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::Scope;
use crate::services::Services;

pub struct BundleFooter {
    pub services: Services,
    /// An update rewrites the bundle's agents and skills, so it invalidates these.
    pub scope: Scope,
}

impl BundleFooter {
    pub fn new(
        services: Services,
        scope: Scope,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self { services, scope }
    }

    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        cx.notify();
    }

    pub fn dump(&self, _cx: &App) -> Value {
        json!({ "kind": "bundle" })
    }
}

impl Render for BundleFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tracked(
            "bundle-footer",
            div()
                .relative()
                .typed(Type::Ui)
                .text_color(tokens(cx).ink_dim)
                .child("Agent bundle"),
        )
    }
}
