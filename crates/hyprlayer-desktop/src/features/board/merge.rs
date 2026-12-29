use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, Bounds, Context, Div, Edges, FontWeight, Hitbox, Hsla,
    InteractiveElement as _, IntoElement as _, MouseButton, ParentElement as _, Pixels, Point,
    ScrollHandle, SharedString, Size, StatefulInteractiveElement as _, Styled as _, WeakEntity,
    Window, anchored, div, point, px,
};
use gpui_component::menu::PopupMenu;
use hyprlayer_models::{
    MergeApproval, MergeEntry, MergeEntryState, MergeJoinPreview, MergeLine, MergeLineState,
    MergePlace, MergeRefusal, MergeStop,
};
use hyprlayer_ui::copy;
use hyprlayer_ui::elevation;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::popover;
use hyprlayer_ui::scale::{BASE_REM, zpx};
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::{
    SubmenuEntry, disabled_menu_item, menu_item, menu_submenu, tip, tracked,
};
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::{BoardFrame, BoardView};
use crate::features::dashboard::model::compact_age;
use crate::state::merge_line::{
    DragSlot, EntryMatch, LineRole, LineSegment, MergeCardFoot, MergeCardRight, MergeCardTone,
    can_move_next, current_after_id, entry_needs_ok, entry_under_test, find_entry,
    has_waiting_entries, number_waiting,
};

pub(super) const LINE_GUTTER: f32 = 20.0;
pub(super) const GUTTER_PULL: f32 = 20.0;
const LINE_CENTER_X: f32 = -11.0;
const BAR_TOP: f32 = 10.0;
const BAR_H: f32 = 34.0;
const DOT_CENTER_Y: f32 = BAR_TOP + BAR_H / 2.0;
const DRAG_THRESHOLD: f32 = 5.0;
const JOIN_UP_THRESHOLD: f32 = 12.0;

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

pub(super) fn render_number(role: LineRole, n: u32, t: &Tokens) -> Div {
    let active = role == LineRole::Active;
    div()
        .flex_none()
        .h(zpx(18.0))
        .min_w(zpx(18.0))
        .p(zpx(1.0))
        .rounded_full()
        .bg(t.surface)
        .child(
            div()
                .h(zpx(16.0))
                .min_w(zpx(16.0))
                .px(zpx(2.5))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .typed(Type::Tag)
                .map(|el| {
                    if active {
                        el.bg(t.commit).text_color(t.surface)
                    } else {
                        el.border_1()
                            .border_color(t.commit.opacity(if t.is_light() { 0.55 } else { 0.45 }))
                            .bg(t.commit.opacity(0.14))
                            .text_color(t.commit)
                    }
                })
                .child(n.to_string()),
        )
}

pub(super) fn render_left_number(role: LineRole, n: u32, key: String, t: &Tokens) -> AnyElement {
    div()
        .absolute()
        .left(zpx(LINE_CENTER_X - 12.0))
        .top(zpx(DOT_CENTER_Y - 9.0))
        .w(zpx(24.0))
        .flex()
        .justify_center()
        .child(tracked(key, render_number(role, n, t).relative()))
        .into_any_element()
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
    let line_left = LINE_GUTTER + LINE_CENTER_X - 1.0;
    div()
        .absolute()
        .left(zpx(-LINE_GUTTER))
        .top(px(-1.0))
        .bottom(px(-1.0))
        .w(zpx(LINE_GUTTER))
        .children(segment.connect_up.map(|up| {
            div()
                .absolute()
                .left(zpx(line_left))
                .top(zpx(-10.0))
                .w(zpx(2.0))
                .h(zpx(DOT_CENTER_Y + 10.0))
                .bg(role_color(up, t))
        }))
        .children(segment.connect_down.map(|down| {
            div()
                .absolute()
                .left(zpx(line_left))
                .top(zpx(DOT_CENTER_Y))
                .bottom_0()
                .w(zpx(2.0))
                .bg(role_color(down, t))
        }))
}

