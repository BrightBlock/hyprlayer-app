//! A harness's built-in `/command` that the app runs itself, as its TUI would.

use gpui::{Context, Window};
use hyprlayer_client::session::transcript::ItemKind;
use hyprlayer_core::slash::{self, Action};
use hyprlayer_models::PermissionMode;

use super::super::complete::{self, Typed};
use super::{Composer, ComposerEvent};
use crate::status_controls::Menu;
use crate::status_controls::Pick;

impl Composer {
    /// True when the draft was a command the app ran or refused, so nothing is sent.
    pub(super) fn ran_builtin(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let harness = self.harness_for(cx);
        let typed = complete::typed(text, harness, self.slash_commands(cx), &self.offered(cx));
        match typed {
            Typed::Send => false,
            Typed::TerminalOnly(name) => {
                self.error = Some(crate::error::UiError::local(format!(
                    "/{name} only works in the {} terminal UI.",
                    slash::tui_name(harness)
                )));
                cx.notify();
                true
            }
            Typed::App(action, args) => {
                self.error = None;
                self.set_text("", 0, window, cx);
                self.run_builtin(action, args, window, cx);
                true
            }
        }
    }

    fn run_builtin(
        &mut self,
        action: Action,
        args: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            Action::Clear => cx.emit(ComposerEvent::Clear),
            Action::Model => cx.emit(ComposerEvent::Menu(Menu::Model)),
            Action::Effort => cx.emit(ComposerEvent::Menu(Menu::Effort)),
            Action::Permissions => cx.emit(ComposerEvent::Menu(Menu::Permission)),
            Action::Plan => cx.emit(ComposerEvent::Pick(Pick::Permission(PermissionMode::Plan))),
            Action::Goal => {
                self.set_draft(&args, window, cx);
                self.goal(window, cx);
            }
            Action::Rewind => self.rewind_last(cx),
            Action::Passthrough | Action::Protocol(_) => {}
        }
    }

    /// The transcript's "Rewind to here" on the newest prompt: its text comes back as the draft.
    fn rewind_last(&mut self, cx: &mut Context<Self>) {
        let last = self.entry(cx).and_then(|e| {
            e.view.items.iter().rev().find_map(|it| match &it.kind {
                ItemKind::User { text, .. } => Some((it.id.clone(), text.clone())),
                _ => None,
            })
        });
        match last {
            Some((item, text)) => {
                self.update_session(cx, |m, cx| m.rewind(&item, &text, cx));
            }
            None => {
                self.error = Some(crate::error::UiError::local("Nothing to rewind yet."));
                cx.notify();
            }
        }
    }
}
