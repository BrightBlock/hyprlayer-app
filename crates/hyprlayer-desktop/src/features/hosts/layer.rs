//! What floats above the shell: `HostsDialog`, its confirms, `ServerUpdateConfirm` and
//! `SshPromptDialog`, highest last, so signing in resolves the dialog it sits above.

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    deferred, div, AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::hosts::HostsFile;
use hyprlayer_client::provision::HostServerState;
use hyprlayer_client::ssh::{SshPrompt, SshPromptKind};
use hyprlayer_ui::badge::{badge, Tone};
use hyprlayer_ui::dialog::Size;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::domain::{self, host_name, sign_in_action, LinkState, NO_SERVER, SERVER_OUTDATED};
use super::list::{local_servers, HostList};
use super::widgets::{
    error_note, field, modal, remedy, rich, spinner, text, work_status, Button, Modal, Variant,
};
use super::{Confirm, Hosts};

struct Secret {
    id: String,
    input: Entity<InputState>,
    _sub: Subscription,
}

pub struct HostsLayer {
    hosts: Entity<Hosts>,
    list: Entity<HostList>,
    secret: Option<Secret>,
    focus: FocusHandle,
    /// The layer that owned the keys last frame.
    top: Option<Top>,
    #[cfg(test)]
    secret_creations: usize,
    #[cfg(test)]
    focus_syncs: usize,
}

/// The highest layer shown, which Escape and focus belong to.
#[derive(Clone, Debug, PartialEq)]
enum Top {
    Dialog { blocking: bool },
    Confirm,
    Prompt { id: String, secret: bool },
}

