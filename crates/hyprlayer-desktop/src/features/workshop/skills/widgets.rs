//! `components/ui.tsx`'s controls as the skill views draw them: Button, Badge, ErrorNote,
//! StepList/StepRow, Callout, Card, Toggle, SegmentedControl, TabStrip and EmptyState.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use hyprlayer_models::StepStatus;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;

pub type Click = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Ghost,
    Primary,
    Danger,
}

/// `Button`: a busy or disabled one takes no click, so a second press can't race the first.
pub struct Btn {
    pub id: SharedString,
    pub label: SharedString,
    pub variant: Variant,
    pub small: bool,
    pub busy: bool,
    pub disabled: bool,
}

impl Btn {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            variant: Variant::Ghost,
            small: false,
            busy: false,
            disabled: false,
        }
    }

    pub fn primary(mut self) -> Self {
        self.variant = Variant::Primary;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = Variant::Danger;
        self
    }

    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn render(
        self,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        let inert = self.busy || self.disabled;
        let el = div()
            .id(ElementId::Name(self.id.clone()))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(3.0))
            .border_1()
            .font_weight(FontWeight::MEDIUM)
            .map(|el| {
                if self.small {
                    el.h(px(24.0)).gap(px(6.0)).px(px(8.0)).typed(Type::Ui)
                } else {
                    el.gap(px(8.0)).px(px(12.0)).py(px(6.0)).typed(Type::Body)
                }
            })
            .map(|el| match self.variant {
                Variant::Primary => el
                    .border_color(t.accent)
                    .bg(t.accent)
                    .text_color(t.accent_ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.accent_hover))),
                Variant::Ghost => el
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .text_color(t.ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.edge.opacity(0.6)))),
                Variant::Danger => el
                    .border_color(t.bad.opacity(0.25))
                    .text_color(t.bad_ink)
                    .when(!inert, |el| el.hover(move |s| s.bg(t.bad.opacity(0.1)))),
            })
            .when(inert, |el| el.opacity(0.5))
            .when(!inert, |el| el.cursor_pointer().on_click(on_click))
            .when(self.busy, |el| {
                el.child(icon(
                    Key::Loading,
                    if self.small { Size::Xs } else { Size::Sm },
                ))
            })
            .child(self.label);
        tracked(self.id, el)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Warn,
    Dim,
    Accent,
}

pub fn badge(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let t = tokens(cx);
    let el = div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(px(3.0))
        .px(px(6.0))
        .py(px(2.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM);
    match tone {
        Tone::Warn => el.bg(t.warn.opacity(0.15)).text_color(t.warn_ink),
        Tone::Dim => el.bg(t.edge.opacity(0.6)).text_color(t.ink_dim),
        Tone::Accent => el
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .text_color(t.ink),
    }
    .child(label.into())
}

/// `ErrorNote`, tracked at `id`; a dismissable one tracks its close at `<id>-dismiss`.
pub fn error_note(
    id: impl Into<SharedString>,
    error: &UiError,
    dismiss: Option<Click>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let close = dismiss.map(|on_click| {
        let close_id = SharedString::from(format!("{id}-dismiss"));
        tracked(
            close_id.clone(),
            div()
                .id(ElementId::Name(close_id))
                .absolute()
                .right(px(6.0))
                .top(px(6.0))
                .size(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.0))
                .cursor_pointer()
                .text_color(t.bad.opacity(0.7))
                .hover(move |s| s.bg(t.bad.opacity(0.15)).text_color(t.bad))
                .on_click(on_click)
                .child(icon(Key::Close, Size::Xs)),
        )
    });
    let padded = close.is_some();
    tracked(
        id,
        div()
            .relative()
            .rounded(px(3.0))
            .border_1()
            .border_color(t.bad.opacity(0.3))
            .bg(t.bad.opacity(0.1))
            .p(px(12.0))
            .typed(Type::Body)
            .children(close)
            .child(
                div()
                    .text_color(t.bad)
                    .when(padded, |el| el.pr(px(20.0)))
                    .child(error.message.clone()),
            )
            .children(
                error
                    .remedy
                    .clone()
                    .map(|r| div().mt(px(4.0)).text_color(t.ink_dim).child(r)),
            ),
    )
    .into_any_element()
}

