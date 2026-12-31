//! `ServerMenu.tsx`: the status bar's server switcher. The Servers page keeps add, edit and install.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_client::hosts::HostsFile;
use hyprlayer_models::HostStats;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::Hosts;
use super::domain::{Link, RowState, server_rows};
use super::servers::summary;
use crate::features::lead::meters::{host_meters_for, host_rows};

pub struct MenuHostStats {
    pub stats: Option<HostStats>,
    pub agents: Option<usize>,
    pub workstreams: Option<usize>,
}

fn stat_row(label: &'static str, value: String, t: Tokens) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(zpx(16.0))
        .typed(Type::Meta)
        .tabular()
        .child(div().text_color(t.ink_dim).child(label))
        .child(div().text_color(t.ink).child(value))
}

fn render_host_stats(link: Option<&Link>, menu_stats: &MenuHostStats, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let name = link
        .and_then(Link::name)
        .unwrap_or_else(|| "This machine".into());
    let remote_host = link.and_then(|l| l.host.as_ref());
    let destination = remote_host
        .filter(|h| !h.label.is_empty() && h.label != h.destination)
        .map(|h| h.destination.clone());
    let cores = menu_stats
        .stats
        .as_ref()
        .map(|s| format!("{} cores", s.cpus));
    let agents = menu_stats
        .agents
        .map_or_else(|| "–".into(), |n| n.to_string());
    let workstreams = menu_stats
        .workstreams
        .map_or_else(|| "–".into(), |n| n.to_string());
    let meters = menu_stats
        .stats
        .as_ref()
        .map(|stats| match stats.cpu_percent {
            Some(cpu) => host_meters_for("server-host", stats, cpu, cx),
            None => div()
                .flex()
                .flex_col()
                .gap(zpx(6.0))
                .px(zpx(12.0))
                .pb(zpx(12.0))
                .children(host_rows(stats).into_iter().map(|(k, v)| stat_row(k, v, t)))
                .into_any_element(),
        });
    tracked(
        "server-menu-stats",
        div()
            .relative()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(3.0))
                    .px(zpx(12.0))
                    .pt(zpx(4.0))
                    .pb(zpx(10.0))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(zpx(7.0))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(t.ink_dim)
                                    .child(icon(Key::Server, IconSize::Sm)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Ui)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child(name),
                            )
                            .when(remote_host.is_some(), |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px(zpx(5.0))
                                        .py(zpx(1.0))
                                        .rounded(zpx(3.0))
                                        .bg(t.panel_2)
                                        .border_1()
                                        .border_color(t.edge)
                                        .typed(Type::Tag)
                                        .text_color(t.ink_dim)
                                        .child("remote"),
                                )
                            })
                            .children(cores.map(|text| {
                                div()
                                    .ml_auto()
                                    .flex_none()
                                    .typed(Type::Meta)
                                    .tabular()
                                    .text_color(t.ink_dim)
                                    .child(text)
                            })),
                    )
                    .children(destination.map(|dest| {
                        div()
                            .pl(zpx(21.0))
                            .truncate()
                            .typed(Type::Meta)
                            .text_color(t.ink_dim)
                            .child(dest)
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .px(zpx(12.0))
                    .pb(zpx(12.0))
                    .child(stat_row("Agents running", agents, t))
                    .child(stat_row("Workstreams", workstreams, t)),
            )
            .children(meters),
    )
    .into_any_element()
}

/// The popover's body; `manage` opens the Servers page.
pub fn render(
    hosts: &Entity<Hosts>,
    worktrees: Option<usize>,
    host_stats: Option<&MenuHostStats>,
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
    let stats_section = host_stats.map(|ms| {
        div()
            .flex()
            .flex_col()
            .child(render_host_stats(link.as_ref(), ms, cx))
            .child(div().mx(zpx(4.0)).mb(zpx(6.0)).h(zpx(1.0)).bg(t.edge_2))
    });
    tracked(
        "server-menu",
        div()
            .relative()
            .flex()
            .flex_col()
            .children(stats_section)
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
