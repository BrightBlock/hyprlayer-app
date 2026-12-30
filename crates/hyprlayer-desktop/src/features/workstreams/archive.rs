//! `ArchiveWorkstreamDialog`: a neutral confirm that can take the workstream's children along, and
//! offers to skip a failing archive script.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, FontWeight, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    StyledText, WeakEntity, Window, div,
};
use gpui_component::WindowExt as _;
use hyprlayer_models::{ChildWorkstream, WorktreeMode};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::{Look, Scale, click, web_button_state};
use hyprlayer_ui::checkbox::checkbox;
use hyprlayer_ui::dialog::{Size, sized, title};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};

use crate::error::{UiError, error_note};
use crate::navigation::Navigation;
use crate::services::Services;

const SCRIPT_FAILED: &str = "archive_script_failed";

struct ArchiveDialog {
    nav: WeakEntity<Navigation>,
    view: WorkstreamView,
    children: Vec<ChildWorkstream>,
    with_children: bool,
    pending: bool,
    error: Option<UiError>,
}

/// What archiving does to the workstream's directory.
fn outcome(mode: WorktreeMode, deletes_remote: bool) -> &'static str {
    match mode {
        WorktreeMode::Folder => {
            "the folder is left untouched; only this workstream is archived. You can restore it \
             from the Archive view for 30 days."
        }
        WorktreeMode::Inplace | WorktreeMode::Attached => {
            "the folder and branch are left untouched; only this workstream is archived. You can \
             restore it from the Archive view for 30 days."
        }
        WorktreeMode::Isolated if deletes_remote => {
            "the worktree moves to archived-contexts/ and the local branch is kept. The remote \
             branch is deleted if its PR merged everything on it. You can restore it from \
             the Archive view for 30 days."
        }
        WorktreeMode::Isolated | WorktreeMode::Existing => {
            "the worktree moves to archived-contexts/ and the branch is kept. You can \
             restore it from the Archive view for 30 days."
        }
    }
}

fn changes(child: &ChildWorkstream) -> String {
    match child.changed_files.as_slice() {
        [] => "· no uncommitted changes".into(),
        files => format!("· {} changed: {}", files.len(), files.join(", ")),
    }
}

impl ArchiveDialog {
    fn clear_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    /// Children go first; a failure leaves the dialog up with the error.
    fn run(&mut self, skip_scripts: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.error = None;
        cx.notify();
        let ids: Vec<String> = self
            .children
            .iter()
            .filter(|_| self.with_children)
            .map(|c| c.id.clone())
            .chain([self.view.item.id.clone()])
            .collect();
        let (sent, dialog, nav) = (ids.clone(), cx.weak_entity(), self.nav.clone());
        // `rpc` fails a disconnected call inline, which must not reenter this update.
        window.defer(cx, move |window, cx| {
            let _ = nav.update(cx, |n, cx| {
                n.rpc(
                    move |c| async move {
                        for id in sent {
                            c.archive_workstream(id, skip_scripts).await?;
                        }
                        Ok(())
                    },
                    move |nav, result, window, cx| match result {
                        Ok(()) => {
                            window.close_dialog(cx);
                            nav.after_archive(&ids, cx);
                        }
                        Err(e) => {
                            let _ = dialog.update(cx, |d, cx| {
                                d.pending = false;
                                d.error = Some(e);
                                cx.notify();
                            });
                        }
                    },
                    window,
                    cx,
                )
            });
        });
    }

    fn lede(&self, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        let item = &self.view.item;
        let branch = match item.worktree_mode {
            WorktreeMode::Folder => String::new(),
            _ => format!(" ({})", item.branch),
        };
        let deletes_remote = (cx.global::<Services>().app_settings(cx))
            .is_none_or(|settings| settings.git.delete_branch_on_archive);
        let text = format!(
            "{}{branch} : {}",
            item.title,
            outcome(item.worktree_mode, deletes_remote)
        );
        let name = HighlightStyle {
            color: Some(t.ink),
            font_weight: Some(FontWeight::MEDIUM),
            ..HighlightStyle::default()
        };
        tracked(
            "archive-lede",
            div()
                .relative()
                .typed(Type::Body)
                .line_height(gpui::relative(PROSE))
                .text_color(t.ink_dim)
                .child(StyledText::new(text).with_highlights([(0..item.title.len(), name)])),
        )
    }

