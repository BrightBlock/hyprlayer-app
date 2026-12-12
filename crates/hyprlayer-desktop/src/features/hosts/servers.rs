//! `ServersSettings.tsx`: add, test, install, edit, remove and choose servers. Settings' Servers
//! section; `summary` is `ServerSummary`, which the status-bar menu shares.

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::Sizable as _;
use hyprlayer_client::autostart::Status as AutostartStatus;
use hyprlayer_client::hosts::{Host, HostsFile};
use hyprlayer_ui::button::click;
use hyprlayer_ui::card::row;
use hyprlayer_ui::dot::dot;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::input::{Input, InputEvent, InputState};
use hyprlayer_ui::popover::{self, Layer, Place};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::switch::switch;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::domain::{
    self, destination_problem, server_rows, short_failure, sign_in_action, to_host, Check, Link,
    LinkState, RowState, ServerRow, HOST_KEY_CHANGED, NO_SERVER,
};
use super::widgets::{
    card, error_note, field, icon_button, label, remedy, spinner, text, work_status, Button,
    Variant,
};
use super::{AutostartState, Hosts};
use crate::keymap::Dismiss;

struct Fields {
    destination: Entity<InputState>,
    label: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl Fields {
    fn new(
        destination: &str,
        label: &str,
        submit: fn(&mut ServersPage, &mut Window, &mut Context<ServersPage>),
        window: &mut Window,
        cx: &mut Context<ServersPage>,
    ) -> Self {
        let destination = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("you@devbox.local")
                .default_value(destination.to_string())
        });
        let label = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Label")
                .default_value(label.to_string())
        });
        let subs = [&destination, &label]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, move |this, _, e: &InputEvent, window, cx| {
                    if matches!(e, InputEvent::PressEnter { .. }) {
                        submit(this, window, cx);
                    }
                    cx.notify();
                })
            })
            .collect();
        Self {
            destination,
            label,
            _subs: subs,
        }
    }

    fn values(&self, cx: &App) -> (String, String) {
        (
            self.destination.read(cx).value().to_string(),
            self.label.read(cx).value().to_string(),
        )
    }
}

type WorktreeCount = Box<dyn Fn(&App) -> Option<usize>>;

pub struct ServersPage {
    hosts: Entity<Hosts>,
    /// The worktrees the connected server owns, as the row's detail counts them.
    worktrees: WorktreeCount,
    add: Fields,
    /// The row edited, by key, and its fields.
    editing: Option<(String, Fields)>,
    retrying: bool,
    _retry: Option<Subscription>,
    info_open: bool,
    /// The (i) button, focused while its bubble is open so Esc closes it.
    info_button: FocusHandle,
    #[cfg(test)]
    edit_builds: usize,
}

