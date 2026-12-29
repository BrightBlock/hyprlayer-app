use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::skill_sources::skills_sh;
use hyprlayer_ui::field;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::popover::{close_under_modal, end_aligned, menu_item, panel};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::keymap::Dismiss;

const MENU_ID: &str = "skills-sh-filter-menu";
const MENU_WIDTH: f32 = 212.0;
const OWNER_LABEL_MAX_WIDTH: f32 = 136.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillsShFilter {
    Official,
    Owner(String),
}

impl SkillsShFilter {
    pub fn label(&self) -> String {
        match self {
            Self::Official => "Official".into(),
            Self::Owner(owner) => owner.clone(),
        }
    }

    pub fn dump(&self) -> Value {
        match self {
            Self::Official => json!({ "kind": "official" }),
            Self::Owner(owner) => json!({ "kind": "owner", "owner": owner }),
        }
    }
}

pub fn empty_text(filter: Option<&SkillsShFilter>, query: &str) -> String {
    match (filter, query) {
        (Some(SkillsShFilter::Owner(owner)), q) if !q.is_empty() => {
            format!("No skills by {owner} match “{q}”")
        }
        (Some(SkillsShFilter::Owner(owner)), _) => format!("No skills by {owner}"),
        (Some(SkillsShFilter::Official), _) => "No official skills".into(),
        (None, q) if !q.is_empty() => format!("No skills match “{q}”"),
        (None, _) => "No skills".into(),
    }
}

pub enum FilterMenuEvent {
    Apply(SkillsShFilter),
    Clear,
}

