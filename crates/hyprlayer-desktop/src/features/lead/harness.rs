//! Lead Engineer engine helpers and shared picker menu (`LeadHarnessSwitch.tsx`).

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_models::Harness;
use hyprlayer_ui::brand::{mark, Brand};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::popover;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::error::UiError;
use crate::features::settings::ui as settings_ui;

pub const LEAD_HARNESSES: [(Harness, &str); 2] =
    [(Harness::Claude, "Claude"), (Harness::Codex, "Codex")];

pub const SWITCH_NOTE: &str = "Starts a fresh Lead with context carried over on the next message.";

pub fn effective_harness(stored: Option<Harness>) -> Harness {
    match stored {
        Some(Harness::Codex) => Harness::Codex,
        _ => Harness::Claude,
    }
}

pub fn parse_lead_harness(raw: &str) -> Option<Harness> {
    match raw {
        "claude" => Some(Harness::Claude),
        "codex" => Some(Harness::Codex),
        _ => None,
    }
}

pub fn short_label(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
        Harness::Claude => "Claude",
    }
}

/// Shared popover menu panel for the Lead engine switch, used in both the collapsed Lead dock
/// composer and the expanded Lead chat's status bar.
pub fn render_menu(
    prefix: &'static str,
    current: Harness,
    error: Option<(&UiError, settings_ui::Click)>,
    on_pick: impl Fn(Harness, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> Div {
    let t = tokens(cx);
    let rows = LEAD_HARNESSES.iter().map(|&(harness, label)| {
        let active = harness == current;
        let id = format!("{prefix}:{}", harness.as_str());
        let on_pick = on_pick.clone();
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .px(zpx(10.0))
                .py(zpx(6.0))
                .rounded(zpx(3.0))
                .typed(Type::Body)
                .text_color(if active { t.ink } else { t.ink_dim })
                .cursor_pointer()
                .hover(move |s| s.bg(t.panel_2))
                .on_click(move |_, window, cx| on_pick(harness, window, cx))
                .child(
                    div()
                        .flex_none()
                        .child(mark(Brand::of_harness(harness.as_str()), Size::Sm)),
                )
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when(active, |el| {
                    el.child(div().ml_auto().child(icon(Key::Check, Size::Sm)))
                }),
        )
        .into_any_element()
    });
    let note = tracked(
        format!("{prefix}:note"),
        div()
            .relative()
            .px(zpx(10.0))
            .py(zpx(6.0))
            .typed(Type::Ui)
            .text_color(t.ink_dim)
            .child(SWITCH_NOTE),
    );
    let inline_error = error.map(|(err, dismiss)| {
        div()
            .px(zpx(6.0))
            .pb(zpx(6.0))
            .child(settings_ui::error_note(
                &format!("{prefix}:error"),
                err,
                Some(dismiss),
                cx,
            ))
    });
    tracked(
        format!("{prefix}:menu"),
        popover::panel(cx)
            .relative()
            .w(zpx(256.0))
            .children(rows)
            .child(div().flex_none().my(zpx(4.0)).h(zpx(1.0)).bg(t.edge))
            .child(note)
            .children(inline_error),
    )
}

/// Label + chevron trigger content shared by the composer and status-bar engine switches.
pub fn trigger_content(harness: Harness, pending: bool, cx: &App) -> Vec<AnyElement> {
    let t = tokens(cx);
    let glyph = if pending {
        div()
            .flex_none()
            .text_color(t.ink_dim)
            .child(icon(Key::Loading, Size::Xs))
            .into_any_element()
    } else {
        div()
            .flex_none()
            .text_color(t.ink_dim)
            .child(mark(Brand::of_harness(harness.as_str()), Size::Xs))
            .into_any_element()
    };
    vec![
        glyph,
        div()
            .min_w_0()
            .truncate()
            .font_weight(FontWeight::MEDIUM)
            .child(short_label(harness))
            .into_any_element(),
        div()
            .flex_none()
            .text_color(t.ink_4)
            .child(icon(Key::ChevronDown, Size::Xs))
            .into_any_element(),
    ]
}