impl ServersPage {
    pub fn new(
        hosts: Entity<Hosts>,
        worktrees: impl Fn(&App) -> Option<usize> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&hosts, |_, _, cx| cx.notify()).detach();
        hosts.update(cx, |h, cx| h.reload(cx));
        Self {
            add: Fields::new("", "", Self::add, window, cx),
            hosts,
            worktrees: Box::new(worktrees),
            editing: None,
            retrying: false,
            _retry: None,
            info_open: false,
            info_button: cx.focus_handle().tab_index(0).tab_stop(true),
            #[cfg(test)]
            edit_builds: 0,
        }
    }

    fn start_edit(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.file(cx);
        let Some(host) = file.hosts.iter().find(|h| h.destination == key) else {
            return;
        };
        let fields = Fields::new(&host.destination, &host.label, Self::save_edit, window, cx);
        let focus = if domain::active(&file) == Some(key.as_str()) {
            &fields.label
        } else {
            &fields.destination
        };
        focus.read(cx).focus_handle(cx).focus(window, cx);
        self.editing = Some((key, fields));
        #[cfg(test)]
        {
            self.edit_builds += 1;
        }
        cx.notify();
    }

    fn file(&self, cx: &App) -> HostsFile {
        self.hosts.read(cx).file.clone()
    }

    fn add_problem(&self, cx: &App) -> Option<String> {
        let (destination, _) = self.add.values(cx);
        destination_problem(&destination, &self.file(cx).hosts, None)
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (destination, label) = self.add.values(cx);
        if destination.trim().is_empty() || self.add_problem(cx).is_some() {
            return;
        }
        let host = to_host(&destination, &label);
        let current = self.file(cx);
        let file = HostsFile {
            hosts: current
                .hosts
                .iter()
                .cloned()
                .chain(std::iter::once(host.clone()))
                .collect(),
            ..current
        };
        let save = self.hosts.update(cx, |h, cx| h.save(file, cx));
        cx.spawn_in(window, async move |this, cx| {
            if !save.await {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                for input in [&this.add.destination, &this.add.label] {
                    input.update(cx, |i, cx| i.set_value("", window, cx));
                }
                this.hosts.update(cx, |h, cx| h.test(host, cx).detach());
            });
        })
        .detach();
    }

    fn edit_problem(&self, cx: &App) -> Option<String> {
        let (key, fields) = self.editing.as_ref()?;
        let (destination, _) = fields.values(cx);
        if destination.trim().is_empty() {
            Some("SSH destination required.".into())
        } else {
            destination_problem(&destination, &self.file(cx).hosts, Some(key))
        }
    }

    fn save_edit(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.edit_problem(cx).is_some() {
            return;
        }
        let Some((key, fields)) = &self.editing else {
            return;
        };
        let (destination, label) = fields.values(cx);
        let current = self.file(cx);
        let file = HostsFile {
            hosts: current
                .hosts
                .iter()
                .map(|h| {
                    if &h.destination == key {
                        to_host(&destination, &label)
                    } else {
                        h.clone()
                    }
                })
                .collect(),
            ..current
        };
        let save = self.hosts.update(cx, |h, cx| h.save(file, cx));
        cx.spawn(async move |this, cx| {
            if !save.await {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.editing = None;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn retry(&mut self, row: &ServerRow, cx: &mut Context<Self>) {
        match &row.host {
            Some(host) if !row.is_connected => {
                let host = host.clone();
                self.hosts.update(cx, |h, cx| h.test(host, cx).detach());
            }
            _ => {
                self.retrying = true;
                let connection = self.hosts.read(cx).connection.clone();
                connection.update(cx, |c, cx| c.retry(cx));
                self._retry = Some(cx.observe(&connection, |this, c, cx| {
                    if !c.read(cx).attempting() {
                        this.retrying = false;
                        this._retry = None;
                        cx.notify();
                    }
                }));
            }
        }
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        let h = self.hosts.read(cx);
        let link = h.link(cx);
        let rows = server_rows(&h.file, link.as_ref(), &h.checks);
        json!({
            "draft": self.add.values(cx).0,
            "addError": self.add_problem(cx),
            "editing": self.editing.as_ref().map(|(k, _)| k),
            "editError": self.edit_problem(cx),
            "rows": rows.iter().map(|r| json!({
                "key": r.key,
                "name": r.name,
                "default": r.is_default,
                "connected": r.is_connected,
                "state": format!("{:?}", r.state).to_lowercase(),
                "detail": detail(r, r.host.as_ref().and_then(|x| h.checks.get(&x.destination)), (self.worktrees)(cx).filter(|_| r.is_connected)),
                "actions": actions(r, &link, h.installing.as_ref().is_some_and(|(d, _)| *d == r.key)),
            })).collect::<Vec<_>>(),
            "autostart": {
                "on": h.autostart_on,
                "detail": autostart_detail(h.autostart_on, h.connected_host(cx).as_deref(), h.autostart.as_ref()),
            },
        })
    }

    fn render_autostart(&self, cx: &mut Context<Self>) -> AnyElement {
        let h = self.hosts.read(cx);
        let on = h.autostart_on;
        let detail = autostart_detail(on, h.connected_host(cx).as_deref(), h.autostart.as_ref());
        let hosts = self.hosts.clone();
        let flip = click(move |_, cx| hosts.update(cx, |h, cx| h.set_autostart(!on, cx)));
        card(cx)
            .child(div().px(zpx(16.0)).py(zpx(12.0)).child(row(
                "Start servers at login",
                Some(&detail),
                switch("servers-autostart", on, false, flip, cx),
                cx,
            )))
            .into_any_element()
    }

    fn render_info(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let toggle = div()
            .id("servers-info")
            .track_focus(&self.info_button)
            .size(zpx(24.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(zpx(3.0))
            .text_color(t.ink_dim)
            .cursor_pointer()
            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
            .on_click(cx.listener(|this, _, window, cx| {
                this.info_open = !this.info_open;
                this.info_button.focus(window, cx);
                cx.notify();
            }))
            .child(icon(Key::Info, IconSize::Sm));
        let p = |s: &'static str| div().child(s);
        let entity = cx.entity().downgrade();
        let dismiss = move |_: &mut Window, cx: &mut App| {
            let _ = entity.update(cx, |this, cx| {
                this.info_open = false;
                cx.notify();
            });
        };
        let panel = tracked(
            "servers-info-popover",
            div()
                .id("servers-info-popover")
                .w(zpx(320.0))
                .p(zpx(12.0))
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .rounded(zpx(5.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel)
                .shadow_md()
                .occlude()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(p("This machine's server is found automatically."))
                .child(p("Hyprlayer runs `ssh <destination>` with your SSH config and agent, so keys, ports and jump hosts come from ~/.ssh/config. It stores only the destination and label."))
                .child(p("When ssh needs a password or a new host's key trusted, Hyprlayer asks here and stores neither. One connection per host is shared for 10 minutes after its last use, unless your config sets its own ControlPath."))
                .child(p("If the host has no Hyprlayer server, Test offers to install one.")),
        );
        div()
            .relative()
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                if !this.info_open {
                    return cx.propagate();
                }
                this.info_open = false;
                cx.notify();
            }))
            .child(tracked("servers-info", toggle))
            .when(self.info_open, |el| {
                el.child(popover::backdrop(
                    Layer::Page,
                    "servers-info:backdrop",
                    dismiss,
                    window,
                ))
                .child(popover::float(
                    Layer::Page,
                    Place::BelowEnd,
                    zpx(4.0),
                    panel,
                ))
            })
            .into_any_element()
    }

    fn render_item(&mut self, row: &ServerRow, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let h = self.hosts.read(cx);
        let link = h.link(cx);
        let check = row
            .host
            .as_ref()
            .and_then(|x| h.checks.get(&x.destination))
            .cloned();
        let install_step = h
            .installing
            .as_ref()
            .filter(|(d, _)| *d == row.key)
            .map(|(_, s)| *s);
        let probing = h.testing.is_some() || h.installing.is_some() || self.retrying;
        let testing =
            h.testing.as_deref() == Some(row.key.as_str()) || (row.is_connected && self.retrying);
        let unreachable = row.state == RowState::Unreachable;
        let outdated = row.is_connected
            && link
                .as_ref()
                .is_some_and(|l| l.state == LinkState::Connected && l.outdated);
        let can_install =
            unreachable && row.host.is_some() && row.failure_code.as_deref() == Some(NO_SERVER);
        let failure_remedy = if row.is_connected {
            link.as_ref()
                .and_then(|l| l.error.clone())
                .filter(|e| e.code == HOST_KEY_CHANGED)
                .and_then(|e| e.remedy)
        } else {
            check
                .as_ref()
                .filter(|c| !c.ok && c.code.as_deref() == Some(HOST_KEY_CHANGED))
                .and_then(|c| c.remedy.clone())
        }
        .filter(|_| unreachable);
        let worktrees = (self.worktrees)(cx).filter(|_| row.is_connected);
        let key = row.key.clone();
        let id = |part: &str| SharedString::from(format!("server-{part}:{key}"));
        let buttons: Vec<AnyElement> = match install_step {
            Some(step) => vec![work_status(domain::step_label(step), cx).into_any_element()],
            None => [
                can_install.then(|| {
                    let (hosts, host) = (self.hosts.clone(), row.host.clone());
                    Button::new(id("install"), "Install", Variant::Ghost)
                        .small(true)
                        .enabled(!probing)
                        .render(
                            Some(Box::new(move |_, _, cx| {
                                if let Some(host) = host.clone() {
                                    hosts.update(cx, |h, cx| h.install_on(host, cx));
                                }
                            })),
                            cx,
                        )
                }),
                unreachable.then(|| {
                    let this = cx.entity();
                    let r = row.clone();
                    Button::new(
                        id("retry"),
                        sign_in_action(row.failure_code.as_deref()).unwrap_or("Retry"),
                        Variant::Ghost,
                    )
                    .small(true)
                    .enabled(!probing)
                    .render(
                        Some(Box::new(move |_, _, cx| {
                            this.update(cx, |this, cx| this.retry(&r, cx))
                        })),
                        cx,
                    )
                }),
                outdated.then(|| {
                    let hosts = self.hosts.clone();
                    Button::new(id("update"), "Update", Variant::Ghost)
                        .small(true)
                        .render(
                            Some(Box::new(move |_, _, cx| {
                                hosts.update(cx, |h, cx| h.show_dialog(cx))
                            })),
                            cx,
                        )
                }),
                (!unreachable && !row.is_default).then(|| {
                    let hosts = self.hosts.clone();
                    let active = row.host.as_ref().map(|h| h.destination.clone());
                    icon_button(
                        id("default"),
                        Key::Star,
                        false,
                        true,
                        Box::new(move |_, _, cx| {
                            let active = active.clone();
                            hosts.update(cx, |h, cx| {
                                let file = HostsFile {
                                    active,
                                    local_profile: None,
                                    ..h.file.clone()
                                };
                                h.request_switch(file, cx)
                            })
                        }),
                        cx,
                    )
                }),
                row.host.is_some().then(|| {
                    let this = cx.entity();
                    let key = row.key.clone();
                    icon_button(
                        id("edit"),
                        Key::Edit,
                        false,
                        true,
                        Box::new(move |_, window, cx| {
                            let key = key.clone();
                            this.update(cx, |this, cx| this.start_edit(key, window, cx))
                        }),
                        cx,
                    )
                }),
                (row.host.is_some() && !row.is_default).then(|| {
                    let hosts = self.hosts.clone();
                    let key = row.key.clone();
                    icon_button(
                        id("remove"),
                        Key::Close,
                        true,
                        true,
                        Box::new(move |_, _, cx| {
                            let key = key.clone();
                            hosts.update(cx, |h, cx| {
                                h.confirm = Some(super::Confirm::Remove(key));
                                cx.notify();
                            })
                        }),
                        cx,
                    )
                }),
            ]
            .into_iter()
            .flatten()
            .collect(),
        };
        let actions = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .children(buttons);
        tracked(
            id("row"),
            div()
                .relative()
                .border_t_1()
                .border_color(t.edge_2)
                .px(zpx(16.0))
                .py(zpx(12.0))
                .when(unreachable, |el| el.bg(t.warn.opacity(0.05)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(12.0))
                        .child(summary(row, check.as_ref(), worktrees, testing, cx))
                        .child(actions),
                )
                .children(failure_remedy.map(|r| remedy(&r, cx).mt(zpx(8.0)).pl(zpx(22.0)))),
        )
        .into_any_element()
    }

    fn render_editor(&self, row: &ServerRow, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let Some((_, fields)) = &self.editing else {
            return div().into_any_element();
        };
        let problem = self.edit_problem(cx);
        let saving = false;
        let this = cx.entity();
        let save = Box::new(
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| this.save_edit(window, cx))
            },
        );
        let this = cx.entity();
        let cancel = Box::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| {
                this.editing = None;
                cx.notify();
            })
        });
        tracked(
            SharedString::from(format!("server-editor:{}", row.key)),
            div()
                .relative()
                .border_t_1()
                .border_color(t.edge_2)
                .px(zpx(16.0))
                .py(zpx(12.0))
                .flex()
                .flex_col()
                .gap(zpx(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "server-edit-destination",
                            div().relative().flex_1().min_w_0().child(
                                field(&fields.destination, true, problem.is_some(), cx)
                                    .small()
                                    .disabled(row.is_default),
                            ),
                        ))
                        .child(tracked(
                            "server-edit-label",
                            div()
                                .relative()
                                .w(zpx(170.0))
                                .flex_none()
                                .child(Input::new(&fields.label).small()),
                        ))
                        .child(
                            Button::new("server-save", "Save", Variant::Primary)
                                .small(true)
                                .enabled(problem.is_none() && !saving)
                                .render(Some(save), cx),
                        )
                        .child(
                            Button::new("server-cancel", "Cancel", Variant::Ghost)
                                .small(true)
                                .render(Some(cancel), cx),
                        ),
                )
                .children(
                    problem.map(|p| {
                        tracked("server-edit-error", text(Type::Ui, t.bad_ink, p).relative())
                    }),
                )
                .when(!row.is_default, |el| {
                    el.child(text(
                        Type::Ui,
                        t.ink_dim,
                        "Changing the destination starts this server with a fresh layout.",
                    ))
                }),
        )
        .into_any_element()
    }
}

