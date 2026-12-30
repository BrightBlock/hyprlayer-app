//! Git header, PR card, branch target, popovers and pane tabs for `ChangesPanel`.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, Context, Div, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, div, relative,
};
use hyprlayer_core::claude::memory::MemoryKeyCheck;
use hyprlayer_core::pr::{
    ChecksState, PrLookup, PrLookupFailure, PrState, PrStatus, ReviewDecision,
};
use hyprlayer_core::worktree::PullOutcome;
use hyprlayer_models::{MergeApproval, MergeEntryState, MergePlace};
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::button::icon_button;
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::note::dismissible;
use hyprlayer_ui::popover::{menu_item, popover, trigger};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};

use super::ui::{
    ahead_behind, busy_glyph, fast_forward_label, git_button, plural, pr_face, pr_pill, pr_unknown,
    quota_low, short_branch, spinner, tail_first, tinted, tip,
};
use super::{ChangesPanel, Pane, commit, committing, merge, ship};

const ATTACH: &str = "Attach an existing PR…";

/// The target-branch menu, read from the panel on every frame it is open.
fn base_menu_content(weak: &WeakEntity<ChangesPanel>, cx: &App) -> Div {
    let t = tokens(cx);
    let Some(panel) = weak.upgrade() else {
        return div();
    };
    let p = panel.read(cx);
    let Some(view) = p.view(cx) else {
        return div();
    };
    let base_short = short_branch(&view.item.base_branch).to_string();
    let bases = p.bases.as_ref().map(|q| q.read(cx));
    let refreshing = p.calls.refetch_bases.running() || bases.is_some_and(|q| !q.settled());
    let loading = bases.is_none_or(|q| q.last().is_none() && !q.settled());
    let choices: Vec<(String, String)> = bases
        .and_then(|q| q.last())
        .map(|b| {
            b.branches
                .iter()
                .filter(|b| b.starts_with("origin/"))
                .map(|b| (b.clone(), short_branch(b).to_string()))
                .filter(|(_, label)| *label != view.item.branch)
                .collect()
        })
        .unwrap_or_default();
    let refresh = {
        let weak = weak.clone();
        tracked(
            "changes-base-refresh",
            div()
                .id("changes-base-refresh")
                .relative()
                .size(zpx(20.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(4.0))
                .text_color(t.ink_dim)
                .tooltip(tip("Fetch & prune, then refresh branches"))
                .child(busy_glyph(refreshing, Key::Sync, IconSize::Sm, &t))
                .when(refreshing, |b| b.opacity(0.5))
                .when(!refreshing, |b| {
                    b.cursor_pointer()
                        .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |p, cx| p.refetch_bases(window, cx));
                        })
                }),
        )
    };
    let list: Vec<AnyElement> = if loading {
        vec![
            div()
                .flex()
                .justify_center()
                .py(zpx(12.0))
                .child(spinner(IconSize::Sm, &t))
                .into_any_element(),
        ]
    } else if choices.is_empty() {
        let hint = if refreshing { "" } else { ", try refreshing" };
        vec![
            div()
                .px(zpx(8.0))
                .py(zpx(6.0))
                .typed(Type::Ui)
                .text_color(t.ink_dim)
                .child(format!("No remote branches{hint}."))
                .into_any_element(),
        ]
    } else {
        choices
            .into_iter()
            .map(|(base, label)| {
                let current = label == base_short;
                let id = format!("changes-base:{label}");
                let weak = weak.clone();
                tracked(
                    id.clone(),
                    div()
                        .id(SharedString::from(id))
                        .relative()
                        .flex()
                        .w_full()
                        .items_center()
                        .gap(zpx(8.0))
                        .rounded(zpx(4.0))
                        .px(zpx(8.0))
                        .py(zpx(6.0))
                        .typed(Type::Meta)
                        .text_color(if current { t.ink } else { t.ink_dim })
                        .cursor_pointer()
                        .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                        .child(icon(Key::Branch, IconSize::Sm))
                        .child(div().min_w_0().flex_1().truncate().child(label))
                        .when(current, |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim.opacity(0.7))
                                    .child("current"),
                            )
                        })
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |p, cx| p.pick_base(base.clone(), window, cx));
                        }),
                )
                .into_any_element()
            })
            .collect()
    };
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(zpx(8.0))
                .px(zpx(8.0))
                .py(zpx(4.0))
                .child(
                    div()
                        .typed(Type::Label)
                        .text_color(t.ink_dim)
                        .child("TARGET BRANCH"),
                )
                .child(refresh),
        )
        .child(
            div()
                .id("changes-base-list")
                .max_h(zpx(240.0))
                .overflow_y_scroll()
                .children(list),
        )
}

