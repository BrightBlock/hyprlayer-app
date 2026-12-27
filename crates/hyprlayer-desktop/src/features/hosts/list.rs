//! `HostList.tsx`: the server dialog's hosts, edited in place, reordered by dragging, tested and
//! provisioned per row; and `LocalServerList`, other profiles' servers on this machine.

use gpui_component::Sizable as _;
use hyprlayer_ui::scale::zpx;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Entity, EntityId, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, anchored, div,
};
use gpui_component::input::InputEvent;
use hyprlayer_client::hosts::{Host, HostsChange};
use hyprlayer_ui::dot::dot;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::Hosts;
use super::domain::{self, NO_SERVER, host_name, to_host};
use super::form::Form;
use super::widgets::{field, icon_button, label, spinner, work_status};
use crate::error::UiError;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ask {
    Save,
    Close,
    Cancel,
}

struct Editor {
    form: Form,
    before: Host,
    was_active: bool,
    asked: Option<Ask>,
}

/// A row being dragged to a new place.
#[derive(Clone)]
struct Dragged(String);

struct DragGhost(SharedString);

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .px(zpx(10.0))
            .py(zpx(4.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.accent.opacity(0.3))
            .bg(t.panel)
            .opacity(0.8)
            .typed(Type::Body)
            .child(self.0.clone())
    }
}

pub struct HostList {
    hosts: Entity<Hosts>,
    editing: Vec<Editor>,
    adding: Option<Form>,
    menu_for: Option<String>,
}

impl HostList {
    pub fn new(hosts: Entity<Hosts>, cx: &mut Context<Self>) -> Self {
        cx.observe(&hosts, |this, hosts, cx| {
            if !hosts.read(cx).dialog_visible(cx) {
                this.end_edits(cx);
            }
            cx.notify();
        })
        .detach();
        Self {
            hosts,
            editing: Vec::new(),
            adding: None,
            menu_for: None,
        }
    }

    fn rows(&self, cx: &App) -> Vec<(Host, Option<&Editor>)> {
        let hosts = &self.hosts.read(cx).file.hosts;
        let open = || self.editing.iter().filter(|e| e.asked != Some(Ask::Cancel));
        let no_longer_listed =
            open().filter(|e| !hosts.iter().any(|h| e.form.is_for(&h.destination)));
        hosts
            .iter()
            .map(|h| (h, open().find(|e| e.form.is_for(&h.destination))))
            .map(|(h, editor)| match editor {
                Some(e) => (e.form.typed(cx), editor),
                None => (h.clone(), None),
            })
            .chain(no_longer_listed.map(|e| (e.form.typed(cx), Some(e))))
            .collect()
    }

    fn start_edit(&mut self, destination: &str, window: &mut Window, cx: &mut Context<Self>) {
        let file = &self.hosts.read(cx).file;
        let was_active = file.active.as_deref() == Some(destination);
        let Some(host) = file
            .hosts
            .iter()
            .find(|h| h.destination == destination)
            .cloned()
        else {
            return;
        };
        let form = Form::new(Some(host.clone()), "Devbox", Self::on_input, window, cx);
        form.focus_label(window, cx);
        self.editing.push(Editor {
            form,
            before: host,
            was_active,
            asked: None,
        });
        cx.notify();
    }

    fn breaks_a_rule(&self, cx: &App) -> bool {
        let hosts = &self.hosts.read(cx).file.hosts;
        self.editing
            .iter()
            .filter(|e| e.asked != Some(Ask::Cancel))
            .any(|e| e.form.problem(hosts, cx).is_some())
    }

    fn end_edits(&mut self, cx: &mut Context<Self>) {
        let (cancelled, ended): (Vec<_>, Vec<_>) = std::mem::take(&mut self.editing)
            .into_iter()
            .partition(|e| e.asked == Some(Ask::Cancel));
        self.editing = cancelled;
        ended
            .into_iter()
            .for_each(|e| e.form.finish(&self.hosts, cx));
    }

