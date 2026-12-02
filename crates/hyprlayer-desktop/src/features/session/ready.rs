//! `ReadyForReviewCard.tsx`'s "Ready for review" card for an implement session: its plan once the
//! turn is over, and the review's diff and notes. The validate steps are `review::flow`'s; the
//! card's use of them, the plan's tasks and Ship aren't ported yet.

use std::sync::{Arc, LazyLock};

use gpui::{Context, Entity, Subscription};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::session::transcript::{ItemKind, TranscriptItem};
use hyprlayer_core::docs::vocab::DocStatus;
use hyprlayer_core::models::{ReviewStatus, RuntimeEvent, Workstream};
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_core::Stage;
use hyprlayer_proto::WireError;
use regex::Regex;
use serde::Serialize;

use super::model::SessionModel;
use super::rows::{self, Plan};
use super::store;
use super::tools;
use crate::connection::{Connection, Notice};
use crate::io::Io;

/// `AfterImplement`'s card. The validation layer adds its `Validate the plan`, `Validation found N
/// issues` and `Validating in a new agent` cards here (ReadyForReviewCard.tsx:80-133).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Review,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    #[serde(skip)]
    pub phase: Phase,
    pub title: String,
    pub branch: String,
    pub base: String,
    pub additions: u32,
    pub deletions: u32,
    pub files: usize,
    pub notes: usize,
    pub unresolved: usize,
    /// Validated: the card stays while the agent works again.
    pub passed: bool,
}

pub struct Ready {
    model: Entity<SessionModel>,
    workstream: Workstream,
    connection: Entity<Connection>,
    io: Io,
    /// The plan the last review read was for.
    asked: Option<Plan>,
    checked: bool,
    busy: bool,
    card: Option<Card>,
    /// Only the newest read lands.
    reads: u64,
    _subscriptions: Vec<Subscription>,
}