fn foot_text(foot: &MergeCardFoot, workstream_id: &str) -> Div {
    div()
        .min_w_0()
        .flex()
        .gap(zpx(4.0))
        .child(div().min_w_0().truncate().child(foot.text.clone()))
        .children((foot.more > 0).then(|| {
            tracked(
                format!("card-merge-more:{workstream_id}"),
                div()
                    .relative()
                    .flex_none()
                    .child(format!("+ {}", foot.more)),
            )
        }))
}

pub(super) fn render_merge_foot(
    foot: &MergeCardFoot,
    workstream_id: &str,
    connected: bool,
    board: WeakEntity<BoardView>,
    t: &Tokens,
) -> AnyElement {
    let is_resume = matches!(foot.right, MergeCardRight::Resume { .. });
    let left: AnyElement = if foot.detail_trigger {
        let ws_id = workstream_id.to_string();
        let key = format!("card-merge-detail:{workstream_id}");
        let bad = t.bad_ink;
        let trigger_board = board.clone();
        tracked(
            key.clone(),
            div()
                .id(SharedString::from(key))
                .relative()
                .min_w_0()
                .flex()
                .items_center()
                .gap(zpx(2.0))
                .mx(zpx(-4.0))
                .px(zpx(4.0))
                .my(zpx(-2.0))
                .py(zpx(2.0))
                .rounded(zpx(3.0))
                .cursor_pointer()
                .hover(move |s| s.bg(bad.opacity(0.1)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = trigger_board.update(cx, |b, cx| {
                        b.toggle_detail_popover(ws_id.clone(), cx);
                    });
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(bad)
                        .child(foot.text.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(bad)
                        .child(icon(Key::ChevronRight, IconSize::Xs)),
                ),
        )
        .into_any_element()
    } else {
        let text = if is_resume {
            div().min_w_0().flex_1().child(foot.text.clone())
        } else {
            foot_text(foot, workstream_id)
        };
        text.typed(Type::UiSm)
            .font_weight(FontWeight::MEDIUM)
            .text_color(tone_color(foot.tone, t))
            .into_any_element()
    };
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
        } if connected => {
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
        } if connected => {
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
        MergeCardRight::Approve { .. } | MergeCardRight::Resume { .. } | MergeCardRight::None => {
            None
        }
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

pub(super) fn render_drag_gap(height: Pixels, segment: LineSegment, t: &Tokens) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .w_full()
        .child(tracked(
            "merge-drag-gap",
            div()
                .relative()
                .w_full()
                .h(height)
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.line_strong)
                .bg(t.panel.opacity(0.35))
                .child(render_line_gutter(segment, t)),
        ))
        .children((segment.number > 0).then(|| {
            render_left_number(
                LineRole::Active,
                segment.number,
                format!("merge-drag-number:{}", segment.number),
                t,
            )
        }))
        .into_any_element()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DropHover {
    #[default]
    None,
    Legal(usize),
    Refused,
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
    pub origin: Point<Pixels>,
    pub pointer: Point<Pixels>,
    pub grab_offset: Point<Pixels>,
    pub card_size: Size<Pixels>,
    pub slots: Vec<DragSlot>,
    pub queue_end: usize,
    pub failed_end: usize,
    pub hover: DropHover,
    pub drawn_slot: Option<DragSlot>,
    pub drawn_hover: bool,
    pub original_index: Option<usize>,
    pub started_in_line: bool,
}

impl ActiveDrag {
    pub(super) fn hovered_slot(&self) -> Option<DragSlot> {
        match self.hover {
            DropHover::Legal(i) => self.slots.get(i).cloned(),
            _ => None,
        }
    }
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

    pub(super) fn is_refused(&self) -> bool {
        matches!(self, Self::Active(d) if d.hover == DropHover::Refused)
    }

    pub(super) fn dragged_id(&self) -> Option<&str> {
        match self {
            Self::Active(d) => Some(d.workstream_id.as_str()),
            _ => None,
        }
    }

    pub(super) fn hovered_slot(&self) -> Option<&DragSlot> {
        match self {
            Self::Active(d) => match d.hover {
                DropHover::Legal(i) => d.slots.get(i),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn hovered_visual_index(&self) -> Option<usize> {
        self.hovered_slot().map(|s| s.visual_index)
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
    pub drawn_scroll_y: Rc<Cell<Pixels>>,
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

    fn raw_index(
        &self,
        pointer: Point<Pixels>,
        dragged_id: &str,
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
        Some(raw_idx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_drop(
        &self,
        pointer: Point<Pixels>,
        origin: Point<Pixels>,
        dragged_id: &str,
        slots: &[DragSlot],
        queue_end: usize,
        failed_end: usize,
        started_in_line: bool,
        original_index: Option<usize>,
        window: &Window,
    ) -> DropHover {
        let Some(raw_idx) = self.raw_index(pointer, dragged_id, window) else {
            return DropHover::None;
        };
        let lookup_idx = if !started_in_line && raw_idx > queue_end && raw_idx <= failed_end {
            queue_end
        } else {
            raw_idx
        };
        if let Some(slot_idx) = slots.iter().position(|s| s.visual_index == lookup_idx) {
            let same_spot = original_index == Some(lookup_idx);
            if started_in_line {
                if same_spot {
                    return DropHover::None;
                }
            } else if !dragged_up_to_join(origin, pointer, window) {
                return DropHover::None;
            }
            return DropHover::Legal(slot_idx);
        }
        if raw_idx < queue_end {
            DropHover::Refused
        } else {
            DropHover::None
        }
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

fn dragged_up_to_join(origin: Point<Pixels>, pos: Point<Pixels>, window: &Window) -> bool {
    f32::from(origin.y - pos.y) >= JOIN_UP_THRESHOLD * zoom_scale(window)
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
                foot_text(foot, &drag.workstream_id)
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tone_color(foot.tone, &t)),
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
    pub join_has_waiting: bool,
    pub base_pr: Option<u32>,
    pub titles: HashMap<String, String>,
    pub include_separator: bool,
}

pub(super) struct InLineMenu {
    pub target: String,
    pub line_stopped: bool,
    pub stop_approval: Option<MergeApproval>,
    pub is_first: bool,
    pub under_test: bool,
    pub needs_ok: bool,
    pub merging_or_merged: bool,
    pub can_move_next: bool,
    pub places_after: Vec<String>,
    pub current_after: Option<String>,
}

impl MenuContext {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_board(
        workstream_id: &str,
        title: &str,
        pr_number: u32,
        project_path: &str,
        lines: &[MergeLine],
        preview: Option<MergeJoinPreview>,
        base_pr: Option<u32>,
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
                can_move_next: can_move_next(line, entry),
                places_after: entry.places.after.clone(),
                current_after: current_after_id(line, workstream_id).map(str::to_string),
            },
        );
        let join_has_waiting = preview
            .as_ref()
            .is_some_and(|p| has_waiting_entries(lines, &p.target));
        Self {
            workstream_id: workstream_id.to_string(),
            title: title.to_string(),
            pr_number,
            project_path: project_path.to_string(),
            in_line,
            join_preview: preview,
            join_has_waiting,
            base_pr,
            titles: all_titles,
            include_separator: true,
        }
    }
}

pub(super) fn append_merge_menu_items(
    menu: PopupMenu,
    ctx: MenuContext,
    board: WeakEntity<BoardView>,
    _window: &mut Window,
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
        let show_next = item.can_move_next;
        let show_after = can_reorder && !item.places_after.is_empty();
        let show_take_out = !item.merging_or_merged;
        let show_resume = item.is_first && item.line_stopped;
        if !show_next && !show_after && !show_take_out && !show_resume {
            return menu;
        }
        let mut menu = if ctx.include_separator {
            menu.separator()
        } else {
            menu
        };
        if show_resume {
            let (board, project, target, approval) = (
                board.clone(),
                ctx.project_path,
                item.target,
                item.stop_approval,
            );
            menu = menu.item(
                menu_item("menu:merge-resume", "Resume merge queue").on_click(move |_, _, cx| {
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
            let entries: Vec<SubmenuEntry> = item
                .places_after
                .iter()
                .map(|after_id| {
                    let ticked = item.current_after.as_deref() == Some(after_id.as_str());
                    let label = label_for(after_id);
                    let on_pick = (!ticked).then(|| {
                        let (board, id, after) = (board.clone(), id.clone(), after_id.clone());
                        Rc::new(move |_: &mut Window, cx: &mut App| {
                            let _ = board.update(cx, |b, cx| {
                                b.queue_move(
                                    id.clone(),
                                    MergePlace::After {
                                        workstream_id: after.clone(),
                                    },
                                    cx,
                                );
                            });
                        }) as Rc<dyn Fn(&mut Window, &mut App)>
                    });
                    SubmenuEntry {
                        id: SharedString::from(format!("menu:merge-after:{after_id}")),
                        label: SharedString::from(label),
                        ticked,
                        on_pick,
                    }
                })
                .collect();
            menu = menu.item(menu_submenu("menu:merge-after", "Merge after", entries, cx));
        }
        if show_take_out {
            let (board, id) = (board.clone(), id.clone());
            menu = menu.item(
                menu_item("menu:merge-take-out", "Take out of queue").on_click(move |_, _, cx| {
                    let _ = board.update(cx, |b, cx| b.queue_take_out(id.clone(), cx));
                }),
            );
        }
        return menu;
    }

    let Some(preview) = ctx.join_preview else {
        return menu;
    };
    if preview.refusal == Some(MergeRefusal::BaseNotInLine) {
        let reason = match ctx.base_pr {
            Some(n) => format!("PR #{n} has to join first"),
            None => "Its base PR has to join first".to_string(),
        };
        return menu.separator().item(disabled_menu_item(
            "menu:merge-join-disabled",
            "Merge",
            reason,
        ));
    }
    if preview.refusal == Some(MergeRefusal::Draft) {
        return menu.separator().item(disabled_menu_item(
            "menu:merge-join-disabled",
            "Merge",
            "Mark ready for review first",
        ));
    }
    if preview.refusal.is_some() {
        return menu;
    }
    let (title, pr_number) = (ctx.title, ctx.pr_number);
    let mut menu = if ctx.include_separator {
        menu.separator()
    } else {
        menu
    };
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
    if preview.places.next && ctx.join_has_waiting {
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
        let entries: Vec<SubmenuEntry> = preview
            .places
            .after
            .iter()
            .map(|after_id| {
                let label = label_for(after_id);
                let (board, id, title, after) =
                    (board.clone(), id.clone(), title.clone(), after_id.clone());
                SubmenuEntry {
                    id: SharedString::from(format!("menu:merge-after:{after_id}")),
                    label: SharedString::from(label),
                    ticked: false,
                    on_pick: Some(Rc::new(move |_: &mut Window, cx: &mut App| {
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
                    })),
                }
            })
            .collect();
        menu = menu.item(menu_submenu("menu:merge-after", "Merge after", entries, cx));
    }
    menu
}

pub(super) fn optimistic_apply_move(
    lines: &[MergeLine],
    project_path: &str,
    workstream_id: &str,
    target: &str,
    place: &MergePlace,
    title: &str,
    pr_number: u32,
) -> Vec<MergeLine> {
    let mut next = lines.to_vec();
    let line = match next.iter_mut().position(|l| l.target == target) {
        Some(idx) => &mut next[idx],
        None => {
            next.push(MergeLine {
                project_path: project_path.to_string(),
                target: target.to_string(),
                state: MergeLineState::Running,
                groups: Vec::new(),
                in_line: Vec::new(),
                out: Vec::new(),
            });
            next.last_mut().expect("line just pushed")
        }
    };
    let entry = if let Some(idx) = line
        .in_line
        .iter()
        .position(|e| e.workstream_id == workstream_id)
    {
        line.in_line.remove(idx)
    } else {
        let last_failure = line
            .out
            .iter()
            .position(|e| e.workstream_id == workstream_id)
            .map(|idx| line.out.remove(idx))
            .and_then(|old| {
                matches!(
                    old.state,
                    MergeEntryState::Failed { .. }
                        | MergeEntryState::Conflict { .. }
                        | MergeEntryState::Blocked { .. }
                )
                .then_some(old.state)
            });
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
            github_checks_pending: false,
            last_failure,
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
    number_waiting(line);
    next
}

pub(super) fn approve_error_toast(
    nav: &WeakEntity<crate::navigation::Navigation>,
    err: &crate::error::UiError,
    cx: &mut App,
) {
    let _ = nav.update(cx, |n, cx| n.fail(err, cx));
}

pub(super) type DetailAnchors = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;

pub(super) struct DetailPopover {
    pub workstream_id: String,
    pub scroll: ScrollHandle,
    pub scrolled_initial: bool,
    pub copied: bool,
    pub copy_reset: Option<gpui::Task<()>>,
}

impl DetailPopover {
    pub(super) fn new(workstream_id: String) -> Self {
        Self {
            workstream_id,
            scroll: ScrollHandle::new(),
            scrolled_initial: false,
            copied: false,
            copy_reset: None,
        }
    }
}

pub(super) enum FailureBody {
    Output(String),
    Files(Vec<String>),
}

pub(super) struct FailureDetail {
    pub workstream_id: String,
    pub title: String,
    pub state_label: String,
    pub hint: Option<String>,
    pub body: FailureBody,
    pub resume: Option<(String, String, Option<MergeApproval>)>,
}

fn check_failed_state_label(since: f64, now_ms: f64) -> String {
    let age = compact_age(since, now_ms);
    if age == "0m" {
        "Check failed just now".to_string()
    } else {
        format!("Check failed {age} ago")
    }
}

pub(super) fn resolve_failure_detail(
    frame: &BoardFrame,
    workstream_id: &str,
    now_ms: f64,
) -> Option<FailureDetail> {
    if !frame.merge_enabled {
        return None;
    }
    let matched = find_entry(&frame.merge_lines, workstream_id)?;
    let (line, entry) = (matched.line, matched.entry);
    let title = frame
        .all
        .iter()
        .find(|w| w.item.id == workstream_id)
        .map_or_else(|| entry.title.clone(), |w| w.item.title.clone());
    if matched.in_line
        && matched.entry_idx == 0
        && let MergeLineState::Stopped {
            stop: MergeStop::TargetFails,
            detail,
            since,
            approval,
        } = &line.state
    {
        return Some(FailureDetail {
            workstream_id: workstream_id.to_string(),
            title: line.target.clone(),
            state_label: check_failed_state_label(*since, now_ms),
            hint: None,
            body: FailureBody::Output(detail.clone()),
            resume: frame.connected.then(|| {
                (
                    line.project_path.clone(),
                    line.target.clone(),
                    approval.clone(),
                )
            }),
        });
    }
    let detail_state = match &entry.state {
        MergeEntryState::Waiting { .. } if !entry.github_checks_pending => {
            entry.last_failure.as_ref().unwrap_or(&entry.state)
        }
        other => other,
    };
    match detail_state {
        MergeEntryState::Failed {
            output_tail, since, ..
        } => Some(FailureDetail {
            workstream_id: workstream_id.to_string(),
            title,
            state_label: check_failed_state_label(*since, now_ms),
            hint: None,
            body: FailureBody::Output(output_tail.clone()),
            resume: None,
        }),
        MergeEntryState::Conflict { with, files, .. } => {
            let stacked_conflict =
                matched.in_line && matches!(entry.state, MergeEntryState::Conflict { .. });
            let (state_label, hint) = if stacked_conflict {
                (
                    format!("Conflicts with {}", line.target),
                    Some(format!(
                        "Merge {} into this branch and resolve each conflict.",
                        line.target
                    )),
                )
            } else {
                let against = match with {
                    Some(party) if !party.title.is_empty() => party.title.clone(),
                    Some(party) => format!("#{}", party.pr_number),
                    None => line.target.clone(),
                };
                (format!("Conflicts with {against}"), None)
            };
            Some(FailureDetail {
                workstream_id: workstream_id.to_string(),
                title,
                state_label,
                hint,
                body: FailureBody::Files(files.clone()),
                resume: None,
            })
        }
        _ => None,
    }
}

pub(super) fn render_detail_popover(
    detail: &FailureDetail,
    popover_state: &DetailPopover,
    anchor: Option<Bounds<Pixels>>,
    board: WeakEntity<BoardView>,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let t = tokens(cx);
    let viewport = window.viewport_size();
    let rem = window.rem_size();
    let margin = zpx(8.0).to_pixels(rem);
    let desired_w = zpx(480.0).to_pixels(rem);
    let min_w = zpx(280.0)
        .to_pixels(rem)
        .min((viewport.width - margin * 2.0).max(px(160.0)));
    let max_w = (viewport.width - margin * 2.0).max(px(160.0));
    let card_bounds = anchor.unwrap_or_else(|| {
        Bounds::new(
            point(viewport.width * 0.5, viewport.height * 0.5),
            gpui::size(px(220.0), px(90.0)),
        )
    });
    let gap_left = zpx(28.0).to_pixels(rem);
    let gap_right = zpx(12.0).to_pixels(rem);
    let room_left = (card_bounds.left() - gap_left - margin).max(px(0.0));
    let room_right = (viewport.width - card_bounds.right() - gap_right - margin).max(px(0.0));
    let (panel_w, x) = if room_left >= desired_w {
        let w = desired_w.min(max_w);
        (w, card_bounds.left() - gap_left - w)
    } else if room_right >= desired_w {
        let w = desired_w.min(max_w);
        (w, card_bounds.right() + gap_right)
    } else if room_left >= room_right {
        let w = room_left.clamp(min_w, desired_w).min(max_w);
        (w, card_bounds.left() - gap_left - w)
    } else {
        let w = room_right.clamp(min_w, desired_w).min(max_w);
        (w, card_bounds.right() + gap_right)
    };
    let x = x.clamp(margin, (viewport.width - margin - panel_w).max(margin));
    let header_h = zpx(46.0).to_pixels(rem);
    let max_cap = zpx(340.0).to_pixels(rem);
    let upper_half = card_bounds.top() <= viewport.height * 0.5;
    let (anchor_corner, y, max_body_h) = if upper_half {
        let y = card_bounds
            .top()
            .clamp(margin, (viewport.height - margin).max(margin));
        let room = (viewport.height - y - margin - header_h).max(zpx(100.0).to_pixels(rem));
        (Anchor::TopLeft, y, room.min(max_cap))
    } else {
        let y = card_bounds
            .bottom()
            .clamp(margin, (viewport.height - margin).max(margin));
        let room = (y - margin - header_h).max(zpx(100.0).to_pixels(rem));
        (Anchor::BottomLeft, y, room.min(max_cap))
    };

    let dismiss_board = board.clone();
    let backdrop = popover::backdrop(
        popover::Layer::Page,
        "merge-detail-backdrop",
        move |_, cx| {
            let _ = dismiss_board.update(cx, |b, cx| b.close_detail_popover(cx));
        },
        window,
    );

    let ink = t.ink;
    let panel_2 = t.panel_2;
    let edge = t.edge;
    let resume_btn = detail.resume.as_ref().map(|(project, target, approval)| {
        let (project, target, approval) = (project.clone(), target.clone(), approval.clone());
        let resume_board = board.clone();
        tracked(
            "merge-detail-resume",
            div()
                .id("merge-detail-resume")
                .relative()
                .mr(zpx(4.0))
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
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = resume_board.update(cx, |b, cx| {
                        b.queue_resume(project.clone(), target.clone(), approval.clone(), cx);
                        b.close_detail_popover(cx);
                    });
                })
                .child("Resume"),
        )
    });

    let copy_text = match &detail.body {
        FailureBody::Output(text) => text.clone(),
        FailureBody::Files(files) => files.join("\n"),
    };
    let copied = popover_state.copied;
    let copy_board = board.clone();
    let copy_btn = tracked(
        "merge-detail-copy",
        div()
            .id("merge-detail-copy")
            .relative()
            .size(zpx(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(4.0))
            .cursor_pointer()
            .text_color(if copied { t.ok } else { t.ink_dim })
            .hover(move |s| s.bg(panel_2).text_color(ink))
            .tooltip(tip(if copied { "Copied" } else { "Copy" }))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                copy::copy(copy_text.clone(), cx);
                let _ = copy_board.update(cx, |b, cx| b.mark_detail_copied(cx));
            })
            .child(icon(
                if copied { Key::Check } else { Key::Copy },
                IconSize::Sm,
            )),
    );

    let close_board = board.clone();
    let close_btn = tracked(
        "merge-detail-close",
        div()
            .id("merge-detail-close")
            .relative()
            .size(zpx(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(4.0))
            .cursor_pointer()
            .text_color(t.ink_dim)
            .hover(move |s| s.bg(panel_2).text_color(ink))
            .tooltip(tip("Close"))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let _ = close_board.update(cx, |b, cx| b.close_detail_popover(cx));
            })
            .child(icon(Key::Close, IconSize::Sm)),
    );

    let header = div()
        .px(zpx(14.0))
        .py(zpx(10.0))
        .border_b_1()
        .border_color(t.edge)
        .flex()
        .items_center()
        .gap(zpx(8.0))
        .child(
            div()
                .flex_none()
                .text_color(t.bad_ink)
                .child(icon(Key::Warning, IconSize::Sm)),
        )
        .child(
            div()
                .flex_none()
                .max_w(zpx(200.0))
                .truncate()
                .typed(Type::Ui)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.ink)
                .child(detail.title.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .child(detail.state_label.clone()),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(zpx(4.0))
                .children(resume_btn)
                .child(copy_btn)
                .child(close_btn),
        );

    let body_content: Vec<AnyElement> = match &detail.body {
        FailureBody::Output(text) if text.trim().is_empty() => vec![
            div()
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .child("The check produced no output.")
                .into_any_element(),
        ],
        FailureBody::Output(text) => text
            .split('\n')
            .map(|line| {
                let text = if line.is_empty() {
                    "\u{a0}".to_string()
                } else {
                    line.to_string()
                };
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(fonts::MONO)
                    .typed(Type::Meta)
                    .text_color(t.ink_2)
                    .child(text)
                    .into_any_element()
            })
            .collect(),
        FailureBody::Files(files) if files.is_empty() => vec![
            div()
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .child("No conflicting files listed.")
                .into_any_element(),
        ],
        FailureBody::Files(files) => files
            .iter()
            .map(|file| {
                div()
                    .w_full()
                    .min_w_0()
                    .font_family(fonts::MONO)
                    .typed(Type::Meta)
                    .text_color(t.ink_2)
                    .child(file.clone())
                    .into_any_element()
            })
            .collect(),
    };

    let hint_line = detail.hint.as_ref().map(|hint| {
        tracked(
            "merge-detail-hint",
            div()
                .relative()
                .w_full()
                .min_w_0()
                .mb(zpx(8.0))
                .typed(Type::UiSm)
                .line_height(Type::UiSm.leading(hyprlayer_ui::type_scale::PROSE))
                .text_color(t.ink_dim)
                .child(hint.clone()),
        )
        .into_any_element()
    });

    let body = tracked(
        "merge-detail-body",
        div()
            .id("merge-detail-body")
            .relative()
            .w_full()
            .min_w_0()
            .max_h(max_body_h)
            .overflow_y_scroll()
            .track_scroll(&popover_state.scroll)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(zpx(14.0))
                    .py(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .children(hint_line)
                    .children(body_content),
            ),
    );

    let panel = popover::layer(
        popover::Layer::Page,
        anchored()
            .position(point(x, y))
            .anchor(anchor_corner)
            .snap_to_window_with_margin(Edges::all(margin))
            .child(tracked(
                "merge-detail",
                popover::panel(cx)
                    .id("merge-detail")
                    .relative()
                    .p(px(0.0))
                    .w(panel_w)
                    .overflow_hidden()
                    .block_mouse_except_scroll()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(header)
                    .child(body),
            )),
    );

    vec![backdrop.into_any_element(), panel.into_any_element()]
}
