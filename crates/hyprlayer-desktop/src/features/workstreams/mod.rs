//! The workstream page and its dialogs: create (`CreateWorkstreamDialog`), rename and archive.
//! Each dialog is a thin form over a `Navigation` method the E2E tier calls directly.

mod attach_pr;

pub use attach_pr::attach_pr_dialog;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::rc::Rc;

use gpui::Focusable as _;
use gpui::{
    div, AnyElement, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window,
};
use gpui_component::input::{Input, InputState};
use gpui_component::WindowExt as _;
use hyprlayer_models::{ProjectSource, Stage, WorktreeMode};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};

use crate::features::plan;
use crate::features::session::composer::{suggested_doc_kind, DocChip};
use crate::features::session::{live, tools};
use crate::navigation::{Navigation, Route};
use crate::tabs::tree::WsTabs;

/// The newest doc of each kind the workstream's open sessions wrote, by the transcript stamp it
/// was read from (`useWrittenDocs`' store, which the client keeps per workstream).
pub struct Written {
    workstream: String,
    stamp: u64,
    newest: BTreeMap<&'static str, String>,
}

impl Written {
    fn is(&self, workstream: &str, stamp: u64) -> bool {
        self.workstream == workstream && self.stamp == stamp
    }

    fn newest(&self, workstream: &str, kind: &str) -> Option<&String> {
        (self.workstream == workstream).then(|| self.newest.get(kind))?
    }
}

const STAGE_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// `ws.cycleStage`'s order.
const STAGES: [Stage; 5] = [
    Stage::General,
    Stage::Research,
    Stage::Plan,
    Stage::Implement,
    Stage::Validate,
];

fn field(input: &Entity<InputState>) -> impl IntoElement {
    div().w_full().child(Input::new(input).typed(Type::Body))
}

pub(crate) fn footer(
    cancel: impl Fn(&mut Window, &mut gpui::App) + 'static,
    confirm_id: &'static str,
    confirm: &'static str,
    variant: Variant,
    on_confirm: impl Fn(&mut Window, &mut gpui::App) + 'static,
    cx: &gpui::App,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .justify_end()
        .gap(zpx(8.0))
        .child(
            button("dialog-cancel", "Cancel", Variant::Subtle, cx)
                .typed(Type::Body)
                .font_weight(FontWeight::MEDIUM)
                .on_click(move |_, w, cx| cancel(w, cx)),
        )
        .child(tracked(
            confirm_id,
            button(confirm_id, confirm, variant, cx)
                .typed(Type::Body)
                .font_weight(FontWeight::MEDIUM)
                .on_click(move |_, w, cx| on_confirm(w, cx)),
        ))
}

