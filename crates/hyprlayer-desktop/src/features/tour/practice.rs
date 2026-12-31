use std::collections::HashMap;
use std::time::Duration;

use gpui::{Context, Task};
use hyprlayer_core::pr::{
    ChecksState, MergeMethod, MergeState, PrChecks, PrState as LookupPrState, PrStatus,
    ReviewDecision,
};
use hyprlayer_core::runtime::projects::{ProjectInspection, ProjectView};
use hyprlayer_core::worktree::thoughts_links::LinkStatus;
use hyprlayer_core::worktree::{Divergence, WorktreeStatus};
use hyprlayer_models::workstream::{ObservedPr, PrState};
use hyprlayer_models::{
    MergeApproval, MergeEntry, MergeEntryState, MergeGroup, MergeJoinPreview, MergeLine,
    MergeLineState, MergePlace, MergePlaces, ProjectIcon, ProjectSource, Stage, Workstream,
    WorkstreamStatus, WorktreeMode,
};
use hyprlayer_server::rpc::WorkstreamView;

use crate::format::now_ms;
use crate::state::merge_line::{
    entry_needs_ok, entry_under_test, move_in_test_line, renumber_waiting,
};

pub const PRACTICE_PROJECT: &str = "practice://merge-queue";
pub const FASTER_SEARCH_ID: &str = "practice-faster-search";
pub const DARK_MODE_ID: &str = "practice-dark-mode";
pub const FIX_LOGIN_ID: &str = "practice-fix-login";
pub const EXPORT_CSV_ID: &str = "practice-export-csv";
pub const UPDATE_FOOTER_ID: &str = "practice-update-footer";

const GROUP_ID: &str = "practice-group-1";
const APPROVAL_TOKEN: &str = "practice-ok";
const CHECK_DURATION: Duration = Duration::from_millis(1600);

const CHECK_FAILURE_TAIL: &str = concat!(
    "Running tests/checkout.rs\n",
    "running 4 tests\n",
    "test totals_include_tax ... ok\n",
    "test empty_cart_is_refused ... ok\n",
    "test retries_twice_then_gives_up ... FAILED\n",
    "test saved_address_is_reused ... ok\n\n",
    "---- retries_twice_then_gives_up ----\n",
    "tests/checkout.rs:88:\n",
    "expected 2 attempts, got 3\n\n",
    "failures:\n",
    "    retries_twice_then_gives_up\n\n",
    "test result: FAILED. 3 passed; 1 failed; finished in 5.31s"
);

struct CardSpec {
    id: &'static str,
    title: &'static str,
    branch: &'static str,
    pr_number: u32,
}

const SPECS: [CardSpec; 5] = [
    CardSpec {
        id: FASTER_SEARCH_ID,
        title: "Faster search",
        branch: "faster-search",
        pr_number: 101,
    },
    CardSpec {
        id: DARK_MODE_ID,
        title: "Dark mode",
        branch: "dark-mode",
        pr_number: 102,
    },
    CardSpec {
        id: FIX_LOGIN_ID,
        title: "Fix login bug",
        branch: "fix-login-bug",
        pr_number: 103,
    },
    CardSpec {
        id: UPDATE_FOOTER_ID,
        title: "Update footer",
        branch: "update-footer",
        pr_number: 105,
    },
    CardSpec {
        id: EXPORT_CSV_ID,
        title: "Export to CSV",
        branch: "export-to-csv",
        pr_number: 104,
    },
];

fn spec_of(id: &str) -> Option<&'static CardSpec> {
    SPECS.iter().find(|s| s.id == id)
}

fn sample_workstream(spec: &CardSpec, idx: usize) -> WorkstreamView {
    let ts = 1_700_000_000_000.0 - (idx as f64) * 60_000.0;
    WorkstreamView {
        item: Workstream {
            id: spec.id.to_string(),
            project_path: PRACTICE_PROJECT.to_string(),
            title: spec.title.to_string(),
            slug: spec.branch.to_string(),
            branch: spec.branch.to_string(),
            worktree_path: String::new(),
            base_branch: "main".to_string(),
            worktree_mode: WorktreeMode::Isolated,
            stage: Stage::Ship,
            status: WorkstreamStatus::Active,
            pr_number: Some(spec.pr_number),
            observed_pr: Some(ObservedPr {
                number: spec.pr_number,
                state: PrState::Open,
            }),
            observed_ref: Some(spec.branch.to_string()),
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: ts,
            updated_at: ts,
            archived_at: None,
            parent_workstream_id: None,
            lead: false,
        },
        git: WorktreeStatus {
            exists: true,
            branch: Some(spec.branch.to_string()),
            dirty: 0,
            additions: 0,
            deletions: 0,
            untracked: 0,
            base: Divergence::default(),
            upstream: None,
            unpushed: 0,
            thoughts: LinkStatus::Ok,
            unreadable: None,
        },
        seed: None,
        setup_refused: None,
    }
}

