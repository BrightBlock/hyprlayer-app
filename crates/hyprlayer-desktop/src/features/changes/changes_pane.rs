//! Working-tree Changes pane: file tree caching, virtualized list, docs card and file rows.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, list,
};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use hyprlayer_core::gitops::GitFileEntry;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::rows::{Tier, row};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::ui::{card, doc_kind, doc_tone, file_icon, glyph, indent, loading, note_for, tip};
use super::{ChangesPanel, Layout};
use crate::error::UiError;
use crate::features::files::diff::{At, DiffKey};
use crate::features::files::renamed_label;
use crate::format::doc_title;
use crate::list::changed_span;
use crate::tabs::tree::{DOC, TabSpec};

/// `TreeLevel`'s order: folders first, then `localeCompare`, which ignores case first and puts
/// lowercase before uppercase.
type TreeKey = (bool, String, Reverse<String>);

fn tree_key(name: &str, file: bool) -> TreeKey {
    (file, name.to_lowercase(), Reverse(name.to_string()))
}

/// `buildTree`: each leaf indexes into `status.unstaged` or `status.staged` so the tree can be
/// cached across renders without cloning `GitFileEntry`.
#[derive(Default)]
struct TreeNode {
    entry: Option<usize>,
    children: BTreeMap<TreeKey, TreeNode>,
}

pub(super) struct CachedTrees {
    rev: u64,
    unstaged: TreeNode,
    staged: TreeNode,
}

fn build_tree(entries: &[GitFileEntry]) -> TreeNode {
    entries
        .iter()
        .enumerate()
        .fold(TreeNode::default(), |mut root, (idx, entry)| {
            let parts: Vec<&str> = entry.path.split('/').filter(|p| !p.is_empty()).collect();
            if let Some((leaf, dirs)) = parts.split_last() {
                let parent = dirs.iter().fold(&mut root, |node, dir| {
                    node.children.entry(tree_key(dir, false)).or_default()
                });
                parent
                    .children
                    .entry(tree_key(leaf, true))
                    .or_default()
                    .entry = Some(idx);
            }
            root
        })
}

// WHY: `gpui::list` measures a row without its outer margins, so the gap is padding.
fn below_docs(spaced: bool, row: AnyElement) -> AnyElement {
    if spaced {
        div().w_full().pt(zpx(12.0)).child(row).into_any_element()
    } else {
        row
    }
}

pub(super) enum ChangeRow {
    DocsCard(Vec<(String, &'static str)>),
    Loading {
        spaced: bool,
    },
    Error {
        error: UiError,
        spaced: bool,
    },
    EmptyCard {
        spaced: bool,
    },
    LayoutToggle {
        spaced: bool,
    },
    SectionHead {
        staged: bool,
        count: usize,
        spaced: bool,
    },
    SectionEmpty {
        staged: bool,
    },
    TreeDir {
        staged: bool,
        name: String,
        path: String,
        open: bool,
        depth: usize,
    },
    File {
        staged: bool,
        index: usize,
        depth: usize,
        leaf_only: bool,
    },
}

impl ChangesPanel {
    fn docs_collapsed(&self, cx: &App) -> bool {
        self.services
            .nav
            .upgrade()
            .is_some_and(|n| n.read(cx).state.docs_collapsed)
    }

    fn toggle_docs(&mut self, cx: &mut Context<Self>) {
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, |n, cx| {
                n.state.docs_collapsed = !n.state.docs_collapsed;
                n.save();
                cx.notify();
            });
        }
        cx.notify();
    }

    pub(super) fn open_review(&mut self, cx: &mut Context<Self>) {
        if let Some(nav) = self.services.nav.upgrade() {
            nav.update(cx, crate::seams::open_review_tab);
        }
    }

    pub(super) fn ensure_trees(&mut self, cx: &App) {
        if self
            .cached_trees
            .as_ref()
            .is_some_and(|c| c.rev == self.status_rev)
        {
            return;
        }
        let Some(status) = self.git_status(cx) else {
            return;
        };
        let unstaged = build_tree(&status.unstaged);
        let staged = build_tree(&status.staged);
        self.cached_trees = Some(CachedTrees {
            rev: self.status_rev,
            unstaged,
            staged,
        });
    }

