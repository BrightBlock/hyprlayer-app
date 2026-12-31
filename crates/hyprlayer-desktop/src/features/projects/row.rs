use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Div, FontWeight, Hsla, InteractiveElement as _, MouseButton, ParentElement as _,
    SharedString, Stateful, Styled as _, div,
};
use hyprlayer_models::Stage;
use hyprlayer_ui::critter::{self, Role};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Critters, Tokens};
use hyprlayer_ui::track::tracked_with;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::features::dashboard::fleet::Activity;
use crate::state::merge_line::SidebarBadge;

const HEIGHT: f32 = 50.0;
const RADIUS: f32 = 8.0;
pub(super) const GAP: f32 = 4.0;
pub(super) const INDENT: f32 = 16.0;
const TITLE_BESIDE_GIT: f32 = 100.0;
const TITLE_BESIDE_PIN: f32 = 60.0;
const CHIP_LEADING: f32 = 1.7;

pub(super) struct Status {
    pub(super) badge: SidebarBadge,
    pub(super) ask: Option<String>,
}

#[derive(Default)]
pub(super) struct Place {
    pub(super) mark: Option<AnyElement>,
    pub(super) text: String,
}

#[derive(Default)]
pub(super) struct Marks {
    pub(super) git: Option<AnyElement>,
    pub(super) pin: Option<AnyElement>,
    pub(super) fold: Option<AnyElement>,
}

pub(crate) fn role_of(stage: Stage) -> Role {
    match stage {
        Stage::Research => Role::Explorer,
        Stage::Validate => Role::Validator,
        Stage::Revise => Role::Reviewer,
        Stage::Plan | Stage::Implement | Stage::Commit | Stage::Ship | Stage::General => {
            Role::Implementer
        }
    }
}

pub(super) fn row(
    id: SharedString,
    tint: Hsla,
    selected: bool,
    set: critter::Set,
    figure: AnyElement,
    lines: Div,
    t: Tokens,
) -> Stateful<Div> {
    let (pad_left, figure_box, gap) = match set {
        critter::Set::Classic => (10.0, critter::SIZE, 10.0),
        critter::Set::SciFi | critter::Set::Ring => (6.0, critter::SCIFI_SIZE, 6.0),
    };
    div()
        .id(id)
        // WHY: a press would hand the shell the keyboard until the row's page takes it.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .relative()
        .w_full()
        .h(zpx(HEIGHT))
        .rounded(zpx(RADIUS))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(zpx(gap))
        .pl(zpx(pad_left))
        .pr(zpx(10.0))
        .when_else(
            selected,
            |el| {
                el.bg(tint.opacity(Critters::SELECTED)).child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(zpx(RADIUS))
                        .border(zpx(1.5))
                        .border_color(tint),
                )
            },
            |el| el.cursor_pointer().hover(move |s| s.bg(t.accent_soft)),
        )
        .child(
            div()
                .flex_none()
                .size(zpx(figure_box))
                .when(set == critter::Set::SciFi, |el| {
                    el.relative().top(zpx(-1.5))
                })
                .flex()
                .items_center()
                .justify_center()
                .child(figure),
        )
        .child(lines)
}

pub(super) fn lines(
    row: &str,
    title: impl Into<SharedString>,
    marks: Marks,
    status: Option<Status>,
    place: Place,
    t: Tokens,
) -> Div {
    let bare = status.is_none() && place.text.is_empty();
    let (beside_title, below) = match bare {
        true => (place.mark, None),
        false => (None, Some(below(row, status, place, t))),
    };
    let title = div()
        .truncate()
        .typed(Type::Body)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.ink)
        .child(title.into());
    let title = yielding(title, TITLE_BESIDE_GIT, marks.git);
    let title = yielding(title, TITLE_BESIDE_PIN, marks.pin);
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(zpx(2.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .child(title)
                .children(marks.fold)
                .children(beside_title),
        )
        .children(below)
}

fn yielding(title: Div, width: f32, mark: Option<AnyElement>) -> Div {
    // WHY: a mark that would leave the title under `width` wraps below the clip, so it hides whole.
    div()
        .flex_1()
        .min_w_0()
        .h(Type::Body.line_height())
        .overflow_hidden()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(zpx(6.0))
        .child(title.flex_1().flex_basis(zpx(width)).min_w_0())
        .children(mark)
}

