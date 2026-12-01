//! `RemoveProjectDialog`: drops a project from the sidebar, and its directory when asked.

use std::cell::Cell;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AppContext as _, Context, Div, ElementId, FocusHandle, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledText, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_models::ProjectSource;
use hyprlayer_ui::dialog::{sized, title, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::error::UiError;
use crate::features::settings::ui::{self, Click};
use crate::navigation::{Navigation, Route};

pub struct RemoveProject {
    nav: WeakEntity<Navigation>,
    project: ProjectView,
    delete_files: bool,
    pending: bool,
    error: Option<UiError>,
    focus: FocusHandle,
}

fn on(
    this: &WeakEntity<RemoveProject>,
    f: impl Fn(&mut RemoveProject, &mut Window, &mut Context<RemoveProject>) + 'static,
) -> Click {
    let this = this.clone();
    ui::click(move |window, cx| {
        let _ = this.update(cx, |r, cx| f(r, window, cx));
    })
}

impl RemoveProject {
    fn can_delete(&self) -> bool {
        self.project.exists_on_disk
    }

    fn deletes(&self) -> bool {
        self.can_delete() && self.delete_files
    }

    fn confirm_label(&self) -> &'static str {
        if self.deletes() {
            "Remove & delete"
        } else {
            "Remove"
        }
    }

    /// `isUserDirectory`: only a clone was made by the app.
    fn warning(&self) -> Option<&'static str> {
        self.can_delete().then_some(match self.project.source {
            ProjectSource::Clone => "Permanent.",
            _ => "Your own directory. Can't be undone.",
        })
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.can_delete() && !self.pending {
            self.delete_files = !self.delete_files;
            cx.notify();
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending {
            window.close_dialog(cx);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        self.pending = true;
        self.error = None;
        cx.notify();
        let (path, delete) = (self.project.path.clone(), self.deletes());
        let this = cx.weak_entity();
        let _ = self.nav.update(cx, |n, cx| {
            n.rpc(
                {
                    let path = path.clone();
                    move |c| async move { c.remove_project(path, delete).await }
                },
                move |n, result, window, cx| {
                    n.projects.update(cx, |q, cx| q.invalidate(cx));
                    n.workstreams.update(cx, |q, cx| q.invalidate(cx));
                    n.archived.update(cx, |q, cx| q.invalidate(cx));
                    match result {
                        Ok(()) => {
                            window.close_dialog(cx);
                            if n.route.project_path() == Some(path.as_str()) {
                                n.go(Route::Home, cx);
                            }
                        }
                        Err(e) => {
                            let _ = this.update(cx, |r, cx| {
                                r.pending = false;
                                r.error = Some(e);
                                cx.notify();
                            });
                        }
                    }
                },
                window,
                cx,
            )
        });
    }

    pub fn dump(&self) -> Value {
        json!({
            "path": self.project.path,
            "name": self.project.mapped_name,
            "canDeleteFiles": self.can_delete(),
            "deleteFiles": self.delete_files,
            "confirm": self.confirm_label(),
            "warning": self.warning(),
            "pending": self.pending,
            "error": self.error.as_ref().map(|e| e.message.clone()),
            "remedy": self.error.as_ref().and_then(|e| e.remedy.clone()),
        })
    }

    fn render_delete(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let t = tokens(cx);
        let checked = self.delete_files;
        let this = cx.weak_entity();
        let user_owned = self.project.source != ProjectSource::Clone;
        tracked(
            "remove-project-delete-files",
            div()
                .id("remove-project-delete-files")
                .relative()
                .flex()
                .items_start()
                .gap(zpx(10.0))
                .p(zpx(12.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .cursor_pointer()
                .typed(Type::Body)
                .on_click(move |_, _, cx| {
                    let _ = this.update(cx, |r, cx| r.toggle(cx));
                })
                .child(tracked(
                    "remove-project-checkbox",
                    div()
                        .relative()
                        .flex_none()
                        .mt(zpx(2.0))
                        .size(zpx(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(zpx(3.0))
                        .border_1()
                        .map(|el| {
                            if checked {
                                el.border_color(t.accent)
                                    .bg(t.accent)
                                    .text_color(t.accent_ink)
                                    .child(icon(Key::Check, IconSize::Xs))
                            } else {
                                // WebKit's native box: a light ring on the card.
                                el.border_color(t.ink_dim)
                            }
                        }),
                ))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_color(t.ink)
                                .child("Also delete the directory from disk"),
                        )
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(self.project.path.clone()),
                        )
                        .children(self.warning().map(|w| {
                            div()
                                .mt(zpx(4.0))
                                .typed(Type::Ui)
                                .text_color(if user_owned { t.bad } else { t.ink_dim })
                                .child(w)
                        })),
                ),
        )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let pending = self.pending;
        let confirm = on(&this, |r, window, cx| r.confirm(window, cx));
        let id: SharedString = "remove-project-confirm".into();
        // `Button variant="danger"`: an outline that tints red on hover, never a red fill.
        let danger = tracked(
            id.clone(),
            div()
                .id(ElementId::Name(id))
                .relative()
                .h(zpx(32.0))
                .px(zpx(12.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(zpx(8.0))
                .rounded(zpx(3.0))
                .border_1()
                .border_color(t.bad.opacity(0.25))
                .typed(Type::Body)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.bad_ink)
                .when(pending, |el| {
                    el.opacity(0.5).child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Loading, IconSize::Sm)),
                    )
                })
                .child(self.confirm_label())
                .when(!pending, |el| {
                    el.cursor_pointer()
                        .hover(move |s| s.bg(t.bad.opacity(0.1)))
                        .on_click(move |_, window, cx| confirm(window, cx))
                }),
        );
        div()
            .flex()
            .justify_end()
            .gap(zpx(8.0))
            .child(ui::button(
                "remove-project-cancel",
                "Cancel",
                pending,
                on(&this, |r, window, cx| r.close(window, cx)),
                cx,
            ))
            .child(danger)
    }
}

