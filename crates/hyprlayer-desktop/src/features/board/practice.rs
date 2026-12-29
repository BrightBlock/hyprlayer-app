use std::collections::{HashMap, HashSet};

use gpui::{
    App, Context, Div, Entity, FontWeight, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div,
};
use gpui_component::menu::PopupMenu;
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, Tokens};
use hyprlayer_ui::track::{sized_menu, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::merge::{MenuContext, append_merge_menu_items};
use super::{BoardFrame, BoardView};
use crate::features::tour::practice::PracticeBoard;
use crate::navigation::Navigation;

pub(super) fn practice_frame(practice: &PracticeBoard) -> BoardFrame {
    let all = practice.workstreams().to_vec();
    BoardFrame {
        shown: all.clone(),
        all,
        live: HashMap::new(),
        ask: None,
        folder: false,
        driving: HashSet::new(),
        merge_enabled: true,
        connected: true,
        merge_lines: practice.lines().to_vec(),
    }
}

pub(super) fn practice_header(nav: WeakEntity<Navigation>, t: Tokens, cx: &App) -> Div {
    div()
        .min_h(hyprlayer_ui::rows::header_height())
        .px(zpx(20.0))
        .py(zpx(4.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(zpx(10.0))
        .border_b_1()
        .border_color(t.edge)
        .child(
            div()
                .typed(Type::Title)
                .text_color(t.ink)
                .child("Practice board"),
        )
        .child(
            div()
                .h(zpx(18.0))
                .px(zpx(6.0))
                .flex()
                .items_center()
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.edge)
                .typed(Type::Tag)
                .text_color(t.ink)
                .child("SAMPLE CARDS"),
        )
        .child(div().flex_1())
        .child(tracked(
            "practice-leave",
            button(
                "practice-leave",
                "Leave practice",
                Variant::Subtle,
                Ground::Surface,
                cx,
            )
            .h_auto()
            .py(zpx(5.0))
            .px(zpx(13.0))
            .typed(Type::Body)
            .font_weight(FontWeight::MEDIUM)
            .on_click(move |_, _, cx| {
                if let Some(tour) = nav
                    .upgrade()
                    .and_then(|n| n.read(cx).tour.as_ref()?.upgrade())
                {
                    tour.update(cx, |t, cx| t.pause(cx));
                }
            }),
        ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_practice_card_menu(
    menu: PopupMenu,
    practice: &Entity<PracticeBoard>,
    board: &WeakEntity<BoardView>,
    id: &str,
    title: &str,
    merge_pr: Option<u32>,
    project_path: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let menu = sized_menu(menu, window);
    let mut ctx = {
        let p = practice.read(cx);
        MenuContext::from_board(
            id,
            title,
            merge_pr.unwrap_or(0),
            project_path,
            p.lines(),
            p.preview(id),
            None,
            p.titles(),
        )
    };
    ctx.include_separator = false;
    append_merge_menu_items(menu, ctx, board.clone(), window, cx)
}
