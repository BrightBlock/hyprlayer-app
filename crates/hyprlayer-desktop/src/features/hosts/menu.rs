//! `ServerMenu.tsx`: the status bar's server switcher. The Servers page keeps add, edit and install.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_client::hosts::HostsFile;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::domain::{server_rows, RowState};
use super::servers::summary;
use super::Hosts;

/// The popover's body; `manage` opens the Servers page.
pub fn render(
    hosts: &Entity<Hosts>,
    worktrees: Option<usize>,
    manage: impl Fn(&mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let h = hosts.read(cx);
    let link = h.link(cx);
    let rows = server_rows(&h.file, link.as_ref(), &h.checks);
    let outdated = link.as_ref().is_some_and(|l| l.outdated) && !h.updating;
    let bar_row = |id: &'static str| {
        div()
            .id(id)
            .relative()
            .flex()
            .items_center()
            .gap(zpx(10.0))
            .rounded(zpx(3.0))
            .px(zpx(12.0))
            .py(zpx(8.0))
            .typed(Type::Ui)
            .text_color(t.ink_2)
            .cursor_pointer()
            .hover(move |s| s.bg(t.edge.opacity(0.5)))
    };
    let items = rows.iter().map(|row| {
        // As the Servers page's "Set default": switching is what makes a server the default.
        let can = row.state != RowState::Unreachable && !row.is_default;
        let id = SharedString::from(format!("server-menu:{}", row.key));
        let check = row.host.as_ref().and_then(|x| h.checks.get(&x.destination));
        let (hosts, active) = (
            hosts.clone(),
            row.host.as_ref().map(|x| x.destination.clone()),
        );
        let el = div()
            .id(id.clone())
            .relative()
            .w_full()
            .flex()
            .items_center()
            .gap(zpx(12.0))
            .rounded(zpx(3.0))
            .px(zpx(12.0))
            .py(zpx(8.0))
            .child(summary(
                row,
                check,
                worktrees.filter(|_| row.is_connected),
                false,
                cx,
            ))
            .when(can, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.5)))
                    .on_click(move |_, _, cx| {
                        let active = active.clone();
                        hosts.update(cx, |h, cx| {
                            let file = HostsFile {
                                active,
                                local_profile: None,
                                ..h.file.clone()
                            };
                            h.request_switch(file, cx)
                        })
                    })
            });
        tracked(id, el)
    });
    let update = outdated.then(|| {
        let hosts = hosts.clone();
        tracked(
            "server-menu-update",
            bar_row("server-menu-update")
                .on_click(move |_, _, cx| hosts.update(cx, |h, cx| h.request_update(true, cx)))
                .child(
                    div()
                        .flex_1()
                        .text_color(t.warn_ink)
                        .child("Server update available"),
                )
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronRight, IconSize::Sm)),
                ),
        )
    });
    tracked(
        "server-menu",
        div()
            .relative()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(zpx(12.0))
                    .pb(zpx(6.0))
                    .pt(zpx(4.0))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child("SERVERS"),
            )
            .children(items)
            .children(update)
            .child(div().mx(zpx(4.0)).my(zpx(4.0)).h(zpx(1.0)).bg(t.edge_2))
            .child(tracked(
                "server-menu-manage",
                bar_row("server-menu-manage")
                    .bg(t.panel_2)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.ink)
                    .on_click(move |_, _, cx| manage(cx))
                    .child(div().flex_1().child("Manage servers"))
                    .child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::ChevronRight, IconSize::Sm)),
                    ),
            )),
    )
    .into_any_element()
}
