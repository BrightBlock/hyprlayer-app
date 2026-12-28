use rusqlite::{Row, params};

use super::lead_threads::project_removed;
use super::{Db, now_ms};
use crate::error::Result;

pub use hyprlayer_models::project::{ProjectIcon, ProjectRecord, ProjectSource};

pub struct NewProject {
    pub path: String,
    pub name: String,
    pub origin_url: Option<String>,
    pub source: ProjectSource,
}

fn is_icon_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_icon(raw: Option<&str>) -> ProjectIcon {
    raw.and_then(|json| serde_json::from_str(json).ok())
        .filter(|icon| match icon {
            ProjectIcon::Image { image } => is_icon_hash(image),
            _ => true,
        })
        .unwrap_or_default()
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<ProjectRecord> {
    let source: String = row.get("source")?;
    let icon: Option<String> = row.get("icon")?;
    Ok(ProjectRecord {
        path: row.get("path")?,
        name: row.get("name")?,
        origin_url: row.get("origin_url")?,
        source: ProjectSource::parse(&source),
        created_at: row.get("created_at")?,
        icon: parse_icon(icon.as_deref()),
    })
}

const COLS: &str = "path, name, origin_url, source, created_at, icon";

impl Db {
    pub fn insert_project(&self, new: NewProject) -> Result<ProjectRecord> {
        let rec = ProjectRecord {
            path: new.path,
            name: new.name,
            origin_url: new.origin_url,
            source: new.source,
            created_at: now_ms(),
            icon: ProjectIcon::Owner,
        };
        self.with(|conn| {
            conn.execute(
                "INSERT INTO projects (path, name, origin_url, source, created_at, position)
                 VALUES (?1,?2,?3,?4,?5, (SELECT COALESCE(MAX(position), -1) + 1 FROM projects))
                 ON CONFLICT(path) DO UPDATE SET
                     name = excluded.name,
                     origin_url = excluded.origin_url,
                     source = excluded.source",
                params![
                    rec.path,
                    rec.name,
                    rec.origin_url,
                    rec.source.as_str(),
                    rec.created_at
                ],
            )?;
            Ok(())
        })?;
        Ok(rec)
    }

    pub fn reorder_projects(&self, ordered_paths: &[String]) -> Result<()> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            for (i, path) in ordered_paths.iter().enumerate() {
                tx.execute(
                    "UPDATE projects SET position = ?1 WHERE path = ?2",
                    params![i as f64, path],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLS} FROM projects ORDER BY position, name"
            ))?;
            let rows = stmt.query_map([], row_to_project)?;
            rows.collect()
        })
    }

    pub fn get_project_record(&self, path: &str) -> Result<Option<ProjectRecord>> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {COLS} FROM projects WHERE path = ?1"),
                params![path],
                row_to_project,
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
    }

    pub fn set_project_icon(&self, path: &str, icon: &ProjectIcon) -> Result<Option<ProjectIcon>> {
        let stored = match icon {
            ProjectIcon::Owner => None,
            other => Some(serde_json::to_string(other).map_err(std::io::Error::other)?),
        };
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let before = tx
                .query_row(
                    "SELECT icon FROM projects WHERE path = ?1",
                    params![path],
                    |row| row.get::<_, Option<String>>(0),
                )
                .map(|raw| Some(parse_icon(raw.as_deref())))
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    other => Err(other),
                })?;
            if before.is_some() {
                tx.execute(
                    "UPDATE projects SET icon = ?1 WHERE path = ?2",
                    params![stored, path],
                )?;
            }
            tx.commit()?;
            Ok(before)
        })
    }

    pub fn delete_project(&self, path: &str) -> Result<Vec<(String, String)>> {
        self.with(|conn| {
            let tx = conn.unchecked_transaction()?;
            let threads = project_removed(&tx, path)?;
            tx.execute("DELETE FROM projects WHERE path = ?1", params![path])?;
            tx.commit()?;
            Ok(threads)
        })
    }
}