impl Render for ServersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let h = self.hosts.read(cx);
        let link = h.link(cx);
        let rows = server_rows(&h.file, link.as_ref(), &h.checks);
        let probing = h.testing.is_some() || h.installing.is_some() || self.retrying;
        let testing_all = h.testing_all;
        let testable: Vec<Host> = rows
            .iter()
            .filter(|r| !(r.is_connected && r.state == RowState::Ok))
            .filter_map(|r| r.host.clone())
            .collect();
        let save_error = h.save_error.clone();
        let add_problem = self.add_problem(cx);
        let add_invalid = add_problem.is_some();
        let can_add = !self.add.values(cx).0.trim().is_empty() && add_problem.is_none();
        let add_card = card(cx)
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(zpx(16.0))
                    .px(zpx(16.0))
                    .pt(zpx(16.0))
                    .child(text(Type::Title, t.ink, "Add a Hyprlayer server"))
                    .child(self.render_info(window, cx)),
            )
            .child(
                div()
                    .px(zpx(16.0))
                    .pb(zpx(16.0))
                    .pt(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(tracked(
                                "servers-add-destination",
                                div().relative().flex_1().min_w_0().child(field(
                                    &self.add.destination,
                                    true,
                                    add_invalid,
                                    cx,
                                )),
                            ))
                            .child(tracked(
                                "servers-add-label",
                                div()
                                    .relative()
                                    .w(zpx(170.0))
                                    .flex_none()
                                    .child(Input::new(&self.add.label)),
                            ))
                            .child(
                                Button::new("servers-add", "Add server", Variant::Primary)
                                    .enabled(can_add)
                                    .render(
                                        Some(Box::new({
                                            let this = cx.entity();
                                            move |_, window, cx| {
                                                this.update(cx, |this, cx| this.add(window, cx))
                                            }
                                        })),
                                        cx,
                                    ),
                            ),
                    )
                    .children(add_problem.map(|p| {
                        tracked("servers-add-error", text(Type::Ui, t.bad_ink, p).relative())
                    })),
            );
        let items: Vec<AnyElement> = rows
            .iter()
            .map(|row| {
                if self.editing.as_ref().is_some_and(|(k, _)| *k == row.key) && row.host.is_some() {
                    self.render_editor(row, cx)
                } else {
                    self.render_item(row, cx)
                }
            })
            .collect();
        let hosts = self.hosts.clone();
        let list_card = card(cx)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(12.0))
                    .px(zpx(16.0))
                    .py(zpx(12.0))
                    .child(label("Your servers", cx))
                    .child(
                        Button::new("servers-test-all", "Test all", Variant::Ghost)
                            .small(true)
                            .enabled(!probing && !testable.is_empty())
                            .busy(testing_all)
                            .render(
                                Some(Box::new(move |_, _, cx| {
                                    let testable = testable.clone();
                                    hosts.update(cx, |h, cx| h.test_all(testable, cx))
                                })),
                                cx,
                            ),
                    ),
            )
            .children(items);
        tracked(
            "servers-page",
            div()
                .relative()
                .w_full()
                .flex()
                .flex_col()
                .gap(zpx(14.0))
                .children(save_error.map(|e| error_note("servers-save-error", &e, cx)))
                .child(add_card)
                .child(list_card)
                .child(self.render_autostart(cx)),
        )
    }
}

