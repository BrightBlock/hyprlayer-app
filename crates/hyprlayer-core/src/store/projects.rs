use rusqlite::{params, Row};

use super::{now_ms, Db};
use crate::error::Result;

pub use hyprlayer_models::project::{ProjectRecord, ProjectSource};

pub struct NewProject {
    pub path: String,
    pub name: String,
    pub origin_url: Option<String>,
    pub source: ProjectSource,
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<ProjectRecord> {
    let source: String = row.get("source")?;
    Ok(ProjectRecord {
        path: row.get("path")?,
        name: row.get("name")?,
        origin_url: row.get("origin_url")?,
        source: ProjectSource::parse(&source),
        created_at: row.get("created_at")?,
    })
}

const COLS: &str = "path, name, origin_url, source, created_at";

impl Db {
    pub fn insert_project(&self, new: NewProject) -> Result<ProjectRecord> {
        let rec = ProjectRecord {
            path: new.path,
            name: new.name,
            origin_url: new.origin_url,
            source: new.source,
            created_at: now_ms(),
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

    pub fn delete_project(&self, path: &str) -> Result<()> {
        self.with(|conn| {
            conn.execute("DELETE FROM projects WHERE path = ?1", params![path])?;
            Ok(())
        })
    }
}
