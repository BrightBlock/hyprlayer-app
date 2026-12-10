//! The `web` tab kind: `WebPreviewTab`'s URL bar, with the page opened in the system browser
//! (Decision 4). Its `TabSpec::key` is the normalized URL, `None` until one is entered.

mod url;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyView, App, AppContext as _, Context, Div, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tip, tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::navigation::Navigation;
use crate::tabs::kinds::{self, TabKind, TabPlace, TabUpdate};
use crate::tabs::tree::TabSpec;

pub const KIND: &str = "web";

/// The globe's new tab (`addWebPreviewToPane`).
pub fn tab() -> TabSpec {
    TabSpec {
        kind: KIND.into(),
        key: None,
        title: "Web preview".into(),
        adopted: false,
        origin: None,
        ..Default::default()
    }
}

pub fn register(cx: &mut App) {
    kinds::register(KIND, WebKind, cx);
}

struct WebKind;

impl TabKind for WebKind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let place = place.clone();
        cx.new(|cx| WebPreview::new(place, window, cx)).into()
    }

    /// `autoFocus={!url}`.
    fn focus(&self, view: &AnyView, window: &mut Window, cx: &mut App) -> bool {
        let Some(view) = view.clone().downcast::<WebPreview>().ok() else {
            return false;
        };
        let view = view.read(cx);
        let empty = view.url.is_none();
        if empty {
            let focus = view.input.focus_handle(cx);
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        empty
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<WebPreview>()
            .map_or(Value::Null, |view| {
                let view = view.read(cx);
                json!({ "url": view.url, "opened": view.opened })
            })
    }
}

pub struct WebPreview {
    place: TabPlace,
    input: Entity<InputState>,
    url: Option<String>,
    /// Every URL handed to the system browser, for the drive state.
    opened: Vec<String>,
    _enter: Subscription,
}

impl WebPreview {
    fn new(place: TabPlace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A restored key comes from the state file, so it passes the same http(s) check as typed text.
        let url = place
            .spec
            .key
            .as_deref()
            .and_then(url::normalize)
            .map(|u| u.href);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("localhost:3000")
                .default_value(url.clone().unwrap_or_default())
        });
        let enter =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.commit(window, cx),
                    // The field's border follows focus.
                    InputEvent::Focus | InputEvent::Blur => cx.notify(),
                    _ => {}
                },
            );
        Self {
            place,
            input,
            url,
            opened: Vec::new(),
            _enter: enter,
        }
    }

    /// `commit`: an unchanged URL opens again, as Tauri's reloads its frame.
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(next) = url::normalize(&self.input.read(cx).value()) else {
            return;
        };
        let href = next.href.clone();
        self.input
            .update(cx, |input, cx| input.set_value(href.clone(), window, cx));
        if self.url.as_deref() != Some(href.as_str()) {
            let update = TabUpdate {
                key: Some(href.clone()),
                title: Some(next.host),
                ..Default::default()
            };
            kinds::update(&self.place, update, cx);
            self.url = Some(href);
        }
        self.open(cx);
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.url.clone() {
            crate::effects::open_link(url.clone(), cx);
            self.opened.push(url);
            cx.notify();
        }
    }

    /// `IconButton`, disabled until there is a URL.
    fn button(
        &self,
        id: String,
        key: Key,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        let enabled = self.url.is_some();
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .flex_none()
                .size(zpx(32.0))
                .rounded(zpx(3.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(t.ink_dim)
                .tooltip(tip(title))
                .child(icon(key, Size::Md))
                .map(|el| match enabled {
                    true => el
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                        .on_click(cx.listener(|this, _, _, cx| this.open(cx))),
                    false => el.opacity(0.5).cursor_not_allowed(),
                }),
        )
    }
}

impl Render for WebPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let tab = self.place.tab;
        let focused = self.input.focus_handle(cx).is_focused(window);
        // `TextInput` with `py-1 text-ui`.
        let input = Input::new(&self.input)
            .focus_bordered(false)
            .typed(Type::Ui)
            .h_auto()
            .rounded(zpx(3.0))
            .border_color(if focused {
                t.ink_dim.opacity(0.7)
            } else {
                t.edge
            })
            .bg(t.panel_2)
            .px(zpx(10.0))
            .py(zpx(4.0))
            .text_color(t.ink);
        let field = tracked_with(
            || format!("web-url:{tab}"),
            div().relative().flex_1().min_w_0().child(input),
        );
        // `EmptyState`; the frame Tauri shows here is the system browser's.
        let (state, title, body) = match self.url {
            None => (
                "empty",
                "Preview a web page",
                Some("Enter a URL, such as a local dev server on localhost:3000."),
            ),
            Some(_) => ("opened", "Opened in your browser", None),
        };
        let empty = tracked_with(
            || format!("web-{state}:{tab}"),
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(zpx(8.0))
                .p(zpx(48.0))
                .text_center()
                .child(tracked_with(
                    || format!("web-title:{tab}"),
                    div()
                        .relative()
                        .typed(Type::Title)
                        .text_color(t.ink)
                        .child(title),
                ))
                .children(body.map(|body| {
                    tracked_with(
                        || format!("web-body:{tab}"),
                        div()
                            .relative()
                            .max_w(zpx(448.0))
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child(body),
                    )
                })),
        );
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(tracked_with(
                || format!("web-bar:{tab}"),
                div()
                    .relative()
                    .h(zpx(40.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0))
                    .px(zpx(8.0))
                    .border_b_1()
                    .border_color(t.edge)
                    .child(field)
                    .child(self.button(format!("web-reload:{tab}"), Key::Retry, "Reload", cx))
                    .child(self.button(
                        format!("web-open:{tab}"),
                        Key::External,
                        "Open in browser",
                        cx,
                    )),
            ))
            .child(div().flex_1().min_h_0().child(empty))
    }
}

impl Navigation {
    /// The globe: a web tab at the end of `pane` (`addWebPreviewToPane`).
    pub fn open_web_preview(&mut self, workstream: &str, pane: u32, cx: &mut Context<Self>) {
        let tabs = self.tabs(workstream);
        if tabs.focus_pane(pane) {
            tabs.append(tab());
            self.save();
            cx.notify();
        }
    }
}
