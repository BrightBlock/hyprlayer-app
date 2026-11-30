//! `parts.tsx`, `editorForm.tsx` and the `ui.tsx` pieces the agent library draws: badges, callouts,
//! the tab strip, form rows, radio rows, the point-anchored menu, the toast and `FolderCombo`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, px, AnyElement, App, AppContext as _, Context, Div, Entity,
    EventEmitter, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point,
    Render, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window,
};
use gpui_component::input::{Input, InputEvent, InputState};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::{mode, tokens, Mode};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::folder_suggestions;

/// `PHASE_COLOR`'s stage colours per mode; any other folder gets the muted dot.
pub fn folder_color(folder: &str, cx: &App) -> Hsla {
    let dark = mode(cx) == Mode::Dark;
    let hex = match folder {
        "Discover" => Some(if dark { 0x38bdf8 } else { 0x0284c7 }),
        "Design" => Some(if dark { 0xfbbf24 } else { 0xb45309 }),
        "Build" => Some(if dark { 0x34d399 } else { 0x047857 }),
        "Verify" => Some(if dark { 0xa78bfa } else { 0x6d28d9 }),
        "Deliver" => Some(if dark { 0x2dd4bf } else { 0x0f766e }),
        _ => None,
    };
    match hex {
        Some(hex) => gpui::rgb(hex).into(),
        None => tokens(cx).ink_dim.opacity(0.55),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Warn,
    Bad,
    Dim,
    Accent,
}

/// `Badge`.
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
        .font_weight(gpui::FontWeight::MEDIUM)
        .child(label.into());
    match tone {
        Tone::Warn => el.bg(t.warn.opacity(0.15)).text_color(t.warn_ink),
        Tone::Bad => el.bg(t.bad.opacity(0.15)).text_color(t.bad),
        Tone::Dim => el.bg(t.edge.opacity(0.6)).text_color(t.ink_dim),
        Tone::Accent => el
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .text_color(t.ink),
    }
}

/// `Callout` in its warn or bad tone.
pub fn callout(tone: Tone, glyph: Key, body: impl IntoElement, cx: &App) -> Div {
    let t = tokens(cx);
    let (edge, bg, ink) = match tone {
        Tone::Bad => (t.bad.opacity(0.35), t.bad.opacity(0.1), t.bad),
        _ => (t.warn.opacity(0.35), t.warn.opacity(0.1), t.warn_ink),
    };
    div()
        .flex()
        .gap(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .p(px(12.0))
        .typed(Type::Ui)
        .text_color(t.ink_dim)
        .child(
            div()
                .flex_none()
                .pt(px(1.0))
                .text_color(ink)
                .child(icon(glyph, Size::Sm)),
        )
        .child(div().flex_1().min_w_0().child(body))
}

/// One `TabStrip` tab; the caller adds `on_click`.
pub fn strip_tab(
    id: impl Into<SharedString>,
    label: &'static str,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .rounded(px(6.0))
            .px(px(8.0))
            .py(px(4.0))
            .typed(Type::Ui)
            .font_weight(gpui::FontWeight::MEDIUM)
            .cursor_pointer()
            .map(|el| {
                if on {
                    el.bg(t.panel_2).text_color(t.ink)
                } else {
                    el.text_color(t.ink_dim).hover(move |s| s.text_color(t.ink))
                }
            })
            .child(label),
    )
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
            .mb(px(12.0))
            .flex()
            .items_start()
            .justify_between()
            .gap(px(12.0))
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
                            .mt(px(2.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .child(d)
                    })),
            )
            .children(action.map(|a| div().flex_none().flex().gap(px(6.0)).child(a)))
    });
    div()
        .when(!first, |el| {
            el.border_t_1().border_color(t.edge).pt(px(20.0))
        })
        .children(head)
}