fn entry_for(id: &str, state: MergeEntryState, group_id: Option<&str>) -> MergeEntry {
    let spec = spec_of(id).expect("practice spec");
    MergeEntry {
        workstream_id: spec.id.to_string(),
        title: spec.title.to_string(),
        pr_number: spec.pr_number,
        pr_url: String::new(),
        method: MergeMethod::Squash,
        state,
        group_id: group_id.map(str::to_string),
        stacked_on: None,
        places: MergePlaces::default(),
        agent_fixing_since: None,
        github_checks_pending: false,
        last_failure: None,
    }
}

fn waiting_entry(id: &str) -> MergeEntry {
    entry_for(id, MergeEntryState::Waiting { place: 1 }, None)
}

fn initial_line() -> MergeLine {
    let mut line = MergeLine {
        project_path: PRACTICE_PROJECT.to_string(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: vec![
            waiting_entry(FASTER_SEARCH_ID),
            waiting_entry(DARK_MODE_ID),
            waiting_entry(FIX_LOGIN_ID),
        ],
        out: Vec::new(),
    };
    renumber_waiting(&mut line);
    line
}

pub struct PracticeBoard {
    workstreams: Vec<WorkstreamView>,
    line: MergeLine,
    step_id: Option<&'static str>,
    check_failed: bool,
    merged: bool,
    timer: Option<Task<()>>,
}

impl PracticeBoard {
    pub fn new() -> Self {
        Self {
            workstreams: SPECS
                .iter()
                .enumerate()
                .map(|(i, s)| sample_workstream(s, i))
                .collect(),
            line: initial_line(),
            step_id: None,
            check_failed: false,
            merged: false,
            timer: None,
        }
    }

    pub fn reset(&mut self) {
        self.timer = None;
        self.step_id = None;
        self.check_failed = false;
        self.merged = false;
        self.line = initial_line();
    }

    pub fn restore_step(&mut self, step_id: &'static str, cx: &mut Context<Self>) {
        self.step_id = None;
        self.sync_step(step_id, cx);
    }

    pub fn can_complete(&self, step_id: &'static str) -> bool {
        match step_id {
            "mq.ok" => {
                self.merged
                    || self
                        .line
                        .groups
                        .iter()
                        .any(|g| g.needs_ok.is_some() && !g.workstream_ids.is_empty())
            }
            "mq.check" => {
                self.check_failed
                    || self
                        .line
                        .in_line
                        .iter()
                        .any(|e| e.workstream_id == FASTER_SEARCH_ID)
            }
            _ => true,
        }
    }

    pub fn sync_step(&mut self, step_id: &'static str, cx: &mut Context<Self>) {
        if self.step_id == Some(step_id) {
            return;
        }
        self.step_id = Some(step_id);
        self.timer = None;
        match step_id {
            "mq.intro" | "mq.add" => {
                self.check_failed = false;
                self.merged = false;
                self.line = initial_line();
            }
            "mq.order" => {
                self.check_failed = false;
                self.merged = false;
                let keep_user_order = self.line.out.is_empty()
                    && self.line.groups.is_empty()
                    && self
                        .line
                        .in_line
                        .iter()
                        .all(|e| matches!(e.state, MergeEntryState::Waiting { .. }))
                    && self
                        .line
                        .in_line
                        .iter()
                        .position(|e| e.workstream_id == EXPORT_CSV_ID)
                        .is_some_and(|idx| idx > 0);
                if !keep_user_order {
                    self.line = MergeLine {
                        project_path: PRACTICE_PROJECT.to_string(),
                        target: "main".to_string(),
                        state: MergeLineState::Running,
                        groups: Vec::new(),
                        in_line: vec![
                            waiting_entry(FASTER_SEARCH_ID),
                            waiting_entry(DARK_MODE_ID),
                            waiting_entry(FIX_LOGIN_ID),
                            waiting_entry(EXPORT_CSV_ID),
                        ],
                        out: Vec::new(),
                    };
                    renumber_waiting(&mut self.line);
                }
            }
            "mq.check" => {
                self.check_failed = false;
                self.merged = false;
                let since = now_ms() - 60_000.0;
                let checking = MergeEntryState::Checking { since };
                self.line = MergeLine {
                    project_path: PRACTICE_PROJECT.to_string(),
                    target: "main".to_string(),
                    state: MergeLineState::Running,
                    groups: vec![MergeGroup {
                        id: GROUP_ID.to_string(),
                        workstream_ids: vec![
                            EXPORT_CSV_ID.to_string(),
                            FASTER_SEARCH_ID.to_string(),
                            DARK_MODE_ID.to_string(),
                        ],
                        needs_ok: None,
                    }],
                    in_line: vec![
                        entry_for(EXPORT_CSV_ID, checking.clone(), Some(GROUP_ID)),
                        entry_for(FASTER_SEARCH_ID, checking.clone(), Some(GROUP_ID)),
                        entry_for(DARK_MODE_ID, checking, Some(GROUP_ID)),
                        waiting_entry(FIX_LOGIN_ID),
                    ],
                    out: Vec::new(),
                };
                renumber_waiting(&mut self.line);
                self.timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(CHECK_DURATION).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.step_id == Some("mq.check") && !this.check_failed {
                            this.fail_faster_search(cx);
                        }
                    });
                }));
            }
            "mq.ok" => {
                self.check_failed = true;
                self.merged = false;
                let since = now_ms() - 60_000.0;
                let ok = MergeEntryState::NeedsOk { since };
                self.line = MergeLine {
                    project_path: PRACTICE_PROJECT.to_string(),
                    target: "main".to_string(),
                    state: MergeLineState::Running,
                    groups: vec![MergeGroup {
                        id: GROUP_ID.to_string(),
                        workstream_ids: vec![EXPORT_CSV_ID.to_string(), DARK_MODE_ID.to_string()],
                        needs_ok: Some(MergeApproval(APPROVAL_TOKEN.to_string())),
                    }],
                    in_line: vec![
                        entry_for(EXPORT_CSV_ID, ok.clone(), Some(GROUP_ID)),
                        entry_for(DARK_MODE_ID, ok, Some(GROUP_ID)),
                        waiting_entry(FIX_LOGIN_ID),
                    ],
                    out: vec![entry_for(
                        FASTER_SEARCH_ID,
                        MergeEntryState::Failed {
                            check: "cargo test".to_string(),
                            output_tail: CHECK_FAILURE_TAIL.to_string(),
                            since,
                        },
                        None,
                    )],
                };
                renumber_waiting(&mut self.line);
            }
            _ => {}
        }
        cx.notify();
    }

    fn fail_faster_search(&mut self, cx: &mut Context<Self>) {
        self.line
            .in_line
            .retain(|e| e.workstream_id != FASTER_SEARCH_ID);
        for group in &mut self.line.groups {
            group.workstream_ids.retain(|id| id != FASTER_SEARCH_ID);
        }
        self.line.out.push(entry_for(
            FASTER_SEARCH_ID,
            MergeEntryState::Failed {
                check: "cargo test".to_string(),
                output_tail: CHECK_FAILURE_TAIL.to_string(),
                since: now_ms(),
            },
            None,
        ));
        renumber_waiting(&mut self.line);
        self.check_failed = true;
        cx.notify();
    }

    pub fn workstreams(&self) -> &[WorkstreamView] {
        &self.workstreams
    }

    pub fn lines(&self) -> &[MergeLine] {
        std::slice::from_ref(&self.line)
    }

    pub fn titles(&self) -> HashMap<String, String> {
        self.workstreams
            .iter()
            .map(|w| (w.item.id.clone(), w.item.title.clone()))
            .collect()
    }

    pub fn preview(&self, workstream_id: &str) -> Option<MergeJoinPreview> {
        spec_of(workstream_id)?;
        if self
            .line
            .in_line
            .iter()
            .any(|e| e.workstream_id == workstream_id)
        {
            return None;
        }
        if self
            .line
            .out
            .iter()
            .any(|e| e.workstream_id == workstream_id)
        {
            return None;
        }
        let after = self
            .line
            .in_line
            .iter()
            .filter(|e| !entry_under_test(e) && !entry_needs_ok(e))
            .map(|e| e.workstream_id.clone())
            .collect();
        Some(MergeJoinPreview {
            target: self.line.target.clone(),
            method: MergeMethod::Squash,
            places: MergePlaces { next: true, after },
            refusal: None,
        })
    }

    pub fn pr_status(&self, workstream_id: &str) -> Option<PrStatus> {
        let spec = spec_of(workstream_id)?;
        Some(PrStatus {
            number: spec.pr_number,
            url: String::new(),
            title: spec.title.to_string(),
            state: LookupPrState::Open,
            is_draft: false,
            base_ref_name: "main".to_string(),
            head_ref_oid: String::new(),
            merge_state: MergeState::Clean,
            checks: PrChecks {
                state: ChecksState::Passing,
                total: 1,
                passed: 1,
                failed: 0,
                pending: 0,
                skipped: 0,
                cancelled: 0,
                list: Vec::new(),
            },
            review_decision: Some(ReviewDecision::Approved),
            reviews: Vec::new(),
            merged_at: None,
        })
    }

    pub fn join(&mut self, workstream_id: &str, place: &MergePlace, cx: &mut Context<Self>) {
        if spec_of(workstream_id).is_none() {
            return;
        }
        let prior = self
            .line
            .out
            .iter()
            .position(|e| e.workstream_id == workstream_id)
            .map(|idx| self.line.out.remove(idx))
            .and_then(|old| {
                matches!(
                    old.state,
                    MergeEntryState::Failed { .. }
                        | MergeEntryState::Conflict { .. }
                        | MergeEntryState::Blocked { .. }
                )
                .then_some(old.state)
            });
        if !self
            .line
            .in_line
            .iter()
            .any(|e| e.workstream_id == workstream_id)
        {
            let mut entry = waiting_entry(workstream_id);
            entry.last_failure = prior;
            self.line.in_line.push(entry);
        }
        move_in_test_line(&mut self.line, workstream_id, place);
        cx.notify();
    }

    pub fn move_entry(&mut self, workstream_id: &str, place: &MergePlace, cx: &mut Context<Self>) {
        if move_in_test_line(&mut self.line, workstream_id, place) {
            cx.notify();
        }
    }

    pub fn take_out(&mut self, workstream_id: &str, cx: &mut Context<Self>) {
        if let Some(idx) = self
            .line
            .in_line
            .iter()
            .position(|e| e.workstream_id == workstream_id)
        {
            self.line.in_line.remove(idx);
            for group in &mut self.line.groups {
                group.workstream_ids.retain(|id| id != workstream_id);
            }
            self.line.groups.retain(|g| !g.workstream_ids.is_empty());
            renumber_waiting(&mut self.line);
            cx.notify();
        }
    }

    pub fn approve(&mut self, approval: &MergeApproval, cx: &mut Context<Self>) {
        let Some(ids) = self
            .line
            .groups
            .iter()
            .find(|g| g.needs_ok.as_ref() == Some(approval))
            .map(|g| g.workstream_ids.clone())
        else {
            return;
        };
        self.line
            .groups
            .retain(|g| g.needs_ok.as_ref() != Some(approval));
        self.line
            .in_line
            .retain(|e| !ids.contains(&e.workstream_id));
        let now = now_ms();
        for (i, id) in ids.iter().enumerate() {
            self.line.out.insert(
                i,
                entry_for(
                    id,
                    MergeEntryState::Merged {
                        at: now - (i as f64) * 1000.0,
                    },
                    None,
                ),
            );
        }
        renumber_waiting(&mut self.line);
        self.merged = true;
        cx.notify();
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        self.line.state = MergeLineState::Running;
        cx.notify();
    }

    pub fn is_export_added(&self) -> bool {
        self.line
            .in_line
            .iter()
            .any(|e| e.workstream_id == EXPORT_CSV_ID)
    }

    pub fn is_export_first(&self) -> bool {
        self.line
            .in_line
            .first()
            .is_some_and(|e| e.workstream_id == EXPORT_CSV_ID)
    }

    pub fn is_check_failed(&self) -> bool {
        self.check_failed
    }

    pub fn is_merged(&self) -> bool {
        self.merged
    }
}

impl Default for PracticeBoard {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sample_project_inspection() -> ProjectInspection {
    ProjectInspection {
        project: ProjectView {
            path: "~/code/storefront".to_string(),
            mapped_name: "storefront".to_string(),
            thoughts_project: None,
            profile: None,
            backend_kind: "git".to_string(),
            exists_on_disk: true,
            origin_url: None,
            source: ProjectSource::Disk,
            icon: ProjectIcon::default(),
        },
        storage: None,
        thoughts_root: None,
    }
}