impl Render for RemoveProject {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let name = self.project.mapped_name.clone();
        let lede = StyledText::new(format!(
            "{name} will be removed from the sidebar. Its workstreams stop showing in hyprlayer."
        ))
        .with_highlights([(
            0..name.len(),
            HighlightStyle {
                color: Some(t.ink),
                font_weight: Some(FontWeight::MEDIUM),
                ..HighlightStyle::default()
            },
        )]);
        let error = self.error.as_ref().map(|e| {
            let dismiss = on(&this, |r, _, cx| {
                r.error = None;
                cx.notify();
            });
            ui::error_note("remove-project-error", e, Some(dismiss), cx)
        });
        let option = if self.can_delete() {
            self.render_delete(cx).into_any_element()
        } else {
            tracked(
                "remove-project-gone",
                div()
                    .relative()
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .child(
                        "This project's directory is already gone from disk. Only the hyprlayer \
                         entry remains to remove.",
                    ),
            )
            .into_any_element()
        };
        tracked(
            "remove-project",
            div()
                .id("remove-project")
                .relative()
                .track_focus(&self.focus)
                // A native checkbox takes Space; Enter confirms nothing, as in the webview.
                .on_key_down(cx.listener(|r, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "space" {
                        r.toggle(cx);
                    }
                }))
                .w_full()
                .pt(zpx(20.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(tracked(
                    "remove-project-lede",
                    div()
                        .relative()
                        .typed(Type::Body)
                        .line_height(zpx((Type::Body.spec().size * 1.65).floor()))
                        .text_color(t.ink_dim)
                        .child(lede),
                ))
                .child(option)
                .children(error)
                .child(self.render_footer(cx)),
        )
    }
}

impl Navigation {
    /// The project menu's Remove project….
    pub fn remove_project_dialog(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.project(path, cx) else {
            return;
        };
        let nav = cx.weak_entity();
        let dialog = cx.new(|cx| RemoveProject {
            nav,
            project,
            delete_files: false,
            pending: false,
            error: None,
            focus: cx.focus_handle(),
        });
        self.remove_dialog = Some(dialog.downgrade());
        let first = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |d, window, cx| {
            if first.replace(false) {
                let focus = dialog.read(cx).focus.clone();
                focus.focus(window, cx);
            }
            let pending = dialog.read(cx).pending;
            sized(d, Size::Md, window)
                .centered()
                .close_button(false)
                .bg(tokens(cx).panel)
                .rounded(zpx(5.0))
                .keyboard(!pending)
                .overlay_closable(!pending)
                .pt(zpx(12.0))
                .title(tracked(
                    "remove-project-title",
                    title("Remove project?").relative(),
                ))
                .child(dialog.clone())
        });
    }
}
