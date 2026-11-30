//! TODO(G11d): the General section.

use gpui::{div, App, Context, IntoElement, Render, Window};
use serde_json::Value;

use super::{Ctx, Tab};

pub struct General {
    _ctx: Ctx,
}

impl General {
    pub fn new(ctx: &Ctx, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { _ctx: ctx.clone() }
    }
}

impl Render for General {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Tab for General {
    fn dump(&self, _: &App) -> Value {
        Value::Null
    }
}
