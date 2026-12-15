//! The GitHub release body for a desktop release, laid out as Omarchy's are: changelog.json's summary, how to
//! upgrade and install, then its improvements and fixes (an entry from before the split lists its notes).

use crate::names::Names;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn list(entry: Option<&Value>, key: &str) -> Vec<String> {
    entry
        .and_then(|e| e[key].as_array())
        .map(|notes| {
            notes
                .iter()
                .map(|n| match n {
                    Value::String(s) => s.trim().to_string(),
                    other => other.to_string(),
                })
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The body's `## <title>` sections: Improvements and Fixes, or one Changes for an unsplit entry.
fn sections(entry: Option<&Value>) -> Vec<(&'static str, Vec<String>)> {
    let split = [
        ("Improvements", list(entry, "improvements")),
        ("Fixes", list(entry, "fixes")),
    ];
    let sections: Vec<_> = match split.iter().all(|(_, notes)| notes.is_empty()) {
        true => vec![("Changes", list(entry, "notes"))],
        false => split.into(),
    };
    sections
        .into_iter()
        .filter(|(_, notes)| !notes.is_empty())
        .collect()
}

pub fn render(
    root: &Path,
    names: &Names,
    version: &str,
    windows_signed: bool,
    assets: &[PathBuf],
) -> Result<String> {
    let changelog: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("changelog.json")).context("reading changelog.json")?,
    )
    .context("parsing changelog.json")?;
    let entry = changelog["versions"]
        .as_array()
        .and_then(|vs| vs.iter().find(|v| v["version"].as_str() == Some(version)));
    let summary = entry
        .and_then(|e| e["summary"].as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let sections = sections(entry);
    if summary.is_empty() && sections.is_empty() {
        bail!("changelog.json has no summary or notes for {version}");
    }
    let rc = version.contains("-rc.");

    let mut out: Vec<String> = Vec::new();
    if !summary.is_empty() {
        out.extend([summary, String::new()]);
    }
    if rc {
        out.extend([
            "This is a release candidate. On macOS and Windows it updates to the next stable release; to get \
             release candidates instead, pick the Dev channel in Settings → General → Updates."
                .into(),
            String::new(),
        ]);
    }

    let files: Vec<String> = assets
        .iter()
        .filter_map(|a| a.file_name())
        .map(|f| f.to_string_lossy().into_owned())
        .collect();
    let find = |suffix: &str| files.iter().find(|f| f.ends_with(suffix));
    let mut install = Vec::new();
    if let Some(dmg) = find(".dmg") {
        install.push(format!(
            "- **macOS (Apple Silicon)**: open `{dmg}` and drag {} to Applications. \
             It's signed with a Developer ID and notarized by Apple.",
            names.get("PRODUCT_NAME")
        ));
    }
    if let Some(exe) = find("-setup.exe") {
        let warning = if windows_signed {
            "It's code-signed. SmartScreen can still warn while the signature is new: \
             choose **More info → Run anyway**."
        } else {
            "It isn't code-signed yet, so SmartScreen shows an \"unknown publisher\" prompt: \
             choose **More info → Run anyway**."
        };
        install.push(format!("- **Windows (x64)**: run `{exe}`. {warning}"));
    }
    let (deb, rpm) = (find(".deb"), find(".rpm"));
    if deb.is_some() || rpm.is_some() {
        let aur = names.get(if rc { "AUR_RC" } else { "AUR_STABLE" });
        let ways: Vec<String> = std::iter::once(format!("`paru -S {aur}` (AUR)"))
            .chain(deb.map(|d| format!("`sudo apt install ./{d}`")))
            .chain(rpm.map(|r| format!("`sudo dnf install ./{r}`")))
            .collect();
        install.push(format!(
            "- **Linux (x64)**: {}. It needs Vulkan (Mesa's drivers do) and glibc 2.36 or newer: \
             Debian 12, Ubuntu 24.04, Fedora 37 or later.",
            ways.join(", ")
        ));
    }
    out.push(
        "You can upgrade on macOS and Windows in the app. Linux installs belong to your package manager, so \
         update them the usual way (`paru -Syu`, `apt`, `dnf`)."
            .into(),
    );
    if !install.is_empty() {
        out.extend(["".into(), "Install on a new machine:".into(), "".into()]);
        out.extend(install);
    }
    sections.into_iter().for_each(|(title, notes)| {
        out.extend(["".into(), format!("## {title}"), "".into()]);
        out.extend(notes.iter().map(|n| format!("- {n}")));
    });
    Ok(out.join("\n"))
}
