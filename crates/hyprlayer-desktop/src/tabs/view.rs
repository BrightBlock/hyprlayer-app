//! The pane grid: each leaf is a tab strip over the active tab's view.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::navigation::Navigation;
use crate::tabs::seed;
use crate::tabs::tree::{Dir, Layout};

impl Navigation {
    pub fn render_panes(
        &mut self,
        workstream: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.seeded(workstream, cx) {
            return div().size_full().into_any_element();
        }
        let layout = self.tabs(workstream).layout.clone();
        self.render_layout(workstream, &layout, window, cx)
    }

    fn render_layout(
        &mut self,
        workstream: &str,
        layout: &Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match layout {
            Layout::Leaf(pane) => self.render_pane(workstream, *pane, window, cx),
            Layout::Split { dir, ratio, a, b } => {
                let edge = tokens(cx).edge;
                let a = self.render_layout(workstream, a, window, cx);
                let b = self.render_layout(workstream, b, window, cx);
                let side = |el: AnyElement, share: f32| {
                    div()
                        .flex_basis(zpx(0.0))
                        .flex_grow(share)
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .child(el)
                };
                let split = div().size_full().flex();
                match dir {
                    Dir::Row => split
                        .flex_row()
                        .child(side(a, *ratio))
                        .child(div().w(zpx(1.0)).bg(edge))
                        .child(side(b, 1.0 - ratio)),
                    Dir::Col => split
                        .flex_col()
                        .child(side(a, *ratio))
                        .child(div().h(zpx(1.0)).bg(edge))
                        .child(side(b, 1.0 - ratio)),
                }
                .into_any_element()
            }
        }
    }

    fn render_pane(
        &mut self,
        workstream: &str,
        pane: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let tabs = self.tabs(workstream).clone();
        let focused = tabs.focused == pane && tabs.layout.leaves().len() > 1;
        let pane_focused = tabs.focused == pane || tabs.layout.leaves().len() <= 1;
        let active = tabs.active.get(&pane).copied();
        let tab = tabs.tabs.iter().find(|tab| Some(tab.id) == active).cloned();
        let body = tab
            .as_ref()
            .map(|tab| self.tab_view(workstream, tab, window, cx));
        if tabs.focused == pane {
            self.follow_focus(workstream, tab.as_ref(), body.as_ref(), window, cx);
        }
        let strip: Vec<_> = tabs
            .in_pane(pane)
            .into_iter()
            .map(|tab| {
                let (id, ws) = (tab.id, workstream.to_string());
                let key = format!("tab:{pane}:{id}");
                let selected = active == Some(id);
                tracked(
                    key.clone(),
                    div()
                        .id(SharedString::from(key))
                        .relative()
                        .h(zpx(30.0))
                        .px(zpx(10.0))
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .cursor_pointer()
                        .typed(Type::Ui)
                        .font_weight(if selected && pane_focused {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if selected { t.ink } else { t.ink_dim })
                        .when(selected, |el| {
                            el.bg(t.surface).child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .h(zpx(2.0))
                                    .bg(t.accent),
                            )
                        })
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.tabs(&ws).focus_tab(id);
                            this.save();
                            cx.notify();
                        }))
                        .child(
                            div()
                                .max_w(zpx(180.0))
                                .truncate()
                                .child(tab.spec.title.clone()),
                        ),
                )
            })
            .collect();
        let add_ws = workstream.to_string();
        let new_tab = tracked(
            format!("tab-new:{pane}"),
            div()
                .id(SharedString::from(format!("tab-new:{pane}")))
                .relative()
                .size(zpx(24.0))
                .rounded(zpx(3.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(t.ink_dim)
                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let engine = this.new_tab_engine(cx);
                    let tabs = this.tabs(&add_ws);
                    if !tabs.focus_pane(pane) {
                        return;
                    }
                    let title = tabs.new_agent_title();
                    tabs.append(seed::agent(engine.as_deref(), title));
                    this.save();
                    cx.notify();
                }))
                .child(icon(Key::Add, Size::Sm)),
        );
        tracked(
            format!("pane:{pane}"),
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .min_w_0()
                .child(
                    div()
                        .h(zpx(32.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .px(zpx(4.0))
                        .gap(zpx(2.0))
                        .bg(t.panel)
                        .border_b_1()
                        .border_color(if focused {
                            t.accent.opacity(0.5)
                        } else {
                            t.edge
                        })
                        .children(strip)
                        .child(new_tab),
                )
                .child(div().flex_1().min_h_0().children(body)),
        )
        .into_any_element()
    }
}