impl Ready {
    pub fn new(
        model: Entity<SessionModel>,
        workstream: Workstream,
        connection: Entity<Connection>,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&model, |this, _, cx| this.check(cx)),
            // TS refetches the review on `reviewChanged` and with the worktree.
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
                let ours = match notice {
                    Notice::Connected => true,
                    Notice::Runtime(event) => match &**event {
                        RuntimeEvent::ReviewChanged { workstream_id }
                        | RuntimeEvent::WorktreeChanged { workstream_id } => {
                            *workstream_id == this.workstream.id
                        }
                        _ => false,
                    },
                    Notice::Lost | Notice::EventsMissed => false,
                };
                if ours && !this.busy {
                    if let Some(plan) = this.asked.clone() {
                        this.read(plan, cx);
                    }
                }
            }),
        ];
        let mut this = Self {
            model,
            workstream,
            connection,
            io,
            asked: None,
            checked: false,
            busy: false,
            card: None,
            reads: 0,
            _subscriptions: subscriptions,
        };
        this.check(cx);
        this
    }

    /// `None` while a turn runs, unless the plan already passed validation.
    pub fn workstream(&self) -> &Workstream {
        &self.workstream
    }

    pub fn card(&self) -> Option<&Card> {
        self.card.as_ref().filter(|c| c.passed || !self.busy)
    }

    // `useReview(id, flow.built)`: a read creates the review, so it waits for a turn to end, and
    // the plan only moves with a turn.
    fn check(&mut self, cx: &mut Context<Self>) {
        let Some(busy) = self
            .model
            .read(cx)
            .entry()
            .and_then(|e| (e.stage == Stage::Implement).then(|| store::is_busy(&e.view)))
        else {
            return;
        };
        let ended = self.busy && !busy;
        if busy != self.busy {
            self.busy = busy;
            cx.notify();
        }
        if busy || (self.checked && !ended) {
            return;
        }
        self.checked = true;
        let plan = self
            .model
            .read(cx)
            .entry()
            .and_then(|e| session_plan(&e.view.items, e.stage));
        match plan {
            Some(plan) => self.read(plan, cx),
            None => {
                self.asked = None;
                self.card = None;
            }
        }
    }

    fn read(&mut self, plan: Plan, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        self.asked = Some(plan.clone());
        self.reads += 1;
        let read = self.reads;
        let (id, key) = (self.workstream.id.clone(), plan.key.clone());
        let inline = key == rows::INLINE_PLAN_KEY;
        let landed = self.io.spawn(fetch(client, id, key, inline));
        cx.spawn(async move |this, cx| {
            let fetched = landed
                .await
                .unwrap_or_else(|_| Err(WireError::internal("the io thread stopped")));
            let _ = this.update(cx, |this, cx| {
                if this.reads != read {
                    return;
                }
                this.card = match fetched {
                    Ok((review, doc)) => card(&plan, &this.workstream.branch, &review, doc),
                    Err(e) => {
                        log::warn!(
                            "reading the review for the ready card failed: {}",
                            e.message
                        );
                        None
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }
}

async fn fetch(
    client: Arc<RpcClient>,
    workstream_id: String,
    key: String,
    inline: bool,
) -> Result<(ReviewView, Option<Document>), WireError> {
    let review = client.get_review(workstream_id).await?;
    let doc = match inline {
        true => None,
        false => Some(client.get_doc(key).await?),
    };
    Ok((review, doc))
}

/// `AfterImplement`'s gates for the phases this client has: an inline plan (`unavailable`) or an
/// implemented one (`done`). An unvalidated plan doc's phases live in `review::flow::ValidateFlow`;
/// the card's validation variants arrive with G10's hook.
fn card(plan: &Plan, branch: &str, review: &ReviewView, doc: Option<Document>) -> Option<Card> {
    if review.files.files.is_empty() || review.status == ReviewStatus::Approved {
        return None;
    }
    let (title, passed) = match doc {
        None => (plan.title.clone(), false),
        Some(doc) => {
            let status = doc.meta.fm.status.as_deref().and_then(DocStatus::try_parse);
            if status != Some(DocStatus::Implemented) {
                return None;
            }
            (doc_title(&plan.key, &doc), true)
        }
    };
    Some(Card {
        phase: Phase::Review,
        title,
        branch: branch.to_string(),
        base: review.files.base.clone(),
        additions: review.files.additions,
        deletions: review.files.deletions,
        files: review.files.files.len(),
        notes: review.notes.len(),
        unresolved: review.notes.iter().filter(|n| !n.resolved).count(),
        passed,
    })
}

/// `PlanDoc.title`: its H1, else the frontmatter's, else the file name.
fn doc_title(path: &str, doc: &Document) -> String {
    let h1 = doc
        .body
        .lines()
        .find_map(|l| l.strip_prefix("# ").map(|h| h.trim().to_string()));
    h1.or_else(|| doc.meta.fm.title.clone()).unwrap_or_else(|| {
        let file = tools::base_name(path);
        let stem = file.strip_suffix(".md").unwrap_or(file);
        if stem.is_empty() { "Plan" } else { stem }.to_string()
    })
}

/// `planKeyForSession` for an implement session: the plan its prompt names, else the newest it
/// presented or wrote.
pub fn session_plan(items: &[TranscriptItem], stage: Stage) -> Option<Plan> {
    let newest = rows::newest_plan(items);
    let referenced = referenced_plan(items);
    // `planKeyForSession`: an implement session keeps the plan it was handed; every other stage
    // follows its own newest, so a plan written after one was handed over wins.
    let key = match stage {
        Stage::Implement => referenced.or_else(|| newest.as_ref().map(|p| p.key.clone())),
        _ => newest.as_ref().map(|p| p.key.clone()).or(referenced),
    }?;
    Some(match newest {
        Some(plan) if plan.key == key => plan,
        _ => Plan {
            tool_use_id: String::new(),
            title: tools::doc_title(&key),
            key,
            superseded: false,
            text: None,
        },
    })
}

/// `referencedPlan`: an attached plan, one in the prompt's documents, or `/implement_plan`'s argument.
pub(crate) fn referenced_plan(items: &[TranscriptItem]) -> Option<String> {
    static IMPLEMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^/implement_plan\s+(\S+\.md)").expect("a valid pattern"));
    let (text, attachments) = items.iter().find_map(|it| match &it.kind {
        ItemKind::User {
            text, attachments, ..
        } => Some((text, attachments)),
        _ => None,
    })?;
    if let Some(a) = attachments.iter().find(|a| tools::is_plan_path(&a.path)) {
        return Some(a.path.clone());
    }
    let docs = text.split("\n\nRelevant documents:\n").nth(1).unwrap_or("");
    let listed = docs.lines().find_map(|line| {
        let path = line.strip_prefix("- ").unwrap_or(line).trim();
        tools::is_plan_path(path).then(|| path.to_string())
    });
    listed.or_else(|| {
        IMPLEMENT
            .captures(text)
            .map(|c| c[1].to_string())
            .filter(|p| tools::is_plan_path(p))
    })
}

const EDIT_TOOLS: [&str; 4] = ["Edit", "Write", "MultiEdit", "NotebookEdit"];

fn edits_worktree(item: &TranscriptItem, root: &str) -> bool {
    let ItemKind::Tool { name, input, .. } = &item.kind else {
        return false;
    };
    if !EDIT_TOOLS.contains(&name.as_str()) {
        return false;
    }
    let Some(path) = tools::file_path(name, input).map(|p| p.replace('\\', "/")) else {
        return false;
    };
    let bytes = path.as_bytes();
    let absolute = path.starts_with('/')
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/");
    let rel = match absolute {
        false => Some(path.as_str()),
        true => path.strip_prefix(root).and_then(|p| p.strip_prefix('/')),
    };
    rel.is_some_and(|r| r != "thoughts" && !r.starts_with("thoughts/"))
}

/// `reviewAnchor`: the user item the card sits before, the one opening the turn after the last
/// finished turn that edited the worktree; `None` puts it last.
pub fn anchor<'a>(items: &'a [TranscriptItem], busy: bool, worktree: &str) -> Option<&'a str> {
    let normalized = worktree.replace('\\', "/");
    let root = normalized.trim_end_matches('/');
    let mut starts = Vec::new();
    let mut edited: Vec<bool> = Vec::new();
    for item in items {
        if matches!(item.kind, ItemKind::User { .. }) {
            starts.push(item.id.as_str());
            edited.push(false);
        } else if let Some(last) = edited.last_mut().filter(|e| !**e) {
            *last = edits_worktree(item, root);
        }
    }
    let finished = if busy {
        starts.len().checked_sub(1)?
    } else {
        starts.len()
    };
    match (0..finished).rev().find(|&i| edited[i]) {
        // Nothing seen edited: a running turn still opens below the card.
        None => (busy && finished >= 1).then(|| starts[finished]),
        Some(last) => starts.get(last + 1).copied(),
    }
}