impl HostsLayer {
    pub fn new(hosts: Entity<Hosts>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&hosts, window, |this, _, window, cx| {
            this.sync_hosts(window, cx);
            cx.notify();
        })
        .detach();
        let list = cx.new(|cx| HostList::new(hosts.clone(), cx));
        let mut this = Self {
            hosts,
            list,
            secret: None,
            focus: cx.focus_handle(),
            top: None,
            #[cfg(test)]
            secret_creations: 0,
            #[cfg(test)]
            focus_syncs: 0,
        };
        this.sync_hosts(window, cx);
        this
    }

    fn sync_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hosts = self.hosts.read(cx);
        let dialog = hosts.dialog_visible(cx);
        let blocking = hosts.blocking(cx);
        let confirming = hosts.confirm.is_some();
        let prompt = hosts.prompt().cloned();

        match &prompt {
            Some(prompt) if prompt.kind == SshPromptKind::Secret => {
                if self.secret.as_ref().is_none_or(|s| s.id != prompt.id) {
                    let input = cx.new(|cx| InputState::new(window, cx).masked(true));
                    let pid = prompt.id.clone();
                    let sub = cx.subscribe_in(
                        &input,
                        window,
                        move |this, input, e: &InputEvent, window, cx| match e {
                            InputEvent::PressEnter { .. } => {
                                let value = input.read(cx).value().to_string();
                                if !value.is_empty() {
                                    input.update(cx, |i, cx| i.set_value("", window, cx));
                                    this.answer(pid.clone(), Some(value), cx);
                                }
                            }
                            _ => cx.notify(),
                        },
                    );
                    input.read(cx).focus_handle(cx).focus(window, cx);
                    self.secret = Some(Secret {
                        id: prompt.id.clone(),
                        input,
                        _sub: sub,
                    });
                    #[cfg(test)]
                    {
                        self.secret_creations += 1;
                    }
                }
            }
            _ => {
                self.secret = None;
            }
        }

        let top = match (&prompt, confirming, dialog) {
            (Some(p), _, _) => Some(Top::Prompt {
                id: p.id.clone(),
                secret: p.kind == SshPromptKind::Secret,
            }),
            (None, true, _) => Some(Top::Confirm),
            (None, false, true) => Some(Top::Dialog { blocking }),
            (None, false, false) => None,
        };
        if top != self.top {
            match &top {
                // The secret's own field takes focus when it is built.
                Some(Top::Prompt { secret: true, .. }) => {}
                Some(_) => self.focus.focus(window, cx),
                // Hands the keys back to the shell, which takes focus when nothing holds it.
                None => window.blur(cx),
            }
            self.top = top;
            #[cfg(test)]
            {
                self.focus_syncs += 1;
            }
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "list": self.list.read(cx).dump(cx),
            "secret": self.secret.as_ref().map(|s| json!({
                "prompt": s.id,
                "filled": !s.input.read(cx).value().is_empty(),
            })),
        })
    }

    fn answer(&mut self, id: String, answer: Option<String>, cx: &mut Context<Self>) {
        self.hosts.update(cx, |h, cx| h.answer(&id, answer, cx));
    }

    fn render_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let hosts = self.hosts.read(cx);
        let link = hosts.link(cx);
        let blocking = hosts.blocking(cx);
        let state = link.as_ref().map(|l| l.state.clone());
        let disconnected = state.as_ref().is_some_and(|s| *s != LinkState::Connected);
        let (badge_tone, badge_label) = match state {
            Some(LinkState::Failed) => (Tone::Bad, "Not connected"),
            Some(LinkState::Lost) => (Tone::Warn, "Connection lost"),
            _ => (Tone::Ok, "Connected"),
        };
        let remote = link.as_ref().and_then(|l| l.host.clone());
        let where_ = link
            .as_ref()
            .and_then(|l| l.name())
            .unwrap_or_else(|| "This machine".into());
        let lost = state == Some(LinkState::Lost);
        let error = link.as_ref().and_then(|l| {
            l.key_changed
                .clone()
                .filter(|_| lost)
                .or_else(|| l.error.clone())
        });
        let code = link.as_ref().and_then(|l| l.code().map(str::to_string));
        let show_install = remote.is_some() && code.as_deref() == Some(NO_SERVER);
        let too_old = remote.is_some() && code.as_deref() == Some(SERVER_OUTDATED);
        let show_update = link
            .as_ref()
            .is_some_and(|l| l.state == LinkState::Connected && l.outdated)
            || too_old;
        // Its remedy points at the panel right below it.
        let remedy_text = error
            .as_ref()
            .filter(|_| !show_install && !too_old)
            .and_then(|e| e.remedy.clone());
        let halted = hosts.connection.read(cx).halted();
        let sign_in = match (&remote, lost) {
            (None, _) => None,
            (Some(_), true) if halted == Some(crate::connection::Halt::SignIn) => Some("Sign in"),
            (Some(_), true) => sign_in_action(
                link.as_ref()
                    .and_then(|l| l.key_changed.as_ref())
                    .map(|e| e.code.as_str()),
            ),
            (Some(_), false) => sign_in_action(code.as_deref()),
        };
        let attempting = hosts.connection.read(cx).attempting();
        let work = hosts.work_label();
        let file = hosts.file.clone();
        let local_failed =
            blocking && remote.is_none() && link.as_ref().is_some_and(|l| l.local_name.is_none());
        let local_profile = file.local_profile.clone().filter(|_| file.active.is_none());
        let using_local = file.active.is_none() && local_profile.is_none();
        let save_error = hosts.save_error.clone();

        let header = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(tracked(
                        "hosts-badge",
                        badge(badge_label, badge_tone, cx).relative(),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child(where_.clone()),
                    )
                    .when_some(work.clone().filter(|_| remote.is_none()), |el, w| {
                        el.child(work_status(&w, cx))
                    }),
            )
            .children(error.as_ref().map(|e| {
                tracked(
                    "hosts-message",
                    div()
                        .relative()
                        .mt(zpx(8.0))
                        .typed(Type::Body)
                        .text_color(t.ink_dim)
                        .child(e.message.clone()),
                )
            }))
            .children(
                remedy_text
                    .map(|r| tracked("hosts-remedy", remedy(&r, cx).relative().mt(zpx(4.0)))),
            )
            .children(sign_in.map(|label| {
                let connection = self.hosts.read(cx).connection.clone();
                div().mt(zpx(12.0)).child(
                    Button::new("hosts-sign-in", label, Variant::Primary)
                        .busy(attempting)
                        .render(
                            Some(Box::new(move |_, _, cx| {
                                connection.update(cx, |c, cx| c.retry(cx))
                            })),
                            cx,
                        ),
                )
            }));

        let install = show_install.then(|| self.render_install(cx));
        let update = show_update.then(|| self.render_update(&link, &where_, cx));
        let body = div()
            .flex()
            .flex_col()
            .gap(zpx(20.0))
            .child(header)
            .children(install)
            .children(update)
            .children(local_servers(&self.hosts, cx))
            .child(self.list.clone())
            .children(save_error.map(|e| error_note("hosts-save-error", &e, cx)));

        let footer = {
            let hosts = self.hosts.clone();
            let use_local = HostsFile {
                active: None,
                local_profile: None,
                ..file.clone()
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(zpx(12.0))
                .child(
                    Button::new("hosts-use-local", "Use this machine", Variant::Ghost)
                        .enabled(!local_failed && !using_local)
                        .render(
                            Some(Box::new(move |_, _, cx| {
                                let file = use_local.clone();
                                hosts.update(cx, |h, cx| h.request_switch(file, cx))
                            })),
                            cx,
                        ),
                )
                .when(disconnected, |el| {
                    el.child(
                        Button::new("hosts-relaunch", "Relaunch", Variant::Primary)
                            .render(Some(Box::new(|_, _, cx| crate::relaunch::relaunch(cx))), cx),
                    )
                })
        };
        let close = (!blocking).then(|| {
            let hosts = self.hosts.clone();
            Box::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                hosts.update(cx, |h, cx| h.close_dialog(cx))
            }) as super::widgets::OnClick
        });
        modal(
            Modal {
                id: "hosts-dialog",
                size: Size::X2,
                top: true,
                seams: true,
                title: Some(div().child("Hyprlayer server").into_any_element()),
                closable: close.is_some(),
                on_close: close,
                body: body.into_any_element(),
                footer: Some(footer.into_any_element()),
            },
            window,
            cx,
        )
    }

    /// `ServerInstall`: installing on someone else's machine names the version and the step.
    fn render_install(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let install = &self.hosts.read(cx).install;
        let Some(Ok(info)) = &install.info else {
            return div()
                .children(
                    install
                        .info
                        .as_ref()
                        .and_then(|i| i.as_ref().err())
                        .map(|e| error_note("hosts-install-error", e, cx)),
                )
                .into_any_element();
        };
        if info.state == HostServerState::Ready {
            return div().into_any_element();
        }
        let note = (info.state == HostServerState::Stale).then(|| {
            format!(
                "A different build of {} is installed; it will be replaced.",
                info.version
            )
        });
        let hosts = self.hosts.clone();
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(zpx(12.0))
            .children(note.map(|n| text(Type::Body, t.ink_dim, n)))
            .map(|el| match (install.done, install.running) {
                (true, _) => el.child(tracked(
                    "hosts-installed",
                    text(Type::Body, t.ink, "Installed. Relaunch to connect.").relative(),
                )),
                (false, true) => el,
                (false, false) => el.child(
                    Button::new(
                        "hosts-install",
                        format!("Install server {}", info.version),
                        Variant::Primary,
                    )
                    .render(
                        Some(Box::new(move |_, _, cx| {
                            hosts.update(cx, |h, cx| h.start_install(cx))
                        })),
                        cx,
                    ),
                ),
            })
            .children(
                install
                    .error
                    .as_ref()
                    .map(|e| error_note("hosts-install-error", e, cx)),
            )
            .into_any_element()
    }

    /// `ServerUpdate`: offered, never done on connect, since it ends every agent there.
    fn render_update(
        &self,
        link: &Option<domain::Link>,
        _where: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let hosts = self.hosts.read(cx);
        let connected = link
            .as_ref()
            .is_some_and(|l| l.state == LinkState::Connected);
        let remote = link.as_ref().is_some_and(|l| l.host.is_some());
        let release = link.as_ref().and_then(|l| l.release.clone());
        let label = if remote {
            "Update server"
        } else {
            "Restart server"
        };
        let confirming = hosts.confirm == Some(Confirm::Update);
        let error = hosts.update_error.clone().filter(|_| !confirming);
        let updating = hosts.updating;
        let entity = self.hosts.clone();
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(zpx(12.0))
            .when(connected, |el| {
                el.child(tracked(
                    "hosts-update-note",
                    text(
                        Type::Body,
                        t.ink_dim,
                        format!(
                            "{}; this app ships a newer one.",
                            release.map_or(
                                "The server is running an older version".to_string(),
                                |r| format!("The server is running {r}")
                            )
                        ),
                    )
                    .relative(),
                ))
            })
            .child(
                Button::new(
                    "hosts-update",
                    if updating { "Updating…" } else { label },
                    Variant::Primary,
                )
                .enabled(!updating)
                .busy(updating)
                .render(
                    Some(Box::new(move |_, _, cx| {
                        entity.update(cx, |h, cx| h.request_update(false, cx))
                    })),
                    cx,
                ),
            )
            .children(error.map(|e| error_note("hosts-update-error", &e, cx)))
            .into_any_element()
    }

    fn render_confirm(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let hosts = self.hosts.read(cx);
        let confirm = hosts.confirm.clone()?;
        let link = hosts.link(cx);
        let where_ = link
            .as_ref()
            .map(|l| l.where_())
            .unwrap_or_else(|| "this machine".into());
        let para = |s: String| text(Type::Body, t.ink_dim, s).into_any_element();
        let named = |before: &str, name: &str, after: &str| {
            rich(
                Type::Body,
                t.ink_dim,
                t.ink,
                &[(before, false), (name, true), (after, false)],
            )
            .into_any_element()
        };
        let (id, title, label, danger, body): (
            &'static str,
            String,
            &'static str,
            bool,
            Vec<AnyElement>,
        ) = match &confirm {
            Confirm::Switch(file) => {
                let joining = match &file.active {
                    Some(active) => file
                        .hosts
                        .iter()
                        .find(|h| &h.destination == active)
                        .map(|h| host_name(h).to_string())
                        .unwrap_or_else(|| active.clone()),
                    None => match &file.local_profile {
                        Some(dir) => hosts
                            .local_servers
                            .iter()
                            .find(|s| &s.data_dir == dir)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| "another server on this machine".into()),
                        None => "this machine".into(),
                    },
                };
                let live = link.as_ref().is_none_or(|l| l.state != LinkState::Failed);
                let body = std::iter::once(named("Hyprlayer will restart on ", &joining, "."))
                    .chain(live.then(|| para(format!(
                        "Agents and terminals on {where_} keep running — they live on the server, not in this window, and are still there when you switch back."
                    ))))
                    .collect();
                (
                    "hosts-switch",
                    "Switch server?".into(),
                    "Switch and restart",
                    false,
                    body,
                )
            }
            Confirm::Remove(destination) => {
                let name = hosts
                    .file
                    .hosts
                    .iter()
                    .find(|h| &h.destination == destination)
                    .map(|h| host_name(h).to_string())
                    .unwrap_or_else(|| destination.clone());
                (
                        "servers-remove",
                        "Remove server?".into(),
                        "Remove",
                        true,
                        vec![named(
                            "Hyprlayer forgets ",
                            &name,
                            ". Nothing on it is stopped or deleted; adding it again brings its layout back.",
                        )],
                    )
            }
            Confirm::Update | Confirm::BarUpdate => {
                let remote = link.as_ref().is_some_and(|l| l.host.is_some());
                let (title, label) = if remote || confirm == Confirm::BarUpdate {
                    ("Update the server?", "Update server")
                } else {
                    ("Restart the server?", "Restart server")
                };
                (
                    "hosts-update-confirm",
                    title.into(),
                    label,
                    true,
                    vec![named(
                        "Every agent and terminal running on ",
                        &where_,
                        " will stop. Hyprlayer reconnects once the updated server is up.",
                    )],
                )
            }
        };
        let error = match confirm {
            Confirm::Update => hosts.update_error.clone(),
            _ => None,
        };
        let busy = confirm == Confirm::Update && hosts.updating;
        let (cancel_h, go_h) = (self.hosts.clone(), self.hosts.clone());
        let go_confirm = confirm.clone();
        let footer = div()
            .flex()
            .justify_end()
            .gap(zpx(8.0))
            .child(
                Button::new("confirm-cancel", "Cancel", Variant::Ghost)
                    .enabled(!busy)
                    .render(
                        Some(Box::new(move |_, _, cx| {
                            cancel_h.update(cx, |h, cx| {
                                h.confirm = None;
                                cx.notify();
                            })
                        })),
                        cx,
                    ),
            )
            .child(
                Button::new(
                    id,
                    label,
                    if danger {
                        Variant::Danger
                    } else {
                        Variant::Primary
                    },
                )
                .busy(busy)
                .render(
                    Some(Box::new(move |_, _, cx| {
                        let confirm = go_confirm.clone();
                        go_h.update(cx, |h, cx| match confirm {
                            Confirm::Switch(_) => h.confirm_switch(cx),
                            Confirm::Remove(destination) => {
                                h.confirm = None;
                                let file = HostsFile {
                                    hosts: h
                                        .file
                                        .hosts
                                        .iter()
                                        .filter(|x| x.destination != destination)
                                        .cloned()
                                        .collect(),
                                    ..h.file.clone()
                                };
                                h.save(file, cx).detach();
                            }
                            Confirm::Update => {
                                h.confirm = None;
                                h.update_server(true, cx);
                            }
                            Confirm::BarUpdate => {
                                h.confirm = None;
                                h.update_server(false, cx);
                            }
                        })
                    })),
                    cx,
                ),
            );
        let cancel = self.hosts.clone();
        Some(modal(
            Modal {
                id: "confirm-dialog",
                size: Size::Md,
                top: false,
                seams: false,
                title: Some(
                    tracked(
                        SharedString::from(format!("{id}-title")),
                        div().relative().child(title),
                    )
                    .into_any_element(),
                ),
                closable: false,
                on_close: Some(Box::new(move |_, _, cx| {
                    cancel.update(cx, |h, cx| {
                        h.confirm = None;
                        cx.notify();
                    })
                })),
                body: div()
                    .flex()
                    .flex_col()
                    .gap(zpx(12.0))
                    .children(body)
                    .children(error.map(|e| error_note("confirm-error", &e, cx)))
                    .child(footer)
                    .into_any_element(),
                footer: None,
            },
            window,
            cx,
        ))
    }

    fn render_prompt(
        &mut self,
        prompt: SshPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let name = host_name(&prompt.host).to_string();
        let title = match prompt.kind {
            SshPromptKind::HostKey => format!("Trust {name}?"),
            SshPromptKind::Secret => format!("Sign in to {name}"),
            SshPromptKind::Confirm | SshPromptKind::Notice => name,
        };
        let id = prompt.id.clone();
        let send = |answer: Option<&'static str>, cx: &mut Context<Self>| {
            let id = id.clone();
            let this = cx.entity();
            Box::new(move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                let id = id.clone();
                this.update(cx, |this, cx| {
                    this.answer(id, answer.map(str::to_string), cx)
                })
            }) as super::widgets::OnClick
        };
        let message = |s: &str| {
            tracked(
                "ssh-prompt-message",
                text(Type::Body, t.ink_dim, s.trim().to_string()).relative(),
            )
            .into_any_element()
        };
        let actions = |children: Vec<AnyElement>| {
            div()
                .mt(zpx(16.0))
                .flex()
                .items_center()
                .justify_end()
                .gap(zpx(8.0))
                .children(children)
                .into_any_element()
        };
        let body = match prompt.kind {
            SshPromptKind::Secret => {
                let Some(secret) = self.secret.as_ref().filter(|s| s.id == prompt.id) else {
                    return div().into_any_element();
                };
                let filled = !secret.input.read(cx).value().is_empty();
                let submit = {
                    let (this, input, id) = (cx.entity(), secret.input.clone(), prompt.id.clone());
                    Box::new(
                        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                            let value = input.read(cx).value().to_string();
                            input.update(cx, |i, cx| i.set_value("", window, cx));
                            let id = id.clone();
                            this.update(cx, |this, cx| this.answer(id, Some(value), cx));
                        },
                    ) as super::widgets::OnClick
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(tracked(
                        "ssh-prompt-message",
                        text(
                            Type::Ui,
                            t.ink_dim,
                            prompt.message.trim().trim_end_matches(':').to_string(),
                        )
                        .relative(),
                    ))
                    .child(tracked(
                        "ssh-prompt-secret",
                        div().relative().rounded(zpx(3.0)).child(field(
                            &secret.input,
                            false,
                            prompt.retry,
                            cx,
                        )),
                    ))
                    .when(prompt.retry, |el| {
                        el.child(tracked(
                            "ssh-prompt-retry",
                            text(Type::Ui, t.bad_ink, "Not accepted. Try again.").relative(),
                        ))
                    })
                    .child(actions(vec![
                        Button::new("ssh-prompt-cancel", "Cancel", Variant::Ghost)
                            .render(Some(send(None, cx)), cx),
                        Button::new("ssh-prompt-continue", "Continue", Variant::Primary)
                            .enabled(filled)
                            .render(Some(submit), cx),
                    ]))
                    .into_any_element()
            }
            SshPromptKind::HostKey => {
                let detail = match &prompt.fingerprint {
                    Some(fingerprint) => div()
                        .flex()
                        .flex_col()
                        .gap(zpx(10.0))
                        .child(tracked(
                            "ssh-prompt-message",
                            rich(
                                Type::Body,
                                t.ink_dim,
                                t.ink,
                                &[
                                    ("First connection to ", false),
                                    (prompt.key_host.as_deref().unwrap_or(&prompt.host.destination), true),
                                    (". Trust it only if this fingerprint matches that host's key.", false),
                                ],
                            )
                            .relative(),
                        ))
                        .child(tracked(
                            "ssh-prompt-fingerprint",
                            div()
                                .relative()
                                .px(zpx(10.0))
                                .py(zpx(8.0))
                                .rounded(zpx(3.0))
                                .border_1()
                                .border_color(t.edge)
                                .bg(t.panel_2)
                                .child(
                                    rich(
                                        Type::Meta,
                                        t.ink,
                                        t.ink_dim,
                                        &[
                                            (&prompt.key_type.as_ref().map(|k| format!("{k} ")).unwrap_or_default(), true),
                                            (fingerprint, false),
                                        ],
                                    ),
                                ),
                        ))
                        .into_any_element(),
                    None => message(&prompt.message),
                };
                div()
                    .flex()
                    .flex_col()
                    .child(detail)
                    .child(actions(vec![
                        Button::new("ssh-prompt-cancel", "Cancel", Variant::Ghost)
                            .render(Some(send(None, cx)), cx),
                        Button::new("ssh-prompt-trust", "Trust", Variant::Primary)
                            .render(Some(send(Some("yes"), cx)), cx),
                    ]))
                    .into_any_element()
            }
            SshPromptKind::Confirm => div()
                .flex()
                .flex_col()
                .child(message(&prompt.message))
                .child(actions(vec![
                    Button::new("ssh-prompt-no", "No", Variant::Ghost)
                        .render(Some(send(Some("no"), cx)), cx),
                    Button::new("ssh-prompt-yes", "Yes", Variant::Primary)
                        .render(Some(send(Some("yes"), cx)), cx),
                ]))
                .into_any_element(),
            SshPromptKind::Notice => div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(zpx(8.0))
                        .child(spinner(cx))
                        .child(message(&prompt.message)),
                )
                .child(actions(vec![Button::new(
                    "ssh-prompt-cancel",
                    "Cancel",
                    Variant::Ghost,
                )
                .render(Some(send(None, cx)), cx)]))
                .into_any_element(),
        };
        let title_el = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(zpx(8.0))
            .child(
                div()
                    .text_color(t.accent)
                    .child(icon(Key::Lock, IconSize::Sm)),
            )
            .child(tracked(
                "ssh-prompt-title",
                div().relative().min_w_0().truncate().child(title),
            ));
        div()
            .absolute()
            .inset_0()
            .child(modal(
                Modal {
                    id: "ssh-prompt",
                    size: Size::Sm,
                    top: false,
                    seams: false,
                    title: Some(
                        title_el
                            .font_weight(FontWeight::SEMIBOLD)
                            .into_any_element(),
                    ),
                    closable: false,
                    on_close: None,
                    body,
                    footer: None,
                },
                window,
                cx,
            ))
            .into_any_element()
    }
}

