//! `PathField`: a path input and Browse, which opens the native folder picker.

use gpui::{div, App, Div, Entity, ParentElement as _, PathPromptOptions, Styled as _, Window};
use gpui_component::input::InputState;
use hyprlayer_client::hosts::Target;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::connection::Connection;
use crate::features::settings::ui;

/// The input is tracked as `id`, Browse as `id-browse`.
pub fn field(
    id: &'static str,
    input: &Entity<InputState>,
    title: &'static str,
    disabled: bool,
    connection: &Entity<Connection>,
    cx: &App,
) -> Div {
    let browse = {
        let (input, connection) = (input.clone(), connection.clone());
        // The native picker browses this machine, not a remote host's.
        ui::click(move |window, cx| {
            if !matches!(connection.read(cx).target(), Target::Remote(_)) {
                native(title, &input, window, cx)
            }
        })
    };
    div()
        .flex()
        .gap(zpx(8.0))
        .child(tracked(
            id,
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .child(ui::input(input, cx).typed(Type::Meta).disabled(disabled)),
        ))
        .child(ui::button(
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
                let _ =
                    cx.update(|window, cx| input.update(cx, |i, cx| i.set_value(path, window, cx)));
            }
        })
        .detach();
}