impl Navigation {
    /// `ws.new`: the create dialog for the shown project.
    pub fn new_workstream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.route.project_path().map(str::to_string) else {
            return;
        };
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("What are you working on?"));
        let nav = cx.entity();
        let first = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let submit = {
                let (nav, input, project) = (nav.clone(), input.clone(), project.clone());
                move |window: &mut Window, cx: &mut gpui::App| {
                    let title = input.read(cx).value().trim().to_string();
                    if title.is_empty() {
                        return;
                    }
                    window.close_dialog(cx);
                    nav.update(cx, |n, cx| {
                        n.create_workstream(&project, &title, window, cx)
                    });
                }
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title("New workstream"))
                .child(tracked(
                    "create-title",
                    div().relative().child(field(&input)),
                ))
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "create-submit",
                    "Create",
                    Variant::Primary,
                    submit,
                    cx,
                ))
        });
    }

    /// The globe's web preview, which opens in the Browser card's browser (Decision 4).
    pub fn web_preview_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("http://localhost:3000"));
        let first = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let submit = {
                let input = input.clone();
                move |window: &mut Window, cx: &mut gpui::App| {
                    let url = input.read(cx).value().trim().to_string();
                    if url.is_empty() {
                        return;
                    }
                    window.close_dialog(cx);
                    let url = match url.contains("://") {
                        true => url,
                        false => format!("http://{url}"),
                    };
                    crate::effects::open_link(url, cx);
                }
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title("Web preview"))
                .child(tracked(
                    "preview-url",
                    div().relative().child(field(&input)),
                ))
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "preview-open",
                    "Open",
                    Variant::Primary,
                    submit,
                    cx,
                ))
        });
    }

    /// `createWorkstream` on a new branch from the default base (in place for a folder project),
    /// then its tabs are seeded and it opens.
    pub fn create_workstream(
        &mut self,
        project: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `CreateWorkstreamDialog`: a folder project has no branch to make.
        let mode = match self.project(project, cx).map(|p| p.source) {
            Some(ProjectSource::Folder) => WorktreeMode::Folder,
            _ => WorktreeMode::Isolated,
        };
        let (project, title) = (project.to_string(), title.to_string());
        self.rpc(
            move |c| async move {
                c.create_workstream(project, title, None, mode, None, None)
                    .await
            },
            |this, result, _, cx| match result {
                Ok(view) => {
                    let id = view.item.id.clone();
                    this.state.tabs.insert(id.clone(), WsTabs::default());
                    this.save();
                    this.workstreams.update(cx, |q, cx| q.invalidate(cx));
                    this.go(Route::workstream(&view.item.project_path, &id), cx);
                }
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    pub fn rename_dialog(
        &mut self,
        id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title.to_string()));
        let (nav, id) = (cx.entity(), id.to_string());
        let first = Rc::new(Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let submit = {
                let (nav, input, id) = (nav.clone(), input.clone(), id.clone());
                move |window: &mut Window, cx: &mut gpui::App| {
                    let title = input.read(cx).value().trim().to_string();
                    if title.is_empty() {
                        return;
                    }
                    window.close_dialog(cx);
                    nav.update(cx, |n, cx| n.rename_workstream(&id, &title, window, cx));
                }
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title("Rename workstream"))
                .child(field(&input))
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "rename-submit",
                    "Rename",
                    Variant::Primary,
                    submit,
                    cx,
                ))
        });
    }

    pub fn rename_workstream(
        &mut self,
        id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, title) = (id.to_string(), title.to_string());
        self.rpc(
            move |c| async move { c.rename_workstream(id, title).await },
            |this, result, _, cx| match result {
                Ok(()) => this.workstreams.update(cx, |q, cx| q.invalidate(cx)),
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    /// `ArchiveWorkstreamDialog`: a confirm; a failing archive script offers to skip it.
    pub fn archive_dialog(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.workstream(id, cx) else {
            return;
        };
        let (nav, id, title) = (cx.entity(), id.to_string(), view.item.title.clone());
        window.open_dialog(cx, move |dialog, window, cx| {
            let confirm = {
                let (nav, id) = (nav.clone(), id.clone());
                move |window: &mut Window, cx: &mut gpui::App| {
                    window.close_dialog(cx);
                    nav.update(cx, |n, cx| n.archive_workstream(&id, false, window, cx));
                }
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title(format!("Archive {title}?")))
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(tokens(cx).ink_dim)
                        .child("Its worktree moves to the archive and can be restored from there."),
                )
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "archive-confirm",
                    "Archive",
                    Variant::Danger,
                    confirm,
                    cx,
                ))
        });
    }

    /// `StopAgentDialog`: archiving a working agent stops its turn.
    pub fn stop_agent_dialog(
        &mut self,
        tab: u32,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let nav = cx.entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let confirm = {
                let nav = nav.clone();
                move |window: &mut Window, cx: &mut gpui::App| {
                    window.close_dialog(cx);
                    nav.update(cx, |n, cx| n.archive_tab(tab, cx));
                }
            };
            sized(dialog, Size::Md, window)
                .title("Stop agent?")
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(tokens(cx).ink_dim)
                        .child(format!(
                            "{title} is still working. Archiving it stops the current turn."
                        )),
                )
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "stop-archive-confirm",
                    "Stop and archive",
                    Variant::Danger,
                    confirm,
                    cx,
                ))
        });
    }

    pub fn archive_workstream(
        &mut self,
        id: &str,
        skip_scripts: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = id.to_string();
        let id = id.to_string();
        self.rpc(
            move |c| async move { c.archive_workstream(target, skip_scripts).await },
            move |this, result, window, cx| match result {
                Ok(()) => {
                    if this.route.item() == Some(id.as_str()) {
                        let path = this.route.project_path().unwrap_or_default().to_string();
                        this.go(Route::project(&path), cx);
                    }
                    this.workstreams.update(cx, |q, cx| q.invalidate(cx));
                    this.archived.update(cx, |q, cx| q.invalidate(cx));
                    this.note("Archived", cx);
                }
                Err(e) if e.code == "archive_script_failed" && !skip_scripts => {
                    this.archive_script_failed(&id, &e.message, window, cx)
                }
                Err(e) => this.fail(&e, cx),
            },
            window,
            cx,
        );
    }

    fn archive_script_failed(
        &mut self,
        id: &str,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (nav, id, message) = (cx.entity(), id.to_string(), message.to_string());
        window.open_dialog(cx, move |dialog, window, cx| {
            let skip = {
                let (nav, id) = (nav.clone(), id.clone());
                move |window: &mut Window, cx: &mut gpui::App| {
                    window.close_dialog(cx);
                    nav.update(cx, |n, cx| n.archive_workstream(&id, true, window, cx));
                }
            };
            sized(dialog, Size::Md, window)
                .title(hyprlayer_ui::dialog::title("The archive script failed"))
                .child(div().typed(Type::Body).child(message.clone()))
                .footer(footer(
                    |w, cx| w.close_dialog(cx),
                    "archive-skip",
                    "Skip script & archive",
                    Variant::Danger,
                    skip,
                    cx,
                ))
        });
    }

    pub fn cycle_stage(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.shown_stage(id, cx) else {
            return;
        };
        // `nextModeStage`: a stage off the cycle starts it over.
        let stage = STAGES
            .iter()
            .position(|s| *s == current)
            .map_or(Stage::General, |at| STAGES[(at + 1) % STAGES.len()]);
        self.pending_stage = Some((id.to_string(), stage));
        cx.notify();
        // `settleWorkstreamStage`: quick presses write once, the last stage.
        self.stage_write = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(STAGE_SETTLE).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some((id, stage)) = this.pending_stage.clone() else {
                    return;
                };
                let sent = (id.clone(), stage);
                this.rpc(
                    move |c| async move { c.set_workstream_stage(id, stage).await },
                    move |this, result, _, cx| {
                        // A press during the write has queued a newer stage; keep it.
                        if this.pending_stage.as_ref() == Some(&sent) {
                            this.pending_stage = None;
                        }
                        match result {
                            Ok(()) => this.workstreams.update(cx, |q, cx| q.invalidate(cx)),
                            Err(e) => this.fail(&e, cx),
                        }
                    },
                    window,
                    cx,
                );
            });
        }));
    }

    /// The stage a press of shift-tab has picked but not yet written, else the server's.
    fn shown_stage(&self, id: &str, cx: &gpui::App) -> Option<Stage> {
        match &self.pending_stage {
            Some((pending, stage)) if pending == id => Some(*stage),
            _ => self.workstream(id, cx).map(|w| w.item.stage),
        }
    }

    /// A tab's chips: its own attached docs, then the mode's suggestion unless this tab already
    /// carries or dismissed it (`WorkstreamDocChips` over `shell.docs`). The suggestion comes from
    /// the memo `render_workstream` refreshes just before the tabs render.
    pub fn tab_docs(&self, id: &str, tab: u32, stage: Stage) -> Vec<DocChip> {
        let Some(tabs) = self.state.tabs.get(id) else {
            return Vec::new();
        };
        let Some(spec) = tabs.tabs.iter().find(|t| t.id == tab).map(|t| &t.spec) else {
            return Vec::new();
        };
        let title = |path: &str| {
            (tabs.tabs.iter())
                .find(|t| t.spec.kind == plan::KIND && t.spec.key.as_deref() == Some(path))
                .map_or_else(
                    || plan::chip_label(path).to_string(),
                    |t| t.spec.title.clone(),
                )
        };
        let suggestion = suggested_doc_kind(stage)
            .and_then(|kind| self.written.as_ref()?.newest(id, kind))
            .filter(|path| {
                !spec.docs.iter().any(|d| &d.path == *path)
                    && !spec.dismissed_docs.iter().any(|p| p == *path)
            });
        (spec.docs.iter())
            .map(|d| DocChip {
                title: title(&d.path),
                path: d.path.clone(),
                role: d.role.clone(),
                suggested: false,
            })
            .chain(suggestion.map(|path| DocChip {
                title: title(path),
                path: path.clone(),
                role: suggested_doc_kind(stage).unwrap_or("other").to_string(),
                suggested: true,
            }))
            .collect()
    }

    /// `useMostRecentDoc`'s scan, kept off the render path: the newest doc of each kind written by
    /// a session of this workstream that the client has open, rescanned only when a transcript
    /// grows. Called where `follow_docs` is, so the shown workstream's is always current.
    pub fn follow_written(&mut self, id: &str, cx: &gpui::App) {
        let models = live::all(cx);
        let mine = || {
            (models.iter())
                .filter_map(|m| m.read(cx).entry())
                .filter(|e| e.workstream_id == id)
        };
        // Order-insensitive, since `live::all` is a map's values, whose order is its own.
        let stamp = mine().fold(0u64, |stamp, e| {
            let mut hasher = DefaultHasher::new();
            (e.id.as_str(), e.view.items.len()).hash(&mut hasher);
            stamp.wrapping_add(hasher.finish())
        });
        if self.written.as_ref().is_some_and(|w| w.is(id, stamp)) {
            return;
        }
        let rows = self.sessions.read(cx).last();
        let started = |session: &str| {
            (rows.iter().flat_map(|r| r.iter()))
                .find(|r| r.session.id == session)
                .map_or(0., |r| r.session.started_at)
        };
        let mut open: Vec<(f64, &str, &[TranscriptItem])> = mine()
            .map(|e| (started(&e.id), e.id.as_str(), e.view.items.as_slice()))
            .collect();
        open.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        let newest = (open.iter())
            .flat_map(|(_, _, items)| items.iter())
            .filter_map(|item| match &item.kind {
                ItemKind::Tool { name, input, .. } => tools::written_doc(name, input),
                _ => None,
            })
            .fold(BTreeMap::new(), |mut found, (path, kind)| {
                found.insert(kind, path);
                found
            });
        self.written = Some(Written {
            workstream: id.to_string(),
            stamp,
            newest,
        });
    }

    pub fn render_workstream(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.workstream(id, cx).is_none() {
            return div().into_any_element();
        }
        self.tabs(id);
        self.follow_docs(id, cx);
        self.follow_written(id, cx);
        self.follow_pty_agents(id, cx);
        // The review and the panes replace each other, dropping whichever held focus; the page's
        // chords need it back.
        if std::mem::take(&mut self.refocus) {
            cx.defer_in(window, |this, window, cx| this.focus.focus(window, cx));
        }
        let aside = crate::features::changes::aside(self, id, cx);
        let body = match crate::features::review::workspace(self, id, window, cx) {
            Some(review) => div().size_full().child(review),
            None => div()
                .size_full()
                .flex()
                .child(self.render_panes(id, window, cx))
                .children(aside),
        };
        div()
            .id(SharedString::from(format!("workstream:{id}")))
            .size_full()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(crate::features::changes::resize))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}
