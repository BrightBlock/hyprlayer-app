//! The GitHub release body for a desktop release: changelog.json's entry, then how to install each asset.

use crate::names::Names;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn entry_text(entry: Option<&Value>) -> (String, Vec<String>) {
    let summary = entry
        .and_then(|e| e["summary"].as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let notes = entry
        .and_then(|e| e["notes"].as_array())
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
        .unwrap_or_default();
    (summary, notes)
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
    let (summary, notes) = entry_text(entry);
    if summary.is_empty() && notes.is_empty() {
        bail!("changelog.json has no summary or notes for {version}");
    }
    let rc = version.contains("-rc.");

    let mut out = vec!["## What's new".to_string()];
    if !summary.is_empty() {
        out.extend(["".into(), summary]);
    }
    if !notes.is_empty() {
        out.push(String::new());
        out.extend(notes.iter().map(|n| format!("- {n}")));
    }
    if rc {
        out.extend([
            String::new(),
            "This is a release candidate. On macOS and Windows it updates to the next stable release; to get \
             release candidates instead, pick the Dev channel in Settings → General → Updates."
                .into(),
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
    if !install.is_empty() {
        out.extend(["".into(), "## Install".into(), "".into()]);
        out.extend(install);
        out.extend([
            String::new(),
            "macOS and Windows update in the app. Linux installs belong to your package manager, so update \
             them the usual way (`paru -Syu`, `apt`, `dnf`)."
                .into(),
        ]);
    }
    Ok(out.join("\n"))
}
