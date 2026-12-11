//! `parts.tsx`, `editorForm.tsx` and the `ui.tsx` pieces only the agent library draws: form rows,
//! radio rows, the point-anchored menu and `FolderCombo`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, div, AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Rems, Render,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{mode, tokens, Stages};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::folder_suggestions;
use hyprlayer_ui::field::text_input;
use hyprlayer_ui::list_frame::editor_at_least;

/// `PHASE_COLOR`'s stage colours per mode; any other folder gets the muted dot.
pub fn folder_color(folder: &str, cx: &App) -> Hsla {
    let stages = Stages::of(mode(cx));
    match folder {
        "Discover" => stages.research,
        "Design" => stages.plan,
        "Build" => stages.implement,
        "Verify" => stages.validate,
        "Deliver" => stages.commit,
        _ => tokens(cx).ink_dim.opacity(0.55),
    }
}

/// `EditorSection`; `first` drops the divider above it, as `first:` does.
pub fn editor_section(
    first: bool,
    title: Option<&str>,
    description: Option<AnyElement>,
    action: Option<AnyElement>,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let head = (title.is_some() || action.is_some()).then(|| {
        div()
            .mb(zpx(12.0))
            .flex()
            .items_start()
            .justify_between()
            .gap(zpx(12.0))
            .child(
                div()
                    .min_w_0()
                    .children(title.map(|title| {
                        div()
                            .typed(Type::Body)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                            .child(title.to_string())
                    }))
                    .children(description.map(|d| {
                        div()
                            .mt(zpx(2.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(d)
                    })),
            )
            .children(action.map(|a| div().flex_none().flex().gap(zpx(6.0)).child(a)))
    });
    div()
        .when(!first, |el| {
            el.border_t_1().border_color(t.edge).pt(zpx(20.0))
        })
        .children(head)
}

/// `FormRow`: a 168px label beside its control from a 560px editor, above it below that; the
/// hint sits under the control.
pub fn form_row(label: &str, control: impl IntoElement, hint: Option<AnyElement>, cx: &App) -> Div {
    let t = tokens(cx);
    let beside = editor_at_least(560.0, cx);
    div()
        .flex()
        .when(!beside, |el| el.flex_col().gap(zpx(6.0)))
        .when(beside, |el| el.gap(zpx(16.0)))
        .py(zpx(8.0))
        .child(
            div()
                .when(beside, |el| el.w(zpx(168.0)).flex_none())
                .pt(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(control)
                .children(hint.map(|h| {
                    div()
                        .mt(zpx(6.0))
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(h)
                })),
        )
}

/// `RadioRow`; the caller adds `on_click` when it is enabled.
pub fn radio_row(
    id: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    label: impl IntoElement,
    hint: Option<String>,
    description: Option<&str>,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .flex()
            .items_start()
            .gap(zpx(10.0))
            .rounded(zpx(6.0))
            .p(zpx(8.0))
            .typed(Type::Body)
            .map(|el| {
                if disabled {
                    el.opacity(0.7)
                } else {
                    el.cursor_pointer()
                }
            })
            .map(|el| {
                if checked && description.is_some() {
                    el.bg(t.panel_2)
                } else if disabled {
                    el
                } else {
                    el.hover(move |s| s.bg(t.panel_2))
                }
            })
            .child(
                div()
                    .mt(zpx(2.0))
                    .size(zpx(14.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border(zpx(1.5))
                    .border_color(if checked { t.accent } else { t.edge })
                    .when(checked, |el| {
                        el.child(div().size(zpx(6.0)).rounded_full().bg(t.accent))
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(zpx(8.0))
                            .child(div().min_w_0().child(label))
                            .children(
                                hint.map(|h| {
                                    div().typed(Type::Meta).text_color(t.ink_dim).child(h)
                                }),
                            ),
                    )
                    .children(description.map(|d| {
                        div()
                            .mt(zpx(2.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(d.to_string())
                    })),
            ),
    )
}

/// A grey token chip (`rounded-md border border-edge bg-panel-2 px-2 py-0.5 text-meta`).
pub fn chip(label: impl Into<SharedString>, bg: Hsla, ink: Hsla, cx: &App) -> Div {
    div()
        .flex_none()
        .rounded(zpx(6.0))
        .border_1()
        .border_color(tokens(cx).edge)
        .bg(bg)
        .px(zpx(8.0))
        .py(zpx(2.0))
        .typed(Type::Meta)
        .text_color(ink)
        .child(label.into())
}

/// `ContextMenu` at `at`, over a backdrop that closes it, as a click anywhere else does.
pub fn context_menu(
    id: &'static str,
    at: Point<Pixels>,
    items: Vec<AnyElement>,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let size = window.viewport_size();
    div()
        .child(hyprlayer_ui::popover::layer(
            hyprlayer_ui::popover::Layer::Page,
            anchored()
                .position(gpui::point(gpui::px(0.0), gpui::px(0.0)))
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-backdrop")))
                        .w(size.width)
                        .h(size.height)
                        .occlude()
                        .on_any_mouse_down(move |_, window, cx| dismiss(window, cx)),
                ),
        ))
        .child(hyprlayer_ui::popover::layer(
            hyprlayer_ui::popover::Layer::Page,
            anchored()
                .position(at)
                .snap_to_window_with_margin(gpui::px(8.0))
                .child(tracked(
                    id,
                    div()
                        .id(id)
                        .relative()
                        .min_w(zpx(176.0))
                        .rounded(zpx(5.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .p(zpx(4.0))
                        .shadow_md()
                        .flex()
                        .flex_col()
                        .occlude()
                        .children(items),
                )),
        ))
        .into_any_element()
}

pub enum ComboEvent {
    Change(String),
}

/// `FolderCombo`: a text field that suggests the library's folders as it is typed in.
pub struct FolderCombo {
    id: &'static str,
    pub input: Entity<InputState>,
    folders: Vec<String>,
    width: Rems,
    /// The list's layer: `Menu` when the combo sits in a dialog, whose priority a page panel is under.
    layer: hyprlayer_ui::popover::Layer,
    open: bool,
    active: Option<usize>,
    disabled: bool,
    _input: Subscription,
}

impl EventEmitter<ComboEvent> for FolderCombo {}

impl FolderCombo {
    pub fn new(
        id: &'static str,
        value: &str,
        folders: Vec<String>,
        width: Rems,
        layer: hyprlayer_ui::popover::Layer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("No folder")
                .default_value(value.to_string())
        });
        let sub = cx.subscribe(&input, |this, input, e: &InputEvent, cx| match e {
            InputEvent::Change => {
                let value = input.read(cx).value().to_string();
                this.active = None;
                this.open = true;
                cx.emit(ComboEvent::Change(value));
                cx.notify();
            }
            InputEvent::Focus => {
                this.open = true;
                cx.notify();
            }
            _ => {}
        });
        Self {
            id,
            input,
            folders,
            width,
            layer,
            open: false,
            active: None,
            disabled: false,
            _input: sub,
        }
    }

    pub fn set_folders(&mut self, folders: Vec<String>) {
        self.folders = folders;
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
    }

    pub fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn suggestions(&self, cx: &App) -> Vec<String> {
        folder_suggestions(&self.value(cx), &self.folders)
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.dismiss();
        cx.notify();
    }

    fn dismiss(&mut self) {
        self.open = false;
        self.active = None;
    }

    #[cfg(test)]
    pub fn layer(&self) -> hyprlayer_ui::popover::Layer {
        self.layer
    }

    fn commit(&mut self, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |s, cx| s.set_value(folder.clone(), window, cx));
        cx.emit(ComboEvent::Change(folder));
        self.close(cx);
    }

    fn on_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let suggestions = self.suggestions(cx);
        match key {
            "down" | "up" if !suggestions.is_empty() => {
                let n = suggestions.len();
                let down = key == "down";
                self.active = Some(match (self.open, self.active) {
                    (true, Some(i)) if down => (i + 1) % n,
                    (true, Some(i)) => (i + n - 1) % n,
                    _ if down => 0,
                    _ => n - 1,
                });
                self.open = true;
                cx.notify();
                true
            }
            "enter" if self.open => match self.active.and_then(|i| suggestions.get(i).cloned()) {
                Some(folder) => {
                    self.commit(folder, window, cx);
                    true
                }
                None => false,
            },
            "escape" if self.open && !suggestions.is_empty() => {
                self.close(cx);
                true
            }
            _ => false,
        }
    }
}

impl Render for FolderCombo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let suggestions = if self.open && !self.disabled {
            self.suggestions(cx)
        } else {
            Vec::new()
        };
        if !suggestions.is_empty() {
            hyprlayer_ui::popover::close_under_modal(&cx.entity(), |c, _| c.dismiss(), cx);
        }
        let value = self.value(cx);
        let id = self.id;
        let list = (!suggestions.is_empty()).then(|| {
            let rows: Vec<AnyElement> = suggestions
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    let key = format!("{id}:{f}");
                    let pick = f.clone();
                    tracked(
                        key.clone(),
                        div()
                            .id(SharedString::from(key))
                            .relative()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .rounded(zpx(3.0))
                            .px(zpx(10.0))
                            .py(zpx(6.0))
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .cursor_pointer()
                            .when(self.active == Some(i) || *f == value, |el| el.bg(t.panel_2))
                            .hover(move |s| s.bg(t.panel_2))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.commit(pick.clone(), window, cx)
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(folder_color(f, cx))
                                    .child(icon(Key::Folder, Size::Sm)),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(f.clone())),
                    )
                    .into_any_element()
                })
                .collect();
            hyprlayer_ui::popover::layer(
                self.layer,
                anchored().snap_to_window_with_margin(gpui::px(8.0)).child(
                    div()
                        .id(SharedString::from(format!("{id}-folders")))
                        .mt(zpx(4.0))
                        .w(self.width)
                        .max_h(zpx(224.0))
                        .overflow_y_scroll()
                        .rounded(zpx(5.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .p(zpx(4.0))
                        .shadow_md()
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)))
                        .children(rows),
                ),
            )
        });
        div()
            .id(id)
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(|this, e: &gpui::KeyDownEvent, window, cx| {
                if this.on_key(e.keystroke.key.as_str(), window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(tracked(
                id,
                div()
                    .relative()
                    .w_full()
                    .child(text_input(&self.input, cx).disabled(self.disabled)),
            ))
            .children(list)
    }
}
