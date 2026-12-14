//! GitHub releases, made idempotent: an existing release gets this notes body and only the assets it lacks or
//! holds with other bytes. Matching assets stay, so an updater never meets a half-replaced release.

use crate::cmd::{Cmd, dry_run};
use crate::files;
use crate::macos::file_name;
use crate::ui;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub fn release(
    repo: &str,
    tag: &str,
    notes: &Path,
    flags: &[&str],
    assets: &[PathBuf],
) -> Result<()> {
    let exists = !dry_run()
        && Cmd::new("gh")
            .args(["release", "view", tag, "--repo", repo])
            .status();
    if !exists {
        return Cmd::new("gh")
            .args([
                "release",
                "create",
                tag,
                "--repo",
                repo,
                "--verify-tag",
                "--notes-file",
            ])
            .arg(notes)
            .args(flags)
            .args(assets)
            .run();
    }
    let body = Cmd::new("gh")
        .args([
            "release", "view", tag, "--repo", repo, "--json", "body", "--jq", ".body",
        ])
        .read()?;
    // GitHub hands back CRLF for a body saved on the web.
    if body.replace('\r', "") != files::read(notes).unwrap_or_default() {
        Cmd::new("gh")
            .args(["release", "edit", tag, "--repo", repo, "--notes-file"])
            .arg(notes)
            .read()?;
        ui::ok(format!("updated {tag}'s release notes"));
    }
    let live = Cmd::new("gh")
        .args([
            "api",
            &format!("repos/{repo}/releases/tags/{tag}"),
            "--jq",
            r#".assets[] | "\(.name) \(.digest // "")""#,
        ])
        .read()?;
    let stale: Vec<&PathBuf> = assets
        .iter()
        .filter(|file| {
            let want = format!(
                "{} sha256:{}",
                file_name(file),
                files::sha256(file).unwrap_or_default()
            );
            !live.lines().any(|l| l == want)
        })
        .collect();
    if stale.is_empty() {
        ui::ok(format!("{tag} already holds these assets"));
        return Ok(());
    }
    Cmd::new("gh")
        .args(["release", "upload", tag, "--repo", repo, "--clobber"])
        .args(stale)
        .run()
}

/// The asset names of `tag`'s release; None when it has no release. Fails when gh cannot tell.
pub fn release_assets(repo: &str, tag: &str) -> Result<Option<Vec<String>>> {
    match Cmd::new("gh")
        .args([
            "release",
            "view",
            tag,
            "--repo",
            repo,
            "--json",
            "assets",
            "--jq",
            ".assets[].name",
        ])
        .timeout(30)
        .read()
    {
        Ok(names) => Ok(Some(names.lines().map(str::to_string).collect())),
        Err(e) if format!("{e:#}").contains("release not found") => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether a server version's release is out, with the checksums remote provisioning reads. A `server-v` tag
/// alone is not: a release stopped after its push leaves one behind.
pub fn server_released(repo: &str, server_tag: &str) -> Result<bool> {
    Ok(release_assets(repo, server_tag)?
        .is_some_and(|names| names.iter().any(|n| n == "hyprlayer-server-sha256sums.txt")))
}
