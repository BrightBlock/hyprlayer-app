//! `PathField`: a path input and Browse, which browses the machine the path is used on: the
//! native picker for a local server, `browse::open` for a remote host.

use std::rc::Rc;

use gpui::{
    div, App, Div, Entity, ParentElement as _, PathPromptOptions, Styled as _, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::hosts::Target;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::browse;
use crate::navigation::Navigation;

/// The input is tracked as `id`, Browse as `id-browse`.
pub fn field(
    id: &'static str,
    input: &Entity<InputState>,
    title: &'static str,
    disabled: bool,
    nav: &WeakEntity<Navigation>,
    window: &Window,
    cx: &App,
) -> Div {
    let browse = {
        let (input, nav) = (input.clone(), nav.clone());
        hyprlayer_ui::button::click(move |window, cx| {
            let Some(nav) = nav.upgrade() else {
                return;
            };
            if matches!(nav.read(cx).connection.read(cx).target(), Target::Remote(_)) {
                server(title, &input, nav, window, cx)
            } else {
                native(title, &input, window, cx)
            }
        })
    };
    div()
        .flex()
        .gap(zpx(8.0))
        .child(tracked(
            id,
            div().relative().flex_1().min_w_0().child(
                hyprlayer_ui::field::input(input, window, cx)
                    .typed(Type::Meta)
                    .disabled(disabled),
            ),
        ))
        .child(hyprlayer_ui::button::ghost_button(
            format!("{id}-browse"),
            "Browse",
            disabled,
            browse,
            cx,
        ))
}

fn native(title: &'static str, input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some(title.into()),
    });
    let input = input.clone();
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                let path = path.display().to_string();
                let _ = cx.update(|window, cx| pick(&input, path, window, cx));
            }
        })
        .detach();
}

fn server(
    title: &'static str,
    input: &Entity<InputState>,
    nav: Entity<Navigation>,
    window: &mut Window,
    cx: &mut App,
) {
    let start = Some(input.read(cx).value().trim().to_string()).filter(|s| !s.is_empty());
    let input = input.clone();
    let picked: browse::Pick = Rc::new(move |path, window, cx| pick(&input, path, window, cx));
    browse::open(title, start, nav, picked, window, cx);
}

/// Fills the field with a Browse pick, heard as typing is: `set_value` emits no `Change`.
pub fn pick(input: &Entity<InputState>, path: String, window: &mut Window, cx: &mut App) {
    input.update(cx, |i, cx| {
        i.set_value(path, window, cx);
        cx.emit(InputEvent::Change);
    });
}
