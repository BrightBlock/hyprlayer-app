use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, BorrowAppContext as _, Entity, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_ui::button::{Look, OnClick, Scale, web_button, web_button_state};
use hyprlayer_ui::icon::Key;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::track::{tracked, tracked_with};

use super::transcript::{card_title, q_card};
use crate::connection::Connection;
use crate::error::UiError;
use crate::features::settings::open_lead_codex_login;
use crate::io::Io;
use crate::navigation::{SignIns, SignedIn};

pub(crate) const TITLE: &str = "The Lead needs its own Codex sign-in";

pub(crate) fn needed(error: &UiError) -> bool {
    error.code == "lead_codex_signed_out"
}

pub(crate) fn landed_on(target: &str, cx: &App) -> bool {
    cx.try_global::<SignIns>()
        .is_some_and(|s| s.latest.as_ref() == Some(&SignedIn::LeadCodex(target.to_string())))
}

pub(crate) fn button(
    id: String,
    look: Look,
    disabled: bool,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &App,
) -> AnyElement {
    let (connection, io) = (connection.clone(), io.clone());
    tracked(
        id.clone(),
        web_button_state(id, "Sign in to Codex", look, Scale::Md, false, disabled, cx).when(
            !disabled,
            |el| {
                el.on_click(move |_, window, cx| {
                    let target = connection.read(cx).target().name();
                    open_lead_codex_login(
                        &connection,
                        &io,
                        move |cx| signed_in(target.clone(), cx),
                        window,
                        cx,
                    )
                })
            },
        ),
    )
    .into_any_element()
}

fn signed_in(target: String, cx: &mut App) {
    cx.update_default_global::<SignIns, _>(|s, _| s.latest = Some(SignedIn::LeadCodex(target)));
}

pub(crate) fn card(
    id: &str,
    retry: OnClick,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &App,
) -> AnyElement {
    let retry_id = format!("{id}:retry");
    tracked_with(
        || id.to_string(),
        q_card(cx)
            .relative()
            .child(card_title(Key::Lock, TITLE, cx))
            .child(
                div()
                    .mt(zpx(10.))
                    .flex()
                    .flex_wrap()
                    .gap(zpx(8.))
                    .child(button(
                        format!("{id}:sign-in"),
                        Look::Primary,
                        false,
                        connection,
                        io,
                        cx,
                    ))
                    .child(tracked(
                        retry_id.clone(),
                        web_button(retry_id, "Retry", Look::Ghost, Scale::Md, cx).on_click(retry),
                    )),
            ),
    )
    .into_any_element()
}
