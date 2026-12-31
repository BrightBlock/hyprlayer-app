//! `DocProperties`, `propertyControls` and `RawFrontmatter`: each schema field edits through the
//! control `CONTROLS` names for it.

use std::collections::HashMap;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div,
};
use gpui_component::Sizable as _;
use hyprlayer_core::docs::vocab::{DocScope, DocStatus, DocType};
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::button::{Look, Scale, web_button};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::detail::DocDetail;
use super::draft::{Field, FmEdit, Value};
use super::model::harness_label;
use crate::navigation::Route;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Vocab {
    Type,
    Status,
    Scope,
}

impl Vocab {
    fn values(self) -> Vec<&'static str> {
        match self {
            Vocab::Type => DocType::ALL.iter().map(|t| t.as_str()).collect(),
            Vocab::Status => DocStatus::ALL.iter().map(|s| s.as_str()).collect(),
            Vocab::Scope => DocScope::ALL.iter().map(|s| s.as_str()).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Text,
    Choice(Vocab),
    Date,
    Ticket,
    Author,
    Tags,
    Related,
}

/// The rows in `SCHEMA_KEYS` order, each with its label and control.
const CONTROLS: [(Field, &str, Control); 10] = [
    (Field::Title, "Title", Control::Text),
    (Field::Type, "Type", Control::Choice(Vocab::Type)),
    (Field::Date, "Date", Control::Date),
    (Field::Status, "Status", Control::Choice(Vocab::Status)),
    (Field::Ticket, "Ticket", Control::Ticket),
    (Field::Project, "Project", Control::Text),
    (Field::Scope, "Scope", Control::Choice(Vocab::Scope)),
    (Field::Tags, "Tags", Control::Tags),
    (Field::Author, "Author", Control::Author),
    (Field::Related, "Related", Control::Related),
];

/// The property inputs, made on first sight from the field's value; typing writes it back.
#[derive(Default)]
pub(super) struct Props {
    /// Each input with the placeholder it was last given.
    inputs: HashMap<Field, (Entity<InputState>, Option<String>)>,
    /// The tag being typed, while "+ tag" is open.
    tag: Option<(Entity<InputState>, Subscription)>,
    raw: Option<(Entity<TextareaState>, Subscription)>,
    ticket_editing: bool,
    menu: Option<Field>,
    subs: Vec<Subscription>,
}

fn id(field: Field) -> String {
    format!("fm-{}", field.key())
}

/// `CONTROL`: blends into the rail until hovered or focused.
fn control(key: impl Into<SharedString>, t: Tokens) -> Stateful<Div> {
    div()
        .id(key.into())
        .relative()
        .h(zpx(28.0))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .px(zpx(8.0))
        .rounded(zpx(3.0))
        .border_1()
        .border_color(gpui::transparent_black())
        .typed(Type::Body)
        .text_color(t.ink)
        .hover(move |s| s.border_color(t.edge).bg(t.panel))
}

fn date_shaped(v: &str) -> bool {
    v.is_empty()
        || (v.len() == 10
            && v.char_indices().all(|(i, c)| {
                if i == 4 || i == 7 {
                    c == '-'
                } else {
                    c.is_ascii_digit()
                }
            }))
}

/// `initialsOf`: each word's first letter, two at most; `DocAvatar`'s `initials` splits differently.
fn initials_of(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}

fn url_shaped(v: &str) -> bool {
    let lower = v.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

impl DocDetail {
    /// Inputs follow the draft after it resets: a reload, a save, or leaving the raw block.
    pub(super) fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let values: Vec<(Entity<InputState>, String)> = self
            .props
            .inputs
            .iter()
            .map(|(f, (input, _))| (input.clone(), self.field(*f, cx).str().to_string()))
            .collect();
        for (input, value) in values {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        if matches!(self.fm, FmEdit::Fields(_)) {
            self.props.raw = None;
        }
        self.props.tag = None;
        self.props.ticket_editing = false;
        self.props.menu = None;
    }

    fn input(
        &mut self,
        field: Field,
        placeholder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((input, shown)) = self.props.inputs.get(&field).cloned() {
            if shown != placeholder {
                let p = placeholder.clone().unwrap_or_default();
                input.update(cx, |s, cx| s.set_placeholder(p, window, cx));
                self.props
                    .inputs
                    .insert(field, (input.clone(), placeholder));
            }
            return input;
        }
        let value = self.field(field, cx).str().to_string();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder.clone().unwrap_or_default())
                .default_value(value)
        });
        self.props.subs.push(cx.subscribe_in(
            &input,
            window,
            move |this, input, e: &InputEvent, _, cx| match e {
                InputEvent::Change => {
                    let v = input.read(cx).value().to_string();
                    this.set_field(field, Value::Str(v), cx);
                }
                InputEvent::Blur if field == Field::Ticket => {
                    this.props.ticket_editing = false;
                    cx.notify();
                }
                _ => {}
            },
        ));
        self.props
            .inputs
            .insert(field, (input.clone(), placeholder));
        input
    }

    fn text_input(
        &mut self,
        field: Field,
        mono: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let placeholder = self.head(cx).and_then(|h| field.placeholder(&h));
        let input = self.input(field, placeholder, window, cx);
        let key = id(field);
        tracked(
            key.clone(),
            control(key, t).child(
                Input::new(&input)
                    .appearance(false)
                    .bordered(false)
                    .small()
                    .p_0()
                    .typed(Type::Body)
                    .when(mono, |i| i.font_family(fonts::mono().family)),
            ),
        )
        .into_any_element()
    }

    /// `EnumSelect`: an off-list value stays selectable, and an empty one names the placeholder.
    fn choice(&mut self, field: Field, vocab: Vocab, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let value = self.field(field, cx).str().to_string();
        let hint = self.head(cx).and_then(|h| field.placeholder(&h));
        let none = hint
            .as_ref()
            .map_or_else(|| "—".to_string(), |h| format!("— ({h})"));
        let canonical = vocab.values();
        let options: Vec<(String, String)> = std::iter::once((String::new(), none.clone()))
            .chain(
                (!value.is_empty() && !canonical.contains(&value.as_str()))
                    .then(|| (value.clone(), value.clone())),
            )
            .chain(canonical.iter().map(|v| (v.to_string(), v.to_string())))
            .collect();
        let shown = if value.is_empty() {
            none
        } else {
            value.clone()
        };
        let key = id(field);
        let open = self.props.menu == Some(field);
        let list = open.then(|| {
            let rows = options.into_iter().map(|(v, label)| {
                let row_id: SharedString =
                    format!("{key}:{}", if v.is_empty() { "-" } else { v.as_str() }).into();
                let selected = v == value;
                tracked(
                    row_id.clone(),
                    div()
                        .id(row_id)
                        .relative()
                        .h(zpx(28.0))
                        .px(zpx(10.0))
                        .flex()
                        .items_center()
                        .typed(Type::Body)
                        .text_color(t.ink)
                        .cursor_pointer()
                        .when(selected, |el| hyprlayer_ui::rows::chosen(el, &t))
                        .hover(move |s| s.bg(t.panel_2))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.props.menu = None;
                            this.set_field(field, Value::Str(v.clone()), cx);
                        }))
                        .child(label),
                )
            });
            hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                div()
                    .id(SharedString::from(format!("{key}:list")))
                    .absolute()
                    .top_full()
                    .left_0()
                    .min_w_full()
                    .py(zpx(4.0))
                    .occlude()
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.edge)
                    .rounded(zpx(5.0))
                    .shadow(hyprlayer_ui::elevation::pop(cx))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.props.menu = None;
                        cx.notify();
                    }))
                    .children(rows),
            )
        });
        tracked(
            key.clone(),
            control(key, t)
                .justify_between()
                .gap(zpx(6.0))
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.props.menu = (this.props.menu != Some(field)).then_some(field);
                    cx.notify();
                }))
                .child(div().min_w_0().truncate().child(shown))
                .children(list),
        )
        .into_any_element()
    }

    /// `TicketField`: a URL reads as a link until its pencil opens the input.
    fn ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let value = self.field(Field::Ticket, cx).str().to_string();
        if !url_shaped(&value) || self.props.ticket_editing {
            return self.text_input(Field::Ticket, false, window, cx);
        }
        let url = value.clone();
        div()
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .child(tracked(
                "fm-ticket",
                control("fm-ticket", t)
                    .cursor_pointer()
                    .text_color(t.link)
                    .underline()
                    .on_click(move |_, _, cx| crate::effects::open_link(url.clone(), cx))
                    .child(div().min_w_0().truncate().child(value)),
            ))
            .child(tracked(
                "fm-ticket-edit",
                div()
                    .id("fm-ticket-edit")
                    .relative()
                    .flex_none()
                    .size(zpx(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.props.ticket_editing = true;
                        if let Some((input, _)) = this.props.inputs.get(&Field::Ticket).cloned() {
                            input.update(cx, |s, cx| s.focus(window, cx));
                        }
                        cx.notify();
                    }))
                    .child(icon(Key::Edit, Size::Xs)),
            ))
            .into_any_element()
    }

    /// `AuthorField`: the author's initials beside the input.
    fn author(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let value = self.field(Field::Author, cx).str().to_string();
        let hint = self.head(cx).and_then(|h| Field::Author.placeholder(&h));
        let letters = initials_of(if value.is_empty() {
            hint.as_deref().unwrap_or("")
        } else {
            &value
        });
        div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .child(
                div()
                    .flex_none()
                    .size(zpx(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(t.panel_2)
                    .typed(Type::Tag)
                    .text_color(t.ink_dim)
                    .child(letters),
            )
            .child(div().flex_1().min_w_0().child(self.text_input(
                Field::Author,
                false,
                window,
                cx,
            )))
            .into_any_element()
    }

    /// `TagsField`: chips, then "+ tag", which opens an input committed by Enter, a comma or blur.
    fn tags(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let tags = self.field(Field::Tags, cx).list().to_vec();
        let chips = tags.iter().map(|tag| {
            let remove_id: SharedString = format!("fm-tag-remove:{tag}").into();
            let gone = tag.clone();
            div()
                .flex()
                .items_center()
                .gap(zpx(4.0))
                .px(zpx(6.0))
                .rounded(zpx(3.0))
                .bg(t.panel_2)
                .typed(Type::Ui)
                .text_color(t.ink)
                .child(tag.clone())
                .child(tracked(
                    remove_id.clone(),
                    div()
                        .id(remove_id)
                        .relative()
                        .text_color(t.ink_dim)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let rest: Vec<String> = this
                                .field(Field::Tags, cx)
                                .list()
                                .iter()
                                .filter(|t| **t != gone)
                                .cloned()
                                .collect();
                            this.set_field(Field::Tags, Value::List(rest), cx);
                        }))
                        .child(icon(Key::Close, Size::Xs)),
                ))
                .into_any_element()
        });
        let adder = match self.props.tag.as_ref().map(|(i, _)| i.clone()) {
            Some(input) => tracked(
                "fm-tags",
                div()
                    .relative()
                    .w(zpx(96.0))
                    .px(zpx(6.0))
                    .py(zpx(2.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .child(
                        Input::new(&input)
                            .appearance(false)
                            .bordered(false)
                            .small()
                            .p_0()
                            .typed(Type::Ui),
                    ),
            )
            .into_any_element(),
            None => tracked(
                "fm-tags",
                div()
                    .id("fm-tags")
                    .relative()
                    .px(zpx(6.0))
                    .py(zpx(2.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(t.ink_dim.opacity(0.7)).text_color(t.ink))
                    .on_click(cx.listener(|this, _, window, cx| this.open_tag(window, cx)))
                    .child("+ tag"),
            )
            .into_any_element(),
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(zpx(6.0))
            .children(chips)
            .child(adder)
            .into_any_element()
    }

    fn open_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("new tag"));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, input, e: &InputEvent, _, cx| match e {
                InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_tag(cx),
                InputEvent::Change if input.read(cx).value().ends_with(',') => this.commit_tag(cx),
                _ => {}
            },
        );
        input.update(cx, |s, cx| s.focus(window, cx));
        self.props.tag = Some((input, sub));
        cx.notify();
    }

    fn commit_tag(&mut self, cx: &mut Context<Self>) {
        let Some((input, _)) = self.props.tag.take() else {
            return;
        };
        let tag = input
            .read(cx)
            .value()
            .trim_end_matches(',')
            .trim()
            .to_string();
        let tags = self.field(Field::Tags, cx).list().to_vec();
        if !tag.is_empty() && !tags.contains(&tag) {
            let next = tags.into_iter().chain([tag]).collect();
            self.set_field(Field::Tags, Value::List(next), cx);
        }
        cx.notify();
    }

    /// `WrittenBy`: the agent that wrote the doc, linking to its workstream while it lives.
    fn written_by(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let agent = self.head(cx)?.meta.agent.clone()?;
        let name = harness_label(agent.harness);
        let link = agent.project_path.clone().map(|path| {
            let (ws, session) = (agent.workstream_id.clone(), agent.session_id.clone());
            let nav = self.services.nav.clone();
            div()
                .id("fm-written-by")
                .text_color(t.ink_2)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink).underline())
                .on_click(move |_, _, cx| {
                    let _ = nav.update(cx, |n, cx| {
                        n.go(
                            Route::Project {
                                path: path.clone(),
                                item: Some(ws.clone()),
                            },
                            cx,
                        );
                        n.select_agent_tab(&ws, &session, name, cx);
                    });
                })
                .child(name)
        });
        Some(
            div()
                .mx(zpx(8.0))
                .mt(zpx(4.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::UiSm)
                .text_color(t.ink_dim)
                .child(mark(
                    crate::format::harness_brand(agent.harness.as_str()),
                    Size::Xs,
                ))
                .child("Written by")
                .map(|el| match link {
                    Some(link) => el.child(link),
                    None => el.child(name),
                })
                .into_any_element(),
        )
    }

    fn row(
        &mut self,
        field: Field,
        label: &str,
        control: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let body = match control {
            Control::Text => self.text_input(field, false, window, cx),
            Control::Date => {
                let mono = date_shaped(self.field(field, cx).str());
                self.text_input(field, mono, window, cx)
            }
            Control::Choice(vocab) => self.choice(field, vocab, cx),
            Control::Ticket => self.ticket(window, cx),
            Control::Author => self.author(window, cx),
            Control::Tags => self.tags(cx),
            Control::Related => self.render_related(cx),
        };
        let was = (field == Field::Status)
            .then(|| self.head(cx))
            .flatten()
            .map(|h| field.file_value(&h).str().to_string())
            .filter(|saved| {
                !saved.is_empty() && self.fm.draft().is_some_and(|d| d.edited(Field::Status))
            })
            .map(|saved| {
                tracked(
                    "fm-status-was",
                    div()
                        .relative()
                        .mx(zpx(8.0))
                        .mt(zpx(2.0))
                        .typed(Type::UiSm)
                        .text_color(t.warn_ink),
                )
                .child(format!("was {saved} · unsaved"))
            });
        let written = (field == Field::Author)
            .then(|| self.written_by(cx))
            .flatten();
        // An input's `overflow_hidden` drops its minimum height to zero, so without `flex_none`
        // the rows shrink inside the scrolling rail and the last ones fall out of reach.
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(zpx(4.0))
                    .typed(Type::Label)
                    .text_color(t.ink_dim)
                    .child(label.to_uppercase()),
            )
            .child(body)
            .children(was)
            .children(written)
            .into_any_element()
    }

    /// The property rows, or the raw block in their place.
    pub(super) fn render_properties(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(head) = self.head(cx) else {
            return div().into_any_element();
        };
        let saving = self.saving(cx);
        let rows = (head.error.is_none() && matches!(self.fm, FmEdit::Fields(_))).then(|| {
            let rows: Vec<AnyElement> = CONTROLS
                .iter()
                .map(|(field, label, control)| self.row(*field, label, *control, window, cx))
                .collect();
            // `<fieldset disabled>` while a save is in flight.
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .children(rows)
                .when(saving, |el| {
                    el.opacity(0.6)
                        .child(div().id("fm-saving").absolute().inset_0().occlude())
                })
        });
        div()
            .flex()
            .flex_col()
            .children(rows)
            .child(self.raw_frontmatter(head.raw.clone(), head.error.clone(), window, cx))
            .into_any_element()
    }

    fn raw_area(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        let area = cx.new(|cx| TextareaState::new(window, cx).rows(12).default_value(text));
        let sub = cx.subscribe(&area, |this, area, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) && matches!(this.fm, FmEdit::Raw(_)) {
                let text = area.read(cx).value().to_string();
                this.set_raw_text(text, cx);
            }
        });
        self.props.raw = Some((area.clone(), sub));
        area
    }

    /// `RawFrontmatter`: the only in-app path for unknown keys, comments and repair.
    fn raw_frontmatter(
        &mut self,
        raw: Option<String>,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let saving = self.saving(cx);
        if let FmEdit::Raw(text) = &self.fm {
            let area = match self.props.raw.as_ref().map(|(a, _)| a.clone()) {
                Some(area) => area,
                None => self.raw_area(text.clone(), window, cx),
            };
            return div()
                .mt(zpx(8.0))
                .flex()
                .flex_col()
                .gap(zpx(6.0))
                .child(tracked(
                    "fm-raw",
                    // WebKit's height for `rows={12}` of `text-meta`, with its padding and border.
                    div()
                        .relative()
                        .w_full()
                        .h(zpx(202.7))
                        .p(zpx(8.0))
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .when(saving, |el| el.opacity(0.6))
                        .child(
                            Textarea::new(&area)
                                .appearance(false)
                                .bordered(false)
                                .p_0()
                                .h_full()
                                .typed(Type::Meta)
                                .font_family(fonts::mono().family),
                        ),
                ))
                // The inline textarea's line box leaves about 5px under it in WebKit.
                .child(
                    div().flex().mt(zpx(5.0)).child(tracked(
                        "fm-raw-cancel",
                        web_button(
                            "fm-raw-cancel",
                            "Cancel raw edit",
                            Look::Ghost,
                            Scale::Sm,
                            cx,
                        )
                        .on_click(
                            cx.listener(|this, _, window, cx| this.set_raw(None, window, cx)),
                        ),
                    )),
                )
                .into_any_element();
        }
        let blocked = self.fm.draft().is_some_and(|d| !d.is_empty());
        // A block kept from before the last save would write over it; the re-read lifts this.
        let stale = self.head(cx).is_some_and(|h| h.stale);
        let start = raw.unwrap_or_default();
        let button = div()
            .id("fm-raw-edit")
            .relative()
            .mt(zpx(8.0))
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .typed(Type::Ui);
        let button = match error {
            Some(_) => button
                .text_color(t.warn_ink)
                .child(div().flex_none().size(zpx(6.0)).rounded_full().bg(t.warn))
                .child("Frontmatter couldn't be parsed · Edit raw"),
            None => button.text_color(t.ink_dim).child("Edit raw"),
        };
        let enabled = !saving && !stale && (error.is_some() || !blocked);
        let button = tracked(
            "fm-raw-edit",
            button
                .when(!enabled, |b| b.opacity(0.5).cursor_not_allowed())
                .when(enabled, |b| {
                    b.cursor_pointer()
                        .hover(move |s| s.text_color(t.ink))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_raw(Some(start.clone()), window, cx)
                        }))
                }),
        );
        // A button, so it keeps its own width in the column.
        div().flex().child(button).into_any_element()
    }
}
