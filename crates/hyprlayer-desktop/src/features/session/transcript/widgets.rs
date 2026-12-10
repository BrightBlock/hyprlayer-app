use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, img, relative, AnyElement, App, Div, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _,
};
use gpui_component::hover_card::HoverCard;
use hyprlayer_client::session::transcript::{Attachment, AttachmentKind, ItemKind};
use hyprlayer_models::{GoalCheckOutcome, GoalIteration};
use hyprlayer_ui::icon::{icon, shimmer, spinner, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use hyprlayer_ui::{elevation, fonts};

use super::super::model::SessionModel;
use super::super::rows::{Body, Row, Status};
use super::super::tools::{base_name, DiffCache, DiffKind, DiffLine, EditDiff};

/// `gapForKinds`: space above a row by what it and the row before it are.
pub(super) fn gap(prev: Option<&Row>, row: &Row) -> f32 {
    let quiet = |r: &Row| {
        matches!(
            r.body,
            Body::Tool(_)
                | Body::Thinking { .. }
                | Body::Group { .. }
                | Body::Subagent { .. }
                | Body::Plan(_)
                | Body::Skill { tool: true, .. }
        )
    };
    match prev {
        None => 0.,
        // A goal iteration's divider stands in for its user turn.
        Some(_) if matches!(row.body, Body::User(_) | Body::GoalIteration { .. }) => 20.,
        Some(_) if matches!(row.body, Body::Assistant { .. }) => 16.,
        Some(p) if quiet(row) => {
            if quiet(p) {
                4.
            } else {
                8.
            }
        }
        Some(_) => 12.,
    }
}

/// `STEP_ROW`: `-ml-1.5` widens it 6px into the gutter, so its content lines up with the prose.
pub(super) fn step(id: &str, cx: &App) -> gpui::Stateful<gpui::Div> {
    let edge = tokens(cx).edge;
    step_static(cx)
        .id(SharedString::from(id.to_string()))
        .group(SharedString::from(id.to_string()))
        .cursor_pointer()
        .hover(move |s| s.bg(edge.opacity(0.5)))
}

pub(super) fn step_static(_cx: &App) -> gpui::Div {
    div()
        .ml(zpx(-6.))
        .flex()
        .items_center()
        .gap(zpx(8.))
        .px(zpx(6.))
        .py(zpx(4.))
        .rounded(zpx(4.))
}

/// `StepChevron`: with `hover_group`, a closed row shows it only while hovered.
pub(super) fn chevron(open: bool, hover_group: Option<&str>, cx: &App) -> impl IntoElement {
    let key = if open {
        Key::ChevronDown
    } else {
        Key::ChevronRight
    };
    div()
        .ml_auto()
        .flex_shrink_0()
        .text_color(tokens(cx).ink_dim)
        .when_some(hover_group.filter(|_| !open), |el, group| {
            el.opacity(0.)
                .group_hover(SharedString::from(group.to_string()), |s| s.opacity(1.))
        })
        .child(icon(key, Size::Xs))
}

pub(super) fn status_dot(status: Status, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let dot = |c: Hsla| {
        div()
            .flex_shrink_0()
            .size(zpx(8.))
            .rounded_full()
            .bg(c)
            .into_any_element()
    };
    match status {
        Status::Running => spinner(Size::Xs, t.ink_dim).into_any_element(),
        Status::Done => dot(t.ok),
        Status::Failed => dot(t.bad),
        Status::Pending => dot(t.ink_dim.opacity(0.5)),
    }
}

/// `FileChip`, as the permission card shows a path.
pub(super) fn file_chip(path: &str, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .min_w_0()
        .truncate()
        .rounded(zpx(4.))
        .bg(t.edge.opacity(0.6))
        .px(zpx(6.))
        .py(zpx(2.))
        .typed(Type::Meta)
        .text_color(t.ink_dim)
        .child(base_name(path).to_string())
}

/// Resolves a tool's edit diff from cache or computes it lazily from the session model.
fn resolve_diff(
    diffs: &RefCell<DiffCache>,
    model: &gpui::WeakEntity<SessionModel>,
    tool_use_id: &str,
    cx: &App,
) -> Option<EditDiff> {
    let model = model.upgrade()?;
    let entry = model.read(cx).entry()?;
    let (name, input) = entry.view.items.iter().find_map(|it| match &it.kind {
        ItemKind::Tool {
            tool_use_id: id,
            name,
            input,
            ..
        } if id == tool_use_id => Some((name.as_str(), input.as_str())),
        _ => None,
    })?;
    diffs.borrow_mut().get_or_compute(tool_use_id, name, input)
}

/// `FileCard`: a file tool's path; an edit's diff opens on hover and computes lazily.
pub(super) fn file_card(
    id: &str,
    tool_use_id: &str,
    path: &str,
    has_diff: bool,
    diffs: &Rc<RefCell<DiffCache>>,
    model: &Entity<SessionModel>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let glyph = if has_diff { Key::Edit } else { Key::Doc };
    let card = div()
        .max_w(zpx(224.))
        .flex()
        .items_center()
        .gap(zpx(4.))
        .rounded(zpx(6.))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2)
        .p(zpx(2.))
        .pr(zpx(4.))
        .text_color(t.ink)
        .child(
            div()
                .size(zpx(22.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(4.))
                .text_color(t.ink_dim)
                .child(icon(glyph, Size::Xs)),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .px(zpx(2.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(base_name(path).to_string()),
        );
    let tracker = format!("file:{id}");
    if !has_diff {
        return tracked(tracker, card.relative()).into_any_element();
    }
    let path = path.to_string();
    let tool_use_id = tool_use_id.to_string();
    let popover_id = format!("diff:{id}");
    let diffs = diffs.clone();
    let model = model.downgrade();
    HoverCard::new(SharedString::from(tracker.clone()))
        .open_delay(Duration::ZERO)
        .close_delay(Duration::from_millis(120))
        .appearance(false)
        .anchor(gpui::Anchor::TopLeft)
        .trigger(tracked(tracker, card.relative()))
        .content(
            move |_, _, cx| match resolve_diff(&diffs, &model, &tool_use_id, cx) {
                Some(diff) => {
                    tracked(popover_id.clone(), diff_popover(&path, &diff, cx)).into_any_element()
                }
                None => div().into_any_element(),
            },
        )
        .into_any_element()
}

/// `DiffPopover`: 520 wide, at most 320 tall.
fn diff_popover(path: &str, diff: &EditDiff, cx: &App) -> gpui::Div {
    let t = tokens(cx);
    let line = |l: &DiffLine| {
        let (bg, ink) = match l.kind {
            DiffKind::Add => (t.ok.opacity(0.1), t.tints.diff_add),
            DiffKind::Del => (t.bad.opacity(0.1), t.tints.diff_del),
            DiffKind::Hunk => (gpui::transparent_black(), t.brand),
            DiffKind::Context => (gpui::transparent_black(), t.ink_dim),
        };
        div()
            .px(zpx(4.))
            .bg(bg)
            .text_color(ink)
            .whitespace_nowrap()
            .child(if l.text.is_empty() {
                " ".to_string()
            } else {
                l.text.clone()
            })
    };
    div()
        .relative()
        .mt(zpx(6.))
        .w(zpx(520.))
        .overflow_hidden()
        .rounded(zpx(6.))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow(elevation::pop(cx))
        .typed(Type::Meta)
        .child(
            div()
                .flex()
                .items_center()
                .gap(zpx(8.))
                .border_b_1()
                .border_color(t.edge)
                .px(zpx(10.))
                .py(zpx(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink_dim)
                        .child(path.to_string()),
                )
                .when(diff.additions > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_color(t.tints.diff_add)
                            .child(format!("+{}", diff.additions)),
                    )
                })
                .when(diff.deletions > 0, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_color(t.tints.diff_del)
                            .child(format!("-{}", diff.deletions)),
                    )
                }),
        )
        .child(
            div()
                .id("diff:lines")
                .max_h(zpx(320. - 32.))
                .overflow_scroll()
                .p(zpx(8.))
                .font_family(fonts::MONO)
                .children(diff.lines.iter().map(line)),
        )
}

