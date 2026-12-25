use std::path::Path;

use super::{App, EditorTarget, app};

pub fn resolve_saved<'a>(targets: &'a [EditorTarget], saved: &str) -> Option<&'a EditorTarget> {
    if saved.is_empty() {
        return None;
    }
    if let Some(exact) = targets.iter().find(|target| {
        target
            .open_with
            .as_deref()
            .is_some_and(|w| exact_match(w, saved))
    }) {
        return Some(exact);
    }
    if saved.contains(['/', '\\']) {
        return None;
    }
    let mut matches = targets
        .iter()
        .filter(|target| matches_legacy(target, saved));
    let found = matches.next()?;
    matches.next().is_none().then_some(found)
}

fn exact_match(open_with: &str, saved: &str) -> bool {
    if cfg!(windows) {
        open_with.eq_ignore_ascii_case(saved)
    } else {
        open_with == saved
    }
}

fn matches_legacy(target: &EditorTarget, saved: &str) -> bool {
    let Some(open_with) = target.open_with.as_deref() else {
        return false;
    };
    let known = app(&target.id);
    if cfg!(target_os = "macos") {
        matches_macos(open_with, known, saved)
    } else if cfg!(windows) {
        matches_windows(open_with, known, saved)
    } else {
        matches_linux(open_with, known, saved)
    }
}

fn matches_macos(open_with: &str, known: Option<&App>, saved: &str) -> bool {
    let by_bundle = macos_bundle_name(open_with).is_some_and(|name| {
        name == saved || open_with.trim_end_matches('/').rsplit('/').next() == Some(saved)
    });
    let by_known = known.is_some_and(|app| {
        (!app.macos_app.is_empty() && app.macos_app == saved) || app.bundle_ids.contains(&saved)
    });
    by_bundle || by_known
}

fn matches_windows(open_with: &str, known: Option<&App>, saved: &str) -> bool {
    let by_file = Path::new(open_with)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case(saved)
                || windows_stem(name).is_some_and(|stem| stem.eq_ignore_ascii_case(saved))
        });
    let by_known =
        known.is_some_and(|app| app.bins.iter().any(|bin| bin.eq_ignore_ascii_case(saved)));
    by_file || by_known
}

fn matches_linux(open_with: &str, known: Option<&App>, saved: &str) -> bool {
    let by_entry = match desktop_id(open_with) {
        Some(id) => id == saved,
        None => Path::new(open_with)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name == saved),
    };
    let by_known =
        known.is_some_and(|app| app.bins.contains(&saved) || app.desktop_ids.contains(&saved));
    by_entry || by_known
}

fn macos_bundle_name(open_with: &str) -> Option<&str> {
    let file_name = open_with.trim_end_matches('/').rsplit('/').next()?;
    let (stem, ext) = file_name.rsplit_once('.')?;
    ext.eq_ignore_ascii_case("app").then_some(stem)
}

fn windows_stem(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|known| ext.eq_ignore_ascii_case(known))
        .then_some(stem)
}

fn desktop_id(open_with: &str) -> Option<&str> {
    open_with.rsplit('/').next()?.strip_suffix(".desktop")
}