    fn start_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = Form::new(None, "Devbox", Self::on_input, window, cx);
        form.focus_label(window, cx);
        self.adding = Some(form);
        cx.notify();
    }

    fn on_input(
        &mut self,
        id: EntityId,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let adding = self.adding.as_ref().is_some_and(|f| f.id() == id);
        match event {
            InputEvent::PressEnter { .. } if adding => self.confirm_add(cx),
            InputEvent::PressEnter { .. } => self.ask(id, Ask::Close, cx),
            InputEvent::Blur if !adding => self.ask(id, Ask::Save, cx),
            _ => cx.notify(),
        }
    }

    fn ask(&mut self, id: EntityId, ask: Ask, cx: &mut Context<Self>) {
        if let Some(editor) = self.editing.iter_mut().find(|e| e.form.id() == id) {
            editor.asked = editor.asked.max(Some(ask));
            self.answer(id, cx);
        }
    }

    fn answer(&mut self, id: EntityId, cx: &mut Context<Self>) {
        cx.notify();
        let Some(i) = self.editing.iter().position(|e| e.form.id() == id) else {
            return;
        };
        let editor = &mut self.editing[i];
        if editor.form.saving() {
            return;
        }
        match editor.asked.take() {
            None => {}
            Some(Ask::Cancel) => {
                let editor = self.editing.remove(i);
                self.put_back(editor, cx);
            }
            Some(Ask::Close) if editor.form.is_saved(cx) => {
                self.editing.remove(i);
            }
            Some(ask) => {
                let hosts = &self.hosts.read(cx).file.hosts;
                if editor.form.is_saved(cx) || !editor.form.can_save(hosts, cx) {
                    return;
                }
                editor.asked = Some(ask).filter(|a| *a == Ask::Close);
                let save = editor.form.save(&self.hosts, cx);
                cx.spawn(async move |this, cx| {
                    let result = save.await;
                    let _ = this.update(cx, |this, cx| this.settled(id, result, cx));
                })
                .detach();
            }
        }
    }

    fn settled(&mut self, id: EntityId, result: Result<(), UiError>, cx: &mut Context<Self>) {
        if let Some(editor) = self.editing.iter_mut().find(|e| e.form.id() == id) {
            let landed = result.is_ok();
            editor.form.settle(result);
            editor.asked = editor.asked.filter(|asked| landed || *asked == Ask::Cancel);
            self.answer(id, cx);
        }
    }

    fn put_back(&mut self, editor: Editor, cx: &mut Context<Self>) {
        let Editor {
            form,
            before,
            was_active,
            ..
        } = editor;
        let Some(saved) = form.saved.filter(|saved| *saved != before) else {
            return;
        };
        let active = Some(before.destination.clone())
            .filter(|destination| was_active && *destination != saved.destination);
        let edit = HostsChange::Edit {
            destination: saved.destination,
            host: before,
        };
        let put_back = self.hosts.update(cx, |h, cx| h.save(edit, cx));
        let hosts = self.hosts.clone();
        cx.spawn(async move |_, cx| {
            if put_back.await.is_ok() && active.is_some() {
                let switch = HostsChange::Switch {
                    active,
                    local_profile: None,
                };
                hosts.update(cx, |h, cx| h.save(switch, cx).detach());
            }
        })
        .detach();
    }

    fn remove(&mut self, destination: &str, cx: &mut Context<Self>) {
        let change = HostsChange::Remove(destination.to_string());
        self.hosts.update(cx, |h, cx| h.save(change, cx).detach());
    }

    fn reorder(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let hosts = &self.hosts.read(cx).file.hosts;
        let mut order: Vec<String> = hosts.iter().map(|h| h.destination.clone()).collect();
        let at = |destination: &str| order.iter().position(|d| d == destination);
        let Some((from, to)) = at(from).zip(at(to)).filter(|(from, to)| from != to) else {
            return;
        };
        let moved = order.remove(from);
        order.insert(to, moved);
        self.hosts
            .update(cx, |h, cx| h.save(HostsChange::Reorder(order), cx).detach());
    }

    fn add_error(&self, cx: &App) -> Option<String> {
        self.adding
            .as_ref()?
            .error(&self.hosts.read(cx).file.hosts, cx)
    }

    fn can_add(&self, cx: &App) -> bool {
        self.adding
            .as_ref()
            .is_some_and(|f| f.can_save(&self.hosts.read(cx).file.hosts, cx))
    }

    fn confirm_add(&mut self, cx: &mut Context<Self>) {
        let can_add = self.can_add(cx);
        let Some(form) = self.adding.as_mut().filter(|_| can_add) else {
            return;
        };
        let (id, save) = (form.id(), form.save(&self.hosts, cx));
        cx.spawn(async move |this, cx| {
            let result = save.await;
            let _ = this.update(cx, |this, cx| {
                let Some(form) = this.adding.as_mut().filter(|f| f.id() == id) else {
                    return;
                };
                form.settle(result);
                if form.is_saved(cx) {
                    this.adding = None;
                } else {
                    form.saved = None;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        let hosts = &self.hosts.read(cx).file.hosts;
        let rows = self.rows(cx);
        let editing = || {
            rows.iter()
                .enumerate()
                .filter_map(|(i, (_, editor))| editor.map(|e| (i, e)))
        };
        json!({
            "draft": rows.iter().map(|(h, _)| json!({ "label": h.label, "destination": h.destination })).collect::<Vec<_>>(),
            "editing": editing().map(|(i, _)| i).collect::<Vec<_>>(),
            "adding": self.adding.is_some(),
            "addError": self.add_error(cx),
            "rowErrors": editing().filter_map(|(i, e)| e.form.error(hosts, cx).map(|p| json!({ "row": i, "error": p }))).collect::<Vec<_>>(),
            "menu": rows.iter().position(|(h, _)| self.menu_for.as_ref() == Some(&h.destination)),
        })
    }

    fn render_row(
        &self,
        i: usize,
        host: &Host,
        editing: Option<&Editor>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let hosts = self.hosts.read(cx);
        let (label, destination) = (host.label.clone(), host.destination.clone());
        let is_active = !destination.is_empty() && Some(&destination) == hosts.file.active.as_ref();
        let error = editing.and_then(|e| e.form.error(&hosts.file.hosts, cx));
        let invalid = editing.is_some_and(|e| e.form.problem(&hosts.file.hosts, cx).is_some());
        let check = hosts.checks.get(&destination).cloned();
        let install_step = hosts
            .installing
            .as_ref()
            .filter(|(d, _)| *d == destination)
            .map(|(_, s)| *s);
        let installing_any = hosts.installing.is_some();
        let work = match install_step {
            Some(step) => Some(domain::step_label(step).to_string()),
            None if is_active => hosts
                .work_label()
                .filter(|_| hosts.link(cx).is_some_and(|l| l.host.is_some())),
            None => None,
        };
        let can_install = check
            .as_ref()
            .is_some_and(|c| !c.ok && c.code.as_deref() == Some(NO_SERVER));
        let testing = hosts.testing.as_deref() == Some(destination.as_str());
        // `Hosts::test` runs one probe at a time, so no other row offers a dead Test.
        let testing_any = hosts.testing.is_some();
        let id = |part: &str| SharedString::from(format!("host-{part}:{destination}"));
        let base = div()
            .id(SharedString::from(format!("host-row:{i}")))
            .relative()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .rounded(zpx(6.0))
            .border_1()
            .pl(zpx(10.0))
            .pr(zpx(6.0))
            .py(zpx(4.0))
            .when(is_active, |el| {
                el.border_color(t.accent.opacity(0.3))
                    .bg(t.accent.opacity(0.1))
            })
            .when(!is_active, |el| {
                el.border_color(gpui::transparent_black())
                    .hover(move |s| s.bg(t.edge.opacity(0.4)))
            })
            .text_color(t.ink);
        let el = match editing {
            None => {
                let select = {
                    let hosts = self.hosts.clone();
                    let switch_dest = destination.clone();
                    let can = !destination.is_empty()
                        && !is_active
                        && !installing_any
                        && !self.breaks_a_rule(cx);
                    div()
                        .id(id("select"))
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .when(can, |el| {
                            el.cursor_pointer().on_click(move |_, _, cx| {
                                let dest = switch_dest.clone();
                                hosts.update(cx, |h, cx| h.request_switch(Some(dest), None, cx));
                            })
                        })
                        .child(
                            div()
                                .w(zpx(16.0))
                                .flex_none()
                                .text_color(t.accent)
                                .when(is_active, |el| el.child(icon(Key::Check, IconSize::Sm))),
                        )
                        .child(div().flex_none().truncate().typed(Type::Body).child(label))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(host.destination.clone()),
                        )
                        .map(|el| match (&work, &check) {
                            (Some(w), _) => el.child(work_status(w, cx)),
                            (None, Some(c)) if c.ok => el.child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(6.0))
                                    .child(dot(t.ok, 6.0))
                                    .child(
                                        div()
                                            .typed(Type::Ui)
                                            .text_color(t.ink_dim)
                                            .child("Answered"),
                                    ),
                            ),
                            (None, Some(c)) => el.child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(zpx(6.0))
                                    .child(dot(t.bad, 6.0))
                                    .child(
                                        div()
                                            .typed(Type::Ui)
                                            .text_color(t.bad)
                                            .child(c.short.clone()),
                                    ),
                            ),
                            _ => el,
                        })
                };
                let install = (can_install && install_step.is_none()).then(|| {
                    let (hosts, host) =
                        (self.hosts.clone(), to_host(&host.destination, &host.label));
                    tracked(
                        id("install"),
                        div()
                            .id(id("install"))
                            .relative()
                            .flex_none()
                            .px(zpx(4.0))
                            .py(zpx(2.0))
                            .rounded(zpx(3.0))
                            .typed(Type::Ui)
                            .text_color(t.accent)
                            .when(!installing_any, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
                                    .on_click(move |_, _, cx| {
                                        let host = host.clone();
                                        hosts.update(cx, |h, cx| h.install_on(host, cx));
                                    })
                            })
                            .child("Install"),
                    )
                });
                let test = {
                    let (hosts, host) =
                        (self.hosts.clone(), to_host(&host.destination, &host.label));
                    let enabled = !destination.is_empty() && !testing_any && !installing_any;
                    if testing {
                        div()
                            .size(zpx(24.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(spinner(cx))
                            .into_any_element()
                    } else {
                        icon_button(
                            id("test"),
                            Key::Prompt,
                            false,
                            enabled,
                            Box::new(move |_, _, cx| {
                                let host = host.clone();
                                hosts.update(cx, |h, cx| h.test(host, cx).detach());
                            }),
                            cx,
                        )
                    }
                };
                let more = icon_button(
                    id("more"),
                    Key::More,
                    false,
                    install_step.is_none(),
                    Box::new({
                        let (this, destination) = (cx.entity(), destination.clone());
                        move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.menu_for = Some(destination.clone())
                                    .filter(|d| this.menu_for.as_ref() != Some(d));
                                cx.notify();
                            })
                        }
                    }),
                    cx,
                );
                // A portal, as `Popover` is: the dialog's scroll area would clip it.
                let menu = (self.menu_for.as_ref() == Some(&destination)).then(|| {
                    hyprlayer_ui::popover::layer(
                        hyprlayer_ui::popover::Layer::Menu,
                        anchored()
                            .anchor(Anchor::TopRight)
                            .snap_to_window()
                            .child(self.render_menu(&destination, cx)),
                    )
                });
                let ghost = SharedString::from(host_name(host).to_string());
                let onto = destination.clone();
                base.child(tracked(id("select"), select))
                    .children(install)
                    .child(test)
                    .child(more)
                    .children(menu)
                    .on_drag(Dragged(destination.clone()), move |_, _, _, cx| {
                        cx.new(|_| DragGhost(ghost.clone()))
                    })
                    .drag_over::<Dragged>(move |s, _, _, _| s.border_color(t.accent.opacity(0.4)))
                    .on_drop(
                        cx.listener(move |this, d: &Dragged, _, cx| this.reorder(&d.0, &onto, cx)),
                    )
            }
            Some(Editor { form, .. }) => {
                let id_of = form.id();
                base.child(
                    div()
                        .w(zpx(144.0))
                        .flex_none()
                        .child(field(&form.label, false, false, cx).small()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(field(&form.destination, true, invalid, cx).small()),
                )
                .child(icon_button(
                    id("done"),
                    Key::Check,
                    false,
                    !invalid,
                    Box::new({
                        let this = cx.entity();
                        move |_, _, cx| this.update(cx, |this, cx| this.ask(id_of, Ask::Close, cx))
                    }),
                    cx,
                ))
                .child(icon_button(
                    id("cancel"),
                    Key::Close,
                    false,
                    true,
                    Box::new({
                        let this = cx.entity();
                        move |_, _, cx| this.update(cx, |this, cx| this.ask(id_of, Ask::Cancel, cx))
                    }),
                    cx,
                ))
            }
        };
        tracked(
            SharedString::from(format!("host-row:{destination}")),
            div().relative().child(el).children(error.map(|e| {
                tracked(
                    SharedString::from(format!("host-row-error:{i}")),
                    div()
                        .relative()
                        .mt(zpx(4.0))
                        .pl(zpx(4.0))
                        .typed(Type::Ui)
                        .text_color(t.bad)
                        .child(e),
                )
            })),
        )
        .into_any_element()
    }

    fn render_menu(&self, destination: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let item = |id: &'static str,
                    text: &'static str,
                    danger: bool,
                    cx: &mut Context<Self>,
                    f: fn(&mut Self, &str, &mut Window, &mut Context<Self>)| {
            let destination = destination.to_string();
            tracked(
                id,
                div()
                    .id(id)
                    .relative()
                    .px(zpx(10.0))
                    .py(zpx(6.0))
                    .rounded(zpx(3.0))
                    .typed(Type::Ui)
                    .cursor_pointer()
                    .text_color(if danger { t.bad_ink } else { t.ink })
                    .hover(move |s| s.bg(t.edge.opacity(0.5)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.menu_for = None;
                        f(this, &destination, window, cx);
                        cx.notify();
                    }))
                    .child(text),
            )
        };
        div()
            .mt(zpx(28.0))
            .min_w(zpx(144.0))
            .p(zpx(4.0))
            .rounded(zpx(5.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .shadow_md()
            .occlude()
            .child(item(
                "host-menu-edit",
                "Edit",
                false,
                cx,
                |this, destination, window, cx| this.start_edit(destination, window, cx),
            ))
            .child(item(
                "host-menu-remove",
                "Remove",
                true,
                cx,
                |this, destination, _, cx| this.remove(destination, cx),
            ))
            .into_any_element()
    }
}

