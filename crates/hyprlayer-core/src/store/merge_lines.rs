use rusqlite::{Connection, OptionalExtension, params};

use super::Db;
use crate::error::{CoreError, Result};
use crate::merge_line::{Line, NeedsUser};

fn unreadable(target: &str, e: serde_json::Error) -> CoreError {
    CoreError::MergeLineUnreadable {
        target: target.to_string(),
        detail: e.to_string(),
    }
}

fn read(conn: &Connection, project_path: &str) -> Result<Vec<Line>> {
    let mut stmt = conn
        .prepare("SELECT target, line FROM merge_lines WHERE project_path = ?1 ORDER BY target")?;
    let rows: Vec<(String, String)> = stmt
        .query_map(params![project_path], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    rows.into_iter()
        .map(|(target, line)| serde_json::from_str(&line).map_err(|e| unreadable(&target, e)))
        .collect()
}

fn approve(conn: &Connection, project_path: &str, command: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO merge_checks (project_path, command)
         SELECT path, ?2 FROM projects WHERE path = ?1
         ON CONFLICT(project_path) DO UPDATE SET command = excluded.command",
        params![project_path, command],
    )
    .map(drop)
}

impl Db {
    pub fn merge_lines(&self, project_path: &str) -> Result<Vec<Line>> {
        self.with_core(|conn| read(conn, project_path))
    }

    pub fn approved_check(&self, project_path: &str) -> Result<Option<String>> {
        self.with(|conn| {
            conn.query_row(
                "SELECT command FROM merge_checks WHERE project_path = ?1",
                params![project_path],
                |r| r.get(0),
            )
            .optional()
        })
    }

    pub fn approve_check(&self, project_path: &str, command: &str) -> Result<()> {
        self.with(|conn| approve(conn, project_path, command))
    }

    pub fn merge_line_projects(&self) -> Result<Vec<String>> {
        self.with(|conn| {
            conn.prepare("SELECT DISTINCT project_path FROM merge_lines")?
                .query_map([], |r| r.get(0))?
                .collect()
        })
    }

    pub fn edit_merge_lines<T>(
        &self,
        project_path: &str,
        approved_check: Option<&str>,
        edit: impl FnOnce(&mut Vec<Line>) -> Result<T>,
    ) -> Result<(T, Vec<String>, Vec<NeedsUser>)> {
        self.with_core(|conn| {
            let tx = conn.unchecked_transaction()?;
            let before = read(&tx, project_path)?;
            let mut lines = before.clone();
            let out = edit(&mut lines)?;
            if let Some(command) = approved_check {
                approve(&tx, project_path, command)?;
            }
            let changed: Vec<&Line> = lines.iter().filter(|line| !before.contains(line)).collect();
            for line in &changed {
                if line.is_empty() {
                    tx.execute(
                        "DELETE FROM merge_lines WHERE project_path = ?1 AND target = ?2",
                        params![project_path, line.target],
                    )?;
                    continue;
                }
                let text = serde_json::to_string(line).map_err(|e| unreadable(&line.target, e))?;
                tx.execute(
                    "INSERT INTO merge_lines (project_path, target, line) VALUES (?1, ?2, ?3)
                     ON CONFLICT(project_path, target) DO UPDATE SET line = excluded.line",
                    params![project_path, line.target, text],
                )?;
            }
            tx.commit()?;
            let targets = changed.iter().map(|line| line.target.clone()).collect();
            let asks = (changed.iter())
                .filter_map(|line| {
                    let was = before.iter().find(|was| was.target == line.target);
                    line.newly_needs_user(was)
                })
                .collect();
            Ok((out, targets, asks))
        })
    }
}