fn below(row: &str, status: Option<Status>, place: Place, t: Tokens) -> Div {
    let (badge, ask) = status.map_or((None, None), |s| (Some(s.badge), s.ask));
    let (mark, text, ink) = match ask {
        Some(ask) => (None, ask, t.tints.q_label),
        None => (place.mark, place.text, t.ink_dim),
    };
    div()
        .h(Type::Tag.leading(CHIP_LEADING))
        .flex()
        .items_center()
        .gap(zpx(6.0))
        .children(badge.map(|b| tracked_badge_chip(row, b, t)))
        .children(mark)
        .child(tracked_with(
            || format!("sidebar-line:{row}:{text}"),
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .truncate()
                .typed(Type::Meta)
                .text_color(ink)
                .child(SharedString::from(text.clone())),
        ))
}

#[derive(Clone, Copy)]
pub(super) struct Tone {
    pub(super) word: &'static str,
    pub(super) ink: Hsla,
    pub(super) fill: Hsla,
}

pub(super) fn tone(activity: Activity, t: Tokens) -> Tone {
    let (word, ink, fill) = match activity {
        Activity::Working => ("WORKING", t.ink, t.ink.opacity(0.10)),
        Activity::Background => (
            "BACKGROUND",
            t.tints.background,
            t.tints.background.opacity(0.14),
        ),
        Activity::NeedsYou => ("NEEDS YOU", t.tints.q_label, t.warn.opacity(0.14)),
        Activity::Error => ("FAILED", t.bad_ink, t.bad.opacity(0.14)),
        Activity::Review => ("FINISHED", t.tints.diff_add, t.ok.opacity(0.14)),
    };
    Tone { word, ink, fill }
}

pub(super) fn merge_tone(t: Tokens) -> Tone {
    Tone {
        word: "MERGE",
        ink: t.commit,
        fill: t.commit.opacity(0.14),
    }
}

pub(super) fn badge_parts(badge: SidebarBadge, t: Tokens) -> (SharedString, Hsla, Hsla) {
    match badge {
        SidebarBadge::NeedsYou => {
            let Tone { word, ink, fill } = tone(Activity::NeedsYou, t);
            (word.into(), ink, fill)
        }
        SidebarBadge::Failed => {
            let Tone { word, ink, fill } = tone(Activity::Error, t);
            (word.into(), ink, fill)
        }
        SidebarBadge::Working => {
            let Tone { word, ink, fill } = tone(Activity::Working, t);
            (word.into(), ink, fill)
        }
        SidebarBadge::Merge(chip) => (chip.label().into(), t.commit, t.commit.opacity(0.14)),
        SidebarBadge::Background => {
            let Tone { word, ink, fill } = tone(Activity::Background, t);
            (word.into(), ink, fill)
        }
        SidebarBadge::Finished => {
            let Tone { word, ink, fill } = tone(Activity::Review, t);
            (word.into(), ink, fill)
        }
    }
}

fn tracked_badge_chip(row: &str, badge: SidebarBadge, t: Tokens) -> Div {
    let (word, ink, fill) = badge_parts(badge, t);
    let label = word.clone();
    let row = row.to_string();
    tracked_with(
        move || format!("sidebar-chip:{row}:{label}"),
        tag_owned(word, ink, fill).relative(),
    )
}

pub(crate) fn chip(activity: Activity, t: Tokens) -> Div {
    let Tone { word, ink, fill } = tone(activity, t);
    tag(word, ink, fill)
}

pub(crate) fn tag(word: &'static str, ink: Hsla, fill: Hsla) -> Div {
    tag_owned(SharedString::from(word), ink, fill)
}

pub(super) fn tag_owned(word: SharedString, ink: Hsla, fill: Hsla) -> Div {
    div()
        .flex_none()
        .h(Type::Tag.leading(CHIP_LEADING))
        .px(zpx(5.0))
        .rounded(zpx(3.0))
        .flex()
        .items_center()
        .bg(fill)
        .typed(Type::UiSm)
        .text_size(Type::Tag.size())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ink)
        .child(word)
}