const PICK_UP: &str = "and agents that were working pick up where they stopped";

/// What the autostart switch says under its title, for the server connected: `host` is its
/// host's label, `None` for this machine's. `state` speaks only for the server it was applied to.
fn autostart_detail(on: bool, host: Option<&str>, state: Option<&AutostartState>) -> String {
    let status = state
        .filter(|s| s.host.as_deref() == host)
        .map(|s| &s.status);
    match (on, host, status) {
        (false, _, _) => "Your servers start when Hyprlayer opens.".into(),
        (true, None, Some(AutostartStatus::Unavailable(why))) => {
            format!("This machine's server can't start at login: {why}.")
        }
        (true, None, _) => format!("This machine's server starts when you log in, {PICK_UP}."),
        (true, Some(host), Some(AutostartStatus::Unavailable(why))) => {
            format!("{host}'s server can't start on its own: {why}.")
        }
        (true, Some(host), Some(AutostartStatus::AtLogin { remedy: Some(fix) })) => format!(
            "{host}'s server starts when you log in there. To start it when {host} boots, \
             run `{fix}` there."
        ),
        (true, Some(host), Some(AutostartStatus::AtLogin { remedy: None })) => {
            format!("{host}'s server starts when you log in there, {PICK_UP}.")
        }
        (true, Some(host), _) => format!("{host}'s server starts when {host} boots, {PICK_UP}."),
    }
}

