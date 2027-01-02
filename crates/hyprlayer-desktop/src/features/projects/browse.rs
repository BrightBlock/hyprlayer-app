//! `ServerPicker`: Browse for a remote host, listing its folders with `browse_directory`. The text
//! after the last separator filters the listed folder; only the part before it is a read.

use std::rc::Rc;
use std::sync::Arc;

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, ElementId, Entity, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, WeakEntity, Window,
    div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::projects::{DirBrowseEntry, DirListing};
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::rows::{self, Tier, row};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use crate::connection::{Connection, Notice};
use crate::error::UiError;
use crate::io::Io;
use crate::navigation::Navigation;

/// Eight compact rows; the list scrolls rather than growing the dialog.
const LIST_H: f32 = 248.0;
const MAX_ROWS: usize = 200;
/// Past this the input scrolls its text, which would strand the completion overlay.
const GHOST_MAX: usize = 56;

pub type Pick = Rc<dyn Fn(String, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickKind {
    Folder,
    File,
}

/// Last `/` or `\`, so a Windows server's paths split too.
fn last_sep(value: &str) -> Option<usize> {
    value.rfind(['/', '\\'])
}

fn sep_of(path: &str) -> &'static str {
    if path.contains('\\') && !path.contains('/') {
        "\\"
    } else {
        "/"
    }
}

/// The folder `value` lists, and the filter after it.
fn split(value: &str) -> (Option<String>, &str) {
    match last_sep(value) {
        Some(cut) => {
            let dir = &value[..cut];
            let dir = if dir.is_empty() { sep_of(value) } else { dir };
            (Some(dir.to_string()), &value[cut + 1..])
        }
        None => (None, value),
    }
}

struct Picker {
    kind: PickKind,
    connection: Entity<Connection>,
    io: Io,
    input: Entity<InputState>,
    /// The folder asked for, and what came back for it.
    asked: Option<Option<String>>,
    listed: Option<(Option<String>, DirListing)>,
    error: Option<UiError>,
    dotfiles: bool,
    nav: WeakEntity<Navigation>,
    pick: Pick,
    seq: u64,
    _subs: Vec<Subscription>,
}

/// The listing's rows as the field filters them.
struct View<'a> {
    total: usize,
    entries: Vec<&'a DirBrowseEntry>,
    matches: Vec<&'a DirBrowseEntry>,
    lead: Option<&'a DirBrowseEntry>,
    chosen: Option<String>,
}

