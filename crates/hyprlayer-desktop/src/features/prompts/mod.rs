//! Prompts (`src/features/prompts/`): the Workshop's library and the `prompts.palette` overlay.

pub mod chord;
pub mod model;

use gpui::{
    div, px, AnyElement, App, Context, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
};
use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::features::workshop::chrome::{frame, list_header};
use crate::features::workshop::WorkshopRequest;
use crate::services::Services;
use crate::tabs::kinds::TabPlace;

pub struct BuiltinPrompt {
    pub id: &'static str,
    pub name: &'static str,
    pub command_id: &'static str,
    pub description: &'static str,
}

/// `BUILTIN_PROMPTS`.
pub const BUILTIN_PROMPTS: [BuiltinPrompt; 2] = [
    BuiltinPrompt {
        id: "commit",
        name: "Commit",
        command_id: "ws.commit",
        description: "Checkpoint this worktree's changes locally. No push or PR.",
    },
    BuiltinPrompt {
        id: "ship",
        name: "Ship",
        command_id: "ws.ship",
        description: "Commit, push, and open a pull request against the base branch.",
    },
];

pub fn custom_prompts(settings: &AppSettings) -> &[CustomPrompt] {
    &settings.prompts.custom
}

pub struct PromptLibrary {
    pub services: Services,
}

impl EventEmitter<WorkshopRequest> for PromptLibrary {}

impl PromptLibrary {
    pub fn new(services: Services, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { services }
    }

    /// `WorkshopNav`'s `action` slot.
    pub fn nav_action(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    /// `WorkshopNav`'s `filters` slot.
    pub fn nav_filters(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    pub fn dump(&self, _cx: &App) -> Value {
        json!({ "kind": "prompts" })
    }
}

impl Render for PromptLibrary {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tracked(
            "prompt-library",
            frame(list_header("All prompts", None, cx), div().p(px(16.0)), cx).relative(),
        )
    }
}

/// Where the palette opened: what a run reads and where it sends.
#[derive(Clone, Debug, Default)]
pub struct PromptContext {
    /// The shown workstream; with none, prompts can't run.
    pub workstream: Option<WorkstreamView>,
    /// The focused pane's active tab. A `session` tab with a key is a live session to send into;
    /// `kinds::request(&place, Change::Open(..))` opens a tab beside it.
    pub tab: Option<TabPlace>,
}

/// What the palette asks of the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteEvent {
    Close,
    /// "Manage prompts…": the Workshop's Prompts section.
    ManagePrompts,
}

pub struct PromptPalette {
    pub services: Services,
    pub context: PromptContext,
}

impl EventEmitter<PaletteEvent> for PromptPalette {}

impl PromptPalette {
    pub fn new(
        services: Services,
        context: PromptContext,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self { services, context }
    }

    pub fn dump(&self, _cx: &App) -> Value {
        let tab = self.context.tab.as_ref();
        json!({
            "kind": "prompts",
            "workstream": self.context.workstream.as_ref().map(|w| &w.item.id),
            "tab": tab.map(|t| json!({ "kind": t.spec.kind, "key": t.spec.key })),
        })
    }
}

impl Render for PromptPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .id("prompts-backdrop")
            .size_full()
            .flex()
            .justify_center()
            .pt(px(80.0))
            .bg(gpui::black().opacity(0.25))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Close)),
            )
            .child(tracked(
                "prompts-palette",
                div()
                    .id("prompts-palette")
                    .relative()
                    .w(px(576.0))
                    .h_auto()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(tracked(
                        "prompts-palette:manage",
                        hyprlayer_ui::rows::row(
                            "prompts-palette:manage",
                            hyprlayer_ui::rows::Tier::Standard,
                            cx,
                        )
                        .gap(px(8.0))
                        .px(px(16.0))
                        .typed(Type::Body)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::ManagePrompts)))
                        .child(div().text_color(t.ink_dim).child(icon(Key::Edit, Size::Sm)))
                        .child(div().text_color(t.ink).child("Manage prompts…")),
                    )),
            ))
    }
}