impl Render for HostList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.menu_for.is_some() {
            hyprlayer_ui::popover::close_under_modal(&cx.entity(), |l, _| l.menu_for = None, cx);
        }
        let t = tokens(cx);
        let rows: Vec<AnyElement> = self
            .rows(cx)
            .iter()
            .enumerate()
            .map(|(i, (host, editing))| self.render_row(i, host, *editing, cx))
            .collect();
        let (add_error, can_add) = (self.add_error(cx), self.can_add(cx));
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(12.0))
            .pr(zpx(6.0))
            .border_1()
            .border_color(gpui::transparent_black())
            .child(label("Hosts", cx))
            .child(icon_button(
                "hosts-add",
                Key::Add,
                false,
                self.adding.is_none(),
                Box::new({
                    let this = cx.entity();
                    move |_, window, cx| this.update(cx, |this, cx| this.start_add(window, cx))
                }),
                cx,
            ));
        let adding = self.adding.as_ref().map(|editor| {
            let invalid = editor
                .problem(&self.hosts.read(cx).file.hosts, cx)
                .is_some();
            tracked(
                "hosts-adding",
                div()
                    .relative()
                    .p(zpx(6.0))
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(tracked(
                                "hosts-add-label",
                                div()
                                    .relative()
                                    .w(zpx(144.0))
                                    .flex_none()
                                    .child(field(&editor.label, false, false, cx).small()),
                            ))
                            .child(tracked(
                                "hosts-add-destination",
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_w_0()
                                    .child(field(&editor.destination, true, invalid, cx).small()),
                            ))
                            .child(icon_button(
                                "hosts-add-cancel",
                                Key::Close,
                                false,
                                true,
                                Box::new({
                                    let this = cx.entity();
                                    move |_, _, cx| {
                                        this.update(cx, |this, cx| {
                                            this.adding = None;
                                            cx.notify();
                                        })
                                    }
                                }),
                                cx,
                            ))
                            .child(icon_button(
                                "hosts-add-confirm",
                                Key::Add,
                                false,
                                can_add,
                                Box::new({
                                    let this = cx.entity();
                                    move |_, _, cx| this.update(cx, |this, cx| this.confirm_add(cx))
                                }),
                                cx,
                            )),
                    )
                    .children(add_error.map(|e| {
                        tracked(
                            "hosts-add-error",
                            div()
                                .relative()
                                .mt(zpx(4.0))
                                .pl(zpx(4.0))
                                .typed(Type::Ui)
                                .text_color(t.bad)
                                .child(e),
                        )
                    })),
            )
        });
        let empty = rows.is_empty() && self.adding.is_none();
        div()
            .flex()
            .flex_col()
            .child(header)
            .when(empty, |el| {
                el.child(
                    div()
                        .mt(zpx(4.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child("No hosts yet."),
                )
            })
            .when(!empty, |el| {
                el.child(
                    div()
                        .mt(zpx(6.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(2.0))
                        .children(rows)
                        .children(adding),
                )
            })
    }
}

/// `LocalServerList`: nothing when no other profile's server runs here.
pub fn local_servers(hosts: &Entity<Hosts>, cx: &App) -> Option<AnyElement> {
    let h = hosts.read(cx);
    if h.local_servers.is_empty() {
        return None;
    }
    let t = tokens(cx);
    let active = h
        .file
        .local_profile
        .clone()
        .filter(|_| h.file.active.is_none());
    let rows = h.local_servers.iter().map(|server| {
        let is_active = Some(&server.data_dir) == active.as_ref();
        let problem = server.error.as_ref().map(|e| e.message.clone());
        let id = SharedString::from(format!("local-server:{}", server.name));
        let (hosts, dir) = (hosts.clone(), server.data_dir.clone());
        let can = !is_active && problem.is_none();
        tracked(
            id.clone(),
            div()
                .id(id)
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .rounded(zpx(6.0))
                .border_1()
                .pl(zpx(10.0))
                .pr(zpx(6.0))
                .py(zpx(4.0))
                .when(is_active, |el| {
                    el.border_color(t.accent.opacity(0.3))
                        .bg(t.accent.opacity(0.1))
                })
                .when(!is_active, |el| {
                    el.border_color(gpui::transparent_black())
                        .hover(move |s| s.bg(t.edge.opacity(0.4)))
                })
                .when(can, |el| {
                    el.cursor_pointer().on_click(move |_, _, cx| {
                        let dir = dir.clone();
                        hosts.update(cx, |h, cx| h.request_switch(None, Some(dir), cx))
                    })
                })
                .child(
                    div()
                        .w(zpx(16.0))
                        .flex_none()
                        .text_color(t.accent)
                        .when(is_active, |el| el.child(icon(Key::Check, IconSize::Sm))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .child(domain::local_profile_label(std::path::Path::new(
                            &server.data_dir,
                        ))),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .child(dot(if problem.is_some() { t.bad } else { t.ok }, 6.0))
                        .child(
                            div()
                                .typed(Type::Ui)
                                .text_color(if problem.is_some() { t.bad } else { t.ink_dim })
                                .child(if problem.is_some() {
                                    "Version mismatch"
                                } else {
                                    "Running"
                                }),
                        ),
                ),
        )
    });
    Some(
        div()
            .flex()
            .flex_col()
            .child(label("On this machine", cx))
            .child(
                div()
                    .mt(zpx(6.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .children(rows),
            )
            .into_any_element(),
    )
}
