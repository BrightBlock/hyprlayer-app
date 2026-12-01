//! `SkillChip.tsx`: a skill the agent loaded, as a chip that opens its instructions.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, ElementId, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::text::TextViewState;
use hyprlayer_ui::icon::Size;
use hyprlayer_ui::markdown;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

/// Lucide's `sparkle`, the registry's `skill`.
const SPARKLE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11.017 2.814a1 1 0 0 1 1.966 0l1.051 5.558a2 2 0 0 0 1.594 1.594l5.558 1.051a1 1 0 0 1 0 1.966l-5.558 1.051a2 2 0 0 0-1.594 1.594l-1.051 5.558a1 1 0 0 1-1.966 0l-1.051-5.558a2 2 0 0 0-1.594-1.594l-5.558-1.051a1 1 0 0 1 0-1.966l5.558-1.051a2 2 0 0 0 1.594-1.594z"/></svg>"#;

/// A transcript row's skill: its row id keys the open state and the parsed body.
#[derive(IntoElement)]
pub struct SkillChip {
    id: SharedString,
    name: String,
    body: Option<String>,
}

impl SkillChip {
    pub fn new(id: &str, name: &str, body: Option<&str>) -> Self {
        Self {
            id: format!("skill-chip:{id}").into(),
            name: name.to_string(),
            body: body.filter(|b| !b.is_empty()).map(str::to_string),
        }
    }
}

impl RenderOnce for SkillChip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let open = window.use_keyed_state(ElementId::from(self.id.clone()), cx, |_, _| false);
        let shown = *open.read(cx);
        let chip = div()
            .id(self.id.clone())
            .relative()
            .max_w_full()
            .flex()
            .items_center()
            .gap(zpx(6.))
            .rounded(zpx(3.))
            .bg(t.accent_soft)
            .px(zpx(10.))
            .py(zpx(4.))
            .typed(Type::Meta)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.ink_2)
            .child(
                gpui::svg()
                    .data(SPARKLE)
                    .size(Size::Xs.px())
                    .flex_none()
                    .text_color(t.ink_2),
            )
            .child(div().truncate().child(format!("{} · skill", self.name)));
        let chip = match &self.body {
            Some(_) => chip
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink))
                .on_click(move |_, _, cx| {
                    open.update(cx, |o, cx| {
                        *o = !*o;
                        cx.notify();
                    })
                }),
            None => chip,
        };
        let body = self.body.filter(|_| shown).map(|body| {
            let state = window.use_keyed_state(
                ElementId::from(SharedString::from(format!("{}:body", self.id))),
                cx,
                |_, cx| TextViewState::markdown(&body, cx),
            );
            div()
                .mt(zpx(4.))
                .border_l_1()
                .border_color(t.edge)
                .pl(zpx(12.))
                .child(markdown::view(&state, cx))
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .typed(Type::Ui)
            .child(tracked(self.id.clone(), chip))
            .when_some(body, |el, b| el.child(b))
    }
}
