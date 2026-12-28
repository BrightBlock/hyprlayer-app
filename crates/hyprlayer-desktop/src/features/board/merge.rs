use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, Context, Div, FontWeight, Hitbox, Hsla, InteractiveElement as _,
    IntoElement as _, MouseButton, ParentElement as _, Pixels, Point, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div, px,
};
use gpui_component::menu::PopupMenu;
use hyprlayer_models::{
    MergeApproval, MergeEntry, MergeEntryState, MergeJoinPreview, MergeLine, MergeLineState,
    MergePlace,
};
use hyprlayer_ui::elevation;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{menu_item, menu_row, sized_menu, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::BoardView;
use crate::state::merge_line::{
    DragSlot, EntryMatch, LineRole, LineSegment, MergeCardFoot, MergeCardRight, MergeCardTone,
    current_after_id, entry_needs_ok, entry_under_test,
};

pub(super) const LINE_GUTTER: f32 = 12.0;
const BAR_TOP: f32 = 10.0;
const BAR_H: f32 = 34.0;
const DOT_CENTER_Y: f32 = BAR_TOP + BAR_H / 2.0;
const DRAG_THRESHOLD: f32 = 5.0;

pub(super) fn role_color(role: LineRole, t: &Tokens) -> Hsla {
    match role {
        LineRole::Active => t.commit,
        LineRole::Quiet => t.commit.opacity(if t.is_light() { 0.45 } else { 0.38 }),
    }
}

pub(super) fn tone_color(tone: MergeCardTone, t: &Tokens) -> Hsla {
    match tone {
        MergeCardTone::Info => t.info,
        MergeCardTone::Ink => t.ink,
        MergeCardTone::Warn => t.warn_ink,
        MergeCardTone::Ok => t.diff_add,
        MergeCardTone::Bad => t.bad_ink,
        MergeCardTone::Dim => t.ink_dim,
    }
}

pub(super) fn render_card_bar(role: LineRole, t: &Tokens) -> Div {
    div()
        .absolute()
        .left(zpx(-1.0))
        .top(zpx(BAR_TOP - 1.0))
        .w(zpx(3.0))
        .h(zpx(BAR_H))
        .rounded_full()
        .bg(role_color(role, t))
}

pub(super) fn render_line_gutter(segment: LineSegment, t: &Tokens) -> Div {
    let dot_color = role_color(segment.role, t);
    div()
        .absolute()
        .left(zpx(-LINE_GUTTER))
        .top(px(-1.0))
        .bottom(px(-1.0))
        .w(zpx(LINE_GUTTER))
        .children(segment.connect_up.map(|up| {
            div()
                .absolute()
                .left(zpx(4.0))
                .top(zpx(-10.0))
                .w(zpx(2.0))
                .h(zpx(DOT_CENTER_Y + 10.0))
                .bg(role_color(up, t))
        }))
        .children(segment.connect_down.map(|down| {
            div()
                .absolute()
                .left(zpx(4.0))
                .top(zpx(DOT_CENTER_Y))
                .bottom_0()
                .w(zpx(2.0))
                .bg(role_color(down, t))
        }))
        .child(
            div()
                .absolute()
                .left(zpx(0.0))
                .top(zpx(DOT_CENTER_Y - 5.0))
                .size(zpx(10.0))
                .rounded_full()
                .bg(t.surface)
                .flex()
                .items_center()
                .justify_center()
                .child(div().size(zpx(6.0)).rounded_full().bg(dot_color)),
        )
}

pub(super) fn render_merge_foot(
    foot: &MergeCardFoot,
    workstream_id: &str,
    board: WeakEntity<BoardView>,
    t: &Tokens,
) -> AnyElement {
    let is_resume = matches!(foot.right, MergeCardRight::Resume { .. });
    let left = div()
        .min_w_0()
        .when(is_resume, |el| el.flex_1())
        .when(!is_resume, |el| el.truncate())
        .typed(Type::UiSm)
        .font_weight(FontWeight::MEDIUM)
        .text_color(tone_color(foot.tone, t))
        .child(foot.text.clone());
    let right: Option<AnyElement> = match &foot.right {
        MergeCardRight::Pr(n) => Some(
            div()
                .ml_auto()
                .flex_none()
                .font_family(fonts::MONO)
                .typed(Type::Meta)
                .text_color(t.ink_4)
                .child(format!("#{n}"))
                .into_any_element(),
        ),
        MergeCardRight::Fixing(label) => Some(
            div()
                .ml_auto()
                .flex_none()
                .font_family(fonts::MONO)
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .child(label.clone())
                .into_any_element(),
        ),
        MergeCardRight::Approve {
            project_path,
            target,
            approval,
            label,
        } => {
            let (project_path, target, approval) =
                (project_path.clone(), target.clone(), approval.clone());
            let key = format!("card-merge-ok:{workstream_id}");
            let element_id =
                SharedString::from(format!("card-merge-ok:{workstream_id}:{}", approval.0));
            let ship = t.ship;
            Some(
                tracked(
                    key,
                    div()
                        .id(element_id)
                        .ml_auto()
                        .flex_none()
                        .relative()
                        .px(zpx(8.0))
                        .py(zpx(3.0))
                        .rounded(zpx(4.0))
                        .border_1()
                        .border_color(ship.opacity(0.5))
                        .bg(ship.opacity(0.15))
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ship)
                        .cursor_pointer()
                        .hover(move |s| s.bg(ship.opacity(0.25)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = board.update(cx, |b, cx| {
                                b.queue_approve(
                                    project_path.clone(),
                                    target.clone(),
                                    approval.clone(),
                                    cx,
                                );
                            });
                        })
                        .child(label.clone()),
                )
                .into_any_element(),
            )
        }
        MergeCardRight::Resume {
            project_path,
            target,
            approval,
        } => {
            let (project_path, target, approval) =
                (project_path.clone(), target.clone(), approval.clone());
            let key = format!("card-merge-resume:{workstream_id}");
            let element_id = match &approval {
                Some(tok) => {
                    SharedString::from(format!("card-merge-resume:{workstream_id}:{}", tok.0))
                }
                None => SharedString::from(key.clone()),
            };
            let ink = t.ink;
            let edge = t.edge;
            let panel_2 = t.panel_2;
            Some(
                tracked(
                    key,
                    div()
                        .id(element_id)
                        .ml_auto()
                        .flex_none()
                        .relative()
                        .px(zpx(8.0))
                        .py(zpx(3.0))
                        .rounded(zpx(4.0))
                        .border_1()
                        .border_color(edge)
                        .bg(panel_2)
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ink)
                        .cursor_pointer()
                        .hover(move |s| s.border_color(ink.opacity(0.4)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = board.update(cx, |b, cx| {
                                b.queue_resume(
                                    project_path.clone(),
                                    target.clone(),
                                    approval.clone(),
                                    cx,
                                );
                            });
                        })
                        .child("Resume"),
                )
                .into_any_element(),
            )
        }
        MergeCardRight::None => None,
    };
    let foot_row = div()
        .mt(zpx(8.0))
        .flex()
        .min_w_0()
        .items_center()
        .gap(zpx(8.0))
        .child(left)
        .children(right);
    let Some(detail) = foot.detail.as_ref().filter(|d| !d.is_empty()) else {
        return foot_row.into_any_element();
    };
    let lines: Vec<AnyElement> = detail
        .split('\n')
        .map(|line| {
            let text = if line.is_empty() {
                "\u{a0}".to_string()
            } else {
                line.to_string()
            };
            div().w_full().min_w_0().child(text).into_any_element()
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .child(tracked(
            format!("card-merge-stop-detail:{workstream_id}"),
            div()
                .relative()
                .mt(zpx(6.0))
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(zpx(2.0))
                .font_family(fonts::MONO)
                .typed(Type::Meta)
                .text_color(t.ink_dim)
                .children(lines),
        ))
        .child(foot_row)
        .into_any_element()
}

pub(super) fn render_drag_gap(height: Pixels, t: &Tokens) -> AnyElement {
    let dot_color = role_color(LineRole::Active, t);
    tracked(
        "merge-drag-gap",
        div()
            .relative()
            .flex_none()
            .w_full()
            .h(height)
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.line_strong)
            .bg(t.panel.opacity(0.35))
            .child(
                div()
                    .absolute()
                    .left(zpx(-LINE_GUTTER))
                    .top(zpx(DOT_CENTER_Y - 5.0))
                    .size(zpx(10.0))
                    .rounded_full()
                    .bg(t.surface)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(zpx(6.0)).rounded_full().bg(dot_color)),
            ),
    )
    .into_any_element()
}

