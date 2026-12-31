//! Files and Memory panes for `ChangesPanel`.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::claude::memory::MemoryKeyCheck;
use hyprlayer_core::gitops::DirEntry;
use hyprlayer_core::runtime::workstreams::ProjectMemory;
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::rows::{Tier, row};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::ui::{card, compact_age, file_icon, indent, loading, note_for, spinner, tip};
use super::{ChangesPanel, read};
use crate::features::files::FILE;
use crate::query::fetch;
use crate::tabs::tree::{DOC, TabSpec};

impl ChangesPanel {
    pub(super) fn open_dir(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.open_dirs.remove(&path) {
            self.open_dirs.insert(path.clone());
            let generation = self.dir_gen;
            if let Some(existing) = self.dirs.get(&path) {
                if self.dir_seen_gen.get(&path).copied().unwrap_or(0) < generation {
                    existing.update(cx, |q, cx| q.invalidate(cx));
                    self.dir_seen_gen.insert(path, generation);
                }
            } else {
                let key = (self.workstream.clone(), path.clone());
                let list = fetch(
                    |c: Arc<RpcClient>, (ws, path): (String, String)| async move {
                        c.worktree_list_dir(ws, path).await
                    },
                );
                let q = read(&self.services, key, list, &mut self._subscriptions, cx);
                self.dirs.insert(path.clone(), q);
                self.dir_seen_gen.insert(path, generation);
            }
        }
        cx.notify();
    }

    /// `MemoryList`.
    pub(super) fn render_memory(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        let read = self.memory.as_ref().map(|q| {
            let q = q.read(cx);
            (q.last().cloned(), q.error().cloned())
        });
        let memory = match read {
            None | Some((None, None)) => return vec![loading(&t)],
            Some((_, Some(e))) => return vec![note_for(&e, cx).into_any_element()],
            Some((Some(memory), None)) => memory,
        };
        let body = match memory {
            m if m.key_check == MemoryKeyCheck::Mismatch => card(
                "Memory unavailable",
                t.warn_ink,
                "This Claude Code version keeps project files somewhere hyprlayer does not compute, so memory is hidden here and codex tabs get none. Claude tabs still read and write it.",
                &t,
            ),
            m if m.files.is_empty() => card(
                "No memory yet",
                t.ink,
                div()
                    .flex()
                    .flex_col()
                    .gap(zpx(6.0))
                    .child(
                        "When auto-memory is on, Claude Code writes notes to this folder, and \
                         codex tabs read its index when they start.",
                    )
                    .child(memory_dir(m.dir)),
                &t,
            ),
            m => self.memory_rows(m, cx),
        };
        vec![body]
    }

    fn memory_rows(&self, memory: ProjectMemory, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let rows = memory.files.into_iter().map(|file| {
            let id = format!("changes-memory-file:{}", file.path);
            let spec = TabSpec::keyed(DOC, file.path.clone(), file.name.clone());
            tracked(
                id.clone(),
                row(SharedString::from(id), Tier::Compact, cx)
                    .gap(zpx(8.0))
                    .px(zpx(8.0))
                    .tooltip(tip(file.path))
                    .child(icon(Key::File, IconSize::Xs))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .typed(Type::Ui)
                            .text_color(t.ink)
                            .child(file.name),
                    )
                    .child(
                        div()
                            .flex_none()
                            .typed(Type::UiSm)
                            .text_color(t.ink_dim)
                            .child(compact_age(file.mtime_ms)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx))),
            )
            .into_any_element()
        });
        div().children(rows.collect::<Vec<_>>()).into_any_element()
    }

    pub(super) fn render_dir(
        &self,
        path: &str,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = tokens(cx);
        let Some(query) = self.dirs.get(path) else {
            return Vec::new();
        };
        let (entries, error) = {
            let q = query.read(cx);
            (q.last().cloned(), q.error().cloned())
        };
        match (entries, error) {
            (None, None) => vec![
                div()
                    .py(zpx(4.0))
                    .pl(indent(depth, 8.))
                    .child(spinner(IconSize::Xs, &t))
                    .into_any_element(),
            ],
            (_, Some(e)) => vec![
                div()
                    .px(zpx(4.0))
                    .py(zpx(4.0))
                    .child(note_for(&e, cx))
                    .into_any_element(),
            ],
            (Some(entries), None) => entries
                .into_iter()
                .flat_map(|entry| self.dir_entry(entry, depth, cx))
                .collect(),
        }
    }

    fn dir_entry(&self, entry: DirEntry, depth: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = tokens(cx);
        if !entry.is_dir {
            let id = format!("files-file:{}", entry.path);
            let spec = TabSpec::keyed(FILE, entry.path.clone(), entry.name.clone());
            return vec![
                tracked(
                    id.clone(),
                    row(SharedString::from(id), Tier::Compact, cx)
                        .gap(zpx(8.0))
                        .pl(indent(depth + 1, 8.))
                        .pr(zpx(0.0))
                        .tooltip(tip(entry.path.clone()))
                        .child(file_icon(&entry.name, &t))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink)
                                .child(entry.name),
                        )
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_tab(spec.clone(), cx)),
                        ),
                )
                .into_any_element(),
            ];
        }
        let open = self.open_dirs.contains(&entry.path);
        let id = format!("files-dir:{}", entry.path);
        let dir = entry.path.clone();
        let head = tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(6.0))
                .pl(indent(depth, 8.))
                .pr(zpx(0.0))
                .child(icon(
                    if open {
                        Key::ChevronDown
                    } else {
                        Key::ChevronRight
                    },
                    IconSize::Xs,
                ))
                .child(
                    div()
                        .text_color(t.brand)
                        .child(icon(Key::Folder, IconSize::Xs)),
                )
                .child(
                    div()
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(entry.name),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.open_dir(dir.clone(), cx))),
        )
        .into_any_element();
        let contents = if open {
            self.render_dir(&entry.path, depth + 1, cx)
        } else {
            Vec::new()
        };
        std::iter::once(head).chain(contents).collect()
    }
}

/// The memory folder on one line, cut in the middle so its start and its project's name both
/// show; the whole path is in the tooltip.
fn memory_dir(dir: String) -> AnyElement {
    tracked(
        "changes-memory-dir",
        div()
            .id("changes-memory-dir")
            .relative()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis_middle()
            .font_family(fonts::mono().family)
            .tooltip(tip(dir.clone()))
            .child(dir),
    )
    .into_any_element()
}
