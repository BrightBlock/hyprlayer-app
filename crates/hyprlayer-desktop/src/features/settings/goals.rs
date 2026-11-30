//! TODO(G11d): the Goals section.

use gpui::{div, App, Context, IntoElement, Render, Window};
use serde_json::Value;

use super::{Ctx, Tab};

pub struct Goals {
    _ctx: Ctx,
}

impl Goals {
    pub fn new(ctx: &Ctx, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { _ctx: ctx.clone() }
    }
}

impl Render for Goals {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Tab for Goals {
    fn dump(&self, _: &App) -> Value {
        Value::Null
    }
}