/// `FormRow`: a 168px label beside its control, with the hint under the control.
pub fn form_row(label: &str, control: impl IntoElement, hint: Option<AnyElement>, cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .gap(px(16.0))
        .py(px(8.0))
        .child(
            div()
                .w(px(168.0))
                .flex_none()
                .pt(px(6.0))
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
                        .mt(px(6.0))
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
            .gap(px(10.0))
            .rounded(px(6.0))
            .p(px(8.0))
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
                    .mt(px(2.0))
                    .size(px(14.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border(px(1.5))
                    .border_color(if checked { t.accent } else { t.edge })
                    .when(checked, |el| {
                        el.child(div().size(px(6.0)).rounded_full().bg(t.accent))
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(8.0))
                            .child(label)
                            .children(
                                hint.map(|h| {
                                    div().typed(Type::Meta).text_color(t.ink_dim).child(h)
                                }),
                            ),
                    )
                    .children(description.map(|d| {
                        div()
                            .mt(px(2.0))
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
        .rounded(px(6.0))
        .border_1()
        .border_color(tokens(cx).edge)
        .bg(bg)
        .px(px(8.0))
        .py(px(2.0))
        .typed(Type::Meta)
        .text_color(ink)
        .child(label.into())
}

/// `ContextMenuItem`; the caller adds `on_click` when it is enabled.
pub fn menu_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    danger: bool,
    disabled: bool,
    hint: Option<&'static str>,
    cx: &App,
) -> Stateful<Div> {
    let t = tokens(cx);
    let id = id.into();
    tracked(
        id.clone(),
        div()
            .id(id)
            .relative()
            .w_full()
            .rounded(px(3.0))
            .px(px(10.0))
            .py(px(6.0))
            .typed(Type::Body)
            .map(|el| match (danger, disabled) {
                (_, true) => el
                    .opacity(0.5)
                    .text_color(if danger { t.bad } else { t.ink }),
                (true, false) => el
                    .cursor_pointer()
                    .text_color(t.bad)
                    .hover(move |s| s.bg(t.bad.opacity(0.1))),
                (false, false) => el
                    .cursor_pointer()
                    .text_color(t.ink)
                    .hover(move |s| s.bg(t.panel_2)),
            })
            .child(label.into())
            .children(hint.map(|h| {
                div()
                    .mt(px(2.0))
                    .typed(Type::Ui)
                    .text_color(t.warn_ink)
                    .child(h)
            })),
    )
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
        .child(
            deferred(
                anchored().position(gpui::point(px(0.0), px(0.0))).child(
                    div()
                        .id(SharedString::from(format!("{id}-backdrop")))
                        .w(size.width)
                        .h(size.height)
                        .occlude()
                        .on_any_mouse_down(move |_, window, cx| dismiss(window, cx)),
                ),
            )
            .with_priority(1),
        )
        .child(
            deferred(
                anchored()
                    .position(at)
                    .snap_to_window_with_margin(px(8.0))
                    .child(tracked(
                        id,
                        div()
                            .id(id)
                            .relative()
                            .min_w(px(176.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(t.edge)
                            .bg(t.panel)
                            .p(px(4.0))
                            .shadow_md()
                            .flex()
                            .flex_col()
                            .occlude()
                            .children(items),
                    )),
            )
            .with_priority(2),
        )
        .into_any_element()
}

/// The last action's toast, as `useToast().show(title, message, { tone })` shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub title: String,
    pub message: String,
    pub bad: bool,
    /// Which `show` this is, so an older timer never hides a newer toast.
    pub shown: u64,
}

pub const TOAST_MS: u64 = 5000;

/// The lost-link card's right inset and width, which the toast sits left of while it shows.
const BESIDE_RECOVERY: f32 = 12.0 + 340.0 + 12.0;

/// `Toast.tsx`'s card with its dismiss pill; it hides itself after `TOAST_MS`.
pub fn toast_card(
    toast: &Toast,
    lost: bool,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let (glyph, bg) = if toast.bad {
        (Key::Close, t.bad)
    } else {
        (Key::Check, t.ok)
    };
    tracked(
        "agent-toast",
        div()
            .absolute()
            .right(px(if lost { BESIDE_RECOVERY } else { 24.0 }))
            .bottom(px(24.0))
            .flex()
            .items_start()
            .child(tracked(
                "agent-toast-dismiss",
                div()
                    .id("agent-toast-dismiss")
                    .relative()
                    .mr(px(-16.0))
                    .mt(px(8.0))
                    .h(px(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded_full()
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .px(px(8.0))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(move |_, window, cx| on_dismiss(window, cx))
                    .child(icon(Key::Close, Size::Xs)),
            ))
            .child(
                div()
                    .min_w(px(288.0))
                    .max_w(px(384.0))
                    .flex()
                    .items_start()
                    .gap(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .px(px(16.0))
                    .py(px(14.0))
                    .shadow_md()
                    .child(
                        div()
                            .size(px(24.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(bg)
                            .text_color(t.surface)
                            .child(icon(glyph, Size::Xs)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .child(
                                div()
                                    .typed(Type::Body)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(toast.title.clone()),
                            )
                            .when(!toast.message.is_empty(), |el| {
                                el.child(
                                    div()
                                        .mt(px(2.0))
                                        .typed(Type::Ui)
                                        .text_color(t.ink_dim)
                                        .child(toast.message.clone()),
                                )
                            }),
                    ),
            ),
    )
    .into_any_element()
}

/// `EmptyState`.
pub fn empty_state(title: &str, cx: &App) -> Div {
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
                .child(title.to_string()),
        )
}

pub enum ComboEvent {
    Change(String),
}

/// `FolderCombo`: a text field that suggests the library's folders as it is typed in.
pub struct FolderCombo {
    id: &'static str,
    pub input: Entity<InputState>,
    folders: Vec<String>,
    width: Pixels,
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
        width: Pixels,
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
        self.open = false;
        self.active = None;
        cx.notify();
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
                            .gap(px(8.0))
                            .rounded(px(3.0))
                            .px(px(10.0))
                            .py(px(6.0))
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
            deferred(
                anchored().snap_to_window_with_margin(px(8.0)).child(
                    div()
                        .id(SharedString::from(format!("{id}-folders")))
                        .mt(px(4.0))
                        .w(self.width)
                        .max_h(px(224.0))
                        .overflow_y_scroll()
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .p(px(4.0))
                        .shadow_md()
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)))
                        .children(rows),
                ),
            )
            .with_priority(2)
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
                    .child(Input::new(&self.input).disabled(self.disabled)),
            ))
            .children(list)
    }
}
