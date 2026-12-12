use std::path::{Path, PathBuf};

use crate::docs::lifecycle::{self, Milestone};
use crate::docs::vocab::DocType;
use crate::error::Result;

pub fn records_dir(root: &Path, repos_dir: &str, mapped_name: &str) -> PathBuf {
    root.join(repos_dir)
        .join(mapped_name)
        .join("shared")
        .join("prs")
}

pub fn file_name(number: u32) -> String {
    format!("{number}_description.md")
}

/// The PR a `<number>_description.md` record describes.
pub fn record_number(path: &Path) -> Option<u32> {
    let stem = path.file_stem()?.to_str()?;
    stem.strip_suffix("_description")?.parse().ok()
}

pub fn promote_merged(content: &str) -> Result<Option<String>> {
    lifecycle::settle_as(content, DocType::Pr, Milestone::Merged)
}

pub fn promote_merged_record(path: &Path) -> Result<bool> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let Some(patched) = promote_merged(&content)? else {
        return Ok(false);
    };
    std::fs::write(path, patched)?;
    Ok(true)
}
