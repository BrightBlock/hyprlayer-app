//! `HostList.tsx`: the server dialog's hosts, edited in place, reordered by dragging, tested and
//! provisioned per row; and `LocalServerList`, other profiles' servers on this machine.

use gpui::Focusable as _;
use gpui_component::Sizable as _;
use hyprlayer_ui::scale::zpx;
use std::collections::{HashMap, VecDeque};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    anchored, deferred, div, Anchor, AnyElement, App, AppContext as _, Context, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::hosts::{Host, HostsFile};
use hyprlayer_ui::dot::dot;
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::domain::{self, to_host, validate_destination, validate_host_list, NO_SERVER};
use super::widgets::{field, icon_button, label, spinner, work_status};
use super::Hosts;

type Row = (String, String);

struct Editor {
    /// The row as it was saved when editing began, for Cancel.
    before: Row,
    label: Entity<InputState>,
    destination: Entity<InputState>,
    _subs: Vec<Subscription>,
}

/// A row being dragged to a new place.
#[derive(Clone)]
struct Dragged(usize);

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
    /// `(label, destination)` as edited; the file it was read from, to notice outside writes.
    draft: Vec<Row>,
    sent: HostsFile,
    /// Writes this list has sent whose `Hosts::save` has not settled yet, so their notify does not
    /// look like an outside edit and wipe an open editor.
    pending_saves: VecDeque<HostsFile>,
    editing: HashMap<usize, Editor>,
    adding: Option<Editor>,
    menu_for: Option<usize>,
    #[cfg(test)]
    editor_builds: usize,
}

fn rows(file: &HostsFile) -> Vec<Row> {
    file.hosts
        .iter()
        .map(|h| (h.label.clone(), h.destination.clone()))
        .collect()
}

impl HostList {
    pub fn new(hosts: Entity<Hosts>, cx: &mut Context<Self>) -> Self {
        let sent = hosts.read(cx).file.clone();
        cx.observe(&hosts, |this, hosts, cx| {
            let file = hosts.read(cx).file.clone();
            if file != this.sent && !this.pending_saves.contains(&file) {
                this.draft = rows(&file);
                this.sent = file;
                this.editing.clear();
            }
            cx.notify();
        })
        .detach();
        Self {
            draft: rows(&sent),
            sent,
            pending_saves: VecDeque::new(),
            hosts,
            editing: HashMap::new(),
            adding: None,
            menu_for: None,
            #[cfg(test)]
            editor_builds: 0,
        }
    }

    fn start_edit(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((label, destination)) = self.draft.get(i).cloned() else {
            return;
        };
        let editor = self.editor(&label, &destination, Some(i), window, cx);
        self.editing.insert(i, editor);
        #[cfg(test)]
        {
            self.editor_builds += 1;
        }
        cx.notify();
    }