    fn push_tree_items(
        node: &TreeNode,
        prefix: &str,
        depth: usize,
        staged: bool,
        collapsed: &BTreeSet<(bool, String)>,
        entries: &[GitFileEntry],
        out: &mut (Vec<ChangeRow>, Vec<String>),
    ) {
        let side = if staged { "s" } else { "u" };
        for ((_, _, Reverse(name)), child) in &node.children {
            let path = match prefix {
                "" => name.clone(),
                prefix => format!("{prefix}/{name}"),
            };
            match child.entry.filter(|_| child.children.is_empty()) {
                Some(index) => {
                    let entry_path = entries
                        .get(index)
                        .map(|e| e.path.as_str())
                        .unwrap_or_default();
                    out.1.push(format!("f:{side}:{depth}:{entry_path}"));
                    out.0.push(ChangeRow::File {
                        staged,
                        index,
                        depth,
                        leaf_only: true,
                    });
                }
                None => {
                    let open = !collapsed.contains(&(staged, path.clone()));
                    out.1.push(format!("d:{side}:{depth}:{open}:{path}"));
                    out.0.push(ChangeRow::TreeDir {
                        staged,
                        name: name.clone(),
                        path: path.clone(),
                        open,
                        depth,
                    });
                    if open {
                        Self::push_tree_items(
                            child,
                            &path,
                            depth + 1,
                            staged,
                            collapsed,
                            entries,
                            out,
                        );
                    }
                }
            }
        }
    }

