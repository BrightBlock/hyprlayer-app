//! Commits pane: virtualized commit list, expandable commit files and diff opening.

use std::sync::Arc;

use gpui::{
    div, list, AnyElement, App, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::gitops::{CommitEntry, GitFileEntry};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::rows::{row, Tier};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, PROSE};

use super::ui::{card, file_icon, glyph, loading, mono, note_for, relative_time, spinner};
use super::{read, ChangesPanel, LISTED_COMMITS};
use crate::error::UiError;
use crate::features::files::diff::{At, DiffKey};
use crate::features::files::{renamed_label, short_sha};
use crate::list::changed_span;
use crate::query::fetch;

pub(super) enum CommitRow {
    Loading,
    Error(UiError),
    EmptyCard(String),
    Commit { index: usize },
    FilesLoading,
    FilesError(UiError),
    FilesEmpty,
    CommitFile { commit_idx: usize, file_idx: usize },
    MoreFooter { total: usize, base: String },
}

impl ChangesPanel {
    fn expand(&mut self, sha: String, cx: &mut Context<Self>) {
        if !self.expanded.remove(&sha) {
            self.expanded.insert(sha.clone());
            let key = (self.workstream.clone(), sha.clone());
            self.commit_files.entry(sha).or_insert_with(|| {
                let files = fetch(
                    |c: Arc<RpcClient>, (ws, sha): (String, String)| async move {
                        c.worktree_commit_files(ws, sha).await
                    },
                );
                read(&self.services, key, files, &mut self._subscriptions, cx)
            });
        }
        cx.notify();
    }

    pub(super) fn sync_commits_list(&mut self, cx: &App) {
        let mut items: Vec<CommitRow> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        let error = self
            .commits
            .as_ref()
            .and_then(|q| q.read(cx).error().cloned());
        let has_source = self.commits.is_some() || self.commits_slice(cx).is_some();
        if let Some(e) = error {
            keys.push(format!("err:{}", e.message));
            items.push(CommitRow::Error(e));
        } else if !has_source {
            // Commits query not started yet.
        } else if let Some(commits) = self.commits_slice(cx) {
            let (base, ahead) = self
                .view(cx)
                .map(|v| (v.item.base_branch, v.git.base.ahead as usize))
                .unzip();
            if commits.is_empty() {
                let base = base.unwrap_or_else(|| "its base branch".into());
                keys.push(format!("empty:{base}"));
                items.push(CommitRow::EmptyCard(base));
            } else {
                for (index, c) in commits.iter().enumerate() {
                    let open = self.expanded.contains(&c.sha);
                    keys.push(format!("c:{}:{open}", c.sha));
                    items.push(CommitRow::Commit { index });
                    if open {
                        let read = self.commit_files.get(&c.sha).map(|q| {
                            let q = q.read(cx);
                            (q.last().map(Vec::len), q.error().cloned())
                        });
                        match read {
                            None | Some((None, None)) => {
                                keys.push(format!("cf-load:{}", c.sha));
                                items.push(CommitRow::FilesLoading);
                            }
                            Some((_, Some(e))) => {
                                keys.push(format!("cf-err:{}:{}", c.sha, e.message));
                                items.push(CommitRow::FilesError(e));
                            }
                            Some((Some(0), None)) => {
                                keys.push(format!("cf-empty:{}", c.sha));
                                items.push(CommitRow::FilesEmpty);
                            }
                            Some((Some(len), None)) => {
                                for file_idx in 0..len {
                                    keys.push(format!("cf:{}:{file_idx}", c.sha));
                                    items.push(CommitRow::CommitFile {
                                        commit_idx: index,
                                        file_idx,
                                    });
                                }
                            }
                        }
                    }
                }
                if let Some(total) =
                    ahead.filter(|&total| commits.len() == LISTED_COMMITS && total > LISTED_COMMITS)
                {
                    let base = base.unwrap_or_else(|| "<base>".into());
                    keys.push(format!("more:{total}:{base}"));
                    items.push(CommitRow::MoreFooter { total, base });
                }
            }
        } else {
            keys.push("loading".into());
            items.push(CommitRow::Loading);
        }
        if let Some((range, count)) = changed_span(&self.commits_keys, &keys) {
            self.commits_list.splice(range, count);
        }
        self.commits_items = items;
        self.commits_keys = keys;
    }