    fn start_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = Some(self.editor("", "", None, window, cx));
        #[cfg(test)]
        {
            self.editor_builds += 1;
        }
        cx.notify();
    }

    fn active(&self) -> Option<String> {
        self.sent.active.clone()
    }

    fn build(&self, rows: &[Row], active: Option<&str>) -> Option<HostsFile> {
        validate_host_list(rows).is_empty().then(|| {
            let hosts: Vec<Host> = rows.iter().map(|(l, d)| to_host(d, l)).collect();
            let active = active
                .filter(|a| hosts.iter().any(|h| h.destination == *a))
                .map(str::to_string);
            HostsFile {
                local_profile: self.sent.local_profile.clone().filter(|_| active.is_none()),
                hosts,
                active,
            }
        })
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        if !self.hosts.read(cx).is_loaded() {
            return;
        }
        let Some(file) = self.build(&self.draft, self.active().as_deref()) else {
            return;
        };
        if self.pending_saves.back().unwrap_or(&self.sent) == &file {
            return;
        }
        // Only a write that landed is what the list now shows; a failed one keeps the draft.
        self.pending_saves.push_back(file.clone());
        let save = self.hosts.update(cx, |h, cx| h.save(file.clone(), cx));
        cx.spawn(async move |this, cx| {
            let ok = save.await;
            let _ = this.update(cx, |this, cx| {
                this.pending_saves.pop_front();
                if ok {
                    this.sent = file;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn editor(
        &self,
        label: &str,
        destination: &str,
        row: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Editor {
        let label_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Devbox")
                .default_value(label.to_string())
        });
        let dest_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("you@devbox.local")
                .default_value(destination.to_string())
        });
        let subs = [&label_input, &dest_input]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(
                    input,
                    window,
                    move |this, _, event: &InputEvent, window, cx| match (event, row) {
                        (InputEvent::Change, Some(i)) => this.sync(i, cx),
                        (InputEvent::PressEnter { .. }, Some(i)) => this.done(i, cx),
                        (InputEvent::PressEnter { .. }, None) => this.confirm_add(window, cx),
                        (InputEvent::Blur, Some(_)) => this.commit(cx),
                        _ => cx.notify(),
                    },
                )
            })
            .collect();
        label_input.read(cx).focus_handle(cx).focus(window, cx);
        Editor {
            before: (label.to_string(), destination.to_string()),
            label: label_input,
            destination: dest_input,
            _subs: subs,
        }
    }

    fn sync(&mut self, i: usize, cx: &mut Context<Self>) {
        if let (Some(editor), Some(row)) = (self.editing.get(&i), self.draft.get_mut(i)) {
            row.0 = editor.label.read(cx).value().to_string();
            row.1 = editor.destination.read(cx).value().to_string();
        }
        cx.notify();
    }

    fn done(&mut self, i: usize, cx: &mut Context<Self>) {
        self.commit(cx);
        if !validate_host_list(&self.draft).contains_key(&i) {
            self.editing.remove(&i);
        }
        cx.notify();
    }

    /// Puts back the row as editing found it, so a blanked field cannot trap the list. A click
    /// on Cancel blurs the field first, which commits, so this writes the old row back.
    fn cancel_edit(&mut self, i: usize, cx: &mut Context<Self>) {
        if let (Some(editor), Some(row)) = (self.editing.remove(&i), self.draft.get_mut(i)) {
            *row = editor.before;
        }
        self.commit(cx);
        cx.notify();
    }

    fn remove(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.draft.len() {
            self.draft.remove(i);
        }
        self.editing.clear();
        self.commit(cx);
        cx.notify();
    }

    fn reorder(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from == to || to >= self.draft.len() || from >= self.draft.len() {
            return;
        }
        let row = self.draft.remove(from);
        self.draft.insert(to, row);
        self.editing.clear();
        self.commit(cx);
        cx.notify();
    }

    fn add_problem(&self, cx: &App) -> Option<String> {
        let editor = self.adding.as_ref()?;
        let destination = editor.destination.read(cx).value().trim().to_string();
        match validate_destination(&destination) {
            Some(why) => Some(format!("Destination {why}.")),
            None => (!destination.is_empty()
                && self.draft.iter().any(|(_, d)| d.trim() == destination))
            .then(|| "Another host already uses this destination.".to_string()),
        }
    }

    fn confirm_add(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.adding else {
            return;
        };
        let destination = editor.destination.read(cx).value().trim().to_string();
        if destination.is_empty() || self.add_problem(cx).is_some() {
            return;
        }
        let label = editor.label.read(cx).value().to_string();
        let host = to_host(&destination, &label);
        self.draft.push((host.label, host.destination));
        self.adding = None;
        self.commit(cx);
        cx.notify();
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "draft": self.draft.iter().map(|(l, d)| json!({ "label": l, "destination": d })).collect::<Vec<_>>(),
            "editing": self.editing.keys().collect::<Vec<_>>(),
            "adding": self.adding.is_some(),
            "addError": self.add_problem(cx),
            "rowErrors": validate_host_list(&self.draft).into_iter().filter(|(i, _)| self.editing.contains_key(i)).map(|(i, e)| json!({ "row": i, "error": e })).collect::<Vec<_>>(),
            "menu": self.menu_for,
        })
    }

    fn render_row(
        &self,
        i: usize,
        row: &Row,
        errors: &HashMap<usize, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let hosts = self.hosts.read(cx);
        let (label, destination) = (row.0.clone(), row.1.trim().to_string());
        let name = Some(row.0.trim())
            .filter(|l| !l.is_empty())
            .unwrap_or("host")
            .to_string();
        let is_active =
            !destination.is_empty() && Some(destination.as_str()) == self.sent.active.as_deref();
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
        let editing = self.editing.get(&i);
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
                    let file = self.build(&self.draft, Some(&destination));
                    let can = !destination.is_empty() && !is_active && !installing_any;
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
                                if let Some(file) = file.clone() {
                                    hosts.update(cx, |h, cx| h.request_switch(file, cx));
                                }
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
                                .child(row.1.clone()),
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
                    let (hosts, host) = (self.hosts.clone(), to_host(&row.1, &row.0));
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
                    let (hosts, host) = (self.hosts.clone(), to_host(&row.1, &row.0));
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
                        let this = cx.entity();
                        move |_, _, cx| {
                            this.update(cx, |this, cx| {
                                this.menu_for = (this.menu_for != Some(i)).then_some(i);
                                cx.notify();
                            })
                        }
                    }),
                    cx,
                );
                // A portal, as `Popover` is: the dialog's scroll area would clip it.
                let menu = (self.menu_for == Some(i)).then(|| {
                    deferred(
                        anchored()
                            .anchor(Anchor::TopRight)
                            .snap_to_window()
                            .child(self.render_menu(i, cx)),
                    )
                    .with_priority(40)
                });
                let dragged = name.clone();
                base.child(tracked(id("select"), select))
                    .children(install)
                    .child(test)
                    .child(more)
                    .children(menu)
                    .on_drag(Dragged(i), move |_, _, _, cx| {
                        cx.new(|_| DragGhost(dragged.clone().into()))
                    })
                    .drag_over::<Dragged>(move |s, _, _, _| s.border_color(t.accent.opacity(0.4)))
                    .on_drop(cx.listener(move |this, d: &Dragged, _, cx| this.reorder(d.0, i, cx)))
            }
            Some(editor) => {
                let error = errors.get(&i);
                base.child(
                    div()
                        .w(zpx(144.0))
                        .flex_none()
                        .child(field(&editor.label, false, false, cx).small()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(field(&editor.destination, true, error.is_some(), cx).small()),
                )
                .child(icon_button(
                    id("done"),
                    Key::Check,
                    false,
                    error.is_none(),
                    Box::new({
                        let this = cx.entity();
                        move |_, _, cx| this.update(cx, |this, cx| this.done(i, cx))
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
                        move |_, _, cx| this.update(cx, |this, cx| this.cancel_edit(i, cx))
                    }),
                    cx,
                ))
            }
        };
        let error = editing.and(errors.get(&i)).cloned();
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

    fn render_menu(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let item = |id: &'static str,
                    text: &'static str,
                    danger: bool,
                    cx: &mut Context<Self>,
                    f: fn(&mut Self, usize, &mut Window, &mut Context<Self>)| {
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
                        f(this, i, window, cx);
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
                |this, i, window, cx| this.start_edit(i, window, cx),
            ))
            .child(item(
                "host-menu-remove",
                "Remove",
                true,
                cx,
                |this, i, _, cx| this.remove(i, cx),
            ))
            .into_any_element()
    }
}

