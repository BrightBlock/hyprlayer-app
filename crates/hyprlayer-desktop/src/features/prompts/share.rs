//! `ExportPromptsDialog.tsx`, `ImportPromptsDialog.tsx` and the shell's `write_prompt_export` /
//! `read_prompt_import`: the file lives on this machine, so the desktop reads and writes it and
//! the server parses, merges and renders it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::runtime::prompts::{
    PROMPTS_FILE_EXT, PromptConflictAction, PromptImportDecision, PromptImportMode,
};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dialog::{Size as DialogSize, sized};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::{tracked, tracked_with};
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use super::chord;
use super::library::{PromptLibrary, Selected};
use super::model::{
    BUILTIN_PROMPTS, BuiltinId, ExportEntry, ExportOptions, ImportDecision, ImportRow,
    conflict_actions, default_export_name, export_entries, export_file_name, export_request,
    file_name, first_line, import_notes, import_rows, is_builtin_modified, read_import,
    will_import_count, write_export,
};
use super::parts::mac;
use crate::error::UiError;
use crate::settings_store as store;
use hyprlayer_ui::button::Btn;

/// The paths the next file prompts answer with, oldest first, so the drive bridge and the E2E
/// tier never reach a native picker.
#[derive(Default)]
struct Picks(Vec<PathBuf>);

impl Global for Picks {}

pub fn answer_next_pick(path: PathBuf, cx: &mut App) {
    cx.default_global::<Picks>().0.push(path);
}

pub fn injected_pick(cx: &mut App) -> Option<PathBuf> {
    let picks = &mut cx.default_global::<Picks>().0;
    (!picks.is_empty()).then(|| picks.remove(0))
}

fn start_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub struct ExportState {
    entries: Vec<ExportEntry>,
    checked: HashSet<String>,
    include_chords: bool,
    include_overrides: bool,
}

impl ExportState {
    fn selected(&self) -> Vec<ExportEntry> {
        self.entries
            .iter()
            .filter(|e| self.checked.contains(&e.id))
            .cloned()
            .collect()
    }

    fn dump(&self) -> Value {
        json!({
            "entries": self.entries.iter().map(|e| json!({
                "name": e.name,
                "checked": self.checked.contains(&e.id),
            })).collect::<Vec<_>>(),
            "includeChords": self.include_chords,
            "includeOverrides": self.include_overrides,
        })
    }
}

pub struct ImportState {
    file: String,
    contents: String,
    sha: String,
    source: Option<String>,
    rows: Vec<ImportRow>,
    decisions: HashMap<String, ImportDecision>,
    taken: Vec<String>,
}

impl ImportState {
    fn decision(&self, key: &str) -> ImportDecision {
        self.decisions.get(key).copied().unwrap_or_default()
    }

    fn dump(&self) -> Value {
        json!({
            "file": self.file,
            "source": self.source,
            "willImport": will_import_count(&self.rows, &self.decisions),
            "rows": self.rows.iter().map(|r| {
                let d = self.decision(&r.candidate.key);
                json!({
                    "name": r.candidate.name,
                    "conflict": r.conflict.map(|c| format!("{c:?}")),
                    "include": d.include,
                    "resolution": format!("{:?}", d.resolution),
                })
            }).collect::<Vec<_>>(),
        })
    }
}

/// `takenChords`: every chord a built-in or custom prompt already holds.
fn taken_chords(settings: &AppSettings) -> Vec<String> {
    let mut seen = HashSet::new();
    BUILTIN_PROMPTS
        .iter()
        .filter_map(|b| chord::effective(&settings.keybindings.overrides, b.command_id, mac()))
        .chain(
            settings
                .prompts
                .custom
                .iter()
                .filter_map(|p| p.chord.as_deref().map(chord::normalize)),
        )
        .filter(|c| seen.insert(c.clone()))
        .collect()
}

/// `ShareCheck`; the caller adds `on_click`.
fn share_check(id: String, checked: bool, cx: &App) -> gpui::Stateful<gpui::Div> {
    let t = tokens(cx);
    div()
        .id(SharedString::from(id))
        .relative()
        .size(zpx(16.0))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(zpx(4.0))
        .border_1()
        .cursor_pointer()
        .map(|el| {
            if checked {
                el.border_color(t.accent)
                    .bg(t.accent)
                    .text_color(t.accent_ink)
                    .child(icon(Key::Check, Size::Xs))
            } else {
                el.border_color(t.edge).bg(t.panel_2)
            }
        })
}