pub(super) struct DragSeed {
    pub workstream_id: String,
    pub title: String,
    pub branch: String,
    pub pr_number: u32,
    pub foot: Option<MergeCardFoot>,
    pub column_dot: Hsla,
    pub has_bar: bool,
}

pub(super) struct DragCandidate {
    pub workstream_id: String,
    pub title: String,
    pub branch: String,
    pub pr_number: u32,
    pub foot: Option<MergeCardFoot>,
    pub column_dot: Hsla,
    pub has_bar: bool,
    pub origin: Point<Pixels>,
    pub grab_offset: Point<Pixels>,
    pub card_size: Size<Pixels>,
}

pub(super) struct ActiveDrag {
    pub workstream_id: String,
    pub title: String,
    pub branch: String,
    pub pr_number: u32,
    pub foot: Option<MergeCardFoot>,
    pub column_dot: Hsla,
    pub has_bar: bool,
    pub pointer: Point<Pixels>,
    pub grab_offset: Point<Pixels>,
    pub card_size: Size<Pixels>,
    pub slots: Vec<DragSlot>,
    pub hovered_slot: Option<usize>,
    pub original_index: Option<usize>,
    pub started_in_line: bool,
    pub last_scroll_y: Pixels,
}

#[derive(Default)]
pub(super) enum BoardDrag {
    #[default]
    Idle,
    Pending(DragCandidate),
    Active(ActiveDrag),
}

