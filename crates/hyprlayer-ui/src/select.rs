//! `DropdownSelect`: opens below or above its trigger, at least as wide, with group headings and
//! a scrollable list.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, canvas, deferred, div, Anchor, AnyElement, App, Bounds, Edges, ElementId, Entity,
    Global, InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels, ScrollHandle,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
};
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use serde_json::{json, Value};

use crate::icon::{icon, Key, Size};
use crate::scale::{zpx, BASE_REM};
use crate::segmented::Pick;
use crate::theme::tokens;
use crate::track::{tracked, tracked_with, Tracker};
use crate::type_scale::{Type, Typed as _};

#[derive(Clone, Debug)]
pub struct Choice {
    pub value: String,
    pub label: String,
    /// Starts a labelled group, as an `<optgroup>`.
    pub group: Option<String>,
    pub disabled: bool,
}

impl Choice {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            group: None,
            disabled: false,
        }
    }

    pub fn group(self, group: impl Into<String>) -> Self {
        Self {
            group: Some(group.into()),
            ..self
        }
    }
}

/// Which dropdown is open, one at a time across the page, and where its list goes.
#[derive(Default)]
pub struct Menus {
    pub open: Option<SharedString>,
    place: Placement,
    scroll: ScrollHandle,
    /// The list scrolls its pick into view once, on the first frame after it opens.
    reveal: Cell<bool>,
}

impl Menus {
    /// The open list's box and how far it scrolls.
    pub fn dump(&self, cx: &App) -> Value {
        let list = self
            .open
            .as_ref()
            .and_then(|id| Tracker::find(cx, &format!("{id}:list")));
        json!({
            "open": self.open,
            "bounds": list.map(|b| [b.left(), b.top(), b.right(), b.bottom()].map(f32::from)),
            "offset": -f32::from(self.scroll.offset().y),
            "max": f32::from(self.scroll.max_offset().y),
        })
    }
}

/// Every `Menus` with a list open, so `PopupsUnderModals` can close them when a modal opens: the
/// list paints at the menu layer, over every modal, and holds no focus to send `Cancel` to.
#[derive(Default)]
struct OpenLists(Vec<WeakEntity<Menus>>);

impl Global for OpenLists {}

/// Closes every open list; for `PopupsUnderModals`, as a modal opens over them.
pub(crate) fn close_open_lists(cx: &mut App) {
    let lists = cx
        .try_global::<OpenLists>()
        .map(|l| l.0.clone())
        .unwrap_or_default();
    cx.set_global(OpenLists::default());
    lists
        .iter()
        .filter_map(WeakEntity::upgrade)
        .for_each(|menus| {
            menus.update(cx, |m, cx| {
                m.open = None;
                cx.notify();
            })
        });
}

fn note_open(menus: &Entity<Menus>, cx: &mut App) {
    let lists = cx.default_global::<OpenLists>();
    lists.0.retain(|m| m.upgrade().is_some());
    lists.0.push(menus.downgrade());
}

/// `DropdownSelect`'s placement, measured from the trigger when the list opens.
#[derive(Clone, Copy, Default)]
struct Placement {
    up: bool,
    max_h: Option<Pixels>,
    rem: Option<Pixels>,
    /// The trigger's border box, the list's `minWidth`.
    min_w: Option<Pixels>,
    /// `maxWidth: calc(100vw - 16px)`.
    max_w: Option<Pixels>,
}