/// The strip's outcome: "N failed", or "All N passed".
pub(super) fn strip_text(it: &GoalIteration) -> String {
    match (it.results.iter())
        .filter(|r| r.outcome != GoalCheckOutcome::Pass)
        .count()
    {
        0 => format!("All {} passed", it.results.len()),
        failed => format!("{failed} failed"),
    }
}

/// `showGoalChecks`, on the shell.
pub(super) fn show_goal_checks(goal: &str, n: u32, cx: &mut App) {
    if let Some(nav) = cx
        .try_global::<crate::navigation::ShellServices>()
        .map(|s| s.nav.clone())
    {
        let _ = nav.update(cx, |nav, cx| nav.show_goal_checks(goal, n, cx));
    }
}

pub(super) fn rule(color: Hsla) -> impl IntoElement {
    div().h(zpx(1.)).flex_1().bg(color)
}

pub(super) fn boundary(label: &str, color: Hsla, line: Hsla, _cx: &App) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .typed(Type::Label)
        .text_color(color)
        .child(rule(line))
        .child(div().flex_shrink_0().child(label.to_uppercase()))
        .child(rule(line))
        .into_any_element()
}

pub(super) fn notice(label: &str, bad: bool, cx: &App) -> gpui::Div {
    let t = tokens(cx);
    let (edge, bg, ink) = if bad {
        (t.tints.fail_card_border, t.tints.fail_card_bg, t.bad_ink)
    } else {
        (t.line_strong, t.panel, t.ink_dim)
    };
    div()
        .flex()
        .flex_col()
        .rounded(zpx(6.))
        .border_1()
        .border_color(edge)
        .bg(bg)
        .px(zpx(12.))
        .py(zpx(8.))
        .shadow(elevation::card(cx))
        .child(
            div()
                .text_center()
                .typed(Type::Ui)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(ink)
                .child(label.to_string()),
        )
}