impl HostsLayer {
    /// How many of its layers stack: the connection dialog, a confirm, an ssh prompt.
    pub fn depth(&self, cx: &App) -> usize {
        let hosts = self.hosts.read(cx);
        [
            hosts.dialog_visible(cx),
            hosts.confirm.is_some(),
            hosts.prompt().is_some(),
        ]
        .into_iter()
        .filter(|up| *up)
        .count()
    }

    /// Escape closes the top layer, as `useEscape` does; a blocking dialog has no way out.
    fn escape(&mut self, cx: &mut Context<Self>) {
        match self.top.clone() {
            Some(Top::Prompt { id, .. }) => self.answer(id, None, cx),
            Some(Top::Confirm) => self.hosts.update(cx, |h, cx| {
                if !(h.confirm == Some(Confirm::Update) && h.updating) {
                    h.confirm = None;
                    cx.notify();
                }
            }),
            Some(Top::Dialog { blocking: false }) => {
                self.hosts.update(cx, |h, cx| h.close_dialog(cx))
            }
            Some(Top::Dialog { blocking: true }) | None => {}
        }
    }
}

impl Render for HostsLayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hosts = self.hosts.read(cx);
        let dialog = hosts.dialog_visible(cx);
        let prompt = hosts.prompt().cloned();
        let layers: Vec<AnyElement> = [
            dialog.then(|| self.render_dialog(window, cx)),
            self.render_confirm(window, cx),
            prompt.map(|prompt| self.render_prompt(prompt, window, cx)),
        ]
        .into_iter()
        .flatten()
        .collect();
        if layers.is_empty() {
            return div().into_any_element();
        }
        // Above the shell's own dialogs: signing in is how a blocking state resolves.
        deferred(
            div()
                .absolute()
                .inset_0()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "escape" {
                        this.escape(cx);
                        cx.stop_propagation();
                    }
                }))
                .children(layers),
        )
        .with_priority(30)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{px, size, TestAppContext};

    use hyprlayer_ui::theme;

    use super::*;
    use crate::connection::Connection;
    use crate::io::Io;

    fn hosts(cx: &mut TestAppContext) -> (crate::test_support::TempDir, Entity<Hosts>) {
        cx.executor().allow_parking();
        let dir = crate::test_support::TempDir::new("hl-hosts-layer-test");
        let config =
            crate::config::Config::new("test".into(), dir.app_paths(), None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        let hosts = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            cx.new(|cx| Hosts::new(connection, io.clone(), cx))
        });
        (dir, hosts)
    }

    fn secret_prompt() -> SshPrompt {
        SshPrompt {
            id: "prompt-1".into(),
            host: hyprlayer_client::hosts::Host {
                destination: "dev@box".into(),
                label: String::new(),
            },
            message: "Password:".into(),
            kind: SshPromptKind::Secret,
            key_type: None,
            fingerprint: None,
            key_host: None,
            retry: false,
        }
    }

    #[gpui::test]
    fn depth_counts_each_open_hosts_modal(cx: &mut TestAppContext) {
        let (_dir, hosts) = hosts(cx);
        let (layer, vcx) =
            cx.add_window_view(|window, cx| HostsLayer::new(hosts.clone(), window, cx));
        let depth = |vcx: &mut gpui::VisualTestContext| layer.read_with(vcx, |l, cx| l.depth(cx));
        assert_eq!(depth(vcx), 0);
        let steps: [fn(&mut Hosts); 3] = [
            |h| h.dialog_open = true,
            |h| h.confirm = Some(Confirm::Update),
            |h| h.prompts.push(secret_prompt()),
        ];
        for (n, step) in steps.into_iter().enumerate() {
            vcx.update(|_, cx| hosts.update(cx, |h, _| step(h)));
            assert_eq!(depth(vcx), n + 1);
        }
    }

    #[gpui::test]
    fn secret_prompt_input_and_focus_sync_run_in_observer_not_render(cx: &mut TestAppContext) {
        let (_dir, hosts) = hosts(cx);
        let (layer, vcx) =
            cx.add_window_view(|window, cx| HostsLayer::new(hosts.clone(), window, cx));

        let viewport = size(px(800.), px(600.));
        vcx.simulate_resize(viewport);
        vcx.run_until_parked();
        let syncs_before = layer.read_with(vcx, |l, _| l.focus_syncs);
        for _ in 0..3 {
            vcx.refresh().unwrap();
        }
        assert_eq!(layer.read_with(vcx, |l, _| l.secret_creations), 0);
        assert_eq!(layer.read_with(vcx, |l, _| l.focus_syncs), syncs_before);

        // Delivering a secret SSH prompt creates the InputState and syncs focus via the observer.
        vcx.update(|_, cx| {
            hosts.update(cx, |h, cx| {
                h.prompts.push(secret_prompt());
                cx.notify();
            });
        });
        assert_eq!(layer.read_with(vcx, |l, _| l.secret_creations), 1);
        assert_eq!(layer.read_with(vcx, |l, _| l.focus_syncs), syncs_before + 1);
        assert!(layer.read_with(vcx, |l, _| l.secret.is_some()));

        // Repeated renders must not recreate the secret input or re-run focus transitions.
        for _ in 0..5 {
            vcx.refresh().unwrap();
        }
        assert_eq!(layer.read_with(vcx, |l, _| l.secret_creations), 1);
        assert_eq!(layer.read_with(vcx, |l, _| l.focus_syncs), syncs_before + 1);
    }
}
