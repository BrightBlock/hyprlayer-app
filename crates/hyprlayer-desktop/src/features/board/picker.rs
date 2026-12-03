//! `ProjectPipeline`'s `ProjectPicker`: the board title opens a menu that switches projects.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, point, AnyElement, App, BoxShadow, Context, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::navigation::{Navigation, Route};

/// `--elevation-pop`.
fn pop(cx: &App) -> Vec<BoxShadow> {
    let dark = gpui_component::Theme::global(cx).is_dark();
    vec![BoxShadow {
        color: gpui::black().opacity(if dark { 0.6 } else { 0.12 }),
        offset: point(gpui::px(0.0), gpui::px(8.0)),
        blur_radius: gpui::px(20.0),
        spread_radius: gpui::px(0.0),
        inset: false,
    }]
}

impl Navigation {
    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.project_picker = false;
        cx.notify();
    }

    pub(super) fn render_project_picker(
        &mut self,
        project: &str,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = self.project_picker;
        let projects = self.projects.read(cx).last().cloned().unwrap_or_default();
        let rows = projects.into_iter().map(|p| {
            let current = p.path == project;
            let key: SharedString = format!("project-picker:{}", p.path).into();
            let path = p.path.clone();
            tracked(
                key.clone(),
                div()
                    .id(key)
                    .relative()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .px(zpx(12.0))
                    .py(zpx(8.0))
                    .rounded(zpx(3.0))
                    .cursor_pointer()
                    .typed(Type::Ui)
                    .text_color(if current { t.ink } else { t.ink_2 })
                    .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
                    .hover(move |s| s.bg(t.edge.opacity(0.5)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_picker(cx);
                        if !current {
                            this.go(Route::project(&path), cx);
                        }
                    }))
                    .child(div().min_w_0().flex_1().truncate().child(p.mapped_name))
                    .when(current, |el| el.child(icon(Key::Check, Size::Xs))),
            )
        });
        let menu = open.then(|| {
            let viewport = window.viewport_size();
            // `Popover`'s modal backdrop: a click anywhere outside the panel closes it.
            let backdrop = deferred(
                anchored()
                    .position(point(gpui::px(0.0), gpui::px(0.0)))
                    .child(
                        div()
                            .id("project-picker-backdrop")
                            .w(viewport.width)
                            .h(viewport.height)
                            .occlude()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.close_picker(cx)),
                            ),
                    ),
            )
            .with_priority(1);
            let panel = deferred(tracked(
                "project-picker-menu",
                div()
                    .id("project-picker-menu")
                    .absolute()
                    .top_full()
                    .mt(zpx(4.0))
                    .left_0()
                    .min_w_full()
                    .max_h(zpx(320.0))
                    .overflow_y_scroll()
                    .occlude()
                    .p(zpx(6.0))
                    .rounded(zpx(5.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .shadow(pop(cx))
                    .flex()
                    .flex_col()
                    .whitespace_nowrap()
                    .children(rows.collect::<Vec<_>>()),
            ))
            .with_priority(2);
            [backdrop.into_any_element(), panel.into_any_element()]
        });
        // The h1's `-mx-1.5` takes back the button's padding, so the name sits on the header's edge.
        tracked(
            "board-title",
            div()
                .relative()
                .mx(zpx(-6.0))
                .min_w_0()
                .typed(Type::H2)
                .text_color(t.ink)
                .child(tracked(
                    "project-picker",
                    div()
                        .id("project-picker")
                        .relative()
                        .max_w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .px(zpx(6.0))
                        .rounded(zpx(3.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.project_picker = !this.project_picker;
                            cx.notify();
                        }))
                        .child(div().min_w_0().truncate().child(name))
                        .child(
                            div()
                                .flex_none()
                                .text_color(t.ink_dim)
                                .child(icon(Key::ChevronDown, Size::Sm)),
                        )
                        .children(menu.into_iter().flatten()),
                )),
        )
        .into_any_element()
    }

    pub(super) fn picker_dump(&self, project: &str) -> Value {
        json!({
            "open": self.project_picker,
            "checked": self.project_picker.then_some(project),
        })
    }
}
