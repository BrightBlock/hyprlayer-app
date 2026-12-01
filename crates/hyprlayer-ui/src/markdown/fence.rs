//! `ShikiCodeBlock`'s header: the language, and a copy button while the block is hovered.
//! gpui-base gives a code block's actions only its top-right corner, so the strip lays itself out
//! across the block's clip, which is its padding box.

use std::cell::Cell;
use std::panic::Location;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    div, point, prelude::FluentBuilder as _, size, AnyElement, App, AvailableSpace, Bounds,
    ClipboardItem, DispatchPhase, Element, ElementId, GlobalElementId, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, MouseMoveEvent, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Style, Styled as _, Window,
};

use crate::icon::{icon, Key, Size};
use crate::scale::zpx;
use crate::theme::tokens;
use crate::type_scale::{Type, Typed as _};

/// `py-1` around the 16px copy button, plus the bottom border.
pub(super) const HEIGHT: f32 = 25.;
/// gpui-base insets the actions corner by `top_2`/`right_2`.
const CORNER_REMS: f32 = 0.5;
const COPIED_FOR: Duration = Duration::from_millis(1200);

/// `shikiHighlight.ts`'s `LANG_ALIASES`.
const ALIASES: [(&str, &str); 42] = [
    ("bash", "shellscript"),
    ("batch", "bat"),
    ("c#", "csharp"),
    ("c++", "cpp"),
    ("cjs", "javascript"),
    ("clj", "clojure"),
    ("cmd", "bat"),
    ("console", "shellsession"),
    ("cs", "csharp"),
    ("cts", "typescript"),
    ("dockerfile", "docker"),
    ("erl", "erlang"),
    ("f#", "fsharp"),
    ("fs", "fsharp"),
    ("gql", "graphql"),
    ("hbs", "handlebars"),
    ("hs", "haskell"),
    ("jl", "julia"),
    ("js", "javascript"),
    ("kt", "kotlin"),
    ("kts", "kotlin"),
    ("makefile", "make"),
    ("md", "markdown"),
    ("mjs", "javascript"),
    ("mmd", "mermaid"),
    ("mts", "typescript"),
    ("objc", "objective-c"),
    ("properties", "ini"),
    ("protobuf", "proto"),
    ("ps", "powershell"),
    ("ps1", "powershell"),
    ("py", "python"),
    ("rb", "ruby"),
    ("regex", "regexp"),
    ("rs", "rust"),
    ("sh", "shellscript"),
    ("shell", "shellscript"),
    ("tf", "terraform"),
    ("tfvars", "terraform"),
    ("ts", "typescript"),
    ("yml", "yaml"),
    ("zsh", "shellscript"),
];

pub(super) struct Header {
    lang: SharedString,
    code: SharedString,
}

impl Header {
    pub(super) fn new(lang: Option<SharedString>, code: SharedString) -> Self {
        Self {
            lang: label(lang.as_deref()).into(),
            code,
        }
    }

    fn strip(&self, hovered: bool, copied: Rc<Cell<Option<Instant>>>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let done = copied.get().is_some_and(|at| at.elapsed() < COPIED_FOR);
        let code = self.code.clone();
        let copy = div()
            .id("copy")
            .flex()
            .items_center()
            .gap(zpx(4.))
            .px(zpx(6.))
            .py(zpx(2.))
            .rounded(zpx(4.))
            .typed(Type::Label)
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(t.edge).text_color(t.ink))
            .child(icon(Key::Copy, Size::Xs))
            .child(if done { "COPIED" } else { "COPY" })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
                copied.set(Some(Instant::now()));
                window.refresh();
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(COPIED_FOR).await;
                        cx.update(|window, _| window.refresh()).ok();
                    })
                    .detach();
            });
        div()
            .w_full()
            .h(zpx(HEIGHT))
            .flex()
            .items_center()
            .justify_between()
            .px(zpx(12.))
            .bg(t.panel_2.opacity(0.4))
            .border_b_1()
            .border_color(t.edge)
            .rounded_t(zpx(5.))
            .child(
                div()
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(self.lang.clone()),
            )
            .when(hovered, |strip| strip.child(copy))
            .into_any_element()
    }
}

/// `resolveLang`, uppercased as `text-label` shows it.
fn label(raw: Option<&str>) -> String {
    let lang = raw
        .map(|lang| lang.trim().to_lowercase())
        .filter(|lang| !lang.is_empty())
        .unwrap_or_else(|| "text".into());
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == lang)
        .map_or(lang.as_str(), |(_, name)| name)
        .to_uppercase()
}

impl Element for Header {
    type RequestLayoutState = ();
    type PrepaintState = AnyElement;

    fn id(&self) -> Option<ElementId> {
        Some("header".into())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (window.request_layout(Style::default(), [], cx), ())
    }

    /// `bounds` sit at the actions corner; the clip gives the block's left edge.
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let block = window.content_mask().bounds;
        let corner = window.rem_size() * CORNER_REMS;
        let copied = window.with_element_state(
            id.expect("the header has an id"),
            |state: Option<Rc<Cell<Option<Instant>>>>, _| {
                let state = state.unwrap_or_default();
                (state.clone(), state)
            },
        );
        let hovered = block.contains(&window.mouse_position());
        let mut strip = self.strip(hovered, copied, cx);
        strip.prepaint_as_root(
            point(block.left(), bounds.top() - corner),
            size(
                AvailableSpace::Definite(bounds.left() + corner - block.left()),
                AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
        strip
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        strip: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        strip.paint(window, cx);
        let block = window.content_mask().bounds;
        let hovered = block.contains(&window.mouse_position());
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase == DispatchPhase::Bubble && block.contains(&event.position) != hovered {
                window.refresh();
            }
        });
    }
}