    pub(super) fn sync_changes_list(&mut self, cx: &App) {
        let docs: Vec<(String, &'static str)> = self
            .docs
            .as_ref()
            .and_then(|q| q.read(cx).last())
            .into_iter()
            .flatten()
            .filter_map(|d| doc_kind(&d.doc_path).map(|k| (d.doc_path.clone(), k)))
            .collect();
        let has_docs = !docs.is_empty();
        let mut items: Vec<ChangeRow> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        if has_docs {
            let open = !self.docs_collapsed(cx);
            keys.push(format!("docs:{open}:{}", docs.len()));
            items.push(ChangeRow::DocsCard(docs));
        }
        let status_error = self
            .status
            .as_ref()
            .and_then(|q| q.read(cx).error().cloned());
        let has_status_source = self.status.is_some() || self.git_status(cx).is_some();
        if let Some(error) = status_error {
            keys.push(format!("err:{has_docs}:{}", error.message));
            items.push(ChangeRow::Error {
                error,
                spaced: has_docs,
            });
        } else if !has_status_source {
            // Folder workstream has no git status.
        } else if let Some(status) = self.git_status(cx) {
            if status.staged.is_empty() && status.unstaged.is_empty() {
                keys.push(format!("empty-card:{has_docs}"));
                items.push(ChangeRow::EmptyCard { spaced: has_docs });
            } else {
                if self.layout == Layout::Tree {
                    self.ensure_trees(cx);
                }
                let Some(status) = self.git_status(cx) else {
                    return;
                };
                keys.push(format!("toggle:{}:{has_docs}", self.layout.name()));
                items.push(ChangeRow::LayoutToggle { spaced: has_docs });
                for (staged, entries) in [(false, &status.unstaged), (true, &status.staged)] {
                    let side = if staged { "s" } else { "u" };
                    keys.push(format!("head:{side}:{}", entries.len()));
                    items.push(ChangeRow::SectionHead {
                        staged,
                        count: entries.len(),
                        spaced: true,
                    });
                    if entries.is_empty() {
                        keys.push(format!("empty:{side}"));
                        items.push(ChangeRow::SectionEmpty { staged });
                    } else {
                        match self.layout {
                            Layout::List => {
                                for (index, e) in entries.iter().enumerate() {
                                    keys.push(format!("l:{side}:{}", e.path));
                                    items.push(ChangeRow::File {
                                        staged,
                                        index,
                                        depth: 0,
                                        leaf_only: false,
                                    });
                                }
                            }
                            Layout::Tree => {
                                if let Some(trees) = &self.cached_trees {
                                    let root = if staged {
                                        &trees.staged
                                    } else {
                                        &trees.unstaged
                                    };
                                    let mut out =
                                        (std::mem::take(&mut items), std::mem::take(&mut keys));
                                    Self::push_tree_items(
                                        root,
                                        "",
                                        0,
                                        staged,
                                        &self.collapsed,
                                        entries,
                                        &mut out,
                                    );
                                    (items, keys) = out;
                                }
                            }
                        }
                    }
                }
            }
        } else if self.listed_changes(cx) == Some(0) {
            keys.push(format!("empty-card:{has_docs}"));
            items.push(ChangeRow::EmptyCard { spaced: has_docs });
        } else {
            keys.push(format!("loading:{has_docs}"));
            items.push(ChangeRow::Loading { spaced: has_docs });
        }
        if let Some((range, count)) = changed_span(&self.changes_keys, &keys) {
            self.changes_list.splice(range, count);
        }
        self.changes_items = items;
        self.changes_keys = keys;
    }

    pub(super) fn render_changes_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_changes_list(cx);
        let panel = cx.entity();
        list(self.changes_list.clone(), move |ix, _window, cx| {
            let t = tokens(cx);
            let this = panel.read(cx);
            let Some(item) = this.changes_items.get(ix) else {
                return div().into_any_element();
            };
            match item {
                ChangeRow::DocsCard(docs) => this.docs_card(docs, &panel, cx),
                ChangeRow::Loading { spaced } => below_docs(*spaced, loading(&t)),
                ChangeRow::Error { error, spaced } => {
                    below_docs(*spaced, note_for(error, cx).into_any_element())
                }
                ChangeRow::EmptyCard { spaced } => below_docs(
                    *spaced,
                    card(
                        "No changes yet",
                        t.ink,
                        "Edits in this workstream's worktree show up here.",
                        &t,
                    ),
                ),
                ChangeRow::LayoutToggle { spaced } => {
                    below_docs(*spaced, this.layout_toggle(&panel, cx))
                }
                ChangeRow::SectionHead {
                    staged,
                    count,
                    spaced,
                } => this.section_head(*staged, *count, *spaced, &panel, cx),
                ChangeRow::SectionEmpty { staged } => {
                    let side = if *staged { "s" } else { "u" };
                    tracked(
                        format!("changes-empty:{side}"),
                        div()
                            .relative()
                            .w_full()
                            .px(zpx(4.0))
                            .pb(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim.opacity(0.7))
                            .child("Nothing here."),
                    )
                    .into_any_element()
                }
                ChangeRow::TreeDir {
                    staged,
                    name,
                    path,
                    open,
                    depth,
                } => Self::tree_dir(name, path, *open, *depth, *staged, &panel, cx),
                ChangeRow::File {
                    staged,
                    index,
                    depth,
                    leaf_only,
                } => {
                    let entry = this.git_status(cx).and_then(|s| {
                        let slice = if *staged { &s.staged } else { &s.unstaged };
                        slice.get(*index)
                    });
                    match entry {
                        Some(e) => {
                            let label = renamed_label(&e.path, e.old_path.as_deref(), *leaf_only);
                            this.file_row(e, *staged, *depth, label, &panel, cx)
                        }
                        None => div().into_any_element(),
                    }
                }
            }
        })
        .flex_1()
        .min_h_0()
        .p(zpx(12.0))
        .into_any_element()
    }

