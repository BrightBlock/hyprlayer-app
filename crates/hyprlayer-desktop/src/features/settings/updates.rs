//! General's Updates card (`updates.tsx`): this device's release channel, the last check, and the
//! offer, which installs itself on macOS and Windows and is a command to run on Linux.

use gpui::prelude::FluentBuilder as _;
use gpui::{div, App, ClipboardItem, Entity, IntoElement, ParentElement as _, Styled as _};
use hyprlayer_client::update::{Action, InstallSource, ReleaseChannel};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::ui::{self, click, pick};
use crate::format::relative_time;
use crate::update::{Install, Updates};

const ID: &str = "settings:updates";

pub fn status(u: &Updates) -> String {
    let text = match (&u.last_check, &u.offer) {
        _ if u.cfg.source.is_none() => "This build doesn’t check for updates.",
        _ if u.checking() => "Checking…",
        (_, Some(o)) => return format!("{} available", o.version),
        (Some(check), None) if check.result.is_err() => "Couldn’t check",
        _ if u.memory.last_checked.is_none() => "Not checked yet",
        _ => "Up to date",
    };
    text.to_string()
}

/// On stable while this build is newer than stable: it stays until stable passes it.
pub fn ahead(u: &Updates) -> Option<String> {
    let current = &u.cfg.current;
    let stable = u
        .latest_stable
        .as_ref()
        .filter(|s| u.channel == ReleaseChannel::Stable && s.cmp_precedence(current).is_lt())?;
    Some(format!(
        "Stable is {stable}. You’ll move to stable at the first stable release above {current}. Nothing was uninstalled."
    ))
}

/// An AUR install's channel is its package; switching is a package swap.
fn package(u: &Updates) -> Option<(&'static str, String)> {
    let source = u.cfg.source?;
    Some((source.aur_package()?, source.aur_switch_line()?))
}

pub fn dump(u: &Updates) -> Value {
    json!({
        "status": status(u),
        "ahead": ahead(u),
        "package": package(u).map(|(name, switch)| json!({ "name": name, "switch": switch })),
    })
}

fn copy_button(id: String, line: String, cx: &App) -> impl IntoElement {
    ui::button(
        id,
        "Copy",
        false,
        click(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(line.clone()))),
        cx,
    )
}

fn command(id: &str, line: &str, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    div()
        .flex()
        .items_center()
        .gap(zpx(8.0))
        .child(tracked(
            id.to_string(),
            div()
                .flex_1()
                .min_w_0()
                .px(zpx(8.0))
                .py(zpx(6.0))
                .rounded(zpx(3.0))
                .bg(t.panel_2)
                .typed(Type::Meta)
                .text_color(t.ink)
                .child(line.to_string()),
        ))
        .child(copy_button(format!("{id}:copy"), line.to_string(), cx))
}

fn retry(
    id: &str,
    error: &crate::error::UiError,
    log: String,
    on: ui::Click,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(zpx(8.0))
        .child(ui::error_note(id, error, None, cx))
        .child(ui::copy(format!("Details are in {log}."), cx))
        .child(
            div()
                .flex()
                .child(ui::button(format!("{id}:retry"), "Retry", false, on, cx)),
        )
}