pub struct FilterMenu {
    active: Option<SkillsShFilter>,
    open: bool,
    cursor: Option<usize>,
    trigger_focus: FocusHandle,
    clear_focus: FocusHandle,
    menu_focus: FocusHandle,
    owner_input: Entity<InputState>,
    owner_error: Option<SharedString>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<FilterMenuEvent> for FilterMenu {}

impl FilterMenu {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let owner_input = cx.new(|cx| InputState::new(window, cx).placeholder("GitHub owner"));
        let subs = vec![
            cx.subscribe(&owner_input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.owner_error.is_some() {
                    this.owner_error = None;
                    cx.notify();
                }
            }),
        ];
        Self {
            active: None,
            open: false,
            cursor: None,
            trigger_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            clear_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            menu_focus: cx.focus_handle(),
            owner_input,
            owner_error: None,
            _subs: subs,
        }
    }

    pub fn set_active(&mut self, active: Option<SkillsShFilter>, cx: &mut Context<Self>) {
        if self.active != active {
            self.active = active;
            cx.notify();
        }
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.open {
            return false;
        }
        self.close_silent();
        cx.notify();
        true
    }

    fn close_silent(&mut self) {
        self.open = false;
        self.cursor = None;
        self.owner_error = None;
    }

    fn open_menu(&mut self, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        self.owner_error = None;
        let owner_value = match &self.active {
            Some(SkillsShFilter::Owner(owner)) => owner.clone(),
            _ => String::new(),
        };
        self.owner_input
            .update(cx, |input, cx| input.set_value(owner_value, window, cx));
        self.cursor = keyboard.then_some(0);
        self.menu_focus.focus(window, cx);
        close_under_modal(&cx.entity(), |m, _| m.close_silent(), cx);
        cx.notify();
    }

    fn close_menu(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.close_silent();
        if restore_focus {
            self.trigger_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open {
            self.close_menu(false, window, cx);
        } else {
            self.open_menu(false, window, cx);
        }
    }

    fn pick_official(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(true, window, cx);
        cx.emit(FilterMenuEvent::Apply(SkillsShFilter::Official));
    }

    fn submit_owner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.owner_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self.owner_error = None;
            cx.notify();
            return;
        }
        match skills_sh::valid_owner(&raw) {
            Some(owner) => {
                let owner = owner.to_string();
                self.close_menu(true, window, cx);
                cx.emit(FilterMenuEvent::Apply(SkillsShFilter::Owner(owner)));
            }
            None => {
                self.owner_error = Some("Not a valid GitHub owner name.".into());
                cx.notify();
            }
        }
    }

    fn on_trigger_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event.keystroke.key.as_str(), "enter" | "space" | "down")
            && !event.keystroke.modifiers.platform
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
        {
            cx.stop_propagation();
            self.open_menu(true, window, cx);
        }
    }

    fn on_clear_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event.keystroke.key.as_str(), "enter" | "space")
            && !event.keystroke.modifiers.platform
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
        {
            cx.stop_propagation();
            self.close_menu(false, window, cx);
            self.trigger_focus.focus(window, cx);
            cx.emit(FilterMenuEvent::Clear);
        }
    }

    fn on_menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if key == "escape" {
            cx.stop_propagation();
            self.close_menu(true, window, cx);
            return;
        }
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let owner_focused = self
            .owner_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if owner_focused {
            match key {
                "enter" => {
                    cx.stop_propagation();
                    self.submit_owner(window, cx);
                }
                "up" => {
                    cx.stop_propagation();
                    self.cursor = Some(0);
                    self.menu_focus.focus(window, cx);
                    cx.notify();
                }
                "tab" if mods.shift => {
                    cx.stop_propagation();
                    self.cursor = Some(0);
                    self.menu_focus.focus(window, cx);
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        match key {
            "down" => {
                cx.stop_propagation();
                match self.cursor {
                    None => self.cursor = Some(0),
                    Some(_) => {
                        self.cursor = None;
                        self.owner_input.read(cx).focus_handle(cx).focus(window, cx);
                    }
                }
                cx.notify();
            }
            "up" | "home" => {
                cx.stop_propagation();
                self.cursor = Some(0);
                cx.notify();
            }
            "end" | "tab" => {
                cx.stop_propagation();
                self.cursor = None;
                self.owner_input.read(cx).focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            "enter" | "space" => {
                cx.stop_propagation();
                if self.cursor == Some(0) {
                    self.pick_official(window, cx);
                }
            }
            _ => {}
        }
    }

    fn render_trigger(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        match &self.active {
            None => tracked(
                "skills-sh-filter",
                div()
                    .id("skills-sh-filter")
                    .relative()
                    .h(zpx(24.0))
                    .px(zpx(8.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(zpx(5.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(t.edge)
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .cursor_pointer()
                    .track_focus(&self.trigger_focus)
                    .when(self.open, |el| el.bg(t.panel_2))
                    .hover(move |s| s.bg(t.panel_2))
                    .focus_visible(move |s| s.bg(t.panel_2))
                    .child(
                        div()
                            .flex_none()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Filter, IconSize::Xs)),
                    )
                    .child("Filter")
                    .on_key_down(cx.listener(Self::on_trigger_key))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
            )
            .into_any_element(),
            Some(active) => div()
                .h(zpx(24.0))
                .flex()
                .flex_none()
                .items_center()
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .overflow_hidden()
                .child(tracked(
                    "skills-sh-filter",
                    div()
                        .id("skills-sh-filter")
                        .relative()
                        .h_full()
                        .pl(zpx(8.0))
                        .pr(zpx(4.0))
                        .flex()
                        .items_center()
                        .gap(zpx(4.0))
                        .cursor_pointer()
                        .track_focus(&self.trigger_focus)
                        .hover(move |s| s.bg(t.edge.opacity(0.6)))
                        .focus_visible(move |s| s.bg(t.edge.opacity(0.6)))
                        .child(
                            div()
                                .min_w_0()
                                .max_w(zpx(OWNER_LABEL_MAX_WIDTH))
                                .truncate()
                                .typed(Type::Ui)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink)
                                .child(active.label()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(t.ink_dim)
                                .child(icon(Key::ChevronDown, IconSize::Xs)),
                        )
                        .on_key_down(cx.listener(Self::on_trigger_key))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
                ))
                .child(tracked(
                    "skills-sh-filter-clear",
                    div()
                        .id("skills-sh-filter-clear")
                        .relative()
                        .h_full()
                        .px(zpx(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(t.ink_dim)
                        .track_focus(&self.clear_focus)
                        .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                        .focus_visible(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                        .child(icon(Key::Close, IconSize::Xs))
                        .on_key_down(cx.listener(Self::on_clear_key))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_menu(false, window, cx);
                            this.trigger_focus.focus(window, cx);
                            cx.emit(FilterMenuEvent::Clear);
                        })),
                ))
                .into_any_element(),
        }
    }

    fn render_panel(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let selected = self.active == Some(SkillsShFilter::Official);
        let highlighted = self.cursor == Some(0);
        let row_label = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .child(div().min_w_0().truncate().child("Official"))
            .children(selected.then(|| {
                div()
                    .flex_none()
                    .text_color(t.ink_dim)
                    .child(icon(Key::Check, IconSize::Xs))
            }));
        let official = menu_item(
            "skills-sh-filter-item:official".to_string(),
            row_label,
            false,
            false,
            None,
            cx,
        )
        .when(highlighted, |el| el.bg(t.panel_2))
        .on_click(cx.listener(|this, _, window, cx| this.pick_official(window, cx)));
        let owner_heading = div()
            .px(zpx(10.0))
            .pt(zpx(8.0))
            .pb(zpx(4.0))
            .typed(Type::Label)
            .text_color(t.ink_dim)
            .child("OWNER");
        let owner_box = div()
            .px(zpx(6.0))
            .pb(zpx(4.0))
            .flex()
            .flex_col()
            .gap(zpx(4.0))
            .child(tracked(
                "skills-sh-filter-owner",
                div()
                    .relative()
                    .child(field::input(&self.owner_input, window, cx)),
            ))
            .children(self.owner_error.clone().map(|err| {
                tracked(
                    "skills-sh-filter-owner-error",
                    div()
                        .relative()
                        .px(zpx(4.0))
                        .typed(Type::UiSm)
                        .text_color(t.bad_ink)
                        .child(err),
                )
            }));
        tracked(
            MENU_ID,
            panel(cx)
                .id(MENU_ID)
                .relative()
                .w(zpx(MENU_WIDTH))
                .block_mouse_except_scroll()
                .track_focus(&self.menu_focus)
                .capture_key_down(cx.listener(Self::on_menu_key))
                .child(official)
                .child(owner_heading)
                .child(owner_box),
        )
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "open": self.open,
            "cursor": self.cursor,
            "ownerDraft": self.owner_input.read(cx).value().to_string(),
            "ownerError": self.owner_error.as_ref().map(|e| e.as_ref()),
        })
    }
}

impl Render for FilterMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let trigger = self.render_trigger(cx);
        let popover = self.open.then(|| {
            let this = cx.entity().downgrade();
            let dismiss = move |window: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |m, cx| m.close_menu(false, window, cx));
            };
            let content = self.render_panel(window, cx);
            end_aligned(MENU_ID, None, zpx(4.0), content, dismiss, window, cx)
        });
        div()
            .relative()
            .flex_none()
            .key_context("Desktop")
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.open {
                    this.close_menu(true, window, cx);
                }
            }))
            .child(trigger)
            .children(popover)
    }
}