fn row_icon(builtin: Option<BuiltinId>) -> Key {
    match builtin {
        Some(BuiltinId::Commit) => Key::Commit,
        Some(BuiltinId::Ship) => Key::PullRequest,
        None => Key::Prompt,
    }
}

fn plural_prompts(n: usize) -> String {
    format!("{n} prompt{}", if n == 1 { "" } else { "s" })
}

impl PromptLibrary {
    /// A save path from the picker, or the next injected one.
    fn pick_save(
        &mut self,
        suggested: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Option<PathBuf>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if let Some(path) = injected_pick(cx) {
            return then(self, Some(path), window, cx);
        }
        let picked = cx.prompt_for_new_path(&start_dir(), Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let path = picked.await.ok().and_then(Result::ok).flatten();
            let _ = this.update_in(cx, |this, window, cx| then(this, path, window, cx));
        })
        .detach();
    }

    fn pick_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Option<PathBuf>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if let Some(path) = injected_pick(cx) {
            return then(self, Some(path), window, cx);
        }
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import prompts".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = picked
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|p| p.into_iter().next());
            let _ = this.update_in(cx, |this, window, cx| then(this, path, window, cx));
        })
        .detach();
    }

    fn toast(&mut self, title: &'static str, message: String, bad: bool, cx: &mut Context<Self>) {
        self.toast
            .update(cx, |t, cx| t.show(title, message, bad, cx));
    }

    /// `exportTo`: picks a path, renders through the server, writes the file here.
    fn export_to(
        &mut self,
        suggested: String,
        entries: Vec<ExportEntry>,
        opts: ExportOptions,
        done: impl FnOnce(&Path) -> (&'static str, String) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.exporting {
            return;
        }
        self.flush(cx);
        self.exporting = true;
        cx.notify();
        self.pick_save(suggested, window, cx, move |this, path, window, cx| {
            let Some(path) = path else {
                this.exporting = false;
                return cx.notify();
            };
            let request = export_request(&entries, opts);
            let client = this.services.connection.read(cx).client();
            let io = this.services.io.clone();
            let written = this.services.io.spawn(async move {
                let client = client.ok_or_else(UiError::disconnected)?;
                let content = client.export_prompts(request).await?.content;
                let wrote = io
                    .handle()
                    .spawn_blocking(move || write_export(&path, &content))
                    .await;
                wrote.unwrap_or_else(|_| Err(UiError::cancelled()))
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = written.await.unwrap_or_else(|_| Err(UiError::cancelled()));
                let _ = this.update_in(cx, |this, window, cx| {
                    this.exporting = false;
                    match result {
                        Ok(path) => {
                            if this.export.take().is_some() {
                                window.close_dialog(cx);
                            }
                            let (title, message) = done(&path);
                            this.toast(title, message, false, cx);
                        }
                        Err(e) => this.toast("Export failed", e.message, true, cx),
                    }
                });
            })
            .detach();
        });
    }

    /// The editor's Export: the selected prompt alone, with its shortcut and overrides.
    pub(super) fn export_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.drafted(cx) else {
            return;
        };
        let key = match self.selection(&settings) {
            Selected::Builtin(id) => id.key().to_string(),
            Selected::Custom(id) => id,
        };
        let overrides = settings.keybindings.overrides.clone();
        let entries = export_entries(&settings, |id| chord::effective(&overrides, id, mac()));
        let Some(entry) = entries.into_iter().find(|e| e.id == key) else {
            return;
        };
        let name = entry.name.clone();
        let opts = ExportOptions {
            include_chords: true,
            include_overrides: true,
        };
        self.export_to(
            export_file_name(&entry.name),
            vec![entry],
            opts,
            move |path| {
                let message = format!("Exported “{name}” → {}.", file_name(path));
                ("Prompt exported", message)
            },
            window,
            cx,
        );
    }

    /// `ExportPromptsDialog`: custom prompts and changed built-ins, all ticked.
    pub(super) fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.drafted(cx) else {
            return;
        };
        let overrides = settings.keybindings.overrides.clone();
        let entries: Vec<ExportEntry> =
            export_entries(&settings, |id| chord::effective(&overrides, id, mac()))
                .into_iter()
                .filter(|e| {
                    e.builtin
                        .is_none_or(|id| is_builtin_modified(&settings, id))
                })
                .collect();
        let state = cx.new(|_| ExportState {
            checked: entries.iter().map(|e| e.id.clone()).collect(),
            entries,
            include_chords: true,
            include_overrides: false,
        });
        self.export = Some(state.clone());
        let library = cx.weak_entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let s = state.read(cx);
            let count = s.checked.len();
            let busy = library.upgrade().is_some_and(|l| l.read(cx).exporting);
            let toggle = |state: &Entity<ExportState>, f: fn(&mut ExportState)| {
                let state = state.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    state.update(cx, |s, _| f(s));
                    window.refresh();
                }
            };
            let rows: Vec<AnyElement> = s
                .entries
                .iter()
                .map(|e| {
                    let checked = s.checked.contains(&e.id);
                    let id = e.id.clone();
                    let flip = {
                        let state = state.clone();
                        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                            state.update(cx, |s, _| {
                                if !s.checked.remove(&id) {
                                    s.checked.insert(id.clone());
                                }
                            });
                            window.refresh();
                        }
                    };
                    let overrides = e.overrides.len();
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .px(zpx(10.0))
                        .py(zpx(8.0))
                        .when(!checked, |el| el.opacity(0.5))
                        .child(tracked_with(
                            || format!("prompt-export:check:{}", e.id),
                            share_check(format!("prompt-export:check:{}", e.id), checked, cx)
                                .on_click(flip),
                        ))
                        .child(
                            div()
                                .text_color(t.ink_dim)
                                .child(icon(row_icon(e.builtin), Size::Sm)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::Body)
                                        .text_color(t.ink)
                                        .child(e.name.clone()),
                                )
                                .when(e.builtin.is_some(), |el| {
                                    el.child(badge("Built-in", Tone::Dim, cx))
                                })
                                .when(overrides > 0, |el| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .rounded(zpx(4.0))
                                            .bg(t.brand.opacity(0.15))
                                            .px(zpx(4.0))
                                            .py(zpx(2.0))
                                            .typed(Type::Tag)
                                            .text_color(t.brand)
                                            .child(format!("{overrides} OVERRIDE")),
                                    )
                                }),
                        )
                        .children(e.chord.as_deref().map(|c| {
                            div()
                                .ml(zpx(8.0))
                                .flex_none()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(chord::format(c, mac()))
                        }))
                        .into_any_element()
                })
                .collect();
            let empty = s.entries.is_empty().then(|| {
                div()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_dashed()
                    .border_color(t.edge)
                    .px(zpx(12.0))
                    .py(zpx(20.0))
                    .text_center()
                    .typed(Type::Ui)
                    .line_height(Type::Ui.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child(
                        "Nothing to export yet. Add a custom prompt or customize a built-in first.",
                    )
            });
            let option =
                |id: &'static str, on: bool, text: &'static str, f: fn(&mut ExportState)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(tracked(
                            id,
                            share_check(id.into(), on, cx).on_click(toggle(&state, f)),
                        ))
                        .child(div().typed(Type::Ui).text_color(t.ink).child(text))
                };
            let run = {
                let (library, state) = (library.clone(), state.clone());
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    let (selected, opts) = {
                        let s = state.read(cx);
                        (
                            s.selected(),
                            ExportOptions {
                                include_chords: s.include_chords,
                                include_overrides: s.include_overrides,
                            },
                        )
                    };
                    let n = selected.len();
                    let _ = library.update(cx, |this, cx| {
                        this.export_to(
                            default_export_name(),
                            selected,
                            opts,
                            move |path| {
                                let message = format!(
                                    "Exported {} → {}.",
                                    plural_prompts(n),
                                    file_name(path)
                                );
                                ("Prompts exported", message)
                            },
                            window,
                            cx,
                        )
                    });
                }
            };
            let footer = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(10.0))
                        .child(option(
                            "prompt-export:chords",
                            s.include_chords,
                            "Include keyboard shortcuts",
                            |s| s.include_chords = !s.include_chords,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(zpx(4.0))
                                .child(option(
                                    "prompt-export:overrides",
                                    s.include_overrides,
                                    "Include project overrides",
                                    |s| s.include_overrides = !s.include_overrides,
                                ))
                                .child(
                                    div()
                                        .pl(zpx(26.0))
                                        .typed(Type::UiSm)
                                        .line_height(Type::UiSm.leading(PROSE))
                                        .text_color(t.ink_dim)
                                        .child("Overrides only apply if the importer has a project with the same name."),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .border_t_1()
                        .border_color(t.edge)
                        .pt(zpx(12.0))
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink_dim)
                                .child(default_export_name()),
                        )
                        .child(
                            div()
                                .ml_auto()
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .child(Btn::new("prompt-export:cancel", "Cancel").render(
                                    {
                                        let library = library.clone();
                                        move |_, w, cx| {
                                            w.close_dialog(cx);
                                            let _ = library.update(cx, |this, cx| {
                                                this.export = None;
                                                cx.notify();
                                            });
                                        }
                                    },
                                    cx,
                                ))
                                .child(
                                    Btn::new(
                                        "prompt-export:run",
                                        format!("Export {}", plural_prompts(count)),
                                    )
                                    .primary()
                                    .disabled(count == 0 || busy)
                                    .render(run, cx),
                                ),
                        ),
                );
            let library = library.clone();
            sized(dialog, DialogSize::Lg, window)
                .title(
                    div()
                        .typed(Type::Body)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(div().text_color(t.accent).child(icon(Key::Export, Size::Md)))
                        .child("Export prompts"),
                )
                .on_close(move |_, _, cx| {
                    let _ = library.update(cx, |this, cx| {
                        this.export = None;
                        cx.notify();
                    });
                })
                .child(tracked(
                    "prompt-export",
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(zpx(12.0))
                        .child(
                            div()
                                .typed(Type::Ui)
                                .line_height(Type::Ui.leading(PROSE))
                                .text_color(t.ink_dim)
                                .child(format!(
                                    "Writes a .{PROMPTS_FILE_EXT} file anyone on Hyprlayer desktop can import."
                                )),
                        )
                        .child(
                            div()
                                .id("prompt-export-list")
                                .max_h(zpx(320.0))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(zpx(4.0))
                                .children(rows)
                                .children(empty),
                        ),
                ))
                .footer(footer)
        });
        cx.notify();
    }

    /// `openImportDialog`: pick a file, read it here, let the server preview it.
    pub(super) fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        let Some(settings) = self.drafted(cx) else {
            return;
        };
        self.flush(cx);
        self.importing = true;
        cx.notify();
        let taken = taken_chords(&settings);
        self.pick_open(window, cx, move |this, path, window, cx| {
            let Some(path) = path else {
                this.importing = false;
                return cx.notify();
            };
            let client = this.services.connection.read(cx).client();
            let io = this.services.io.clone();
            let chords = taken.clone();
            let read = this.services.io.spawn(async move {
                let at = path.clone();
                let contents = io
                    .handle()
                    .spawn_blocking(move || read_import(&at))
                    .await
                    .unwrap_or_else(|_| Err(UiError::cancelled()))?;
                let client = client.ok_or_else(UiError::disconnected)?;
                let preview = client
                    .preview_prompt_import(contents.clone(), chords)
                    .await?;
                Ok::<_, UiError>((path, contents, preview))
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = read.await.unwrap_or_else(|_| Err(UiError::cancelled()));
                let _ = this.update_in(cx, |this, window, cx| {
                    this.importing = false;
                    match result {
                        Ok((path, contents, preview)) => {
                            let state = ImportState {
                                file: file_name(&path),
                                contents,
                                sha: preview.source_sha256.clone(),
                                source: preview.source.clone(),
                                rows: import_rows(&preview),
                                decisions: HashMap::new(),
                                taken,
                            };
                            this.open_import(state, window, cx);
                        }
                        Err(e) => this.toast("Import failed", e.message, true, cx),
                    }
                    cx.notify();
                });
            })
            .detach();
        });
    }

    fn open_import(&mut self, state: ImportState, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|_| state);
        self.import = Some(state.clone());
        let library = cx.weak_entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let s = state.read(cx);
            let will = will_import_count(&s.rows, &s.decisions);
            let rows: Vec<AnyElement> = s
                .rows
                .iter()
                .map(|row| {
                    let c = &row.candidate;
                    let d = s.decision(&c.key);
                    let skipped =
                        row.conflict.is_some() && d.resolution == PromptConflictAction::Skip;
                    let live = d.include && !skipped;
                    let notes = if live {
                        import_notes(row, d.resolution, |c| chord::format(c, mac()))
                    } else {
                        Vec::new()
                    };
                    let flip = {
                        let (state, key) = (state.clone(), c.key.clone());
                        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                            state.update(cx, |s, _| {
                                let d = s.decision(&key);
                                s.decisions.insert(
                                    key.clone(),
                                    ImportDecision {
                                        include: !d.include,
                                        ..d
                                    },
                                );
                            });
                            window.refresh();
                        }
                    };
                    let choices = (row.conflict.is_some() && d.include).then(|| {
                        let buttons = [
                            (PromptConflictAction::KeepBoth, "Keep both", "keep"),
                            (PromptConflictAction::Replace, "Replace yours", "replace"),
                            (PromptConflictAction::Skip, "Skip", "skip"),
                        ]
                        .into_iter()
                        .map(|(action, text, slug)| {
                            let on = d.resolution == action;
                            let id = format!("prompt-import:{slug}:{}", c.key);
                            let (state, key) = (state.clone(), c.key.clone());
                            tracked(
                                id.clone(),
                                div()
                                    .id(SharedString::from(id))
                                    .relative()
                                    .rounded(zpx(3.0))
                                    .border_1()
                                    .px(zpx(8.0))
                                    .py(zpx(2.0))
                                    .typed(Type::UiSm)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .map(|el| {
                                        if on {
                                            el.border_color(t.accent)
                                                .bg(t.accent)
                                                .text_color(t.accent_ink)
                                        } else {
                                            el.border_color(t.edge)
                                                .bg(t.panel)
                                                .text_color(t.ink_dim)
                                                .hover(move |s| s.text_color(t.ink))
                                        }
                                    })
                                    .on_click(move |_, window, cx| {
                                        state.update(cx, |s, _| {
                                            let d = s.decision(&key);
                                            s.decisions.insert(
                                                key.clone(),
                                                ImportDecision {
                                                    resolution: action,
                                                    ..d
                                                },
                                            );
                                        });
                                        window.refresh();
                                    })
                                    .child(text),
                            )
                        });
                        div()
                            .pl(zpx(26.0))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(zpx(8.0))
                            .child(
                                div()
                                    .typed(Type::UiSm)
                                    .text_color(t.warn_ink)
                                    .child(format!("“{}” already exists:", c.name)),
                            )
                            .child(div().flex().gap(zpx(4.0)).children(buttons))
                    });
                    let check = format!("prompt-import:check:{}", c.key);
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(8.0))
                        .rounded(zpx(8.0))
                        .border_1()
                        .border_color(if row.conflict.is_some() && d.include {
                            t.warn.opacity(0.4)
                        } else {
                            t.edge
                        })
                        .bg(t.panel_2)
                        .px(zpx(12.0))
                        .py(zpx(10.0))
                        .when(!live, |el| el.opacity(0.5))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(10.0))
                                .child(tracked(
                                    check.clone(),
                                    share_check(check, d.include, cx).on_click(flip),
                                ))
                                .child(
                                    div()
                                        .text_color(t.ink_dim)
                                        .child(icon(Key::Prompt, Size::Sm)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::Body)
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(t.ink)
                                        .child(c.name.clone()),
                                )
                                .children(c.chord.as_deref().map(|ch| {
                                    div()
                                        .flex_none()
                                        .rounded(zpx(3.0))
                                        .border_1()
                                        .border_color(t.edge)
                                        .bg(t.surface)
                                        .px(zpx(4.0))
                                        .typed(Type::Meta)
                                        .text_color(t.ink_dim)
                                        .child(chord::format(ch, mac()))
                                }))
                                .child(div().ml_auto().flex_none().child(match row.conflict {
                                    Some(_) => badge("Name conflict", Tone::Warn, cx),
                                    None => badge("New", Tone::Ok, cx),
                                })),
                        )
                        .child(
                            div()
                                .pl(zpx(26.0))
                                .truncate()
                                .typed(Type::UiSm)
                                .text_color(t.ink_dim)
                                .child({
                                    let line = first_line(&c.body);
                                    if line.is_empty() {
                                        "No prompt text".to_string()
                                    } else {
                                        line.to_string()
                                    }
                                }),
                        )
                        .children(choices)
                        .children(notes.into_iter().map(|n| {
                            div()
                                .pl(zpx(26.0))
                                .flex()
                                .items_start()
                                .gap(zpx(8.0))
                                .typed(Type::UiSm)
                                .line_height(Type::UiSm.leading(PROSE))
                                .text_color(t.ink_dim)
                                .child(
                                    div()
                                        .mt(zpx(2.0))
                                        .text_color(t.warn_ink)
                                        .child(icon(Key::Warning, Size::Xs)),
                                )
                                .child(div().flex_1().child(n))
                        }))
                        .into_any_element()
                })
                .collect();
            let another = {
                let library = library.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    let _ = library.update(cx, |this, cx| {
                        this.import = None;
                        this.import(window, cx)
                    });
                }
            };
            let confirm = {
                let (library, state) = (library.clone(), state.clone());
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    let state = state.clone();
                    let _ = library.update(cx, |this, cx| this.apply_import(&state, cx));
                }
            };
            let footer = div()
                .w_full()
                .flex()
                .items_center()
                .gap(zpx(10.0))
                .child(
                    div()
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child(format!("{will} of {} will be imported", s.rows.len())),
                )
                .child(
                    div()
                        .ml_auto()
                        .flex()
                        .items_center()
                        .gap(zpx(8.0))
                        .child(Btn::new("prompt-import:cancel", "Cancel").render(
                            {
                                let library = library.clone();
                                move |_, w, cx| {
                                    w.close_dialog(cx);
                                    let _ = library.update(cx, |this, cx| {
                                        this.import = None;
                                        cx.notify();
                                    });
                                }
                            },
                            cx,
                        ))
                        .child(
                            Btn::new(
                                "prompt-import:run",
                                format!("Import {}", plural_prompts(will)),
                            )
                            .primary()
                            .disabled(will == 0)
                            .render(confirm, cx),
                        ),
                );
            let closing = library.clone();
            sized(dialog, DialogSize::Xl, window)
                .title(
                    div()
                        .typed(Type::Body)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .flex()
                        .items_center()
                        .gap(zpx(10.0))
                        .child(
                            div()
                                .text_color(t.accent)
                                .child(icon(Key::Import, Size::Md)),
                        )
                        .child("Import prompts"),
                )
                .on_close(move |_, _, cx| {
                    let _ = closing.update(cx, |this, cx| {
                        this.import = None;
                        cx.notify();
                    });
                })
                .child(tracked(
                    "prompt-import",
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .gap(zpx(12.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(zpx(8.0))
                                .rounded(zpx(6.0))
                                .bg(t.panel_2.opacity(0.4))
                                .px(zpx(12.0))
                                .py(zpx(10.0))
                                .child(div().text_color(t.ink_dim).child(icon(Key::File, Size::Sm)))
                                .child(
                                    div()
                                        .truncate()
                                        .typed(Type::Meta)
                                        .text_color(t.ink)
                                        .child(s.file.clone()),
                                )
                                .children(s.source.clone().map(|src| {
                                    div()
                                        .flex_none()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(format!("from {src}"))
                                }))
                                .child(tracked(
                                    "prompt-import:another",
                                    div()
                                        .id("prompt-import:another")
                                        .relative()
                                        .ml_auto()
                                        .flex_none()
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .underline()
                                        .cursor_pointer()
                                        .hover(move |s| s.text_color(t.ink))
                                        .on_click(another)
                                        .child("Choose another file"),
                                )),
                        )
                        .child(
                            div()
                                .id("prompt-import-list")
                                .max_h(zpx(400.0))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(zpx(8.0))
                                .children(rows),
                        ),
                ))
                .footer(footer)
        });
        cx.notify();
    }

    /// `runImport`: merges on the server, in the settings store's queue so no patch resends the
    /// copy from before it.
    fn apply_import(&mut self, state: &Entity<ImportState>, cx: &mut Context<Self>) {
        self.import = None;
        let s = state.read(cx);
        let decision = PromptImportDecision {
            source: s.contents.clone(),
            expected_source_sha256: s.sha.clone(),
            mode: PromptImportMode::Merge,
            conflict_actions: conflict_actions(&s.rows, &s.decisions),
            taken_chords: s.taken.clone(),
        };
        let file = s.file.clone();
        self.flush(cx);
        store::write(
            &self.services.settings,
            move |c| async move { c.apply_prompt_import(decision).await },
            move |this: &mut Self, result, cx| {
                match result {
                    Ok(outcome) => {
                        let imported =
                            (outcome.added + outcome.replaced + outcome.renamed) as usize;
                        if imported > 0 {
                            if let Some(id) = outcome.first_id {
                                this.selected = Selected::Custom(id);
                                this.scope = None;
                            }
                            this.toast(
                                "Prompts imported",
                                format!("Imported {} from {file}.", plural_prompts(imported)),
                                false,
                                cx,
                            );
                        }
                    }
                    Err(e) => this.toast("Import failed", e.message, true, cx),
                }
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn share_dump(&self, cx: &App) -> Value {
        json!({
            "export": self.export.as_ref().map(|s| s.read(cx).dump()),
            "import": self.import.as_ref().map(|s| s.read(cx).dump()),
        })
    }
}
