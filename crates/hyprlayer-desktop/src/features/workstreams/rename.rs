//! `RenameWorkstreamDialog`: the title, and the app-made branch with it while the server allows.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::Focusable as _;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    StyledText, Subscription, Task, TextRun, WeakEntity, Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::tooltip::Tooltip;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::runtime::workstreams::{BranchRename, BranchRenameBlock};
use hyprlayer_proto::WireError;
use hyprlayer_ui::dialog::{Size, sized, title};
use hyprlayer_ui::fonts;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use crate::connection::Connection;
use crate::error::UiError;
use crate::io::Io;
use crate::navigation::Navigation;
use hyprlayer_ui::button::Click;

/// `useDebounced(value.trim(), 200)`.
const DEBOUNCE: Duration = Duration::from_millis(200);

fn blocked_reason(block: BranchRenameBlock) -> &'static str {
    match block {
        BranchRenameBlock::Pushed => "Already pushed",
        BranchRenameBlock::HasPr => "Has a pull request",
        BranchRenameBlock::Moved => "The worktree is on another branch",
        BranchRenameBlock::Taken => "A branch with this name exists",
    }
}

fn on(
    this: &WeakEntity<RenameWorkstream>,
    f: impl Fn(&mut RenameWorkstream, &mut Window, &mut Context<RenameWorkstream>) + 'static,
) -> Click {
    let this = this.clone();
    hyprlayer_ui::button::click(move |window, cx| {
        let _ = this.update(cx, |t, cx| f(t, window, cx));
    })
}

pub struct RenameWorkstream {
    nav: WeakEntity<Navigation>,
    connection: Entity<Connection>,
    io: Io,
    id: String,
    saved: String,
    input: Entity<InputState>,
    /// The trimmed title once typing pauses.
    settled: String,
    /// The last preview to land, with the title it answered; shown while a newer one loads.
    preview: Option<(String, Option<BranchRename>)>,
    rename_branch: bool,
    busy: bool,
    error: Option<UiError>,
    focus: FocusHandle,
    _debounce: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl RenameWorkstream {
    fn new(
        nav: &Navigation,
        weak: WeakEntity<Navigation>,
        id: String,
        saved: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(saved.clone()));
        let subs =
            vec![cx.subscribe_in(
                &input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => this.typed(window, cx),
                    _ => {}
                },
            )];
        Self {
            nav: weak,
            connection: nav.connection.clone(),
            io: nav.io.clone(),
            id,
            settled: saved.clone(),
            saved,
            input,
            preview: None,
            rename_branch: true,
            busy: false,
            error: None,
            focus: cx.focus_handle(),
            _debounce: None,
            _subs: subs,
        }
    }

    fn call<T, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>) -> Fut + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, UiError>, &mut Window, &mut Context<Self>) + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let landed = self.connection.read(cx).client().map(|c| {
            self.io
                .spawn(async move { call(c).await.map_err(UiError::from) })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match landed {
                Some(landed) => landed.await.unwrap_or_else(|_| Err(UiError::cancelled())),
                None => Err(UiError::disconnected()),
            };
            let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
        })
        .detach();
    }

    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// `changed`: the settled title differs from the workstream's.
    fn changed(&self) -> bool {
        self.settled != self.saved
    }

    /// `offered`: the branch rename on offer, if the title moved it.
    fn offered(&self) -> Option<&BranchRename> {
        self.preview
            .as_ref()
            .filter(|_| self.changed())
            .and_then(|(_, p)| p.as_ref())
    }

    fn blocked(&self) -> Option<BranchRenameBlock> {
        self.offered().and_then(|o| o.blocked)
    }

    fn on(&self) -> bool {
        self.rename_branch && self.blocked().is_none()
    }

    fn typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        self._debounce = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update_in(cx, |this, window, cx| this.settle(window, cx));
        }));
    }

    fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settled = self.value(cx).trim().to_string();
        cx.notify();
        if !self.changed() || self.settled.is_empty() {
            return;
        }
        let (id, title) = (self.id.clone(), self.settled.clone());
        let asked = title.clone();
        self.call(
            move |c| async move { c.preview_branch_rename(id, title).await },
            move |this, result, _, cx| {
                // A server too old for the call leaves the dialog without the branch option.
                if this.settled == asked {
                    this.preview = Some((asked, result.ok().flatten()));
                    cx.notify();
                }
            },
            window,
            cx,
        );
    }

    fn dismiss(&self, window: &mut Window, cx: &mut Context<Self>) {
        clear_rename_form(&self.nav, cx.entity_id(), cx);
        window.close_dialog(cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy {
            self.dismiss(window, cx);
        }
    }

    fn flip(&mut self, cx: &mut Context<Self>) {
        if !self.busy && self.blocked().is_none() {
            self.rename_branch = !self.rename_branch;
            cx.notify();
        }
    }

    /// `useRenameWorkstream`: the branch first when asked, then the title; open until both land.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.value(cx).trim().to_string();
        if title.is_empty() || self.busy {
            return;
        }
        let branch = self.offered().is_some() && self.on();
        (self.busy, self.error) = (true, None);
        cx.notify();
        let id = self.id.clone();
        self.call(
            move |c| async move {
                if branch {
                    c.rename_workstream_branch(id.clone(), title.clone())
                        .await?;
                }
                c.rename_workstream(id, title).await
            },
            |this, result, window, cx| {
                this.busy = false;
                let _ = this.nav.update(cx, |n, cx| {
                    n.workstreams.update(cx, |q, cx| q.invalidate(cx))
                });
                match result {
                    Ok(()) => this.dismiss(window, cx),
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "id": self.id,
            "title": self.value(cx),
            "checked": self.preview.as_ref().map(|(t, _)| t),
            "offered": self.offered(),
            "on": self.on(),
            "pending": self.busy,
            "error": self.error.as_ref().map(|e| &e.message),
        })
    }

    /// `Toggle` labelled "Rename branch to <branch>": the label and switch flip it together.
    fn render_toggle(&self, offered: &BranchRename, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let this = cx.weak_entity();
        let disabled = self.blocked().is_some() || self.busy;
        let lead = "Rename branch to ";
        let label = StyledText::new(format!("{lead}{}", offered.branch)).with_runs(vec![
            TextRun {
                len: lead.len(),
                font: gpui::font(Type::Ui.spec().family),
                color: t.ink_dim,
                background_color: None,
                underline: None,
                strikethrough: None,
            },
            TextRun {
                len: offered.branch.len(),
                font: gpui::font(fonts::mono().family),
                color: t.ink,
                background_color: None,
                underline: None,
                strikethrough: None,
            },
        ]);
        let reason = self.blocked().map(blocked_reason);
        tracked(
            "rename-branch-toggle",
            div()
                .id("rename-branch-toggle")
                .relative()
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .when_some(reason, |el, reason| {
                    el.tooltip(move |window, cx| Tooltip::new(reason).build(window, cx))
                })
                .child(div().min_w_0().typed(Type::Ui).child(label))
                .child(hyprlayer_ui::switch::switch(
                    "rename-branch-switch",
                    self.on(),
                    false,
                    hyprlayer_ui::button::click(|_, _| {}),
                    cx,
                ))
                .map(|el| match disabled {
                    true => el.opacity(0.5),
                    false => el.cursor_pointer().on_click(move |_, _, cx| {
                        let _ = this.update(cx, |t, cx| t.flip(cx));
                    }),
                }),
        )
    }
}