impl BoardDrag {
    pub(super) fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    pub(super) fn dragged_id(&self) -> Option<&str> {
        match self {
            Self::Active(d) => Some(d.workstream_id.as_str()),
            _ => None,
        }
    }

    pub(super) fn hovered_visual_index(&self) -> Option<usize> {
        match self {
            Self::Active(d) => d
                .hovered_slot
                .and_then(|i| d.slots.get(i))
                .map(|s| s.visual_index),
            _ => None,
        }
    }

    pub(super) fn active(&self) -> Option<&ActiveDrag> {
        match self {
            Self::Active(d) => Some(d),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct ReviewGeometry {
    pub board_origin: Rc<Cell<Point<Pixels>>>,
    pub review_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub review_hitbox: Rc<RefCell<Option<Hitbox>>>,
    pub card_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    pub review_order: Rc<RefCell<Vec<String>>>,
}

impl ReviewGeometry {
    pub(super) fn clear_cards(&self) {
        self.card_bounds.borrow_mut().clear();
    }

    pub(super) fn shift_cards(&self, dy: Pixels) {
        for bounds in self.card_bounds.borrow_mut().values_mut() {
            bounds.origin.y += dy;
        }
    }

    pub(super) fn hit_slot(
        &self,
        pointer: Point<Pixels>,
        dragged_id: &str,
        slots: &[DragSlot],
        window: &Window,
    ) -> Option<usize> {
        let col = self.review_bounds.get()?;
        if !col.contains(&pointer) {
            return None;
        }
        let unoccluded = self
            .review_hitbox
            .borrow()
            .as_ref()
            .is_some_and(|h| h.is_hovered_at(pointer, window));
        if !unoccluded {
            return None;
        }
        let bounds = self.card_bounds.borrow();
        let order = self.review_order.borrow();
        let remaining: Vec<&String> = order.iter().filter(|id| *id != dragged_id).collect();
        let mut raw_idx = remaining.len();
        for (idx, id) in remaining.iter().enumerate() {
            if let Some(b) = bounds.get(*id) {
                let mid = b.origin.y + b.size.height * 0.5;
                if pointer.y < mid {
                    raw_idx = idx;
                    break;
                }
            }
        }
        slots.iter().position(|s| s.visual_index == raw_idx)
    }
}

fn zoom_scale(window: &Window) -> f32 {
    f32::from(window.rem_size()) / BASE_REM
}

pub(super) fn moved_past_threshold(
    origin: Point<Pixels>,
    pos: Point<Pixels>,
    window: &Window,
) -> bool {
    let dx = f32::from(pos.x - origin.x);
    let dy = f32::from(pos.y - origin.y);
    dx.hypot(dy) > DRAG_THRESHOLD * zoom_scale(window)
}

pub(super) fn render_lifted_card(
    drag: &ActiveDrag,
    board_origin: Point<Pixels>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let left = drag.pointer.x - drag.grab_offset.x - board_origin.x + px(14.0);
    let top = drag.pointer.y - drag.grab_offset.y - board_origin.y + px(4.0);
    let foot = drag.foot.as_ref().map(|foot| {
        div()
            .mt(zpx(8.0))
            .flex()
            .min_w_0()
            .items_center()
            .gap(zpx(8.0))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tone_color(foot.tone, &t))
                    .child(foot.text.clone()),
            )
            .children(match &foot.right {
                MergeCardRight::Pr(n) => Some(
                    div()
                        .ml_auto()
                        .flex_none()
                        .font_family(fonts::MONO)
                        .typed(Type::Meta)
                        .text_color(t.ink_4)
                        .child(format!("#{n}")),
                ),
                _ => None,
            })
    });
    tracked(
        "merge-drag-lifted",
        div()
            .absolute()
            .left(left)
            .top(top)
            .w(drag.card_size.width)
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.line_strong)
            .bg(t.panel)
            .shadow(elevation::pop(cx))
            .when(drag.has_bar, |el| {
                el.child(render_card_bar(LineRole::Quiet, &t))
            })
            .child(
                div()
                    .px(zpx(12.0))
                    .py(zpx(11.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .size(zpx(7.0))
                                    .rounded_full()
                                    .bg(drag.column_dot),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(drag.title.clone()),
                            ),
                    )
                    .child(
                        div()
                            .mt(zpx(4.0))
                            .truncate()
                            .font_family(fonts::MONO)
                            .typed(Type::Meta)
                            .text_color(t.ink_4)
                            .child(drag.branch.clone()),
                    )
                    .children(foot),
            ),
    )
    .into_any_element()
}

