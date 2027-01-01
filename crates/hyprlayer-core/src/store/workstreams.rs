use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Db, now_ms};
use crate::error::Result;
use crate::pipeline::{Stage, pipeline_rank};
use crate::worktree::ArchiveScan;

pub use hyprlayer_models::workstream::{
    ObservedPr, PrState, Workstream, WorkstreamDoc, WorkstreamStatus, WorktreeMode,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMergeArchive {
    pub pr_ref: String,
    pub number: u32,
    pub head_ref_oid: String,
    #[serde(default)]
    pub failures: u32,
}

#[derive(Default)]
pub struct PrObservation {
    pub pr_ref: String,
    pub observed: Option<ObservedPr>,
    pub head: Option<String>,
    pub tip: Option<String>,
    pub pending_archive: Option<PendingMergeArchive>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrRecorded {
    pub changed: bool,
    pub queued_archive: bool,
}

pub struct LinkedPr {
    pub observed: ObservedPr,
    pub head: String,
}

pub struct NewWorkstream {
    pub project_path: String,
    pub title: String,
    pub slug: String,
    pub branch: String,
    pub worktree_path: String,
    pub base_branch: String,
    pub worktree_mode: WorktreeMode,
    pub lead: bool,
}

fn observed_pr(number: Option<u32>, state: Option<String>) -> Option<ObservedPr> {
    let state = PrState::parse(state.as_deref()?)?;
    Some(ObservedPr {
        number: number?,
        state,
    })
}

fn row_to_item(row: &Row<'_>) -> rusqlite::Result<Workstream> {
    let worktree_mode: String = row.get("worktree_mode")?;
    let stage: String = row.get("stage")?;
    let status: String = row.get("status")?;
    Ok(Workstream {
        id: row.get("id")?,
        project_path: row.get("project_path")?,
        title: row.get("title")?,
        slug: row.get("slug")?,
        branch: row.get("branch")?,
        worktree_path: row.get("worktree_path")?,
        base_branch: row.get("base_branch")?,
        worktree_mode: WorktreeMode::parse(&worktree_mode),
        stage: Stage::parse(&stage),
        status: WorkstreamStatus::parse(&status),
        pr_number: row.get("pr_number")?,
        observed_pr: observed_pr(
            row.get("observed_pr_number")?,
            row.get("observed_pr_state")?,
        ),
        observed_ref: row.get("observed_ref")?,
        observed_pr_head: row.get("observed_pr_head")?,
        observed_pr_tip: row.get("observed_pr_tip")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        archived_at: row.get("archived_at")?,
        parent_workstream_id: row.get("parent_workstream_id")?,
        lead: row.get("lead")?,
    })
}

fn pending_json(pending: Option<&PendingMergeArchive>) -> Result<Option<String>> {
    pending.map(serde_json::to_string).transpose().map_err(|e| {
        crate::error::CoreError::OutputParse {
            program: "archive_on_merge_pending".into(),
            detail: e.to_string(),
        }
    })
}

fn stored_pending(conn: &Connection, id: &str) -> rusqlite::Result<Option<PendingMergeArchive>> {
    let raw: Option<String> = conn.query_row(
        "SELECT archive_on_merge_pending FROM workstreams WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
}

const COLS: &str = "id, project_path, title, slug, branch, worktree_path, base_branch, \
                    worktree_mode, stage, status, pr_number, observed_pr_number, observed_pr_state, \
                    observed_ref, observed_pr_head, observed_pr_tip, \
                    created_at, updated_at, archived_at, parent_workstream_id, lead";

pub struct ClaudeWorktree {
    pub workstream: Workstream,
    pub created_head: Option<String>,
}

pub struct NewClaudeWorktree {
    pub workstream_id: String,
    pub project_path: String,
    pub name: String,
    pub harness_session_id: Option<String>,
    pub agent_id: Option<String>,
    pub created_head: Option<String>,
}

const DAY_MS: f64 = 86_400_000.0;
/// An archive is purged this long after it was archived, unless kept.
pub const ARCHIVE_RETENTION_MS: f64 = 30.0 * DAY_MS;
/// The least notice any purge gets: the length of the "purges in" warning.
pub const PURGE_WARNING_MS: f64 = 7.0 * DAY_MS;

/// `pr_state` is `none`, `open`, `merged` or `closed`; NULL until a lookup succeeds.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveRecord {
    pub purge_after: f64,
    pub kept_at: Option<f64>,
    pub size_bytes: Option<f64>,
    pub uncommitted: Option<u32>,
    pub unpushed: Option<u32>,
    pub scanned_at: Option<f64>,
    pub pr_number: Option<u32>,
    pub pr_state: Option<String>,
    pub pr_checked_at: Option<f64>,
}

const RECORD_COLS: &str = "a.purge_after, a.kept_at, a.size_bytes, a.uncommitted, a.unpushed, \
                           a.scanned_at, a.pr_number AS archive_pr_number, a.pr_state, \
                           a.pr_checked_at";

fn row_to_record(row: &Row<'_>) -> rusqlite::Result<ArchiveRecord> {
    Ok(ArchiveRecord {
        purge_after: row.get("purge_after")?,
        kept_at: row.get("kept_at")?,
        size_bytes: row.get("size_bytes")?,
        uncommitted: row.get("uncommitted")?,
        unpushed: row.get("unpushed")?,
        scanned_at: row.get("scanned_at")?,
        pr_number: row.get("archive_pr_number")?,
        pr_state: row.get("pr_state")?,
        pr_checked_at: row.get("pr_checked_at")?,
    })
}

fn qualified_cols() -> String {
    COLS.split(", ")
        .map(|col| format!("w.{col}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Db {
    pub fn set_lead_worktree_owner(&self, workstream_id: &str, session_id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO lead_worktree_owners (workstream_id, session_id) VALUES (?1, ?2)",
                params![workstream_id, session_id],
            )?;
            Ok(())
        })
    }

    pub fn lead_worktree_ids(&self, session_id: &str) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut statement = conn
                .prepare("SELECT workstream_id FROM lead_worktree_owners WHERE session_id = ?1 AND revoked = 0 ORDER BY workstream_id")?;
            let rows = statement.query_map([session_id], |row| row.get(0))?;
            rows.collect()
        })
    }

    pub fn seat_worktree_ids(&self, session_id: &str) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut statement = conn.prepare(
                "SELECT o.workstream_id FROM lead_worktree_owners o
                   JOIN sessions s ON s.id = o.session_id
                   JOIN sessions me ON me.workstream_id = s.workstream_id
                  WHERE me.id = ?1 AND s.origin = 'lead' AND o.revoked = 0
                  ORDER BY o.workstream_id",
            )?;
            let rows = statement.query_map([session_id], |row| row.get(0))?;
            rows.collect()
        })
    }

    /// Ends the Lead's ownership, naming the Lead that held it.
    pub fn revoke_lead_worktree(&self, workstream_id: &str) -> Result<Option<String>> {
        self.with(|conn| {
            conn.query_row(
                "UPDATE lead_worktree_owners SET revoked = 1 WHERE workstream_id = ?1
                 RETURNING session_id",
                [workstream_id],
                |row| row.get(0),
            )
            .optional()
        })
    }

    pub fn insert_workstream(&self, new: NewWorkstream) -> Result<Workstream> {
        self.insert_child_workstream(new, None)
    }

    pub fn insert_child_workstream(
        &self,
        new: NewWorkstream,
        parent_workstream_id: Option<String>,
    ) -> Result<Workstream> {
        let now = now_ms();
        let item = Workstream {
            id: uuid::Uuid::new_v4().to_string(),
            project_path: new.project_path,
            title: new.title,
            slug: new.slug,
            branch: new.branch,
            worktree_path: new.worktree_path,
            base_branch: new.base_branch,
            worktree_mode: new.worktree_mode,
            stage: Stage::General,
            status: WorkstreamStatus::Active,
            pr_number: None,
            observed_pr: None,
            observed_ref: None,
            observed_pr_head: None,
            observed_pr_tip: None,
            created_at: now,
            updated_at: now,
            archived_at: None,
            parent_workstream_id,
            lead: new.lead,
        };
        self.with(|conn| {
            conn.execute(
                "INSERT INTO workstreams (id, project_path, title, slug, branch, worktree_path,
                                         base_branch, worktree_mode, stage, status, pr_number,
                                         created_at, updated_at, archived_at, parent_workstream_id, lead)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                params![
                    item.id,
                    item.project_path,
                    item.title,
                    item.slug,
                    item.branch,
                    item.worktree_path,
                    item.base_branch,
                    item.worktree_mode.as_str(),
                    item.stage.as_str(),
                    item.status.as_str(),
                    item.pr_number,
                    item.created_at,
                    item.updated_at,
                    item.archived_at,
                    item.parent_workstream_id,
                    item.lead,
                ],
            )?;
            Ok(())
        })?;
        Ok(item)
    }

    /// Any status: an archived row still owns its slug's archive dir.
    pub fn workstream_slug_taken(&self, project_path: &str, slug: &str) -> Result<bool> {
        self.with(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM workstreams WHERE project_path = ?1 AND slug = ?2)",
                params![project_path, slug],
                |row| row.get(0),
            )
        })
    }

    pub fn insert_claude_worktree(&self, row: NewClaudeWorktree) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "INSERT INTO claude_worktrees (workstream_id, project_path, name,
                                               harness_session_id, agent_id, created_head)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    row.workstream_id,
                    row.project_path,
                    row.name,
                    row.harness_session_id,
                    row.agent_id,
                    row.created_head,
                ],
            )?;
            Ok(())
        })
    }

    /// Archive keeps the row so a restore finds it again. A restored archive and a
    /// later create of the same name can both be active; the newer create wins.
    pub fn active_claude_worktree(
        &self,
        project_path: &str,
        name: &str,
    ) -> Result<Option<ClaudeWorktree>> {
        self.claude_worktree_where(project_path, "c.name", name)
    }

    pub fn active_claude_worktree_at(
        &self,
        project_path: &str,
        worktree_path: &str,
    ) -> Result<Option<ClaudeWorktree>> {
        self.claude_worktree_where(project_path, "w.worktree_path", worktree_path)
    }

    fn claude_worktree_where(
        &self,
        project_path: &str,
        column: &str,
        value: &str,
    ) -> Result<Option<ClaudeWorktree>> {
        self.with(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {}, c.created_head FROM claude_worktrees c
                     JOIN workstreams w ON w.id = c.workstream_id
                     WHERE c.project_path = ?1 AND {column} = ?2 AND w.status = 'active'
                     ORDER BY c.rowid DESC",
                    qualified_cols()
                ),
                params![project_path, value],
                |row| {
                    Ok(ClaudeWorktree {
                        workstream: row_to_item(row)?,
                        created_head: row.get("created_head")?,
                    })
                },
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
    }

    pub fn get_workstream(&self, id: &str) -> Result<Option<Workstream>> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {COLS} FROM workstreams WHERE id = ?1"),
                params![id],
                row_to_item,
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
    }

    pub fn list_workstreams(
        &self,
        project_path: &str,
        include_archived: bool,
    ) -> Result<Vec<Workstream>> {
        self.with(|conn| {
            let sql = if include_archived {
                format!(
                    "SELECT {COLS} FROM workstreams WHERE project_path = ?1 ORDER BY created_at"
                )
            } else {
                format!(
                    "SELECT {COLS} FROM workstreams WHERE project_path = ?1 AND status = 'active'
                     ORDER BY created_at"
                )
            };
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![project_path], row_to_item)?;
            rows.collect()
        })
    }

    pub fn list_worktree_paths(&self) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut stmt = conn.prepare("SELECT worktree_path FROM workstreams")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect()
        })
    }

    pub fn list_active_workstreams(&self) -> Result<Vec<Workstream>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLS} FROM workstreams WHERE status = 'active' ORDER BY created_at"
            ))?;
            let rows = stmt.query_map([], row_to_item)?;
            rows.collect()
        })
    }

    pub fn list_archived_workstreams(&self) -> Result<Vec<Workstream>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLS} FROM workstreams WHERE status = 'archived'
                 ORDER BY archived_at DESC, created_at DESC"
            ))?;
            let rows = stmt.query_map([], row_to_item)?;
            rows.collect()
        })
    }

    /// Forward only, in one transaction so concurrent writers can't undo each other. `current_ref`
    /// is the ref PRs are looked up by now: a worktree that moved off the observed one starts its
    /// stage over from this pick, before the watcher's next poll can reset it.
    pub fn advance_workstream_stage(
        &self,
        id: &str,
        stage: Stage,
        current_ref: impl FnOnce(&Workstream) -> Option<String>,
    ) -> Result<bool> {
        let Some(to) = pipeline_rank(stage) else {
            return Ok(false);
        };
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let row = tx.query_row(
                &format!("SELECT {COLS} FROM workstreams WHERE id = ?1"),
                params![id],
                row_to_item,
            )?;
            let moved = current_ref(&row)
                .is_some_and(|now| row.observed_ref.as_deref().is_some_and(|s| s != now));
            let changed = if moved {
                tx.execute(
                    "UPDATE workstreams SET stage = ?2, observed_ref = NULL,
                        observed_pr_number = NULL, observed_pr_state = NULL,
                        observed_pr_head = NULL, observed_pr_tip = NULL,
                        archive_on_merge_pending = NULL, updated_at = ?3
                     WHERE id = ?1",
                    params![id, stage.as_str(), now_ms()],
                )? > 0
            } else if pipeline_rank(row.stage).is_none_or(|rank| rank < to) {
                tx.execute(
                    "UPDATE workstreams SET stage = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id, stage.as_str(), now_ms()],
                )? > 0
            } else {
                false
            };
            tx.commit()?;
            Ok(changed)
        })
    }

    pub fn resume_workstream_building(
        &self,
        id: &str,
        stage: Stage,
        parent_session_id: Option<&str>,
    ) -> Result<bool> {
        let lead_parent = match stage {
            Stage::Implement => None,
            Stage::General => match parent_session_id {
                Some(parent) => Some(parent),
                None => return Ok(false),
            },
            _ => return Ok(false),
        };
        self.with(|conn| {
            let changed = match lead_parent {
                None => conn.execute(
                    "UPDATE workstreams SET stage = ?2, updated_at = ?3
                     WHERE id = ?1 AND lead = 0 AND stage = ?4
                       AND pr_number IS NULL AND observed_pr_state IS NULL",
                    params![
                        id,
                        Stage::Implement.as_str(),
                        now_ms(),
                        Stage::Validate.as_str(),
                    ],
                )?,
                Some(parent) => conn.execute(
                    "UPDATE workstreams SET stage = ?2, updated_at = ?3
                     WHERE id = ?1 AND lead = 0 AND stage = ?4
                       AND pr_number IS NULL AND observed_pr_state IS NULL
                       AND EXISTS (
                           SELECT 1 FROM sessions p
                           JOIN workstreams pw ON pw.id = p.workstream_id
                           WHERE p.id = ?5 AND p.origin = ?6
                             AND pw.project_path = workstreams.project_path
                       )",
                    params![
                        id,
                        Stage::Implement.as_str(),
                        now_ms(),
                        Stage::Validate.as_str(),
                        parent,
                        super::sessions::LEAD_ORIGIN,
                    ],
                )?,
            };
            Ok(changed > 0)
        })
    }

    pub fn update_workstream_title(&self, id: &str, title: &str) -> Result<()> {
        self.touch(id, "title", title)
    }

    pub fn update_workstream_base_branch(&self, id: &str, base: &str) -> Result<()> {
        self.touch(id, "base_branch", base)
    }

    pub fn update_workstream_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE workstreams SET branch = ?2, pr_number = NULL,
                    archive_on_merge_pending = NULL WHERE id = ?1",
                params![id, branch],
            )?;
            Ok(())
        })
    }

    /// An in-app rename is the same work, so unlike a move it keeps the observation's place.
    pub fn rename_workstream_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE workstreams SET branch = ?2, pr_number = NULL,
                    observed_ref = CASE WHEN observed_ref IS NULL THEN NULL ELSE ?2 END
                 WHERE id = ?1",
                params![id, branch],
            )?;
            Ok(())
        })
    }

    // WHY: a watcher that reads a link without its PR's state takes an old merge for a new one.
    pub fn follow_pr(
        &self,
        id: &str,
        linked: Option<&LinkedPr>,
        and_cache: impl FnOnce(),
    ) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE workstreams SET pr_number = ?2, observed_pr_number = ?3,
                    observed_pr_state = ?4, observed_ref = ?5, observed_pr_head = ?6,
                    observed_pr_tip = NULL, archive_on_merge_pending = NULL, updated_at = ?7
                 WHERE id = ?1",
                params![
                    id,
                    linked.map(|l| l.observed.number),
                    linked.map(|l| l.observed.number),
                    linked.map(|l| l.observed.state.as_str()),
                    linked.map(|l| l.observed.number.to_string()),
                    linked.map(|l| l.head.as_str()),
                    now_ms(),
                ],
            )?;
            and_cache();
            Ok(())
        })
    }

    pub fn pending_archive(&self, id: &str) -> Result<Option<PendingMergeArchive>> {
        self.with(|conn| stored_pending(conn, id))
    }

    pub fn replace_pending_archive(
        &self,
        id: &str,
        expected: &PendingMergeArchive,
        next: Option<&PendingMergeArchive>,
    ) -> Result<bool> {
        let raw = pending_json(next)?;
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            if stored_pending(&tx, id)?.as_ref() != Some(expected) {
                return Ok(false);
            }
            tx.execute(
                "UPDATE workstreams SET archive_on_merge_pending = ?2 WHERE id = ?1",
                params![id, raw],
            )?;
            tx.commit()?;
            Ok(true)
        })
    }

    pub fn clear_all_archive_on_merge_pending(&self) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE workstreams SET archive_on_merge_pending = NULL
                 WHERE archive_on_merge_pending IS NOT NULL",
                [],
            )?;
            Ok(())
        })
    }

    pub fn list_archive_on_merge_pending(&self) -> Result<Vec<(Workstream, PendingMergeArchive)>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLS}, archive_on_merge_pending FROM workstreams
                 WHERE status = 'active' AND archive_on_merge_pending IS NOT NULL"
            ))?;
            let rows = stmt.query_map([], |row| {
                let item = row_to_item(row)?;
                let raw: String = row.get("archive_on_merge_pending")?;
                Ok((item, raw))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (item, raw) = row?;
                if let Ok(pending) = serde_json::from_str::<PendingMergeArchive>(&raw) {
                    out.push((item, pending));
                }
            }
            Ok(out)
        })
    }

    /// Returns whether the row changed. Moving to a ref with no merged PR starts the stage over;
    /// `updated_at` otherwise stays, since a background poll isn't activity on the workstream.
    pub fn record_pr_observation(
        &self,
        id: &str,
        seen: &PrObservation,
        still_current: impl FnOnce(&Workstream) -> bool,
    ) -> Result<Option<PrRecorded>> {
        let PrObservation {
            pr_ref,
            observed,
            head,
            tip,
            pending_archive,
        } = seen;
        let observed = *observed;
        let pending_raw = pending_json(pending_archive.as_ref())?;
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let (row, had_pending) = tx.query_row(
                &format!(
                    "SELECT {COLS}, archive_on_merge_pending IS NOT NULL AS had_pending
                     FROM workstreams WHERE id = ?1"
                ),
                [id],
                |row| Ok((row_to_item(row)?, row.get::<_, bool>("had_pending")?)),
            )?;
            if !still_current(&row) {
                return Ok(None);
            }
            let same_ref = row.observed_ref.as_deref() == Some(pr_ref);
            let moved = row.observed_ref.is_some() && !same_ref;
            let changed = moved || row.observed_pr != observed;
            let merged = observed.is_some_and(|now| now.state == PrState::Merged);
            // WHY: a PR already merged at the first answer for its ref may have merged long ago.
            let queues = pending_raw.filter(|_| merged && same_ref && changed);
            let queued_archive = queues.is_some();
            let clear_pending = moved || observed.is_some_and(|now| now.state == PrState::Open);
            let same_marks = row.observed_pr_head == *head && row.observed_pr_tip == *tip;
            if !changed && same_ref && same_marks && !(clear_pending && had_pending) {
                return Ok(Some(PrRecorded::default()));
            }
            if moved && !merged {
                tx.execute(
                    "UPDATE workstreams SET stage = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id, Stage::General.as_str(), now_ms()],
                )?;
            }
            tx.execute(
                "UPDATE workstreams SET observed_pr_number = ?2, observed_pr_state = ?3,
                    observed_ref = ?4, observed_pr_head = ?5, observed_pr_tip = ?6,
                    archive_on_merge_pending = CASE
                        WHEN ?7 IS NOT NULL THEN ?7
                        WHEN ?8 = 1 THEN NULL
                        ELSE archive_on_merge_pending
                    END
                 WHERE id = ?1",
                params![
                    id,
                    observed.map(|o| o.number),
                    observed.map(|o| o.state.as_str()),
                    pr_ref,
                    head,
                    tip,
                    queues,
                    i32::from(clear_pending),
                ],
            )?;
            tx.commit()?;
            Ok(Some(PrRecorded {
                changed,
                queued_archive,
            }))
        })
    }

    /// Starts a fresh retention record: anything kept or cached from an earlier
    /// archive of the same row is reset.
    pub fn archive_workstream(&self, id: &str) -> Result<()> {
        let now = now_ms();
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "UPDATE workstreams SET status = 'archived', archived_at = ?2, updated_at = ?2,
                    archive_on_merge_pending = NULL
                 WHERE id = ?1",
                params![id, now],
            )?;
            tx.execute(
                "UPDATE lead_worktree_owners SET revoked = 1 WHERE workstream_id = ?1",
                [id],
            )?;
            tx.execute(
                "INSERT INTO workstream_archives (workstream_id, archived_at, purge_after)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(workstream_id) DO UPDATE SET
                    archived_at = excluded.archived_at, purge_after = excluded.purge_after,
                    kept_at = NULL, size_bytes = NULL, uncommitted = NULL, unpushed = NULL,
                    scanned_at = NULL, pr_number = NULL, pr_state = NULL, pr_checked_at = NULL",
                params![id, now, now + ARCHIVE_RETENTION_MS],
            )?;
            tx.commit()
        })
    }

    pub fn unarchive_workstream(&self, id: &str) -> Result<()> {
        self.unarchive_workstream_at(id, None)
    }

    /// `relocate` is `(from, to)`: the worktree moved, so its path and the cwd of
    /// every session that ran there move with it.
    pub fn unarchive_workstream_at(&self, id: &str, relocate: Option<(&str, &str)>) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "UPDATE workstreams SET status = 'active', archived_at = NULL, updated_at = ?2,
                    archive_on_merge_pending = NULL
                 WHERE id = ?1",
                params![id, now_ms()],
            )?;
            if let Some((from, to)) = relocate {
                tx.execute(
                    "UPDATE workstreams SET worktree_path = ?2 WHERE id = ?1",
                    params![id, to],
                )?;
                tx.execute(
                    "UPDATE sessions SET cwd = ?3 WHERE workstream_id = ?1 AND cwd = ?2",
                    params![id, from, to],
                )?;
            }
            // What the archive learned is newer than the row; `none` may only mean a failed lookup.
            tx.execute(
                "UPDATE workstreams SET
                    observed_pr_number = a.pr_number, observed_pr_state = a.pr_state,
                    observed_pr_head = CASE WHEN workstreams.observed_pr_number IS a.pr_number
                        THEN workstreams.observed_pr_head END,
                    observed_pr_tip = CASE WHEN workstreams.observed_pr_number IS a.pr_number
                        THEN workstreams.observed_pr_tip END
                 FROM workstream_archives a
                 WHERE workstreams.id = ?1 AND a.workstream_id = ?1 AND a.pr_number IS NOT NULL
                    AND a.pr_state IN ('open', 'merged', 'closed')",
                params![id],
            )?;
            // WHY: a PR that merged while nobody followed it must not archive what was just restored.
            tx.execute(
                "UPDATE workstreams SET observed_ref = NULL
                 WHERE id = ?1 AND observed_pr_state IS NOT 'merged'
                    AND observed_pr_state IS NOT 'closed'",
                params![id],
            )?;
            tx.execute(
                "DELETE FROM workstream_archives WHERE workstream_id = ?1",
                params![id],
            )?;
            tx.commit()
        })
    }

    /// Drops records whose row is no longer that archive (an older server
    /// restored or re-archived it) and creates missing ones. A rebuilt deadline
    /// is never nearer than the warning period.
    pub fn ensure_archive_records(&self, now: f64) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "DELETE FROM workstream_archives WHERE NOT EXISTS (
                    SELECT 1 FROM workstreams w
                    WHERE w.id = workstream_archives.workstream_id AND w.status = 'archived'
                      AND COALESCE(w.archived_at, w.updated_at) = workstream_archives.archived_at)",
                [],
            )?;
            tx.execute(
                "INSERT INTO workstream_archives (workstream_id, archived_at, purge_after)
                 SELECT w.id, COALESCE(w.archived_at, w.updated_at),
                        MAX(COALESCE(w.archived_at, w.updated_at) + ?1, ?2 + ?3)
                 FROM workstreams w
                 WHERE w.status = 'archived' AND NOT EXISTS (
                    SELECT 1 FROM workstream_archives a WHERE a.workstream_id = w.id)",
                params![ARCHIVE_RETENTION_MS, now, PURGE_WARNING_MS],
            )?;
            tx.commit()
        })
    }

    pub fn archived_with_records(&self) -> Result<Vec<(Workstream, ArchiveRecord)>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {}, {RECORD_COLS} FROM workstreams w
                 JOIN workstream_archives a ON a.workstream_id = w.id
                 WHERE w.status = 'archived'
                 ORDER BY w.archived_at DESC, w.created_at DESC",
                qualified_cols()
            ))?;
            let rows = stmt.query_map([], |row| Ok((row_to_item(row)?, row_to_record(row)?)))?;
            rows.collect()
        })
    }

    pub fn archive_record(&self, id: &str) -> Result<Option<ArchiveRecord>> {
        self.with(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {RECORD_COLS} FROM workstream_archives a WHERE a.workstream_id = ?1"
                ),
                params![id],
                row_to_record,
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
    }

    pub fn due_archive_ids(&self, now: f64) -> Result<Vec<String>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.workstream_id FROM workstream_archives a
                 JOIN workstreams w ON w.id = a.workstream_id
                 WHERE w.status = 'archived' AND a.kept_at IS NULL AND a.purge_after <= ?1
                 ORDER BY a.purge_after",
            )?;
            let rows = stmt.query_map(params![now], |row| row.get(0))?;
            rows.collect()
        })
    }

    /// Returns whether the archive was newly kept.
    pub fn keep_archive(&self, id: &str, now: f64) -> Result<bool> {
        self.with(|conn| {
            let changed = conn.execute(
                "UPDATE workstream_archives SET kept_at = ?2
                 WHERE workstream_id = ?1 AND kept_at IS NULL",
                params![id, now],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn cache_archive_scan(&self, id: &str, scan: &ArchiveScan, now: f64) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "UPDATE workstream_archives
                 SET size_bytes = ?2, uncommitted = ?3, unpushed = ?4, scanned_at = ?5
                 WHERE workstream_id = ?1",
                params![id, scan.size_bytes, scan.uncommitted, scan.unpushed, now],
            )?;
            Ok(())
        })
    }

    /// `state` of `None` records a lookup that failed: only the time is kept, so
    /// the next one waits out the backoff.
    pub fn cache_archive_pr(
        &self,
        id: &str,
        found: Option<(Option<u32>, &str)>,
        now: f64,
    ) -> Result<()> {
        self.with(|conn| {
            match found {
                Some((number, state)) => conn.execute(
                    "UPDATE workstream_archives
                     SET pr_number = ?2, pr_state = ?3, pr_checked_at = ?4
                     WHERE workstream_id = ?1",
                    params![id, number, state, now],
                )?,
                None => conn.execute(
                    "UPDATE workstream_archives SET pr_checked_at = ?2 WHERE workstream_id = ?1",
                    params![id, now],
                )?,
            };
            Ok(())
        })
    }

    pub fn delete_workstream(&self, id: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute("DELETE FROM workstreams WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    fn touch(&self, id: &str, column: &str, value: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                &format!("UPDATE workstreams SET {column} = ?2, updated_at = ?3 WHERE id = ?1"),
                params![id, value, now_ms()],
            )?;
            Ok(())
        })
    }

    pub fn attach_workstream_doc(
        &self,
        workstream_id: &str,
        doc_path: &str,
        role: &str,
    ) -> Result<()> {
        self.with(|conn| {
            conn.execute(
                "INSERT INTO workstream_docs (workstream_id, doc_path, role) VALUES (?1,?2,?3)
                 ON CONFLICT(workstream_id, doc_path) DO UPDATE SET role = excluded.role",
                params![workstream_id, doc_path, role],
            )?;
            Ok(())
        })
    }

    pub fn workstream_docs(&self, workstream_id: &str) -> Result<Vec<WorkstreamDoc>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT workstream_id, doc_path, role FROM workstream_docs
                 WHERE workstream_id = ?1 ORDER BY doc_path",
            )?;
            let rows = stmt.query_map(params![workstream_id], |row| {
                Ok(WorkstreamDoc {
                    workstream_id: row.get(0)?,
                    doc_path: row.get(1)?,
                    role: row.get(2)?,
                })
            })?;
            rows.collect()
        })
    }
}