impl ChangesPanel {
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.folder {
            return None;
        }
        let t = tokens(cx);
        let view = self.view(cx)?;
        let base = short_branch(&view.item.base_branch).to_string();
        let changed = self.changed(cx);
        let fetching = self.calls.fetch.running();
        let ship =
            self.ship_gate(cx)
                .filter(|g| g.ready || g.blocked.is_some())
                .map(|gate| {
                    let off = !gate.open();
                    if self.lookup(cx).is_none() {
                        return div().flex_1().h(zpx(36.0)).into_any_element();
                    }
                    tracked(
                        "changes-ship",
                        git_button("changes-ship", Key::PullRequest, "Ship", true, off, &t, cx)
                            .when(!off, |b| {
                                b.on_click(
                                    cx.listener(|this, _, window, cx| this.ship_check(window, cx)),
                                )
                            }),
                    )
                    .into_any_element()
                });
        let commit = (changed > 0).then(|| {
            let busy = committing(&self.workstream, cx).is_some();
            tracked(
                "changes-commit",
                git_button(
                    "changes-commit",
                    Key::Commit,
                    format!("Commit · {changed}"),
                    false,
                    busy,
                    &t,
                    cx,
                )
                .when(!busy, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        let reuse =
                            this.services.nav.upgrade().and_then(|n| {
                                commit::live_session(n.read(cx), &this.workstream, cx)
                            });
                        this.commit(reuse, cx);
                    }))
                }),
            )
        });
        let fetch = tracked(
            "changes-fetch",
            icon_button("changes-fetch", false, fetching, cx)
                .tooltip(tip("Fetch remote. Refreshes ahead/behind and PR status"))
                .child(busy_glyph(fetching, Key::Sync, IconSize::Sm, &t))
                .when(!fetching, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| this.fetch_remote(window, cx)))
                }),
        );
        let card = self.pr_card(&view, cx);
        Some(
            div()
                .flex_none()
                .border_b_1()
                .border_color(t.edge)
                .child(
                    div()
                        .h(zpx(36.0))
                        .px(zpx(12.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(zpx(8.0))
                        .child(div().typed(Type::Label).text_color(t.ink_dim).child("GIT"))
                        .child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap(zpx(6.0))
                                .child(ahead_behind(
                                    view.git.base.ahead,
                                    view.git.base.behind,
                                    &base,
                                    &t,
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .min_w_0()
                                        .max_w(zpx(160.0))
                                        .typed(Type::UiSm)
                                        .text_color(t.ink_dim)
                                        .child(div().flex_none().child("vs\u{a0}"))
                                        .child(tail_first(base.clone())),
                                )
                                .child(fetch),
                        ),
                )
                .child(
                    div()
                        .px(zpx(12.0))
                        .pb(zpx(12.0))
                        .flex()
                        .flex_col()
                        .gap(zpx(10.0))
                        .child(card)
                        .when(commit.is_some() || ship.is_some(), |el| {
                            el.child(div().flex().gap(zpx(8.0)).children(commit).children(ship))
                        }),
                )
                .into_any_element(),
        )
    }

    fn automerge(&self, cx: &App) -> bool {
        self.settings
            .read(cx)
            .view()
            .is_some_and(|s| s.git.automerge)
    }

    pub(super) fn merge_rules(&self, pr: &PrStatus, cx: &App) -> merge::Merge {
        merge::merge(
            pr,
            self.automerge(cx),
            self.calls.merge.running(),
            self.merge_line_enabled(cx),
        )
    }

    /// `PrStatusBar`.
    fn pr_bar(
        &self,
        pr: &PrStatus,
        failure: Option<&PrLookupFailure>,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = tokens(cx);
        let rules = self.merge_rules(pr, cx);
        let open = pr.state == PrState::Open;
        let pending = self.calls.merge.running();
        let number = pr.number;
        let url = pr.url.clone();
        let stale = failure.map(|cause| match cause {
            PrLookupFailure::RateLimited { .. } => quota_low(ship::failure_text(cause), &t),
            cause => div()
                .id("changes-pr-stale")
                .typed(Type::UiSm)
                .text_color(t.warn_ink)
                .tooltip(tip("The last PR status GitHub returned"))
                .child(format!("Stale: {}", ship::failure_text(cause)))
                .into_any_element(),
        });
        let fix_ci = (open && pr.checks.state == ChecksState::Failing).then(|| {
            tinted(
                "changes-pr-fix-ci",
                "Fix CI",
                "Hand the failing checks to the agent to fix on this branch",
                (t.bad, t.bad),
                cx.listener(move |this, _, _, cx| this.address(ship::Feedback::Ci, number, cx)),
            )
        });
        let address =
            (open && pr.review_decision == Some(ReviewDecision::ChangesRequested)).then(|| {
                tinted(
                    "changes-pr-address",
                    "Address comments",
                    "Hand the review feedback to the agent to address on this branch",
                    (t.warn, t.warn_ink),
                    cx.listener(move |this, _, _, cx| {
                        this.address(ship::Feedback::Comments, number, cx)
                    }),
                )
            });
        let in_line = self.merge_line_entry(cx);
        let merge = open.then(|| match &in_line {
            Some((line, entry)) => self.in_line_popover(line, entry, pending, cx),
            None => self.merge_popover(&rules, pending, cx),
        });
        let archive = (pr.state == PrState::Merged).then(|| {
            let (nav, ws) = (self.services.nav.clone(), self.workstream.clone());
            tinted(
                "changes-pr-archive",
                "Archive",
                "Merged. Archive this workstream. You can restore it for 30 days.",
                (t.stages.revise, t.stages.revise),
                move |_, window, cx| {
                    let _ = nav.update(cx, |n, cx| n.archive_dialog(&ws, window, cx));
                },
            )
        });
        let reason = (open && in_line.is_none() && !rules.can && !pending).then(|| {
            tracked(
                "changes-pr-merge-reason",
                div()
                    .relative()
                    .w_full()
                    .typed(Type::UiSm)
                    .line_height(Type::UiSm.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child(rules.reason.clone()),
            )
        });
        let github_checks = (open
            && !pending
            && self.merge_line_enabled(cx)
            && match &in_line {
                None => rules.can && pr.checks.state == ChecksState::Pending,
                Some((_, entry)) => {
                    matches!(entry.state, MergeEntryState::Waiting { .. })
                        && (entry.github_checks_pending || pr.checks.state == ChecksState::Pending)
                }
            })
        .then(|| {
            tracked(
                "changes-pr-github-checks",
                div()
                    .relative()
                    .w_full()
                    .typed(Type::UiSm)
                    .line_height(Type::UiSm.leading(PROSE))
                    .text_color(t.ink_dim)
                    .child("GitHub checks"),
            )
        });
        let error = self.calls.merge.failed().map(|e| {
            tracked(
                "changes-pr-merge-error",
                div().relative().w_full().child(dismissible(
                    "changes-pr-merge-dismiss",
                    e.message.clone(),
                    e.remedy.clone(),
                    cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.merge, cx)),
                    cx,
                )),
            )
        });
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(zpx(6.0))
            .child(tracked(
                "changes-pr",
                pr_face(pr.number, &t)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.7)))
                    .tooltip(tip(format!("{}\n{}", pr.title, pr.url)))
                    .on_click(move |_, _, cx| crate::effects::open_link(url.clone(), cx)),
            ))
            .when(pr.state == PrState::Closed, |el| {
                el.child(
                    pr_pill("changes-pr-closed")
                        .border_color(t.edge)
                        .bg(t.panel)
                        .text_color(t.ink_dim)
                        .child("Closed"),
                )
            })
            .children(stale)
            .children(fix_ci)
            .children(address)
            .children(merge)
            .children(archive)
            .children(reason)
            .children(github_checks)
            .children(error)
    }

    /// The Merge button and its methods menu.
    fn merge_popover(
        &self,
        rules: &merge::Merge,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let can = rules.can && self.services.connection.read(cx).client().is_some();
        let button =
            hyprlayer_ui::button::ButtonFrame::slanted_ship("changes-pr-merge", 28.0, !can, cx)
                .relative()
                .flex()
                .h(zpx(28.0))
                .flex_none()
                .items_center()
                .justify_center()
                .gap(zpx(6.0))
                .px(zpx(10.0))
                .typed(Type::Body)
                .font_weight(FontWeight::SEMIBOLD)
                .when(!self.merge_menu, |b| b.tooltip(tip(rules.reason.clone())))
                .children(pending.then(|| spinner(IconSize::Xs, &t)))
                .child(rules.label());
        if !can {
            return tracked("changes-pr-merge", button).into_any_element();
        }
        let weak = cx.weak_entity();
        let close = weak.clone();
        popover("changes-pr-merge-menu")
            .anchor(Anchor::TopRight)
            .open(self.merge_menu)
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| {
                    this.merge_menu = *open;
                    cx.notify();
                });
            })
            .min_w(zpx(176.0))
            .p(zpx(4.0))
            .rounded(zpx(6.0))
            .border_color(t.edge)
            .bg(t.panel)
            .trigger(trigger(tracked("changes-pr-merge", button)))
            .content(move |_, _, cx| {
                div().flex().flex_col().children(merge::METHODS.iter().map(
                    |&(method, key, label)| {
                        let weak = weak.clone();
                        menu_item(
                            format!("changes-pr-merge:{key}"),
                            label,
                            false,
                            false,
                            None,
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |p, cx| p.merge(method, window, cx));
                        })
                    },
                ))
            })
            .into_any_element()
    }

    fn in_line_popover(
        &self,
        line: &hyprlayer_models::MergeLine,
        entry: &hyprlayer_models::MergeEntry,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let connected = self.services.connection.read(cx).client().is_some();
        let label = crate::state::merge_line::entry_place_pill(line, entry);
        let can_next = connected && crate::state::merge_line::can_move_next(line, entry);
        let can_take_out = connected
            && !matches!(
                entry.state,
                MergeEntryState::Merging { .. } | MergeEntryState::Merged { .. }
            );
        let approve: Option<(String, String, MergeApproval, String)> = (connected
            && crate::state::merge_line::entry_needs_ok(entry))
        .then(|| {
            entry
                .group_id
                .as_deref()
                .and_then(|gid| line.groups.iter().find(|g| g.id == gid))
                .and_then(|g| {
                    g.needs_ok.clone().map(|approval| {
                        (
                            line.project_path.clone(),
                            line.target.clone(),
                            approval,
                            crate::state::merge_line::approve_label(g.workstream_ids.len()),
                        )
                    })
                })
        })
        .flatten();
        let interactive = can_next || can_take_out || approve.is_some();
        let button = pr_pill("changes-pr-merge")
            .border_color(t.edge)
            .bg(t.panel)
            .text_color(t.ink)
            .when(interactive, |b| {
                b.cursor_pointer().hover(move |s| s.bg(t.edge.opacity(0.5)))
            })
            .children(pending.then(|| spinner(IconSize::Xs, &t)))
            .child(label)
            .when(interactive, |b| {
                b.child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronDown, IconSize::Xs)),
                )
            });
        if !interactive {
            return tracked("changes-pr-merge", button).into_any_element();
        }
        let weak = cx.weak_entity();
        let close = weak.clone();
        popover("changes-pr-merge-menu")
            .anchor(Anchor::TopRight)
            .open(self.merge_menu)
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| {
                    this.merge_menu = *open;
                    cx.notify();
                });
            })
            .min_w(zpx(176.0))
            .p(zpx(4.0))
            .rounded(zpx(6.0))
            .border_color(t.edge)
            .bg(t.panel)
            .trigger(trigger(tracked("changes-pr-merge", button)))
            .content(move |_, _, cx| {
                let mut items: Vec<AnyElement> = Vec::new();
                if let Some((project, target, approval, label)) = approve.clone() {
                    let weak = weak.clone();
                    let approve_id = format!("changes-pr-merge:approve:{}", approval.0);
                    items.push(
                        tracked(
                            "changes-pr-merge:approve",
                            menu_item(approve_id, label, false, false, None, cx).on_click(
                                move |_, _, cx| {
                                    let _ = weak.update(cx, |p, cx| {
                                        p.approve_in_merge_line(
                                            project.clone(),
                                            target.clone(),
                                            approval.clone(),
                                            cx,
                                        );
                                    });
                                },
                            ),
                        )
                        .into_any_element(),
                    );
                }
                if can_next {
                    let weak = weak.clone();
                    items.push(
                        menu_item(
                            "changes-pr-merge:next",
                            "Merge next",
                            false,
                            false,
                            None,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |p, cx| {
                                p.move_in_merge_line(MergePlace::Next, cx);
                            });
                        })
                        .into_any_element(),
                    );
                }
                if can_take_out {
                    let weak = weak.clone();
                    items.push(
                        menu_item(
                            "changes-pr-merge:take-out",
                            "Take out of queue",
                            false,
                            false,
                            None,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |p, cx| p.take_out_of_merge_line(cx));
                        })
                        .into_any_element(),
                    );
                }
                div().flex().flex_col().children(items)
            })
            .into_any_element()
    }

    /// `GitPanel`'s "Pull Request" card.
    fn pr_card(&self, view: &WorkstreamView, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let lookup = self.lookup(cx).cloned();
        let known = lookup.as_ref().and_then(PrLookup::known).cloned();
        let pr_base = known
            .as_ref()
            .map_or(String::new(), |pr| pr.base_ref_name.clone());
        let base_short = short_branch(&view.item.base_branch).to_string();
        let branch = view.git.branch.clone().unwrap_or(view.item.branch.clone());
        // pull_upstream is `merge --ff-only`, so it only applies with nothing local to replay.
        let fast_forward = view
            .git
            .upstream
            .clone()
            .filter(|u| u.ahead == 0 && u.behind > 0);
        let base_behind = match branch == base_short {
            true => 0,
            false => view.git.base.behind,
        };
        let pulling = match fast_forward {
            Some(_) => self.calls.pull_branch.running(),
            None => self.calls.update.running(),
        };
        let conflicts = match self.calls.update.done() {
            Some(PullOutcome::Conflicts { files }) => Some(files.len()),
            _ => None,
        };
        let failure = match &lookup {
            Some(PrLookup::Failed { cause, .. }) => Some(cause.clone()),
            _ => None,
        };
        let pr_line = match (&lookup, &known) {
            (None, _) => Some(match view.item.observed_pr {
                Some(pr) => div()
                    .flex()
                    .child(tracked("changes-pr", pr_face(pr.number, &t)))
                    .into_any_element(),
                None => div()
                    .invisible()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .child(ATTACH)
                    .into_any_element(),
            }),
            (Some(PrLookup::NoPr), _) => Some(
                div()
                    .flex()
                    .child(tracked(
                        "changes-attach-pr",
                        div()
                            .id("changes-attach-pr")
                            .relative()
                            .typed(Type::Ui)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.accent)
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .on_click({
                                let (nav, ws) =
                                    (self.services.nav.clone(), self.workstream.clone());
                                move |_, window, cx| {
                                    let _ =
                                        nav.update(cx, |n, cx| n.attach_pr_dialog(&ws, window, cx));
                                }
                            })
                            .child(ATTACH),
                    ))
                    .into_any_element(),
            ),
            (_, Some(pr)) => Some(self.pr_bar(pr, failure.as_ref(), cx).into_any_element()),
            (Some(PrLookup::NotGitHub), None) => None,
            (Some(lookup), None) => Some(pr_unknown(lookup, &t)),
        };
        let update =
            ((fast_forward.is_some() || base_behind > 0) && conflicts.is_none()).then(|| {
                let ff = fast_forward.clone();
                let title = match &ff {
                    Some(u) => fast_forward_label(&u.name, u.behind),
                    None => format!(
                        "Update from {}, pulling {base_behind} new commit{} in",
                        view.item.base_branch,
                        plural(base_behind as usize)
                    ),
                };
                tracked(
                    "changes-update",
                    div()
                        .id("changes-update")
                        .relative()
                        .flex()
                        .h(zpx(28.0))
                        .flex_none()
                        .items_center()
                        .gap(zpx(6.0))
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel)
                        .px(zpx(10.0))
                        .typed(Type::Body)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.ink_dim)
                        .tooltip(tip(title))
                        .child(busy_glyph(pulling, Key::Pull, IconSize::Sm, &t))
                        .child("Update")
                        .when(pulling, |b| b.opacity(0.6))
                        .when(!pulling, |b| {
                            b.cursor_pointer()
                                .hover(move |s| s.bg(t.edge.opacity(0.5)).text_color(t.ink))
                                .on_click(cx.listener(move |this, _, window, cx| match ff {
                                    Some(_) => this.pull_branch(window, cx),
                                    None => this.update_from_base(window, cx),
                                }))
                        }),
                )
            });
        let up_to_date = matches!(self.calls.update.done(), Some(PullOutcome::UpToDate));
        let update_error = self.calls.update.failed().map(|e| {
            dismissible(
                "changes-update-dismiss",
                e.message.clone(),
                e.remedy.clone(),
                cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.update, cx)),
                cx,
            )
        });
        let pull_error = self.calls.pull_branch.failed().map(|e| {
            dismissible(
                "changes-pull-branch-dismiss",
                e.message.clone(),
                e.remedy.clone(),
                cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.pull_branch, cx)),
                cx,
            )
        });
        tracked(
            "changes-pr-card",
            div()
                .relative()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .rounded(zpx(8.0))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .p(zpx(10.0)),
        )
        .child(tracked(
            "changes-pr-heading",
            div()
                .relative()
                .min_w_0()
                .truncate()
                .typed(Type::Label)
                .text_color(t.ink_dim)
                .child("PULL REQUEST"),
        ))
            .child(self.branch_target(view, &pr_base, cx))
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(zpx(8.0))
                    .child(div().min_w_0().flex_1().children(pr_line))
                    .children(update),
            )
            .children(conflicts.map(|n| {
                tracked(
                    "changes-conflicts",
                    div()
                        .relative()
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(t.bad.opacity(0.4))
                        .bg(t.bad.opacity(0.1))
                        .px(zpx(8.0))
                        .py(zpx(6.0))
                        .typed(Type::UiSm)
                        .line_height(Type::UiSm.leading(PROSE))
                        .text_color(t.bad)
                        .child(format!(
                            "Merge conflicts in {n} file{}, resolve them in the Changes panel below, then commit.",
                            plural(n)
                        )),
                )
            }))
            .when(up_to_date, |el| {
                el.child(
                    div()
                        .px(zpx(4.0))
                        .typed(Type::UiSm)
                        .text_color(t.ink_dim)
                        .child("Already up to date."),
                )
            })
            .children(update_error)
            .children(pull_error)
    }

    /// `BranchTargetRow`.
    fn branch_target(&self, view: &WorkstreamView, pr_base: &str, cx: &mut Context<Self>) -> Div {
        let t = tokens(cx);
        let item = &view.item;
        let base_short = short_branch(&item.base_branch).to_string();
        let retargeted = !pr_base.is_empty() && pr_base != base_short;
        let detached = view.git.exists && view.git.branch.is_none();
        let branch = view.git.branch.clone().unwrap_or(item.branch.clone());
        let setting = self.calls.set_base.running();
        let chip_title = match (detached, branch == item.branch) {
            (true, _) => format!(
                "{}, HEAD is detached (rebase or bisect in progress)",
                item.branch
            ),
            (false, true) => format!("{branch} → {base_short}"),
            (false, false) => format!(
                "{branch} (workstream branch {}) → {base_short}",
                item.branch
            ),
        };
        let chip = div()
            .id("changes-branch")
            .relative()
            .flex()
            .min_w_0()
            .flex_1()
            .items_center()
            .gap(zpx(6.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel)
            .px(zpx(8.0))
            .h(zpx(25.0))
            .tooltip(tip(chip_title))
            .child(
                div()
                    .flex_none()
                    .text_color(if detached { t.warn_ink } else { t.ok })
                    .child(icon(Key::Branch, IconSize::Xs)),
            )
            .child(
                tail_first(if detached {
                    "detached HEAD".to_string()
                } else {
                    branch.clone()
                })
                .typed(Type::Meta)
                .text_color(t.ink),
            );
        let base_title = if retargeted {
            format!(
                "The PR targets {pr_base}; this workstream targets {}, click to change",
                item.base_branch
            )
        } else {
            format!("Merge target: {}, click to change", item.base_branch)
        };
        let base_button = tracked(
            "changes-base",
            div()
                .id("changes-base")
                .relative()
                .flex()
                .max_w_full()
                .items_center()
                .gap(zpx(4.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_color(match retargeted {
                    true => t.warn.opacity(0.4),
                    false => t.edge,
                })
                .bg(match retargeted {
                    true => t.warn.opacity(0.1),
                    false => t.panel,
                })
                .px(zpx(8.0))
                .h(zpx(25.0))
                .typed(Type::Meta)
                .text_color(match retargeted {
                    true => t.warn_ink,
                    false => t.ink,
                })
                .when(!self.base_menu, |b| b.tooltip(tip(base_title)))
                .when(setting, |b| b.opacity(0.6).child(spinner(IconSize::Xs, &t)))
                .when(!setting, |b| {
                    b.cursor_pointer().hover(move |s| {
                        s.bg(match retargeted {
                            true => t.warn.opacity(0.2),
                            false => t.edge.opacity(0.5),
                        })
                    })
                })
                .child(tail_first(if retargeted {
                    pr_base.to_string()
                } else {
                    base_short.clone()
                }))
                .child(
                    div()
                        .flex_none()
                        .text_color(t.ink_dim)
                        .child(icon(Key::ChevronDown, IconSize::Xs)),
                ),
        );
        let base = match setting {
            true => base_button.into_any_element(),
            false => self.base_popover(base_button, cx),
        };
        let upstream = view
            .git
            .upstream
            .clone()
            .filter(|u| u.behind > 0 && (u.ahead > 0 || branch != base_short))
            .map(|u| {
                let (label, title) = match u.ahead > 0 {
                    true => (
                        format!("↑{} ↓{}", u.ahead, u.behind),
                        format!("Diverged from {}; rebase or merge in a terminal", u.name),
                    ),
                    false => (
                        format!("↓{}", u.behind),
                        format!(
                            "{} commit{} behind {}; Update fast-forwards them in",
                            u.behind,
                            plural(u.behind as usize),
                            u.name
                        ),
                    ),
                };
                div()
                    .id("changes-upstream")
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(t.warn.opacity(0.4))
                    .bg(t.warn.opacity(0.1))
                    .px(zpx(6.0))
                    .h(zpx(25.0))
                    .typed(Type::Meta)
                    .tabular()
                    .text_color(t.warn_ink)
                    .tooltip(tip(title))
                    .child(label)
            });
        let base_error = self.calls.set_base.failed().map(|e| {
            dismissible(
                "changes-set-base-dismiss",
                e.message.clone(),
                e.remedy.clone(),
                cx.listener(|this, _, _, cx| this.dismiss(|c| &mut c.set_base, cx)),
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap(zpx(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .child(tracked("changes-branch", chip))
                    .child(
                        div()
                            .flex_none()
                            .typed(Type::Body)
                            .text_color(t.ink_dim)
                            .child("→"),
                    )
                    .child(
                        div()
                            .relative()
                            .min_w_0()
                            .max_w(relative(0.45))
                            .flex_none()
                            .child(base),
                    )
                    .children(upstream),
            )
            .children(base_error)
    }

    /// The base button's "Target branch" menu.
    fn base_popover(&self, button: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let weak = cx.weak_entity();
        let close = weak.clone();
        popover("changes-base-menu")
            .anchor(Anchor::TopRight)
            .open(self.base_menu)
            .on_open_change(move |open, _, cx| {
                let _ = close.update(cx, |this, cx| this.base_menu(*open, cx));
            })
            .w(zpx(224.0))
            .p(zpx(4.0))
            .rounded(zpx(6.0))
            .border_color(t.edge)
            .bg(t.panel)
            .trigger(trigger(button))
            .content(move |_, _, cx| base_menu_content(&weak, cx))
            .into_any_element()
    }

    pub(super) fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let panes: &[Pane] = if self.folder {
            &[Pane::Files]
        } else {
            &[Pane::Changes, Pane::Commits, Pane::Files]
        };
        let tabs = panes.iter().map(|&pane| {
            let id = format!("changes-pane:{}", pane.name());
            let on = self.pane == pane;
            tracked(
                id.clone(),
                div()
                    .id(SharedString::from(id))
                    .relative()
                    .px(zpx(8.0))
                    .py(zpx(4.0))
                    .rounded(zpx(6.0))
                    .typed(Type::Ui)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .text_color(if on { t.ink } else { t.ink_dim })
                    .when(on, |el| el.bg(t.panel_2))
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(pane, cx)))
                    .child(pane.label()),
            )
        });
        let dim = |n: String| hyprlayer_ui::badge::badge(n, hyprlayer_ui::badge::Tone::Dim, cx);
        let count = match self.pane {
            Pane::Changes => Some(dim(self.changed(cx).to_string())),
            Pane::Memory => self
                .memory
                .as_ref()
                .and_then(|q| q.read(cx).last())
                .map(|m| match m.key_check {
                    MemoryKeyCheck::Mismatch => {
                        hyprlayer_ui::badge::badge("!", hyprlayer_ui::badge::Tone::Warn, cx)
                    }
                    _ => dim(m.files.len().to_string()),
                }),
            Pane::Commits | Pane::Files => None,
        };
        let refreshing = self.refreshing(cx);
        let review = (!self.folder).then(|| {
            tracked(
                "changes-review",
                icon_button("changes-review", false, false, cx)
                    .tooltip(tip("Review changes"))
                    .child(icon(Key::Review, IconSize::Sm))
                    .on_click(cx.listener(|this, _, _, cx| this.open_review(cx))),
            )
        });
        let memory = tracked(
            "changes-memory",
            icon_button("changes-memory", self.pane == Pane::Memory, false, cx)
                .tooltip(tip("Project memory"))
                .child(icon(Key::Tip, IconSize::Sm))
                .on_click(cx.listener(|this, _, _, cx| this.show(Pane::Memory, cx))),
        );
        let refresh = tracked(
            "changes-refresh",
            icon_button("changes-refresh", false, refreshing, cx)
                .tooltip(tip("Refresh"))
                .child(busy_glyph(refreshing, Key::Sync, IconSize::Sm, &t))
                .when(!refreshing, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| this.refresh_pane(cx)))
                }),
        );
        div()
            .h(zpx(36.0))
            .flex_none()
            .px(zpx(12.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(div().flex().items_center().gap(zpx(4.0)).children(tabs))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(10.0))
                    .children(count)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .children(review)
                            .child(memory)
                            .child(refresh),
                    ),
            )
    }
}