    /// The List and Tree segments.
    fn layout_toggle(&self, panel: &Entity<Self>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let segments = [Layout::List, Layout::Tree].into_iter().map(|layout| {
            let id = format!("changes-view:{}", layout.name());
            let on = self.layout == layout;
            let weak = panel.downgrade();
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .px(zpx(8.0))
                    .py(zpx(2.0))
                    .map(|b| match layout {
                        Layout::List => b.rounded_l(zpx(5.0)),
                        Layout::Tree => b.rounded_r(zpx(5.0)),
                    })
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .text_color(if on { t.ink } else { t.ink_dim })
                    .when(on, |b| b.bg(t.panel_2))
                    .hover(move |s| s.bg(t.panel_2))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.layout = layout;
                            cx.notify();
                        });
                    })
                    .child(match layout {
                        Layout::List => "List",
                        Layout::Tree => "Tree",
                    }),
            )
        });
        // Flex roots in `gpui::list` shrink to content width unless `w_full()` is set.
        div()
            .w_full()
            .flex()
            .justify_end()
            .child(
                div()
                    .flex()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.edge)
                    .children(segments),
            )
            .into_any_element()
    }

    /// `DocsSection`, collapsible.
    fn docs_card(
        &self,
        docs: &[(String, &'static str)],
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let open = !self.docs_collapsed(cx);
        let label = format!(
            "{} documents, {}",
            if open { "Hide" } else { "Show" },
            docs.len()
        );
        let toggle_weak = panel.downgrade();
        let head = tracked(
            "changes-docs-toggle",
            div()
                .id("changes-docs-toggle")
                .relative()
                .flex()
                .w_full()
                .items_center()
                .px(zpx(4.0))
                .when(open, |el| el.pb(zpx(6.0)))
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.text_color(t.ink))
                .tooltip(tip(label))
                .on_click(move |_, _, cx| {
                    let _ = toggle_weak.update(cx, |this, cx| this.toggle_docs(cx));
                })
                .child(
                    div()
                        .typed(Type::Ui)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Documents"),
                )
                .child(
                    div()
                        .ml_auto()
                        .flex()
                        .w(zpx(12.0))
                        .flex_none()
                        .justify_center()
                        .child(icon(
                            if open {
                                Key::ChevronDown
                            } else {
                                Key::ChevronRight
                            },
                            IconSize::Xs,
                        )),
                ),
        );
        let rows: Vec<AnyElement> = match open {
            false => Vec::new(),
            true => docs
                .iter()
                .map(|(path, kind)| {
                    let id = format!("changes-doc:{path}");
                    let spec = TabSpec::keyed(DOC, path.clone(), doc_title(path));
                    let (bg, ink) = doc_tone(kind, &t);
                    let weak = panel.downgrade();
                    tracked(
                        id.clone(),
                        div()
                            .id(SharedString::from(id))
                            .relative()
                            .flex()
                            .w_full()
                            .items_center()
                            .gap(zpx(8.0))
                            .rounded(zpx(6.0))
                            .px(zpx(6.0))
                            .py(zpx(4.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.5)))
                            .tooltip(tip(path.clone()))
                            .child(icon(Key::File, IconSize::Xs))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .typed(Type::Ui)
                                    .text_color(t.ink)
                                    .child(spec.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px(zpx(6.0))
                                    .py(zpx(2.0))
                                    .rounded(zpx(4.0))
                                    .bg(bg)
                                    .typed(Type::UiSm)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ink)
                                    .child(*kind),
                            )
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| this.open_tab(spec.clone(), cx));
                            }),
                    )
                    .into_any_element()
                })
                .collect(),
        };
        div()
            .rounded(zpx(8.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .p(zpx(8.0))
            .child(head)
            .when(!rows.is_empty(), |el| {
                el.child(div().flex().flex_col().gap(zpx(2.0)).children(rows))
            })
            .into_any_element()
    }

    fn section_head(
        &self,
        staged: bool,
        count: usize,
        spaced: bool,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let (side, title, all_label, all_id) = if staged {
            ("s", "STAGED", "Unstage all", "changes-unstage-all")
        } else {
            ("u", "UNSTAGED", "Stage all", "changes-stage-all")
        };
        let weak = panel.downgrade();
        // Padding (not margin) and `w_full()` so `gpui::list` measures full height and width.
        tracked(
            format!("changes-section:{side}"),
            div()
                .relative()
                .w_full()
                .when(spaced, |el| el.pt(zpx(12.0)))
                .pb(zpx(4.0))
                .px(zpx(4.0))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child(format!("{title} {count}")),
                )
                .when(count > 0, |el| {
                    el.child(tracked(
                        all_id,
                        div()
                            .id(all_id)
                            .relative()
                            .px(zpx(6.0))
                            .py(zpx(2.0))
                            .rounded(zpx(4.0))
                            .typed(Type::Ui)
                            .text_color(t.ink_dim)
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    let paths: Vec<String> = this
                                        .git_status(cx)
                                        .map(|s| {
                                            let list = if staged { &s.staged } else { &s.unstaged };
                                            list.iter().map(|e| e.path.clone()).collect()
                                        })
                                        .unwrap_or_default();
                                    if !paths.is_empty() {
                                        this.git(!staged, paths, window, cx);
                                    }
                                });
                            })
                            .child(all_label),
                    ))
                }),
        )
        .into_any_element()
    }

    fn tree_dir(
        name: &str,
        path: &str,
        open: bool,
        depth: usize,
        staged: bool,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let side = if staged { "s" } else { "u" };
        let id = format!("change-dir:{side}:{path}");
        let key = (staged, path.to_string());
        let weak = panel.downgrade();
        tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .w_full()
                .gap(zpx(4.0))
                .pl(indent(depth, 6.))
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
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(name.to_string()),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if !this.collapsed.remove(&key) {
                            this.collapsed.insert(key.clone());
                        }
                        cx.notify();
                    });
                }),
        )
        .into_any_element()
    }

    fn file_row(
        &self,
        entry: &GitFileEntry,
        staged: bool,
        depth: usize,
        label: String,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let side = if staged { "s" } else { "u" };
        let id = format!("change:{side}:{}", entry.path);
        let toggle_id = format!("change-toggle:{side}:{}", entry.path);
        let group = SharedString::from(format!("{id}-row"));
        let (sign, color) = glyph(&entry.change, &t);
        let at = if staged { At::Staged } else { At::Working };
        let key = DiffKey {
            at,
            path: entry.path.clone(),
        };
        let path = entry.path.clone();
        let panel_menu = panel.clone();
        let toggle = {
            let path = path.clone();
            let weak = panel.downgrade();
            tracked(
                toggle_id.clone(),
                div()
                    .id(SharedString::from(toggle_id))
                    .relative()
                    .size(zpx(20.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.0))
                    .text_color(t.ink_dim)
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.))
                    .hover(move |s| s.bg(t.edge.opacity(0.7)).text_color(t.ink))
                    .tooltip(tip(if staged { "Unstage" } else { "Stage" }))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = weak.update(cx, |this, cx| {
                            this.git(!staged, vec![path.clone()], window, cx)
                        });
                    })
                    .child(icon(
                        if staged { Key::ArrowUp } else { Key::ArrowDown },
                        IconSize::Sm,
                    )),
            )
        };
        let menu_key = key.clone();
        let open_weak = panel.downgrade();
        let el = row(SharedString::from(id.clone()), Tier::Compact, cx)
            .w_full()
            .group(group)
            .gap(zpx(8.0))
            .pl(indent(depth, 6.))
            .pr(zpx(4.0))
            .child(
                div()
                    .w(zpx(12.0))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .typed(Type::Meta)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(sign),
            )
            .child(file_icon(&entry.path, &t))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink)
                    .child(label),
            )
            .child(toggle)
            .on_click(move |_, _, cx| {
                let _ = open_weak.update(cx, |this, cx| this.open_diff(key.clone(), cx));
            })
            .context_menu(move |menu, _, _| {
                let item = |id: &'static str, label: &'static str| {
                    PopupMenuItem::element(move |_, _| tracked(id, div().relative().child(label)))
                };
                let (p1, p2, p3) = (panel_menu.clone(), panel_menu.clone(), panel_menu.clone());
                let (path1, path2) = (path.clone(), path.clone());
                let key = menu_key.clone();
                menu.item(
                    item(
                        "change-menu:toggle",
                        if staged { "Unstage" } else { "Stage" },
                    )
                    .on_click(move |_, window, cx| {
                        p1.update(cx, |p, cx| p.git(!staged, vec![path1.clone()], window, cx))
                    }),
                )
                .item(
                    item("change-menu:diff", "Open diff").on_click(move |_, _, cx| {
                        p2.update(cx, |p, cx| p.open_diff(key.clone(), cx))
                    }),
                )
                .when(!staged, |menu| {
                    menu.item(item("change-menu:discard", "Discard changes…").on_click(
                        move |_, window, cx| {
                            p3.update(cx, |p, cx| p.confirm_discard(path2.clone(), window, cx))
                        },
                    ))
                })
            });
        tracked(id, el).into_any_element()
    }
}
