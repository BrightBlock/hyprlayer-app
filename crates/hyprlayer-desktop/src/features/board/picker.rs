//! `ProjectPipeline`'s `ProjectPicker`: the board title opens a menu that switches projects.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, Bounds, BoxShadow, Context, Edges, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, anchored, canvas, div, point, px,
};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::BoardView;
use crate::navigation::Route;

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

impl BoardView {
    pub(crate) fn close_picker(&mut self, cx: &mut Context<Self>) {
        if self.project_picker.take().is_some() {
            cx.notify();
        }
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
        let rem = window.rem_size();
        let projects = self
            .services
            .projects(cx)
            .map(<[_]>::to_vec)
            .unwrap_or_default();
        let board = cx.weak_entity();
        let nav = self.nav.clone();
        let rows = projects.into_iter().map(|p| {
            let current = p.path == project;
            let key: SharedString = format!("project-picker:{}", p.path).into();
            let path = p.path.clone();
            let (board, nav) = (board.clone(), nav.clone());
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
                    .on_click(move |_, _, cx| {
                        let _ = board.update(cx, |this, cx| this.close_picker(cx));
                        if !current {
                            let _ = nav.update(cx, |n, cx| n.go(Route::project(&path), cx));
                        }
                    })
                    .child(div().min_w_0().flex_1().truncate().child(p.mapped_name))
                    .when(current, |el| el.child(icon(Key::Check, Size::Xs))),
            )
        });
        let menu = open.map(|trigger| {
            let viewport = window.viewport_size();
            // `Popover`'s MARGIN: it flips above or slides left rather than leave the window.
            let margin = zpx(8.0).to_pixels(rem);
            // `Popover`'s modal backdrop: a click anywhere outside the panel closes it.
            let backdrop = hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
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
            );
            let panel = hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                anchored()
                    .attach(trigger, Anchor::BottomLeft)
                    .offset(point(px(0.0), zpx(4.0).to_pixels(rem)))
                    .snap_to_window_with_margin(Edges::all(margin))
                    .child(tracked(
                        "project-picker-menu",
                        div()
                            .id("project-picker-menu")
                            .relative()
                            .min_w(trigger.size.width)
                            .max_w(viewport.width - margin * 2.0)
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
                    )),
            );
            [backdrop.into_any_element(), panel.into_any_element()]
        });
        let trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
        let measured = trigger_bounds.clone();
        // The h1's `-mx-1.5` takes back the button's padding, so the name sits on the header's edge.
        tracked(
            "board-title",
            div()
                .relative()
                .mx(zpx(-6.0))
                .min_w_0()
                .max_w(Type::Title.ch(window, cx) * 40.0)
                .typed(Type::Title)
                .font_weight(FontWeight::SEMIBOLD)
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.project_picker = match this.project_picker {
                                Some(_) => None,
                                None => trigger_bounds.get(),
                            };
                            cx.notify();
                        }))
                        .child(div().min_w_0().truncate().child(name))
                        .child(
                            div()
                                .flex_none()
                                .text_color(t.ink_dim)
                                .child(icon(Key::ChevronDown, Size::Sm)),
                        )
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    let visible = bounds.intersect(&window.content_mask().bounds);
                                    measured.set((!visible.is_empty()).then_some(visible));
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .children(menu.into_iter().flatten()),
                )),
        )
        .into_any_element()
    }

    pub(super) fn picker_dump(&self, project: &str) -> Value {
        json!({
            "open": self.project_picker.is_some(),
            "checked": self.project_picker.map(|_| project),
        })
    }
}