impl Render for RenameWorkstream {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let offered = self.offered().cloned();
        let error = self.error.as_ref().map(|e| {
            let dismiss = on(&this, |w, _, cx| {
                w.error = None;
                cx.notify();
            });
            crate::error::error_note("rename-error", e, Some(dismiss), cx)
        });
        let empty = self.value(cx).trim().is_empty();
        tracked(
            "rename-workstream",
            div()
                .id("rename-workstream")
                .relative()
                .track_focus(&self.focus)
                .w_full()
                .pt(zpx(20.0))
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(tracked(
                    "rename-title",
                    div().relative().w_full().child(
                        hyprlayer_ui::field::input(&self.input, window, cx).disabled(self.busy),
                    ),
                ))
                // `Toggle` is inline-flex in a block: the line's strut sets it 2px down.
                .children(offered.map(|o| div().pt(zpx(2.0)).child(self.render_toggle(&o, cx))))
                .children(error)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(hyprlayer_ui::button::ghost_button(
                            "rename-cancel",
                            "Cancel",
                            self.busy,
                            on(&this, |w, window, cx| w.close(window, cx)),
                            cx,
                        ))
                        .child(hyprlayer_ui::button::primary_button(
                            "rename-submit",
                            "Rename",
                            empty,
                            self.busy,
                            on(&this, |w, window, cx| w.submit(window, cx)),
                            cx,
                        )),
                ),
        )
    }
}

impl Navigation {
    /// `RenameWorkstreamDialog` on the workstream `id`, titled `saved`.
    pub fn rename_dialog(
        &mut self,
        id: &str,
        saved: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .rename_form
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
        {
            return;
        }
        let weak = cx.weak_entity();
        let (id, saved) = (id.to_string(), saved.to_string());
        let form = cx.new(|cx| RenameWorkstream::new(self, weak.clone(), id, saved, window, cx));
        let form_id = form.entity_id();
        self.rename_form = Some(form.downgrade());
        let first = Rc::new(Cell::new(true));
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            if first.replace(false) {
                let input = form.read(cx).input.clone();
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let busy = form.read(cx).busy;
            let close_nav = weak.clone();
            // `Dialog`'s header is `py-3` over a `p-4` body.
            sized(dialog, Size::Md, window)
                .centered()
                .close_button(false)
                .bg(tokens(cx).panel)
                .rounded(zpx(5.0))
                .keyboard(!busy)
                .overlay_closable(!busy)
                .on_close(move |_, _, cx| clear_rename_form(&close_nav, form_id, cx))
                .pt(zpx(12.0))
                .title(tracked(
                    "rename-heading",
                    title("Rename workstream").relative(),
                ))
                .child(form.clone())
        });
    }
}

fn clear_rename_form(nav: &WeakEntity<Navigation>, id: EntityId, cx: &mut App) {
    let _ = nav.update(cx, |n, _| {
        if n.rename_form.as_ref().is_some_and(|w| w.entity_id() == id) {
            n.rename_form = None;
        }
    });
}