pub fn step_list(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    let t = tokens(cx);
    let mut list = div()
        .flex()
        .flex_col()
        .rounded(px(6.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2.opacity(0.4));
    for (i, row) in rows.into_iter().enumerate() {
        list = list.child(
            div()
                .when(i > 0, |el| {
                    el.border_t_1().border_color(t.edge.opacity(0.6))
                })
                .child(row),
        );
    }
    list
}

/// `StepRow`: a failed or skipped step says so in place of its detail.
pub fn step_row(
    label: impl Into<SharedString>,
    status: Option<StepStatus>,
    detail: Option<String>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let shown = match status {
        Some(StepStatus::Failed) => Some("failed".to_string()),
        Some(StepStatus::Skipped) => Some("skipped".to_string()),
        _ => detail,
    };
    let mark = match status {
        Some(StepStatus::Done) => div().text_color(t.ok).child(icon(Key::Check, Size::Sm)),
        Some(StepStatus::Running) => div()
            .text_color(t.ink_dim)
            .child(icon(Key::Loading, Size::Sm)),
        Some(StepStatus::Failed) => div()
            .text_color(t.bad_ink)
            .child(icon(Key::Close, Size::Xs)),
        _ => div().size(px(5.0)).rounded_full().bg(t.edge),
    };
    let loud = matches!(status, Some(StepStatus::Running | StepStatus::Failed));
    let faint = matches!(status, None | Some(StepStatus::Skipped));
    div()
        .h(px(36.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(12.0))
        .child(
            div()
                .size(px(16.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Body)
                .text_color(if loud { t.ink } else { t.ink_dim })
                .when(faint, |el| el.opacity(0.6))
                .child(label.into()),
        )
        .children(shown.map(|s| {
            let failed = status == Some(StepStatus::Failed);
            let skipped = status == Some(StepStatus::Skipped);
            div()
                .flex_none()
                .max_w(px(190.0))
                .truncate()
                .typed(if skipped { Type::Ui } else { Type::Meta })
                .text_color(if failed { t.bad } else { t.ink_dim })
                .when(skipped, |el| el.opacity(0.6))
                .child(s)
        }))
        .into_any_element()
}

/// `Callout tone="warn"`.
pub fn warn_callout(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .gap(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(t.warn.opacity(0.35))
        .bg(t.warn.opacity(0.1))
        .p(px(12.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(
            div()
                .flex_none()
                .pt(px(1.0))
                .text_color(t.warn_ink)
                .child(icon(Key::Warning, Size::Sm)),
        )
        .child(div().flex_1().min_w_0().child(text.into()))
}

pub fn card(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .rounded(px(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .p(px(16.0))
}

/// `Toggle` with its label on the left, the row filling its width.
pub fn toggle_row(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let track = if on {
        t.accent
    } else {
        t.ink_dim.opacity(0.27)
    };
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .cursor_pointer()
            .child(
                div()
                    .typed(Type::Body)
                    .text_color(t.ink)
                    .child(label.into()),
            )
            .child(
                div()
                    .relative()
                    .flex_none()
                    .w(px(34.0))
                    .h(px(18.0))
                    .rounded_full()
                    .bg(track)
                    .child(
                        div()
                            .absolute()
                            .top(px(3.0))
                            .left(px(if on { 19.0 } else { 3.0 }))
                            .size(px(12.0))
                            .rounded_full()
                            .bg(t.accent_ink),
                    ),
            ),
    )
}

/// One `SegmentedControl` option; a disabled one takes no click.
pub struct Segment {
    pub id: SharedString,
    pub label: SharedString,
    pub on: bool,
    pub disabled: bool,
    pub on_click: Option<Click>,
}

pub fn segmented(segments: Vec<Segment>, fill: bool, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .when(!fill, |el| el.flex_none())
        .rounded(px(3.0))
        .bg(t.panel_2)
        .p(px(2.0))
        .children(segments.into_iter().map(move |s| {
            let el = div()
                .id(ElementId::Name(s.id.clone()))
                .relative()
                .when(fill, |el| el.flex_1())
                .flex()
                .justify_center()
                .rounded(px(2.0))
                .px(px(10.0))
                .py(px(2.0))
                .typed(Type::Ui)
                .map(|el| {
                    if s.on {
                        el.bg(t.panel)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .shadow_sm()
                    } else {
                        el.text_color(t.ink_2)
                    }
                })
                .when(s.disabled, |el| el.opacity(0.5))
                .map(|el| match (s.disabled, s.on_click) {
                    (false, Some(on_click)) => el
                        .cursor_pointer()
                        .hover(move |st| st.text_color(t.ink))
                        .on_click(on_click),
                    _ => el,
                })
                .child(s.label);
            tracked(s.id, el)
        }))
}

/// `TabStrip`'s tab.
pub fn tab(
    id: impl Into<SharedString>,
    label: AnyElement,
    on: bool,
    on_click: Click,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id: SharedString = id.into();
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex()
            .items_center()
            .gap(px(4.0))
            .rounded(px(6.0))
            .px(px(8.0))
            .py(px(4.0))
            .typed(Type::Ui)
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .map(|el| {
                if on {
                    el.bg(t.panel_2).text_color(t.ink)
                } else {
                    el.text_color(t.ink_dim).hover(move |s| s.text_color(t.ink))
                }
            })
            .on_click(on_click)
            .child(label),
    )
}

pub fn empty_state(title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(48.0))
        .child(
            div()
                .typed(Type::Title)
                .text_color(tokens(cx).ink)
                .child(title.into()),
        )
}

pub fn spinner(cx: &App) -> Div {
    div()
        .h(px(96.0))
        .flex()
        .items_center()
        .justify_center()
        .text_color(tokens(cx).ink_dim)
        .child(icon(Key::Loading, Size::Md))
}

/// The dashed box a list shows when nothing matches.
pub fn empty_note(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .mx(px(2.0))
        .rounded(px(6.0))
        .border_1()
        .border_dashed()
        .border_color(t.edge)
        .px(px(10.0))
        .py(px(10.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(text.into())
}

pub fn dim_label(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
        .text_color(tokens(cx).ink_dim)
        .child(text.into())
}

/// A file line in a preview: a flagged script or executable reads in the warning colour.
pub fn preview_file_row(
    rel_path: &str,
    bytes: f64,
    flagged: bool,
    icon_when_clean: bool,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let mark: Option<AnyElement> = if flagged {
        Some(
            div()
                .text_color(t.warn_ink)
                .child(icon(Key::Warning, Size::Sm))
                .into_any_element(),
        )
    } else if icon_when_clean {
        Some(
            div()
                .text_color(t.ink_dim)
                .child(icon(Key::Doc, Size::Sm))
                .into_any_element(),
        )
    } else {
        None
    };
    div()
        .h(px(32.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(
            div()
                .size(px(16.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .children(mark),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Meta)
                .text_color(if flagged { t.warn_ink } else { t.ink })
                .child(rel_path.to_string()),
        )
        .child(
            div()
                .flex_none()
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(super::format_bytes(bytes)),
        )
}
