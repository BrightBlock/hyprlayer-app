use std::cell::Cell;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Div, InteractiveElement as _, KeyDownEvent, ParentElement as _, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Window, div, point, px,
};
use hyprlayer_ui::dialog::{Size, sized, title};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, chord_hint};

use crate::keymap::{COMMANDS, Category, Command, shown_chords};

pub fn open(window: &mut Window, cx: &mut App) {
    let scroll = ScrollHandle::new();
    let focus = cx.focus_handle().tab_stop(true);
    let begun = Cell::new(false);
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let commands: Vec<&Command> = COMMANDS
            .iter()
            .filter(|c| c.category == Category::Review)
            .collect();
        let columns = commands
            .chunks(commands.len().div_ceil(2))
            .map(|half| {
                div()
                    .flex_1()
                    .min_w_0()
                    .children(half.iter().map(|c| line(c, cx)))
            })
            .collect::<Vec<_>>();
        let keys = scroll.clone();
        if !begun.replace(true) {
            focus.focus(window, cx);
        }
        sized(dialog, Size::X3, window)
            .title(title("Review shortcuts"))
            .child(tracked(
                "review-shortcuts",
                div()
                    .id("review-shortcuts")
                    .relative()
                    .max_h(window.viewport_size().height * 0.7)
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .track_focus(&focus)
                    .on_key_down(move |e: &KeyDownEvent, _, cx| {
                        let page = keys.bounds().size.height * 0.9;
                        let by = match e.keystroke.key.as_str() {
                            "down" => px(-40.),
                            "up" => px(40.),
                            "pagedown" => -page,
                            "pageup" => page,
                            _ => return,
                        };
                        let at = keys.offset();
                        let y = (at.y + by).clamp(-keys.max_offset().y, px(0.));
                        keys.set_offset(point(at.x, y));
                        cx.stop_propagation();
                        cx.refresh_windows();
                    })
                    .flex()
                    .gap(zpx(28.))
                    .children(columns),
            ))
    });
}

fn line(command: &Command, cx: &App) -> Div {
    let t = tokens(cx);
    let chords = shown_chords(command, cx);
    div()
        .flex()
        .items_center()
        .gap(zpx(12.))
        .py(zpx(3.))
        .typed(Type::Ui)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(t.ink)
                .child(command.label),
        )
        .children(chords.into_iter().enumerate().map(|(ix, chord)| {
            chord_hint(&chord)
                .flex_none()
                .px(zpx(5.))
                .rounded(zpx(3.))
                .bg(t.panel_2)
                .text_color(t.ink_2)
                .when(ix > 0, |d| d.text_color(t.ink_dim))
        }))
}