pub fn card(updates: &Entity<Updates>, menus: &Entity<ui::Menus>, cx: &App) -> impl IntoElement {
    let u = updates.read(cx);
    let t = tokens(cx);
    let source = u.cfg.source;
    let busy = u.busy();
    let log = u.log.display().to_string();
    let last = u
        .memory
        .last_checked
        .filter(|_| source.is_some())
        .map(|at| format!(" · last checked {}", relative_time(at as f64)));
    let on = |f: fn(&mut Updates, &mut gpui::Context<Updates>)| {
        let updates = updates.clone();
        click(move |_, cx| updates.update(cx, f))
    };

    let channel = {
        let updates = updates.clone();
        let value = match u.channel {
            ReleaseChannel::Stable => "stable",
            ReleaseChannel::Rc => "rc",
        };
        ui::select(
            format!("{ID}:channel"),
            value,
            vec![
                ui::Choice::new("stable", "Stable"),
                ui::Choice::new("rc", "Dev"),
            ],
            busy,
            menus,
            pick(move |v, _, cx| {
                let channel = match v {
                    "rc" => ReleaseChannel::Rc,
                    _ => ReleaseChannel::Stable,
                };
                updates.update(cx, |u, cx| u.set_channel(channel, cx));
            }),
            cx,
        )
        .w(zpx(140.0))
    };
    // The card's own gap spaces this row, so it adds no padding.
    let channel_row = match (u.picks_channel(), package(u)) {
        (true, _) => Some(
            ui::row(
                "Release channel",
                Some("Dev gets builds before they're stable."),
                channel,
                cx,
            )
            .py_0()
            .into_any_element(),
        ),
        (false, Some((name, switch))) => Some(
            div()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(format!("Installed from the AUR as {name}")),
                )
                .child(ui::copy(
                    "The package is the channel. To switch, run this and answer y to replace it:",
                    cx,
                ))
                .child(command(&format!("{ID}:switch"), &switch, cx))
                .into_any_element(),
        ),
        (false, None) => None,
    };

    let offer = u.offer.as_ref().map(|o| {
        let install = matches!(o.action, Action::SelfUpdate(_)).then(|| {
            let label = match u.install {
                Install::Downloading => "Downloading…",
                Install::Installing => "Restarting…",
                _ => "Update & restart",
            };
            ui::primary(
                format!("{ID}:install"),
                label,
                false,
                busy,
                on(Updates::install),
                cx,
            )
        });
        let steps = match &o.action {
            Action::SelfUpdate(_) => None,
            Action::Command { line, .. } => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(ui::copy(
                        match source {
                            Some(InstallSource::Aur | InstallSource::AurRc) => {
                                "Update it with your AUR helper:"
                            }
                            _ => "Install it with your package manager:",
                        },
                        cx,
                    ))
                    .child(command(&format!("{ID}:command"), line, cx)),
            ),
        };
        tracked(
            format!("{ID}:offer"),
            div()
                .flex()
                .flex_col()
                .gap(zpx(10.0))
                .p(zpx(12.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.accent.opacity(0.4))
                .bg(t.accent.opacity(0.1))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(zpx(8.0))
                        .child(
                            div()
                                .min_w_0()
                                .typed(Type::Body)
                                .text_color(t.ink)
                                .child(format!("Version {} is available", o.version)),
                        )
                        .children(install),
                )
                .when(!o.notes.trim().is_empty(), |el| {
                    el.child(ui::copy(o.notes.trim().to_string(), cx))
                })
                .children(steps),
        )
    });

    let check_failed = u
        .last_check
        .as_ref()
        .and_then(|c| c.result.as_ref().err())
        .filter(|_| !u.checking());
    let install_failed = match &u.install {
        Install::Failed(e) => Some(e),
        _ => None,
    };

    tracked(
        ID,
        ui::card(cx)
            .gap(zpx(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(20.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(zpx(3.0))
                            .child(ui::card_title("Updates", cx))
                            .child(ui::card_desc(
                                format!("{}{}", status(u), last.unwrap_or_default()),
                                cx,
                            )),
                    )
                    .when(source.is_some(), |el| {
                        el.child(ui::button(
                            format!("{ID}:check"),
                            "Check now",
                            busy || u.checking(),
                            on(Updates::check),
                            cx,
                        ))
                    }),
            )
            .children(channel_row)
            .children(ahead(u).map(|text| tracked(format!("{ID}:ahead"), ui::copy(text, cx))))
            .children(check_failed.map(|e| {
                retry(
                    &format!("{ID}:check-error"),
                    e,
                    log.clone(),
                    on(Updates::check),
                    cx,
                )
            }))
            .children(offer)
            .children(install_failed.map(|e| {
                let on = match u.offer.as_ref().map(|o| &o.action) {
                    Some(Action::SelfUpdate(_)) => on(Updates::install),
                    _ => on(Updates::check),
                };
                retry(&format!("{ID}:install-error"), e, log.clone(), on, cx)
            })),
    )
}