    fn child_list(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.children.is_empty() {
            return None;
        }
        let t = tokens(cx);
        let rows = self.children.iter().map(|child| {
            let name = HighlightStyle {
                color: Some(t.ink),
                font_weight: Some(FontWeight::MEDIUM),
                ..HighlightStyle::default()
            };
            let line = format!("{} {}", child.title, changes(child));
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(StyledText::new(line).with_highlights([(0..child.title.len(), name)]))
        });
        let too = match self.children.len() {
            1 => "it".to_string(),
            n => format!("all {n}"),
        };
        let ink = t.ink;
        let pending = self.pending;
        let toggle = tracked(
            "archive-children",
            div()
                .id("archive-children")
                .relative()
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .when(!pending, |d| {
                    d.tab_index(0)
                        .cursor_pointer()
                        .focus_visible(move |s| s.text_color(ink))
                        .hover(move |s| s.text_color(ink))
                        .on_click(cx.listener(|d, _, _, cx| {
                            d.with_children = !d.with_children;
                            cx.notify();
                        }))
                })
                .child(checkbox(self.with_children, 12.0, cx))
                .child(format!(
                    "Archive {too} too; uncommitted changes move to archived-contexts/ with each worktree"
                )),
        );
        Some(
            div()
                .flex()
                .flex_col()
                .gap(zpx(6.0))
                .child(
                    div()
                        .typed(Type::Body)
                        .line_height(gpui::relative(PROSE))
                        .text_color(t.ink_dim)
                        .child("Its agents made these workstreams, which are still active:"),
                )
                .child(div().flex().flex_col().gap(zpx(4.0)).children(rows))
                .child(toggle),
        )
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pending = self.pending;
        let failed = self.error.as_ref().is_some_and(|e| e.code == SCRIPT_FAILED);
        let act = |id: &'static str, label: &'static str, look: Look, busy: bool, cx: &App| {
            web_button_state(id, label, look, Scale::Md, busy, pending && !busy, cx)
        };
        let cancel = act("archive-cancel", "Cancel", Look::Ghost, false, cx)
            .when(!pending, |b| b.on_click(|_, w, cx| w.close_dialog(cx)));
        let skip = failed.then(|| {
            let skip = act(
                "archive-skip",
                "Skip script & archive",
                Look::Danger,
                false,
                cx,
            )
            .when(!pending, |b| {
                b.on_click(cx.listener(|d, _, w, cx| d.run(true, w, cx)))
            });
            tracked("archive-skip", skip)
        });
        let label = if failed { "Retry" } else { "Archive" };
        let confirm = act("archive-confirm", label, Look::Primary, pending, cx)
            .when(!pending, |b| {
                b.on_click(cx.listener(|d, _, w, cx| d.run(false, w, cx)))
            });
        div()
            .flex()
            .justify_end()
            .gap(zpx(8.0))
            .child(tracked("archive-cancel", cancel))
            .children(skip)
            .child(tracked("archive-confirm", confirm))
    }
}

impl Render for ArchiveDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let clear = click(move |_, cx| {
            let _ = this.update(cx, |d, cx| d.clear_error(cx));
        });
        let error = self
            .error
            .as_ref()
            .map(|e| error_note("archive-error", e, Some(clear), cx));
        div()
            .w_full()
            .pt(zpx(12.0))
            .flex()
            .flex_col()
            .gap(zpx(12.0))
            .child(self.lede(cx))
            .children(self.child_list(cx))
            .children(error)
            .child(self.footer(cx))
    }
}

impl Navigation {
    pub fn archive_dialog(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workstream(id, cx) else {
            return;
        };
        let nav = cx.weak_entity();
        let dialog = cx.new(|_| ArchiveDialog {
            nav,
            view,
            children: Vec::new(),
            with_children: false,
            pending: false,
            error: None,
        });
        let (id, asking) = (id.to_string(), dialog.downgrade());
        self.rpc(
            move |c| async move { c.list_child_workstreams(id).await },
            move |_, result, _, cx| {
                let _ = asking.update(cx, |d, cx| {
                    d.children = result.unwrap_or_default();
                    cx.notify();
                });
            },
            window,
            cx,
        );
        hyprlayer_ui::dialog::open(window, cx, move |d, window, cx| {
            let pending = dialog.read(cx).pending;
            sized(d, Size::Md, window)
                .close_button(false)
                .keyboard(!pending)
                .overlay_closable(!pending)
                .title(title("Archive workstream?"))
                .child(dialog.clone())
        });
    }
}
