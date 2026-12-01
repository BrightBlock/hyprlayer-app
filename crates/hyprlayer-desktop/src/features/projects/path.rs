//! `PathField`: a path input and Browse, which browses the machine the path is used on: the
//! native picker for a local server, `browse::open` for a remote host.

use std::rc::Rc;

use gpui::{div, App, Div, Entity, ParentElement as _, PathPromptOptions, Styled as _, Window};
use gpui_component::input::InputState;
use hyprlayer_client::hosts::Target;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::browse;
use crate::connection::Connection;
use crate::features::settings::ui;
use crate::io::Io;

/// The input is tracked as `id`, Browse as `id-browse`.
pub fn field(
    id: &'static str,
    input: &Entity<InputState>,
    title: &'static str,
    disabled: bool,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &App,
) -> Div {
    let browse = {
        let (input, connection, io) = (input.clone(), connection.clone(), io.clone());
        ui::click(move |window, cx| {
            if matches!(connection.read(cx).target(), Target::Remote(_)) {
                server(title, &input, &connection, &io, window, cx)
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

fn server(
    title: &'static str,
    input: &Entity<InputState>,
    connection: &Entity<Connection>,
    io: &Io,
    window: &mut Window,
    cx: &mut App,
) {
    let start = Some(input.read(cx).value().trim().to_string()).filter(|s| !s.is_empty());
    let input = input.clone();
    let pick: browse::Pick =
        Rc::new(move |path, window, cx| input.update(cx, |i, cx| i.set_value(path, window, cx)));
    browse::open(
        title,
        start,
        connection.clone(),
        io.clone(),
        pick,
        window,
        cx,
    );
}
