use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

// WHY: stored rows keep the spelling of the id they were keyed by (`C:\h/t`, `/h//t`), and any change
// of how a root is spelled orphans them; the target is always the current key, never a normalized one.
pub fn moves<'a>(
    stored: impl IntoIterator<Item = String>,
    current: impl IntoIterator<Item = &'a str>,
) -> Vec<(String, String)> {
    let live: HashSet<&str> = current.into_iter().collect();
    let stale: Vec<String> = stored
        .into_iter()
        .filter(|key| !live.contains(key.as_str()))
        .collect();
    if stale.is_empty() {
        return Vec::new();
    }
    let by_parts = live.iter().fold(HashMap::new(), |mut by_parts, key| {
        by_parts
            .entry(parts(key))
            .and_modify(|only: &mut Option<&str>| *only = None)
            .or_insert(Some(*key));
        by_parts
    });
    stale
        .into_iter()
        .filter_map(|key| {
            let now = by_parts.get(&parts(&key)).copied().flatten()?;
            Some((key, now.to_string()))
        })
        .collect()
}

fn parts(key: &str) -> PathBuf {
    Path::new(key).components().collect()
}