impl Render for HostList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let errors = validate_host_list(&self.draft);
        let draft = self.draft.clone();
        let rows: Vec<AnyElement> = draft
            .iter()
            .enumerate()
            .map(|(i, row)| self.render_row(i, row, &errors, cx))
            .collect();
        let add_error = self.add_problem(cx);
        let can_add = self
            .adding
            .as_ref()
            .is_some_and(|e| !e.destination.read(cx).value().trim().is_empty())
            && add_error.is_none();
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
                    move |_, window, cx| {
                        this.update(cx, |this, cx| this.start_add(window, cx))
                    }
                }),
                cx,
            ));
        let adding =
            self.adding.as_ref().map(|editor| {
                let invalid = add_error.is_some();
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
                                    div().relative().flex_1().min_w_0().child(
                                        field(&editor.destination, true, invalid, cx).small(),
                                    ),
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
                                        move |_, window, cx| {
                                            this.update(cx, |this, cx| this.confirm_add(window, cx))
                                        }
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
        let empty = draft.is_empty() && self.adding.is_none();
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
                        hosts.update(cx, |h, cx| {
                            let file = HostsFile {
                                active: None,
                                local_profile: Some(dir.clone()),
                                ..h.file.clone()
                            };
                            h.request_switch(file, cx)
                        })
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
                        .child(server.name.clone()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{self, ThemeMode};
    use crate::config::Config;
    use crate::connection::Connection;
    use crate::io::Io;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme;

    #[gpui::test]
    fn host_list_editors_created_in_handlers_not_render(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("hl-host-list-test-{}", std::process::id()));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look = appearance::look(ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
        });
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let hosts = cx.new(|cx| Hosts::new(connection, io, cx));

        let (list, vcx) = cx.add_window_view(|_, cx| HostList::new(hosts.clone(), cx));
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
        assert_eq!(list.read_with(vcx, |l, _| l.editor_builds), 0);

        vcx.update(|window, cx| {
            list.update(cx, |l, cx| {
                l.start_edit(0, window, cx);
                l.start_add(window, cx);
            });
        });
        assert_eq!(list.read_with(vcx, |l, _| l.editor_builds), 2);
        assert!(list.read_with(vcx, |l, _| l.editing.contains_key(&0)));
        assert!(list.read_with(vcx, |l, _| l.adding.is_some()));

        for _ in 0..4 {
            vcx.refresh().unwrap();
        }
        assert_eq!(
            list.read_with(vcx, |l, _| l.editor_builds),
            2,
            "rendering HostList must not create editor inputs"
        );
    }
}