pub(super) struct MenuContext {
    pub workstream_id: String,
    pub title: String,
    pub pr_number: u32,
    pub project_path: String,
    pub in_line: Option<InLineMenu>,
    pub join_preview: Option<MergeJoinPreview>,
    pub titles: HashMap<String, String>,
}

pub(super) struct InLineMenu {
    pub target: String,
    pub line_stopped: bool,
    pub stop_approval: Option<MergeApproval>,
    pub is_first: bool,
    pub under_test: bool,
    pub needs_ok: bool,
    pub merging_or_merged: bool,
    pub places_next: bool,
    pub places_after: Vec<String>,
    pub current_after: Option<String>,
}

impl MenuContext {
    pub(super) fn from_board(
        workstream_id: &str,
        title: &str,
        pr_number: u32,
        project_path: &str,
        lines: &[MergeLine],
        preview: Option<MergeJoinPreview>,
        all_titles: HashMap<String, String>,
    ) -> Self {
        let matched = crate::state::merge_line::find_entry(lines, workstream_id);
        let in_line = matched.filter(|m| m.in_line).map(
            |EntryMatch {
                 line,
                 entry,
                 entry_idx,
                 ..
             }| InLineMenu {
                target: line.target.clone(),
                line_stopped: matches!(line.state, MergeLineState::Stopped { .. }),
                stop_approval: match &line.state {
                    MergeLineState::Stopped { approval, .. } => approval.clone(),
                    _ => None,
                },
                is_first: entry_idx == 0,
                under_test: entry_under_test(entry),
                needs_ok: entry_needs_ok(entry),
                merging_or_merged: matches!(
                    entry.state,
                    MergeEntryState::Merging { .. } | MergeEntryState::Merged { .. }
                ),
                places_next: entry.places.next,
                places_after: entry.places.after.clone(),
                current_after: current_after_id(line, workstream_id).map(str::to_string),
            },
        );
        Self {
            workstream_id: workstream_id.to_string(),
            title: title.to_string(),
            pr_number,
            project_path: project_path.to_string(),
            in_line,
            join_preview: preview,
            titles: all_titles,
        }
    }
}

