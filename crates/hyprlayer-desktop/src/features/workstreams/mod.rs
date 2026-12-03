//! The workstream page and its dialogs: create (`create`), rename (`rename`) and archive.

mod attach_pr;
pub mod docs;

pub use attach_pr::attach_pr_dialog;

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use gpui::{
    div, AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::menu::PopupMenuItem;
use gpui_component::WindowExt as _;
use hyprlayer_core::docs::vocab::DocType;
use hyprlayer_models::{RuntimeEvent, Stage};
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};

use crate::features::plan;
use crate::features::session::composer::{suggested_doc_kind, DocChip};
use crate::features::session::{live, tools, written};
use crate::navigation::{Navigation, Route, Toast, Tone};

pub mod create;
pub mod rename;

/// `useMostRecentDoc`'s answer for every kind at once: the newest doc of each that the
/// workstream's open sessions wrote, with the transcript stamp it was read from.
pub struct Written {
    workstream: String,
    stamp: u64,
    newest: HashMap<DocType, String>,
}

impl Written {
    fn is(&self, workstream: &str, stamp: u64) -> bool {
        self.workstream == workstream && self.stamp == stamp
    }

    fn newest(&self, workstream: &str, kind: DocType) -> Option<&String> {
        (self.workstream == workstream)
            .then(|| self.newest.get(&kind))
            .flatten()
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

    /// Root.tsx's Repair thoughts links: reprovision, then a toast either way.
    pub fn reprovision_workstream(
        &mut self,
        id: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (target, title) = (id.to_string(), title.to_string());
        self.rpc(
            move |c| async move { c.reprovision_workstream(target).await },
            |this, result, _, cx| {
                this.workstreams.update(cx, |q, cx| q.invalidate(cx));
                let toast = match result {
                    Ok(_) => Toast::new("Thoughts links repaired", Tone::Ok).body(title),
                    Err(e) => {
                        log::warn!("{}: {}", e.code, e.message);
                        Toast::new("Couldn't repair thoughts links", Tone::Bad).body(e.message)
                    }
                };
                this.show_toast(toast, cx);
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

    pub fn follow_archiving(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        if let RuntimeEvent::WorkstreamArchiving {
            workstream_id,
            archiving,
            ..
        } = event
        {
            let changed = match archiving {
                true => self.archiving.insert(workstream_id.clone()),
                false => self.archiving.remove(workstream_id),
            };
            if changed {
                cx.notify();
            }
        }
    }

    /// The spinner standing in for an archiving row's status dot, tracked as `key`.
    pub fn archiving_mark(key: String, t: &hyprlayer_ui::theme::Tokens) -> AnyElement {
        tracked(
            key,
            div()
                .flex_none()
                .text_color(t.ink_dim)
                .child(hyprlayer_ui::icon::icon(
                    hyprlayer_ui::icon::Key::Loading,
                    hyprlayer_ui::icon::Size::Xs,
                )),
        )
        .into_any_element()
    }

    /// A finished archive is a settled list without the row.
    pub(crate) fn prune_archiving(&mut self, cx: &App) {
        let query = self.workstreams.read(cx);
        if let Some(list) = query.current(cx).filter(|_| query.settled()) {
            let listed: HashSet<&str> = list.iter().map(|w| w.item.id.as_str()).collect();
            self.archiving.retain(|id| listed.contains(id.as_str()));
        }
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

    /// The saved spec of a workstream's tab.
    pub fn tab_spec(&self, id: &str, tab: u32) -> Option<&crate::tabs::tree::TabSpec> {
        let tabs = self.state.tabs.get(id)?;
        tabs.tabs.iter().find(|t| t.id == tab).map(|t| &t.spec)
    }

    /// A tab's chips (`WorkstreamDocChips` over `shell.docs`): its own docs, then the mode's
    /// suggestion from `follow_written`'s memo, unless the tab carries or dismissed it.
    pub fn tab_docs(&self, id: &str, tab: u32, stage: Stage) -> Vec<DocChip> {
        let Some(tabs) = self.state.tabs.get(id) else {
            return Vec::new();
        };
        let Some(spec) = tabs.tabs.iter().find(|t| t.id == tab).map(|t| &t.spec) else {
            return Vec::new();
        };
        let suggestion = suggested_doc_kind(stage).and_then(|kind| {
            let path = self.written.as_ref()?.newest(id, kind)?;
            let fresh = !spec.docs.iter().any(|d| &d.path == path)
                && !spec.dismissed_docs.iter().any(|p| p == path);
            fresh.then_some((path, kind))
        });
        // `chipLabel` alone: a chip reads the same whether or not the doc's own tab is open.
        (spec.docs.iter())
            .map(|d| DocChip {
                title: plan::chip_label(&d.path).to_string(),
                path: d.path.clone(),
                role: d.role.clone(),
                suggested: false,
            })
            .chain(suggestion.map(|(path, kind)| DocChip {
                title: plan::chip_label(path).to_string(),
                path: path.clone(),
                role: kind.as_str().to_string(),
                suggested: true,
            }))
            .collect()
    }

    /// `useMostRecentDoc`'s scan, rerun only when a transcript grows, so the render path parses no
    /// tool input. Called as the workstream renders, before its tabs do.
    pub fn follow_written(&mut self, id: &str, cx: &gpui::App) {
        let models = live::all(cx);
        let mine = || {
            (models.iter())
                .filter_map(|m| m.read(cx).entry())
                .filter(|e| e.workstream_id == id)
        };
        // Order-insensitive, since `live::all` is a map's values, whose order is its own. A tool's
        // input never grows in place, so a new item or a rewind's seq is the whole signal.
        // The index can prove a shell write after its item lands, so its revision counts too.
        let stamp = mine().fold(written::rev(cx), |stamp, e| {
            let mut hasher = DefaultHasher::new();
            (e.id.as_str(), e.view.items.len(), e.applied_seq).hash(&mut hasher);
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
                ItemKind::Tool { name, input, .. } => {
                    tools::doc_from_tool(name, input, written::of(id, cx))
                }
                _ => None,
            })
            .fold(HashMap::new(), |mut found, (path, kind)| {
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
        self.follow_written(id, cx);
        self.follow_pty_agents(id, cx);
        crate::features::changes::follow_plan(self, cx);
        let body = match crate::features::review::workspace(self, id, window, cx) {
            Some(review) => div().flex_1().min_h_0().child(review).into_any_element(),
            None => {
                let panes = self.render_panes(id, window, cx);
                let aside = crate::features::changes::aside(self, id, cx);
                self.with_scripts_dock(id, panes, aside, window, cx)
            }
        };
        div()
            .id(SharedString::from(format!("workstream:{id}")))
            .size_full()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(crate::features::changes::resize))
            .child(body)
            .into_any_element()
    }
}

/// The workstream menu's Repair thoughts links, shown while its links are broken.
pub(crate) fn repair_item(nav: Entity<Navigation>, id: String, title: String) -> PopupMenuItem {
    hinted_item(
        "menu:repair-thoughts",
        "Repair thoughts links",
        "Symlinks into the thoughts repo are missing or stale.",
    )
    .on_click(move |_, window, cx| {
        nav.update(cx, |n, cx| {
            n.reprovision_workstream(&id, &title, window, cx)
        })
    })
}

/// `ContextMenuItem` with a `hint`: track.rs's `menu_item` row with a warn-ink line under it.
fn hinted_item(id: &'static str, label: &'static str, hint: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        let t = tokens(cx);
        tracked(
            id,
            div()
                .relative()
                .flex_1()
                .flex()
                .flex_col()
                .mx(zpx(-8.0))
                .my(zpx(-1.0))
                .px(zpx(10.0))
                .py(zpx(6.0))
                .rounded(zpx(3.0))
                .typed(Type::Body)
                .text_color(t.ink)
                .hover(move |s| s.bg(t.panel_2))
                .child(label)
                .child(tracked(
                    format!("{id}:hint"),
                    div()
                        .relative()
                        .mt(zpx(2.0))
                        .typed(Type::Ui)
                        .text_color(t.warn_ink)
                        .child(hint),
                )),
        )
    })
}