/// `DropdownSelect`'s `GAP` and `MARGIN`: the list sits 4px off its trigger and 8px inside the window.
fn placement(trigger: Option<Bounds<Pixels>>, window: &Window) -> Placement {
    let Some(b) = trigger else {
        return Placement::default();
    };
    let (gap, margin) = (
        zpx(4.0).to_pixels(window.rem_size()),
        zpx(8.0).to_pixels(window.rem_size()),
    );
    // The tracker holds the trigger's padding box; its 1px border is outside it.
    let below = window.viewport_size().height - b.bottom() - gpui::px(1.0) - gap - margin;
    let above = b.top() - gpui::px(1.0) - gap - margin;
    let up = below < zpx(160.0).to_pixels(window.rem_size()) && above > below;
    let room = if up { above } else { below };
    let max_h = zpx(288.0)
        .to_pixels(window.rem_size())
        .min(room.max(zpx(120.0).to_pixels(window.rem_size())));
    Placement {
        up,
        max_h: Some(max_h),
        rem: Some(window.rem_size()),
        min_w: Some(b.size.width + gpui::px(2.0)),
        max_w: Some(window.viewport_size().width - margin * 2.0),
    }
}

/// `DropdownSelect`: opens below its trigger, or above when there is no room, at least its width.
/// The trigger is `id`, each option `id:value`; callers set its width.
pub fn select(
    id: impl Into<SharedString>,
    value: &str,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<gpui::Div> {
    let label = choices
        .iter()
        .find(|c| c.value == value)
        .map_or_else(|| value.to_string(), |c| c.label.clone());
    select_as(id, value, label, choices, disabled, menus, on, cx)
}

/// `select` whose trigger shows `label` rather than the chosen option's (`triggerLabel`).
#[allow(clippy::too_many_arguments)]
pub fn select_as(
    id: impl Into<SharedString>,
    value: &str,
    label: String,
    choices: Vec<Choice>,
    disabled: bool,
    menus: &Entity<Menus>,
    on: Pick,
    cx: &App,
) -> Stateful<gpui::Div> {
    let t = tokens(cx);
    let id: SharedString = id.into();
    let open = !disabled && menus.read(cx).open.as_ref() == Some(&id);
    let trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
    let toggle = {
        let (menus, id, trigger_bounds) = (menus.clone(), id.clone(), trigger_bounds.clone());
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            let place = placement(trigger_bounds.get(), window);
            let opened = menus.update(cx, |m, cx| {
                m.open = (m.open.as_ref() != Some(&id)).then(|| id.clone());
                // A fresh offset per open, as each `DropdownSelect` mounts its own list.
                (m.place, m.scroll) = (place, ScrollHandle::new());
                m.reveal.set(m.open.is_some());
                cx.notify();
                m.open.is_some()
            });
            if opened {
                note_open(&menus, cx);
            }
        }
    };
    let list = open.then(|| {
        // The pick's child index: each group heading is a child before its first row.
        let picked = choices
            .iter()
            .position(|c| c.value == value)
            .map(|i| i + choices[..=i].iter().filter(|c| c.group.is_some()).count());
        let headers = choices.iter().filter(|c| c.group.is_some()).count();
        let items: Vec<AnyElement> = choices
            .into_iter()
            .enumerate()
            .flat_map(|(n, c)| {
                let header = c.group.as_ref().map(|group| {
                    div()
                        .px(zpx(10.0))
                        .pt(zpx(if n == 0 { 4.0 } else { 8.0 }))
                        .pb(zpx(4.0))
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(group.to_uppercase())
                        .into_any_element()
                });
                let key: SharedString = format!("{id}:{}", c.value).into();
                let (on, menus, v) = (on.clone(), menus.clone(), c.value.clone());
                let selected = c.value == value;
                let row = tracked(
                    key.clone(),
                    div()
                        .id(ElementId::Name(key))
                        .relative()
                        .px(zpx(10.0))
                        .py(zpx(6.0))
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .rounded(zpx(3.0))
                        .typed(Type::Body)
                        .text_color(match (c.disabled, selected) {
                            (true, _) => t.ink_dim.opacity(0.5),
                            (false, true) => t.ink,
                            (false, false) => t.ink_dim,
                        })
                        .when(!c.disabled, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                                .on_click(move |_, window, cx| {
                                    menus.update(cx, |m, cx| {
                                        m.open = None;
                                        cx.notify();
                                    });
                                    on(&v, window, cx);
                                })
                        })
                        .child(div().min_w_0().flex_1().truncate().child(c.label))
                        .when(selected, |el| el.child(icon(Key::Check, Size::Sm))),
                )
                .into_any_element();
                header.into_iter().chain([row])
            })
            .collect();
        let m = menus.read(cx);
        let Placement {
            up,
            max_h,
            rem,
            min_w,
            max_w,
        } = m.place;
        let len = |v: f32| zpx(v).to_pixels(rem.unwrap_or(gpui::px(BASE_REM)));
        // Rows are 30px, group headings about 22; index.css's 8px scrollbar takes from the rows.
        let content = 10.0 + 30.0 * (items.len() - headers) as f32 + 22.0 * headers as f32;
        let tall = len(content) > max_h.unwrap_or(len(288.0));
        if let Some(ix) = picked.filter(|_| m.reveal.replace(false)) {
            m.scroll.scroll_to_top_of_item(ix);
        }
        let scroll = m.scroll.clone();
        let (menus, trigger_bounds) = (menus.clone(), trigger_bounds.clone());
        let max_h = max_h.unwrap_or(len(288.0));
        let margin = len(8.0);
        let (track, thumb, inset) = (len(8.0), len(4.0), len(2.0));
        let bar = tall.then(|| {
            tracked_with(
                || format!("{id}:scrollbar"),
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(track)
                    .child(
                        Scrollbar::vertical(&scroll)
                            .mode(ScrollbarMode::Always)
                            .styles(move |s| {
                                s.track(|s| s.bg(gpui::transparent_black()).width(track))
                                    .thumb(|s| {
                                        s.bg(t.panel_2).width(thumb).inset(inset).radius(track)
                                    })
                                    .thumb_hover(|s| s.bg(t.edge))
                                    .thumb_active(|s| s.bg(t.edge))
                            }),
                    ),
            )
        });
        let frame = tracked_with(
            || format!("{id}:list"),
            div()
                .relative()
                .when_some(min_w, |el, w| el.min_w(w))
                .when_some(max_w, |el, w| el.max_w(w))
                .occlude()
                .bg(t.panel)
                .border_1()
                .border_color(t.edge)
                .rounded(zpx(5.0))
                .shadow_lg()
                // A press on the trigger is its own toggle, which closes the list.
                .on_mouse_down_out(move |e, _, cx| {
                    let on_trigger = trigger_bounds
                        .get()
                        .is_some_and(|b| b.contains(&e.position));
                    if !on_trigger {
                        menus.update(cx, |m, cx| {
                            m.open = None;
                            cx.notify();
                        })
                    }
                })
                .child(
                    div()
                        .id(ElementId::Name(format!("{id}:list").into()))
                        .whitespace_nowrap()
                        .max_h(max_h - gpui::px(2.0))
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .p(zpx(4.0))
                        .when(tall, |el| el.pr(zpx(12.0)))
                        .children(items),
                )
                .children(bar),
        );
        let corner = if up {
            Anchor::BottomLeft
        } else {
            Anchor::TopLeft
        };
        // The wrapper sits on the trigger's border box, 5px off the side the list opens on.
        deferred(
            div()
                .absolute()
                .left(zpx(-1.0))
                .map(|el| match up {
                    true => el.top(zpx(-5.0)),
                    false => el.top_full().mt(zpx(5.0)),
                })
                .child(
                    anchored()
                        .anchor(corner)
                        .snap_to_window_with_margin(Edges {
                            left: margin,
                            right: margin,
                            ..Edges::default()
                        })
                        .child(frame),
                ),
        )
        // gpui-base's POPUP_PRIORITY: dialogs defer at 10 and up, and a list in one must paint over it.
        .with_priority(crate::popover::FLOAT_LAYER)
    });
    tracked(
        id.clone(),
        div()
            .id(ElementId::Name(id))
            .relative()
            .flex_none()
            .h(zpx(32.0))
            .px(zpx(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .rounded(zpx(3.0))
            .bg(t.panel_2)
            .typed(Type::Body)
            .text_color(t.ink)
            .when(disabled, |el| el.opacity(0.5))
            .child(div().truncate().child(label))
            .child(
                div()
                    .text_color(t.ink_dim)
                    .child(icon(Key::ChevronDown, Size::Xs)),
            )
            .when(!disabled, |el| {
                el.cursor_pointer().on_click(toggle).child(
                    canvas(
                        move |bounds, window, _| {
                            let visible = bounds.intersect(&window.content_mask().bounds);
                            trigger_bounds.set((!visible.is_empty()).then_some(visible));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
            })
            .children(list),
    )
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext,
    };

    use super::*;
    use crate::segmented::pick;
    use crate::theme::{self, Tokens};

    struct SelectHost {
        menus: Entity<Menus>,
        value: String,
    }

    impl Render for SelectHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let host = cx.entity();
            let on = pick(move |v, _, cx| {
                let v = v.to_string();
                host.update(cx, |this, cx| {
                    this.value = v;
                    cx.notify();
                });
            });
            div().size_full().p(zpx(24.0)).child(
                select(
                    "demo-select",
                    &self.value,
                    vec![Choice::new("a", "Alpha"), Choice::new("b", "Beta")],
                    false,
                    &self.menus,
                    on,
                    cx,
                )
                .w(zpx(180.0)),
            )
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            Tracker::clear(cx);
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn select_opens_and_closes_without_tracker(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(theme::Mode::Dark, Tokens::dark(), cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| SelectHost {
            menus: cx.new(|_| Menus::default()),
            value: "a".into(),
        });
        draw(cx);
        let trigger = cx
            .read(|cx| Tracker::find(cx, "demo-select"))
            .expect("trigger painted in debug/test");

        // Clear Tracker before clicking so select_as must rely solely on its local anchor bounds.
        cx.update(|_, cx| Tracker::clear(cx));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);

        let menus = host.read_with(cx, |h, _| h.menus.clone());
        let (open, has_placement, dump) = menus.read_with(cx, |m, cx| {
            (
                m.open.clone(),
                m.place.min_w.is_some() && m.place.max_h.is_some(),
                m.dump(cx),
            )
        });
        assert_eq!(open.as_deref(), Some("demo-select"));
        assert!(has_placement);
        assert_eq!(dump["open"], json!("demo-select"));
        assert!(dump["bounds"].is_array());

        // Clicking the trigger again with Tracker cleared toggles closed instead of reopening.
        cx.update(|_, cx| Tracker::clear(cx));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        assert_eq!(menus.read_with(cx, |m, _| m.open.clone()), None);
    }

    /// A page with a select whose list is open, then a modal that opens on its own.
    struct ModalHost {
        menus: Entity<Menus>,
        popups: crate::popover::PopupsUnderModals,
        modal: bool,
    }

    impl Render for ModalHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.popups.frame(usize::from(self.modal), window, cx);
            div().size_full().p(zpx(24.0)).child(
                select(
                    "demo-select",
                    "a",
                    vec![Choice::new("a", "Alpha"), Choice::new("b", "Beta")],
                    false,
                    &self.menus,
                    pick(|_, _, _| {}),
                    cx,
                )
                .w(zpx(180.0)),
            )
        }
    }

    #[gpui::test]
    fn an_open_list_closes_when_a_modal_opens_over_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(theme::Mode::Dark, Tokens::dark(), cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| ModalHost {
            menus: cx.new(|_| Menus::default()),
            popups: Default::default(),
            modal: false,
        });
        draw(cx);
        let trigger = cx
            .read(|cx| Tracker::find(cx, "demo-select"))
            .expect("trigger painted in debug/test");
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        let menus = host.read_with(cx, |h, _| h.menus.clone());
        assert_eq!(
            menus.read_with(cx, |m, _| m.open.clone()).as_deref(),
            Some("demo-select")
        );

        host.update(cx, |h, cx| {
            h.modal = true;
            cx.notify();
        });
        draw(cx);
        cx.run_until_parked();
        assert_eq!(menus.read_with(cx, |m, _| m.open.clone()), None);
    }
}