pub(super) fn append_merge_menu_items(
    menu: PopupMenu,
    ctx: MenuContext,
    board: WeakEntity<BoardView>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let id = ctx.workstream_id;
    let titles = ctx.titles;
    let label_for = move |ws_id: &str| {
        titles
            .get(ws_id)
            .cloned()
            .unwrap_or_else(|| ws_id.to_string())
    };
    if let Some(item) = ctx.in_line {
        let can_reorder = !item.under_test && !item.needs_ok;
        let show_next = can_reorder && item.places_next;
        let show_after = can_reorder && !item.places_after.is_empty();
        let show_take_out = !item.merging_or_merged;
        let show_resume = item.is_first && item.line_stopped;
        if !show_next && !show_after && !show_take_out && !show_resume {
            return menu;
        }
        let mut menu = menu.separator();
        if show_resume {
            let (board, project, target, approval) = (
                board.clone(),
                ctx.project_path,
                item.target,
                item.stop_approval,
            );
            menu = menu.item(
                menu_item("menu:merge-resume", "Resume merge line").on_click(move |_, _, cx| {
                    let _ = board.update(cx, |b, cx| {
                        b.queue_resume(project.clone(), target.clone(), approval.clone(), cx);
                    });
                }),
            );
        }
        if show_next {
            let (board, id) = (board.clone(), id.clone());
            menu = menu.item(menu_item("menu:merge-next", "Merge next").on_click(
                move |_, _, cx| {
                    let _ = board.update(cx, |b, cx| {
                        b.queue_move(id.clone(), MergePlace::Next, cx);
                    });
                },
            ));
        }
        if show_after {
            let (board, id, after_ids, current) = (
                board.clone(),
                id.clone(),
                item.places_after,
                item.current_after,
            );
            let label_for = label_for.clone();
            menu = menu.submenu("Merge after", window, cx, move |sub, window, _| {
                after_ids
                    .iter()
                    .fold(sized_menu(sub, window), |sub, after_id| {
                        let ticked = current.as_deref() == Some(after_id.as_str());
                        let label = label_for(after_id);
                        let (board, id, after) = (board.clone(), id.clone(), after_id.clone());
                        sub.item(
                            menu_row(format!("menu:merge-after:{after_id}"), move |cx| {
                                let t = tokens(cx);
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(zpx(12.0))
                                    .child(div().min_w_0().flex_1().truncate().child(label.clone()))
                                    .when(ticked, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .text_color(t.ink_dim)
                                                .child(icon(Key::Check, IconSize::Xs)),
                                        )
                                    })
                                    .into_any_element()
                            })
                            .on_click(move |_, _, cx| {
                                if !ticked {
                                    let _ = board.update(cx, |b, cx| {
                                        b.queue_move(
                                            id.clone(),
                                            MergePlace::After {
                                                workstream_id: after.clone(),
                                            },
                                            cx,
                                        );
                                    });
                                }
                            }),
                        )
                    })
            });
        }
        if show_take_out {
            let (board, id) = (board.clone(), id.clone());
            menu = menu.item(
                menu_item("menu:merge-take-out", "Take out of line").on_click(move |_, _, cx| {
                    let _ = board.update(cx, |b, cx| b.queue_take_out(id.clone(), cx));
                }),
            );
        }
        return menu;
    }

    let Some(preview) = ctx.join_preview.filter(|p| p.refusal.is_none()) else {
        return menu;
    };
    let (title, pr_number) = (ctx.title, ctx.pr_number);
    let mut menu = menu.separator();
    {
        let (board, id, title) = (board.clone(), id.clone(), title.clone());
        menu = menu.item(
            menu_item("menu:merge-join", "Merge").on_click(move |_, _, cx| {
                let _ = board.update(cx, |b, cx| {
                    b.queue_join(id.clone(), title.clone(), pr_number, MergePlace::Back, cx);
                });
            }),
        );
    }
    if preview.places.next {
        let (board, id, title) = (board.clone(), id.clone(), title.clone());
        menu = menu.item(
            menu_item("menu:merge-next", "Merge next").on_click(move |_, _, cx| {
                let _ = board.update(cx, |b, cx| {
                    b.queue_join(id.clone(), title.clone(), pr_number, MergePlace::Next, cx);
                });
            }),
        );
    }
    if !preview.places.after.is_empty() {
        let (board, id, title, after_ids) =
            (board.clone(), id.clone(), title, preview.places.after);
        menu = menu.submenu("Merge after", window, cx, move |sub, window, _| {
            after_ids
                .iter()
                .fold(sized_menu(sub, window), |sub, after_id| {
                    let label = label_for(after_id);
                    let (board, id, title, after) =
                        (board.clone(), id.clone(), title.clone(), after_id.clone());
                    sub.item(
                        menu_item(format!("menu:merge-after:{after_id}"), label).on_click(
                            move |_, _, cx| {
                                let _ = board.update(cx, |b, cx| {
                                    b.queue_join(
                                        id.clone(),
                                        title.clone(),
                                        pr_number,
                                        MergePlace::After {
                                            workstream_id: after.clone(),
                                        },
                                        cx,
                                    );
                                });
                            },
                        ),
                    )
                })
        });
    }
    menu
}