impl Picker {
    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn view<'a>(&'a self, value: &str) -> View<'a> {
        let (dir, segment) = split(value);
        let needle = segment.to_lowercase();
        let listing = self.listed.as_ref().map(|(_, l)| l);
        let entries: Vec<&DirBrowseEntry> = listing
            .map(|l| {
                l.entries
                    .iter()
                    .filter(|e| self.dotfiles || !e.name.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        let matches: Vec<&DirBrowseEntry> = entries
            .iter()
            .copied()
            .filter(|e| e.name.to_lowercase().contains(&needle))
            .collect();
        let lead = (!segment.is_empty())
            .then(|| {
                matches
                    .iter()
                    .copied()
                    .find(|e| e.name.to_lowercase().starts_with(&needle))
            })
            .flatten();
        let exact = (!segment.is_empty())
            .then(|| {
                matches.iter().find(|e| {
                    let kind_ok = match self.kind {
                        PickKind::Folder => e.is_dir,
                        PickKind::File => !e.is_dir,
                    };
                    kind_ok && e.name == segment
                })
            })
            .flatten();
        let current = self.error.is_none()
            && self
                .listed
                .as_ref()
                .is_some_and(|(asked, l)| *asked == dir || Some(l.path.as_str()) == dir.as_deref());
        let chosen = current
            .then(|| match self.kind {
                PickKind::Folder => {
                    exact.map_or_else(|| listing.map(|l| l.path.clone()), |e| Some(e.path.clone()))
                }
                PickKind::File => exact.map(|e| e.path.clone()),
            })
            .flatten();
        View {
            total: listing.map_or(0, |l| l.entries.len()),
            entries,
            matches,
            lead,
            chosen,
        }
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.value(cx);
        let dir = if value.is_empty() {
            None
        } else {
            split(&value).0
        };
        if self.asked.as_ref() == Some(&dir) {
            cx.notify();
            return;
        }
        self.asked = Some(dir.clone());
        self.seq += 1;
        let seq = self.seq;
        let asked = dir.clone();
        let landed = self.connection.read(cx).client().map(|c: Arc<RpcClient>| {
            self.io
                .spawn(async move { c.browse_directory(asked).await.map_err(UiError::from) })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match landed {
                Some(landed) => landed.await.unwrap_or_else(|_| Err(UiError::cancelled())),
                None => Err(UiError::disconnected()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.seq != seq || this.asked.as_ref() != Some(&dir) {
                    return;
                }
                match result {
                    Ok(listing) => {
                        // First open: adopt the server's home so the field shows where it is.
                        if this.value(cx).is_empty() {
                            let home = format!("{}{}", listing.path, sep_of(&listing.path));
                            this.input.update(cx, |i, cx| i.set_value(home, window, cx));
                        }
                        this.listed = Some((dir, listing));
                        this.error = None;
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |i, cx| i.set_value(value, window, cx));
        self.follow(window, cx);
    }

    fn descend(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set(format!("{path}{}", sep_of(path)), window, cx);
    }

    fn up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.listed.as_ref().and_then(|(_, l)| l.parent.clone());
        if let Some(up) = parent {
            let sep = sep_of(&up);
            let value = if up.ends_with(sep) {
                up
            } else {
                format!("{up}{sep}")
            };
            self.set(value, window, cx);
        }
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.value(cx);
        if let Some(chosen) = self.view(&value).chosen {
            window.close_dialog(cx);
            (self.pick)(chosen, window, cx);
        }
    }

    fn on_enter(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        if secondary {
            return self.choose(window, cx);
        }
        let value = self.value(cx);
        let view = self.view(&value);
        if let Some(path) = view.lead.filter(|e| e.is_dir).map(|e| e.path.clone()) {
            self.descend(&path, window, cx);
            return;
        }
        if self.kind == PickKind::File {
            if view.chosen.is_some() {
                self.choose(window, cx);
            } else if let Some(path) = view.lead.map(|e| e.path.clone()) {
                self.set(path, window, cx);
            }
        }
    }

    fn toggle_dotfiles(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.dotfiles = !self.dotfiles;
        let shown = self.dotfiles;
        let _ = self.nav.update(cx, |nav, _| {
            nav.state.show_dot_files = shown;
            nav.save();
        });
        cx.notify();
    }

    fn complete(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "tab" || event.keystroke.modifiers.modified() {
            return;
        }
        let value = self.value(cx);
        let (_, segment) = split(&value);
        let rest = self
            .view(&value)
            .lead
            .and_then(|e| e.name.get(segment.len()..).map(str::to_string));
        if let Some(rest) = rest {
            cx.stop_propagation();
            window.prevent_default();
            self.set(format!("{value}{rest}"), window, cx);
        }
    }
}

/// Marks the run that matched the filter, so why a row survived it is visible.
fn hit(name: &str, needle: &str, cx: &App) -> StyledText {
    let at = (!needle.is_empty())
        .then(|| name.to_lowercase().find(&needle.to_lowercase()))
        .flatten()
        .filter(|at| name.is_char_boundary(*at) && name.is_char_boundary(at + needle.len()));
    let text = StyledText::new(name.to_string());
    match at {
        Some(at) => text.with_highlights([(
            at..at + needle.len(),
            HighlightStyle {
                color: Some(tokens(cx).accent),
                font_weight: Some(FontWeight::MEDIUM),
                ..HighlightStyle::default()
            },
        )]),
        None => text,
    }
}

fn small(button: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    button
        .h(zpx(26.0))
        .px(zpx(8.0))
        .typed(Type::Ui)
        .font_weight(FontWeight::MEDIUM)
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let value = self.value(cx);
        let (_, segment) = split(&value);
        let view = self.view(&value);
        let ghost = view
            .lead
            .filter(|_| value.chars().count() <= GHOST_MAX)
            .and_then(|e| e.name.get(segment.len()..))
            .filter(|rest| !rest.is_empty())
            .map(|rest| ghost(rest, value.chars().count(), window, cx));
        let parent = self.listed.as_ref().and_then(|(_, l)| l.parent.clone());
        let on = |f: fn(&mut Picker, &mut Window, &mut Context<Picker>)| {
            let this = this.clone();
            hyprlayer_ui::button::click(move |window, cx| {
                let _ = this.update(cx, |p, cx| f(p, window, cx));
            })
        };
        let toolbar = div()
            .mb(zpx(8.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .child(
                small(hyprlayer_ui::button::ghost_button(
                    "browse-up",
                    "Up",
                    parent.is_none(),
                    on(Picker::up),
                    cx,
                ))
                .tooltip(move |window, cx| {
                    let tip = parent
                        .as_ref()
                        .map_or_else(|| "Already at the top".into(), |p| format!("Up to {p}"));
                    Tooltip::new(tip).build(window, cx)
                }),
            )
            .child(tracked(
                "browse-path",
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(Picker::complete))
                    .child(hyprlayer_ui::field::meta_input(&self.input, window, cx))
                    .children(ghost),
            ))
            .child({
                let tip = if self.dotfiles {
                    "Hide dot files"
                } else {
                    "Show dot files"
                };
                small(hyprlayer_ui::button::ghost_button(
                    "browse-dotfiles",
                    if self.dotfiles {
                        "Hide dotfiles"
                    } else {
                        "Dotfiles"
                    },
                    false,
                    on(Picker::toggle_dotfiles),
                    cx,
                ))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
            });
        let error = self
            .error
            .as_ref()
            .map(|e| crate::error::error_note("browse-error", e, None, cx));
        let list: AnyElement = if self.listed.is_none() && self.error.is_none() {
            div()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .px(zpx(4.0))
                .py(zpx(8.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(
                    div()
                        .text_color(t.ink_dim)
                        .child(icon(Key::Loading, IconSize::Xs)),
                )
                .child("Loading…")
                .into_any_element()
        } else {
            let empty = view.matches.is_empty().then(|| {
                div()
                    .px(zpx(4.0))
                    .py(zpx(8.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(if segment.is_empty() {
                        "This folder is empty.".to_string()
                    } else {
                        format!("Nothing here matches “{segment}”.")
                    })
            });
            let rows = view.matches.iter().take(MAX_ROWS).map(|entry| {
                let id: SharedString = format!("browse:{}", entry.name).into();
                let name = hit(&entry.name, segment, cx);
                if entry.is_dir {
                    let path = entry.path.clone();
                    let this = this.clone();
                    tracked(
                        id.clone(),
                        row(ElementId::Name(id), Tier::Compact, cx)
                            .w_full()
                            .gap(zpx(8.0))
                            .px(zpx(8.0))
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |p, cx| p.descend(&path, window, cx));
                            })
                            .child(
                                div()
                                    .text_color(t.ink_dim)
                                    .child(icon(Key::Folder, IconSize::Xs)),
                            )
                            .child(div().min_w_0().flex_1().truncate().child(name))
                            .when(entry.is_repo, |el| el.child(badge("repo", Tone::Dim, cx))),
                    )
                    .into_any_element()
                } else if self.kind == PickKind::File {
                    let path = entry.path.clone();
                    let selected = view.chosen.as_deref() == Some(entry.path.as_str());
                    let this = this.clone();
                    tracked(
                        id.clone(),
                        row(ElementId::Name(id), Tier::Compact, cx)
                            .w_full()
                            .gap(zpx(8.0))
                            .px(zpx(8.0))
                            .typed(Type::Meta)
                            .text_color(t.ink)
                            .when(selected, |el| rows::chosen(el, &t))
                            .on_click(move |_, window, cx| {
                                let _ = this.update(cx, |p, cx| p.set(path.clone(), window, cx));
                            })
                            .child(
                                div()
                                    .text_color(t.ink_dim)
                                    .child(icon(Key::Doc, IconSize::Xs)),
                            )
                            .child(div().min_w_0().flex_1().truncate().child(name)),
                    )
                    .into_any_element()
                } else {
                    tracked(
                        id,
                        div()
                            .relative()
                            .h(Tier::Compact.height())
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(zpx(8.0))
                            .px(zpx(8.0))
                            .typed(Type::Meta)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child(icon(Key::Doc, IconSize::Xs))
                            .child(div().min_w_0().flex_1().truncate().child(name)),
                    )
                    .into_any_element()
                }
            });
            let overflow = view.matches.len().saturating_sub(MAX_ROWS);
            div()
                .id("browse-list")
                .h(zpx(LIST_H))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(zpx(2.0))
                .children(empty)
                .children(rows)
                .when(overflow > 0, |el| {
                    el.child(
                        div()
                            .px(zpx(4.0))
                            .py(zpx(8.0))
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child(format!("{overflow} more — keep typing to narrow.")),
                    )
                })
                .into_any_element()
        };
        // With the title's 8px gap, `Dialog`'s `py-3` header over its `p-4` body.
        tracked(
            "browse",
            div()
                .relative()
                .w_full()
                .pt(zpx(20.0))
                .flex()
                .flex_col()
                .child(toolbar)
                .children(error)
                .child(list),
        )
    }
}

/// The rest of the lead's name, laid over the input after the typed text (`1ch` per character).
fn ghost(rest: &str, typed: usize, window: &Window, cx: &App) -> Div {
    let t = tokens(cx);
    let text = window.text_system();
    let font = text.resolve_font(&gpui::font(Type::Meta.spec().family));
    let ch = text
        .advance(font, Type::Meta.size().to_pixels(window.rem_size()), '0')
        .map_or(gpui::px(0.0), |s| s.width);
    tracked(
        "browse-ghost",
        div()
            .absolute()
            .top(zpx(7.0))
            .left(zpx(11.0).to_pixels(window.rem_size()) + ch * typed as f32)
            .whitespace_nowrap()
            .bg(t.accent.opacity(0.35))
            .typed(Type::Meta)
            .text_color(t.ink)
            .child(rest.to_string()),
    )
}

/// Opens over the dialog that asked; `pick` gets the chosen folder.
pub fn open(
    title: &'static str,
    start: Option<String>,
    nav: Entity<Navigation>,
    pick: Pick,
    window: &mut Window,
    cx: &mut App,
) {
    open_kind(PickKind::Folder, title.into(), start, nav, pick, window, cx);
}

pub fn open_file(
    title: impl Into<SharedString>,
    start: Option<String>,
    nav: Entity<Navigation>,
    pick: Pick,
    window: &mut Window,
    cx: &mut App,
) {
    open_kind(PickKind::File, title.into(), start, nav, pick, window, cx);
}

fn open_kind(
    kind: PickKind,
    title: SharedString,
    start: Option<String>,
    nav: Entity<Navigation>,
    pick: Pick,
    window: &mut Window,
    cx: &mut App,
) {
    let (connection, io, dotfiles) = {
        let n = nav.read(cx);
        (n.connection.clone(), n.io.clone(), n.state.show_dot_files)
    };
    let nav = nav.downgrade();
    let picker = cx.new(|cx| {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Type a path, or a name to filter this folder")
                .default_value(start.unwrap_or_default())
        });
        let subs = vec![
            cx.subscribe_in(
                &input,
                window,
                |p: &mut Picker, _, e: &InputEvent, window, cx| match e {
                    InputEvent::Change => p.follow(window, cx),
                    InputEvent::PressEnter { secondary, .. } => p.on_enter(*secondary, window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &connection,
                window,
                |p: &mut Picker, _, notice: &Notice, window, cx| {
                    let current_dir = {
                        let v = p.value(cx);
                        if v.is_empty() { None } else { split(&v).0 }
                    };
                    let stale = p.listed.as_ref().is_none_or(|(asked, l)| {
                        *asked != current_dir && Some(l.path.as_str()) != current_dir.as_deref()
                    });
                    match notice {
                        Notice::Connected | Notice::EventsMissed => {
                            if p.error.is_some() || stale {
                                p.asked = None;
                                p.follow(window, cx);
                            }
                        }
                        Notice::Lost => {
                            p.seq += 1;
                            if stale {
                                p.asked = None;
                                p.error = Some(UiError::disconnected());
                                cx.notify();
                            }
                        }
                        Notice::Runtime(_) => {}
                    }
                },
            ),
        ];
        let mut picker = Picker {
            kind,
            connection,
            io,
            input,
            asked: None,
            listed: None,
            error: None,
            dotfiles,
            nav,
            pick,
            seq: 0,
            _subs: subs,
        };
        picker.follow(window, cx);
        picker
    });
    let choose_label = match kind {
        PickKind::Folder => "Choose this folder",
        PickKind::File => "Choose this file",
    };
    let first = Rc::new(std::cell::Cell::new(true));
    hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
        let t = tokens(cx);
        if first.replace(false) {
            let handle = picker.read(cx).input.read(cx).focus_handle(cx);
            handle.focus(window, cx);
        }
        let (count, chosen) = {
            let p = picker.read(cx);
            let value = p.value(cx);
            let view = p.view(&value);
            let hidden = view.total - view.entries.len();
            let count = format!(
                "{} of {}{}{}",
                view.matches.len(),
                view.total,
                if hidden > 0 {
                    format!(" · {hidden} hidden")
                } else {
                    String::new()
                },
                if view.lead.is_some() {
                    " · Tab completes"
                } else {
                    ""
                },
            );
            (count, view.chosen.is_some())
        };
        let choose = {
            let picker = picker.clone();
            hyprlayer_ui::button::click(move |window, cx| {
                picker.update(cx, |p, cx| p.choose(window, cx))
            })
        };
        // `Dialog`'s centered panel: a `py-3` header and footer around the body.
        sized(dialog, Size::Lg, window)
            .centered()
            .close_button(false)
            .bg(t.panel)
            .rounded(zpx(5.0))
            .pt(zpx(12.0))
            .pb(zpx(12.0))
            .title(tracked(
                "browse-title",
                hyprlayer_ui::dialog::title(title.clone()).relative(),
            ))
            .child(picker.clone())
            .footer(
                div()
                    .w_full()
                    .pt(zpx(16.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(zpx(12.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child(count),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(zpx(8.0))
                            .child(hyprlayer_ui::button::ghost_button(
                                "browse-cancel",
                                "Cancel",
                                false,
                                hyprlayer_ui::button::click(|window, cx| window.close_dialog(cx)),
                                cx,
                            ))
                            .child(hyprlayer_ui::button::primary_button(
                                "browse-choose",
                                choose_label,
                                !chosen,
                                false,
                                choose,
                                cx,
                            )),
                    ),
            )
    });
}
