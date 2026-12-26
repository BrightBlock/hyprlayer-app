use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use git2::{DiffOptions, Repository};

const REGULAR_FILE: u32 = 0o100000;
const TYPE_MASK: u32 = 0o170000;

pub fn bytes_before_crlf_checkout(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    converted(dir).unwrap_or_default()
}

fn converted(dir: &Path) -> Option<BTreeMap<String, Vec<u8>>> {
    let dir = dunce::canonicalize(dir).ok()?;
    let repo = Repository::discover(&dir).ok()?;
    let root = dunce::canonicalize(repo.workdir()?).ok()?;
    let within = git_path(dir.strip_prefix(&root).ok()?)?;
    let index = repo.index().ok()?;
    let edited = edited_paths(&repo, &index, &within)?;
    let prefix = format!("{within}/");
    Some(
        index
            .iter()
            .filter(|entry| entry.mode & TYPE_MASK == REGULAR_FILE)
            .filter_map(|entry| {
                let path = String::from_utf8(entry.path).ok()?;
                let rel = path.strip_prefix(&prefix)?.to_string();
                let on_disk = (!edited.contains(Path::new(&path)))
                    .then(|| std::fs::read(dir.join(&rel)).ok())??;
                let blob = repo.find_blob(entry.id).ok()?;
                (on_disk != blob.content() && on_disk == with_crlf(blob.content()))
                    .then(|| (rel, blob.content().to_vec()))
            })
            .collect(),
    )
}

// WHY: CRLF endings alone don't make a match: git must also call the file unchanged, which it
// doesn't for a binary, or for text someone converted where no config or attribute does.
fn edited_paths(repo: &Repository, index: &git2::Index, within: &str) -> Option<HashSet<PathBuf>> {
    let mut options = DiffOptions::new();
    options.pathspec(within).disable_pathspec_match(true);
    let diff = repo
        .diff_index_to_workdir(Some(index), Some(&mut options))
        .ok()?;
    Some(
        diff.deltas()
            .filter_map(|delta| delta.old_file().path().map(Path::to_path_buf))
            .collect(),
    )
}

fn git_path(path: &Path) -> Option<String> {
    path.components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

fn with_crlf(text: &[u8]) -> Vec<u8> {
    text.iter()
        .enumerate()
        .flat_map(|(at, &byte)| {
            let bare = byte == b'\n' && (at == 0 || text[at - 1] != b'\r');
            bare.then_some(b'\r').into_iter().chain([byte])
        })
        .collect()
}