/// `rounded-card border-q-card-border bg-q-card-bg p-3.5 shadow-card`.
pub(super) fn q_card(cx: &App) -> gpui::Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .rounded(zpx(5.))
        .border_1()
        .border_color(t.tints.q_card_border)
        .bg(t.tints.q_card_bg)
        .p(zpx(14.))
        .shadow(elevation::card(cx))
}

pub(super) fn card_title(key: Key, title: &str, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(zpx(8.))
        .text_color(tokens(cx).tints.q_label)
        .child(icon(key, Size::Sm))
        .child(
            div()
                .typed(Type::Body)
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(title.to_string()),
        )
}

/// `AttachmentCards`: inline chips; a local target's attachments open on click without
/// synchronously stating the disk in render.
pub fn attachments(list: &[Attachment], cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let local = cx
        .try_global::<crate::services::Services>()
        .is_none_or(|s| {
            !matches!(
                s.connection.read(cx).target(),
                hyprlayer_client::hosts::Target::Remote(_)
            )
        });
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(zpx(6.))
        .children(list.iter().enumerate().map(move |(i, a)| {
            let thumb = if a.kind == AttachmentKind::Image && local {
                img(std::path::PathBuf::from(&a.path))
                    .size(zpx(22.))
                    .rounded(zpx(4.))
                    .object_fit(gpui::ObjectFit::Cover)
                    .into_any_element()
            } else {
                div()
                    .size(zpx(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(t.ink_dim)
                    .child(icon(Key::Doc, Size::Xs))
                    .into_any_element()
            };
            let path = std::path::PathBuf::from(&a.path);
            div()
                .max_w(zpx(224.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(zpx(4.))
                .rounded(zpx(6.))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .p(zpx(2.))
                .pr(zpx(4.))
                .typed(Type::Ui)
                .text_color(t.ink)
                .child(div().flex_shrink_0().child(thumb))
                .child(
                    div()
                        .id(SharedString::from(format!("attachment:{i}:{}", a.path)))
                        .min_w_0()
                        .truncate()
                        .px(zpx(2.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .when(local, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.text_color(t.accent))
                                .on_click(move |_, _, cx| cx.open_with_system(&path))
                        })
                        .child(a.name.clone()),
                )
        }))
}

/// `SyncSkeletonTail`: two rows, each an avatar beside its bars. While `column` (the bars' width
/// from last frame's layout) is set they shimmer, else they sit still at 75%.
pub(super) fn held_placeholder(t: Tokens, column: Option<Pixels>, rem: Pixels) -> impl IntoElement {
    let fill = t.edge.opacity(0.7);
    // `w` is a share of the column, or else a fixed width.
    let piece = move |w: Result<f32, f32>, h: f32| {
        let base = div().flex_shrink_0().h(zpx(h)).rounded(zpx(3.)).bg(fill);
        let base = match w {
            Ok(share) => base.w(relative(share)),
            Err(fixed) => base.w(zpx(fixed)),
        };
        match column {
            Some(column) => {
                let sweep = w.map_or_else(|fixed| zpx(fixed).to_pixels(rem), |s| column * s);
                base.relative()
                    .overflow_hidden()
                    .child(shimmer(sweep, t.ink.opacity(0.1)))
            }
            None => base.opacity(0.75),
        }
    };
    let row = move |i: usize, bars: Div| {
        let avatar = piece(Err(22.), 22.).relative().rounded(zpx(6.));
        div()
            .flex()
            .gap(zpx(10.))
            .child(tracked_with(
                || format!("transcript:held:avatar:{i}"),
                avatar,
            ))
            .child(bars)
    };
    let bars = || div().min_w_0().flex_1().flex().flex_col().gap(zpx(6.));
    tracked("transcript:held", div().relative())
        .mt(zpx(20.))
        .flex()
        .flex_col()
        .gap(zpx(16.))
        .child(row(
            0,
            bars()
                .pt(zpx(4.))
                .child(piece(Err(128.), 12.))
                .child(piece(Ok(0.6), 10.)),
        ))
        .child(row(
            1,
            bars()
                .child(piece(Ok(1.), 36.))
                .child(piece(Ok(0.92), 10.))
                .child(piece(Ok(0.5), 10.)),
        ))
}

#[cfg(test)]
mod tests {
    use super::super::Transcript;
    use super::*;
    use crate::config::Config;
    use crate::connection::Connection;
    use crate::features::session::kept::Kept;
    use crate::features::session::model::Watch;
    use crate::features::session::store::tests::restored;
    use crate::io::Io;
    use gpui::AppContext as _;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::SessionEvent;
    use hyprlayer_models::{Rgb, TerminalTheme};

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[gpui::test]
    fn lazy_file_card_diff_computes_on_first_lookup_and_hits_cache(cx: &mut gpui::TestAppContext) {
        let root = std::env::temp_dir().join(format!("hl-diff-test-{}", uuid::Uuid::new_v4()));
        let _dir = TempDir(root.clone());
        let paths = AppPaths {
            config: root.join("config"),
            data: root.join("data"),
            log: root.join("log"),
        };
        let config = Config::new("test.diff".into(), paths.clone(), None).expect("config");
        let io = Io::start();
        let theme = TerminalTheme {
            foreground: Rgb(255, 255, 255),
            background: Rgb(0, 0, 0),
            cursor: Rgb(255, 255, 255),
            ansi: [Rgb(0, 0, 0); 16],
            dark: true,
        };
        let connection = cx.new(|cx| Connection::new(config, io.clone(), theme, cx));
        let watch = cx.new(|cx| Watch::for_test(connection.clone(), io.clone(), cx));
        let kept = cx.new(|_| Kept::load(&paths.config, io.clone()));

        let edit_input = serde_json::json!({
            "file_path": "/repo/a.rs",
            "old_string": "old",
            "new_string": "new"
        })
        .to_string();
        let entry = restored(
            vec![
                SessionEvent::ToolUse {
                    id: "tu-hover".into(),
                    name: "Edit".into(),
                    input: edit_input,
                    parent_id: None,
                },
                SessionEvent::ToolResult {
                    tool_use_id: "tu-hover".into(),
                    content: "ok".into(),
                    is_error: false,
                    parent_id: None,
                },
            ],
            false,
        );
        let model = cx.new(|cx| {
            SessionModel::for_test(entry, connection.clone(), io.clone(), watch, kept, cx)
        });
        let transcript = cx.new(|cx| {
            Transcript::new(
                model.clone(),
                None,
                None,
                "/repo".into(),
                (connection.clone(), io.clone()),
                cx,
            )
        });
        cx.run_until_parked();

        cx.read(|cx| {
            let t = transcript.read(cx);
            assert_eq!(t.diffs.borrow().computations(), 0);
            let weak = model.downgrade();
            let first = resolve_diff(&t.diffs, &weak, "tu-hover", cx).expect("computed diff");
            assert_eq!(t.diffs.borrow().computations(), 1);
            assert_eq!(first.additions, 1);
            assert_eq!(first.deletions, 1);

            let second = resolve_diff(&t.diffs, &weak, "tu-hover", cx).expect("cached diff");
            assert_eq!(t.diffs.borrow().computations(), 1);
            assert_eq!(second, first);
        });
    }
}