/// The detail line under a server's name.
fn detail(row: &ServerRow, check: Option<&Check>, worktrees: Option<usize>) -> String {
    let where_ = row
        .host
        .as_ref()
        .map_or("this machine".to_string(), |h| h.destination.clone());
    match row.state {
        RowState::Unreachable => {
            // A check's own words beat its code: an "Install failed" is still `remote_cli_missing`.
            let reason = check
                .filter(|c| !row.is_connected && !c.ok)
                .map(|c| c.short.clone())
                .unwrap_or_else(|| match &row.failure_code {
                    Some(code) => short_failure(Some(code)).to_string(),
                    None => "unreachable".into(),
                });
            format!("{where_} · {reason}")
        }
        state => {
            let release = row.release.as_ref().map(|r| format!("v{r}"));
            let count = match (state, worktrees) {
                (RowState::Ok, Some(1)) => Some("1 worktree".to_string()),
                (RowState::Ok, Some(n)) => Some(format!("{n} worktrees")),
                _ => None,
            };
            std::iter::once(where_)
                .chain(release)
                .chain(count)
                .collect::<Vec<_>>()
                .join(" · ")
        }
    }
}

fn actions(row: &ServerRow, link: &Option<Link>, installing: bool) -> Vec<&'static str> {
    let unreachable = row.state == RowState::Unreachable;
    let has_host = row.host.is_some();
    let outdated = row.is_connected
        && link
            .as_ref()
            .is_some_and(|l| l.state == LinkState::Connected && l.outdated);
    if installing {
        vec!["installing"]
    } else {
        [
            (
                unreachable && has_host && row.failure_code.as_deref() == Some(NO_SERVER),
                "install",
            ),
            (
                unreachable,
                sign_in_action(row.failure_code.as_deref()).unwrap_or("retry"),
            ),
            (outdated, "update"),
            (!unreachable && !row.is_default, "default"),
            (has_host, "edit"),
            (has_host && !row.is_default, "remove"),
        ]
        .into_iter()
        .filter_map(|(shown, action)| shown.then_some(action))
        .collect()
    }
}