    pub(super) fn render_commits_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_commits_list(cx);
        let panel = cx.entity();
        #[cfg(test)]
        let built = self.built_commit_rows.clone();
        list(self.commits_list.clone(), move |ix, _window, cx| {
            let t = tokens(cx);
            let this = panel.read(cx);
            let Some(item) = this.commits_items.get(ix) else {
                return div().into_any_element();
            };
            #[cfg(test)]
            built.set(built.get() + 1);
            match item {
                CommitRow::Loading => loading(&t),
                CommitRow::Error(e) => note_for(e, cx).into_any_element(),
                CommitRow::EmptyCard(base) => card(
                    "No commits yet",
                    t.ink,
                    mono(
                        "Commits this workstream adds on top of ",
                        base,
                        " show up here.",
                    ),
                    &t,
                ),
                CommitRow::Commit { index } => {
                    match this.commits_slice(cx).and_then(|c| c.get(*index)) {
                        Some(c) => this.commit_row(c, &panel, cx),
                        None => div().into_any_element(),
                    }
                }
                CommitRow::FilesLoading => div()
                    .py(zpx(4.0))
                    .pl(zpx(26.0))
                    .child(spinner(IconSize::Xs, &t))
                    .into_any_element(),
                CommitRow::FilesError(e) => div()
                    .py(zpx(4.0))
                    .pl(zpx(26.0))
                    .pr(zpx(4.0))
                    .child(note_for(e, cx))
                    .into_any_element(),
                CommitRow::FilesEmpty => div()
                    .pl(zpx(26.0))
                    .pr(zpx(4.0))
                    .pb(zpx(4.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim.opacity(0.7))
                    .child("No files changed.")
                    .into_any_element(),
                CommitRow::CommitFile {
                    commit_idx,
                    file_idx,
                } => {
                    let entry = this
                        .commits_slice(cx)
                        .and_then(|c| c.get(*commit_idx))
                        .and_then(|c| {
                            let file = this
                                .commit_files
                                .get(&c.sha)?
                                .read(cx)
                                .last()?
                                .get(*file_idx)?;
                            Some((c.sha.as_str(), file))
                        });
                    match entry {
                        Some((sha, f)) => this.commit_file(sha, f, &panel, cx),
                        None => div().into_any_element(),
                    }
                }
                CommitRow::MoreFooter { total, base } => div()
                    .px(zpx(6.0))
                    .py(zpx(8.0))
                    .typed(Type::Ui)
                    .line_height(Type::Ui.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child(mono(
                        &format!("Showing the newest {LISTED_COMMITS} of {total} commits. "),
                        &format!("git log {base}..HEAD"),
                        " lists the rest.",
                    ))
                    .into_any_element(),
            }
        })
        .flex_1()
        .min_h_0()
        .p(zpx(12.0))
        .into_any_element()
    }

    fn commit_row(&self, commit: &CommitEntry, panel: &Entity<Self>, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let open = self.expanded.contains(&commit.sha);
        let id = format!("commit:{}", commit.sha);
        let sha = commit.sha.clone();
        let weak = panel.downgrade();
        let head = tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .gap(zpx(8.0))
                .pl(zpx(6.0))
                .pr(zpx(4.0))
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
                        .flex_none()
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(short_sha(&commit.sha).to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .typed(Type::Ui)
                        .text_color(t.ink)
                        .child(commit.subject.clone()),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.expand(sha.clone(), cx));
                }),
        );
        let meta = div()
            .pl(zpx(26.0))
            .pb(zpx(4.0))
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .typed(Type::UiSm)
            .text_color(t.ink_dim)
            .child(commit.author.clone())
            .child("·")
            .child(relative_time(commit.time_ms));
        div().child(head).child(meta).into_any_element()
    }

    fn commit_file(
        &self,
        sha: &str,
        entry: &GitFileEntry,
        panel: &Entity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = format!("commit-file:{sha}:{}", entry.path);
        let (sign, color) = glyph(&entry.change, &t);
        let key = DiffKey {
            at: At::Commit(sha.to_string()),
            path: entry.path.clone(),
        };
        let weak = panel.downgrade();
        tracked(
            id.clone(),
            row(SharedString::from(id), Tier::Compact, cx)
                .w_full()
                .gap(zpx(8.0))
                .pl(zpx(26.0))
                .pr(zpx(4.0))
                .child(
                    div()
                        .w(zpx(12.0))
                        .flex_none()
                        .text_center()
                        .typed(Type::Meta)
                        .font_weight(FontWeight::SEMIBOLD)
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
                        .child(renamed_label(&entry.path, entry.old_path.as_deref(), false)),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.open_diff(key.clone(), cx));
                }),
        )
        .into_any_element()
    }
}
