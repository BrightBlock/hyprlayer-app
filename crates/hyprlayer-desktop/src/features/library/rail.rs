//! `DocRail`: the save controls, then Contents and Properties, each folding to its header.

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

use super::detail::DocDetail;
use super::draft::Draft;
use super::model::Memory;
use super::scroll_area;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Contents = 0,
    Properties = 1,
}

impl Section {
    fn key(self) -> &'static str {
        match self {
            Section::Contents => "contents",
            Section::Properties => "properties",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Section::Contents => "Contents",
            Section::Properties => "Properties",
        }
    }

    fn collapsed(self, m: &Memory) -> bool {
        match self {
            Section::Contents => m.contents_collapsed,
            Section::Properties => m.properties_collapsed,
        }
    }

    fn toggle(self, m: &mut Memory) {
        match self {
            Section::Contents => m.contents_collapsed = !m.contents_collapsed,
            Section::Properties => m.properties_collapsed = !m.properties_collapsed,
        }
    }
}

impl DocDetail {
    /// `RailSection`: an open section shares the rail, a folded one yields it.
    fn section(
        &self,
        section: Section,
        count: usize,
        memory: &Memory,
        body: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let collapsed = section.collapsed(memory);
        let toggle_id: SharedString = format!("doc-rail-{}", section.key()).into();
        div()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(t.edge)
            .map(|el| {
                if collapsed {
                    el.flex_none()
                } else {
                    el.flex_1().min_h_0()
                }
            })
            .child(tracked(
                toggle_id.clone(),
                div()
                    .id(toggle_id)
                    .relative()
                    .h(zpx(36.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .px(zpx(12.0))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.remember(cx, |m| section.toggle(m));
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(zpx(12.0))
                            .flex_none()
                            .flex()
                            .justify_center()
                            .child(icon(
                                if collapsed {
                                    Key::ChevronRight
                                } else {
                                    Key::ChevronDown
                                },
                                Size::Xs,
                            )),
                    )
                    // `.text-label` is uppercase in Tauri; the token leaves casing to the caller.
                    .child(
                        div()
                            .typed(Type::Label)
                            .child(section.title().to_uppercase()),
                    )
                    .when(count > 0, |el| {
                        el.child(div().ml_auto().typed(Type::Meta).child(count.to_string()))
                    }),
            ))
            .when(!collapsed, |el| {
                let slot = section as usize;
                let handle = self.rail_scroll[slot].clone();
                let weak = cx.weak_entity();
                let content = div()
                    .id(SharedString::from(format!(
                        "doc-rail-{}-body",
                        section.key()
                    )))
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .child(body);
                el.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .border_t_1()
                        .border_color(t.edge)
                        .child(scroll_area(
                            content,
                            &handle,
                            self.rail_gutters[slot],
                            move |over, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.rail_gutters[slot] = over;
                                    cx.notify();
                                });
                            },
                            t,
                        )),
                )
            })
            .into_any_element()
    }

    fn contents(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let headings: Vec<_> = self.outline.contents().cloned().collect();
        if headings.is_empty() {
            return div()
                .px(zpx(16.0))
                .py(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_4)
                .child("Add a ## heading to build contents")
                .into_any_element();
        }
        let items = headings.into_iter().enumerate().map(|(i, h)| {
            let on = self.active == Some(i);
            let id: SharedString = format!("doc-contents:{i}").into();
            let text = self.heading_text(h.text.clone(), cx);
            tracked(
                id.clone(),
                div()
                    .id(id)
                    .relative()
                    .w_full()
                    .py(zpx(4.0))
                    .pr(zpx(16.0))
                    .pl(zpx(16.0 + 12.0 * f32::from(h.level.saturating_sub(2))))
                    .truncate()
                    .typed(Type::Ui)
                    .cursor_pointer()
                    .when(on, |el| {
                        el.text_color(t.ink)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left_0()
                                    .w(zpx(2.0))
                                    .bg(t.accent),
                            )
                    })
                    .when(!on, |el| {
                        el.text_color(t.ink_dim).hover(move |s| s.text_color(t.ink))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.jump(i, window, cx)))
                    .child(text),
            )
        });
        div().py(zpx(4.0)).children(items).into_any_element()
    }

    pub(super) fn render_rail(
        &mut self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let memory = self.memory(cx);
        let (status, edit, save) = self.save_controls("doc-rail", cx);
        let header = div()
            .h(zpx(44.0))
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .px(zpx(12.0))
            .border_b_1()
            .border_color(t.edge)
            .children(status)
            .child(div().flex_1())
            .child(edit)
            .child(save);
        // The raw block leaves the draft empty, so the file's keys count.
        let empty = Draft::default();
        let present = self
            .head(cx)
            .map_or(0, |h| self.fm.draft().unwrap_or(&empty).present(&h));
        let contents = self.contents(cx);
        let contents = self.section(
            Section::Contents,
            self.outline.contents().count(),
            &memory,
            contents,
            cx,
        );
        let properties = div()
            .px(zpx(16.0))
            .pb(zpx(16.0))
            .pt(zpx(12.0))
            .child(self.render_properties(window, cx))
            .into_any_element();
        let properties = self.section(Section::Properties, present, &memory, properties, cx);
        tracked(
            "doc-rail",
            div()
                .relative()
                .flex_none()
                .w(zpx(width))
                .h_full()
                .min_h_0()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(t.edge)
                .bg(t.panel),
        )
        .child(header)
        .child(contents)
        .child(properties)
        .into_any_element()
    }
}