pub(super) fn optimistic_apply_move(
    lines: &[MergeLine],
    workstream_id: &str,
    target: &str,
    place: &MergePlace,
    title: &str,
    pr_number: u32,
) -> Vec<MergeLine> {
    let mut next = lines.to_vec();
    let Some(line) = next.iter_mut().find(|l| l.target == target) else {
        return next;
    };
    let entry = if let Some(idx) = line
        .in_line
        .iter()
        .position(|e| e.workstream_id == workstream_id)
    {
        line.in_line.remove(idx)
    } else {
        line.out.retain(|e| e.workstream_id != workstream_id);
        MergeEntry {
            workstream_id: workstream_id.to_string(),
            title: title.to_string(),
            pr_number,
            pr_url: String::new(),
            method: hyprlayer_core::pr::MergeMethod::Squash,
            state: MergeEntryState::Waiting { place: 1 },
            group_id: None,
            stacked_on: None,
            places: Default::default(),
            agent_fixing_since: None,
        }
    };
    let insert_at = match place {
        MergePlace::Back => line.in_line.len(),
        MergePlace::Next => line
            .in_line
            .iter()
            .position(|e| !entry_under_test(e) && !entry_needs_ok(e))
            .unwrap_or(line.in_line.len()),
        MergePlace::After {
            workstream_id: after,
        } => line
            .in_line
            .iter()
            .position(|e| e.workstream_id == *after)
            .map_or(line.in_line.len(), |p| p + 1),
    };
    line.in_line.insert(insert_at, entry);
    let mut n = 1u32;
    for e in &mut line.in_line {
        if let MergeEntryState::Waiting { place: p } = &mut e.state {
            *p = n;
            n += 1;
        }
    }
    next
}

pub(super) fn approve_error_toast(
    nav: &WeakEntity<crate::navigation::Navigation>,
    err: &crate::error::UiError,
    cx: &mut App,
) {
    let _ = nav.update(cx, |n, cx| n.fail(err, cx));
}