/// `ServerSummary`: a server's dot, name and detail line.
pub fn summary(
    row: &ServerRow,
    check: Option<&Check>,
    worktrees: Option<usize>,
    testing: bool,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let unreachable = row.state == RowState::Unreachable;
    let color = match row.state {
        RowState::Ok => t.ok,
        RowState::Unreachable => t.warn,
        RowState::Unknown => t.ink_4,
    };
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap(zpx(12.0))
        .child(
            div()
                .size(zpx(10.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .map(|el| {
                    if testing {
                        el.child(spinner(cx))
                    } else {
                        el.child(dot(color, 8.0))
                    }
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Body)
                                .text_color(t.ink)
                                .child(row.name.clone()),
                        )
                        .when(row.is_default, |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .px(zpx(6.0))
                                    .rounded(zpx(3.0))
                                    .bg(t.accent_soft)
                                    .typed(Type::Tag)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.ink)
                                    .child("DEFAULT"),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .typed(Type::Meta)
                        .text_color(if unreachable { t.warn_ink } else { t.ink_dim })
                        .child(detail(row, check, worktrees)),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{self, ThemeMode};
    use crate::config::Config;
    use crate::connection::Connection;
    use crate::io::Io;

    use hyprlayer_ui::theme;

    #[gpui::test]
    fn edit_fields_and_focus_run_in_click_handler_not_render(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let _dir = crate::test_support::TempDir::new("hl-servers-page-test");
        let paths = _dir.app_paths();
        let config = Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look = appearance::look(ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let hosts = cx.new(|cx| Hosts::new(connection, io, cx));

        let (page, vcx) =
            cx.add_window_view(|window, cx| ServersPage::new(hosts.clone(), |_| None, window, cx));
        vcx.run_until_parked();
        hosts.update(vcx, |h, cx| {
            h.file = HostsFile {
                hosts: vec![Host {
                    destination: "dev@box.local".into(),
                    label: "Box".into(),
                }],
                active: None,
                local_profile: None,
            };
            cx.notify();
        });
        vcx.refresh().unwrap();
        assert_eq!(page.read_with(vcx, |p, _| p.edit_builds), 0);

        vcx.update(|window, cx| {
            page.update(cx, |p, cx| p.start_edit("dev@box.local".into(), window, cx));
        });
        assert_eq!(page.read_with(vcx, |p, _| p.edit_builds), 1);
        assert!(page.read_with(vcx, |p, _| p.editing.is_some()));

        for _ in 0..4 {
            vcx.refresh().unwrap();
        }
        assert_eq!(
            page.read_with(vcx, |p, _| p.edit_builds),
            1,
            "rendering ServersPage must not rebuild edit fields"
        );
    }

    #[test]
    fn the_autostart_switch_says_where_it_stands() {
        let state = |host: Option<&str>, status| AutostartState {
            host: host.map(str::to_string),
            status,
        };
        assert_eq!(
            autostart_detail(false, None, Some(&state(None, AutostartStatus::On))),
            "Your servers start when Hyprlayer opens."
        );
        assert!(autostart_detail(true, None, None)
            .starts_with("This machine's server starts when you log in"));
        let why = AutostartStatus::Unavailable("systemd isn't running".into());
        assert_eq!(
            autostart_detail(true, None, Some(&state(None, why.clone()))),
            "This machine's server can't start at login: systemd isn't running."
        );
        assert!(autostart_detail(
            true,
            Some("devbox"),
            Some(&state(Some("devbox"), AutostartStatus::On))
        )
        .starts_with("devbox's server starts when devbox boots"));
        let no_linger = AutostartStatus::AtLogin {
            remedy: Some("sudo loginctl enable-linger dev".into()),
        };
        assert_eq!(
            autostart_detail(
                true,
                Some("devbox"),
                Some(&state(Some("devbox"), no_linger))
            ),
            "devbox's server starts when you log in there. To start it when devbox boots, run \
             `sudo loginctl enable-linger dev` there."
        );
    }

    /// A debug build never applies, and an apply lands after the switch: the line follows the
    /// connection, and an earlier server's outcome says nothing about this one.
    #[test]
    fn the_autostart_line_names_the_connected_server() {
        assert!(autostart_detail(true, Some("devbox"), None)
            .starts_with("devbox's server starts when devbox boots"));
        let here = AutostartState {
            host: None,
            status: AutostartStatus::Unavailable("systemd isn't running".into()),
        };
        assert!(autostart_detail(true, Some("devbox"), Some(&here))
            .starts_with("devbox's server starts when devbox boots"));
        let there = AutostartState {
            host: Some("devbox".into()),
            status: AutostartStatus::On,
        };
        assert!(autostart_detail(true, None, Some(&there))
            .starts_with("This machine's server starts when you log in"));
    }
}
