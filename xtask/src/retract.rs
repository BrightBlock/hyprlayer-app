//! Takes a published desktop release off its update manifest (docs/RELEASING-desktop.md, "Retracting a
//! release"): puts updates/latest.json (rc.json for a release candidate) back to the previous release's
//! manifest, byte for byte as the website's history last held it, drops the version from the website's
//! changelog, records it in updates/retracted.json so a publish never brings it back, builds the site, pushes
//! it and waits for the live manifest. With no earlier candidate, rc.json is removed.
//!
//! It refuses unless the manifest's history and origin's release tags agree on the previous release, so it
//! never goes back further than one good release. GitHub releases, the AUR and the cask are left as they are.

use crate::cmd::{dry_run, Cmd};
use crate::config::{env, require, Config, Need};
use crate::files;
use crate::site;
use crate::ui;
use crate::version::Version;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub struct Options {
    pub version: Version,
    pub skip: Vec<Version>,
    pub yes: bool,
    /// For a dry run: <dir>/site is a full clone of the website, <dir>/tags.txt optional release tags.
    pub fixtures: Option<PathBuf>,
}

pub fn run(config: &Config, opts: &Options) -> Result<()> {
    let root = &config.root;
    let version = opts.version;
    let file = if version.is_rc() {
        "rc.json"
    } else {
        "latest.json"
    };
    let manifest_rel = format!("public/updates/{file}");
    let work = config.out().join("retract");
    let site_dir = work.join("site");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let live_url = format!("{}{file}", site::update_base(root)?);

    ui::say(format!(
        "retracting {version} from {file}{}",
        if dry_run() { ", dry run" } else { "" }
    ));
    match (&opts.fixtures, dry_run()) {
        (Some(fixtures), true) => {
            Cmd::new("cp").arg("-R").arg(fixtures.join("site")).arg(&site_dir).read()?;
        }
        (None, true) => bail!("a dry run of a retract needs --fixtures <dir>, with a full clone of the website at <dir>/site"),
        (Some(_), false) => bail!("--fixtures goes with --dry-run"),
        (None, false) => {
            require(&[Need::Publish], &config.dir)?;
            if !opts.yes && !std::io::stdin().is_terminal() {
                bail!("stdin is not a terminal, so nobody can confirm: pass --yes");
            }
            let repo = env("HYPRLAYER_WEBSITE_REPO").expect("required above");
            // The real clone, not a dry-run print: the retract reads its history.
            Cmd::new("gh").args(["repo", "clone", &repo]).arg(&site_dir).args(["--", "-q"]).run_always()?;
        }
    }
    let manifest = site_dir.join(&manifest_rel);
    let served = if manifest.exists() {
        site::manifest_version(&manifest).context(format!("{manifest_rel} is not readable"))?
    } else {
        "none".into()
    };
    let retracted = site::retracted(&site_dir)?;
    let remind = || remind_candidate(&site_dir, version);

    if served != version.to_string() {
        if !retracted.contains(&version.to_string()) {
            bail!("{file} serves {served}, not {version}: only the release a manifest is serving can be retracted");
        }
        ui::ok(format!(
            "{version} is already retracted: the website has {file} at {served}"
        ));
        site::wait_live(&live_url, &manifest)?;
        remind();
        return Ok(());
    }

    // The greatest of this channel below the version that may be gone back to.
    let previous = |candidates: &mut dyn Iterator<Item = String>| -> Option<Version> {
        candidates
            .filter_map(|c| c.parse::<Version>().ok())
            .filter(|c| c.is_rc() == version.is_rc() && *c < version)
            .filter(|c| !retracted.contains(&c.to_string()) && !opts.skip.contains(c))
            .max()
    };
    // (version, commit) for every manifest the website's history held, newest commit first.
    let history: Vec<(String, String)> = Cmd::new("git")
        .arg("-C")
        .arg(&site_dir)
        .args(["log", "--format=%H", "--", &manifest_rel])
        .read()?
        .lines()
        .filter_map(|commit| {
            let text = Cmd::new("git")
                .arg("-C")
                .arg(&site_dir)
                .args(["show", &format!("{commit}:{manifest_rel}")])
                .read()
                .ok()?;
            let served = serde_json::from_str::<Value>(&text).ok()?["version"]
                .as_str()?
                .to_string();
            Some((served, commit.to_string()))
        })
        .collect();
    // A publish pushes a release's tag as it publishes it; a tag that was only cut stays local.
    let tags: Vec<String> = match &opts.fixtures {
        Some(fixtures) if fixtures.join("tags.txt").exists() => {
            std::fs::read_to_string(fixtures.join("tags.txt"))?
                .lines()
                .map(|t| t.trim_start_matches('v').to_string())
                .collect()
        }
        Some(_) => crate::git::tags(root, "v*")?
            .iter()
            .map(|t| t.trim_start_matches('v').to_string())
            .collect(),
        None => Cmd::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-remote", "--tags", "--refs", "origin", "refs/tags/v*"])
            .read()?
            .lines()
            .filter_map(|l| l.rsplit("refs/tags/v").next().map(str::to_string))
            .collect(),
    };
    let from_history = previous(&mut history.iter().map(|(v, _)| v.clone()));
    let from_tags = previous(&mut tags.into_iter());
    if from_history != from_tags {
        let show = |v: Option<Version>| v.map_or("none".to_string(), |v| v.to_string());
        bail!(
            "the previous release is unclear: {file}'s history says '{}', the release tags say '{}'. If a tagged release never reached {file} or must not come back, pass --skip <version>; a shallow clone of the website also looks like this",
            show(from_history),
            show(from_tags)
        );
    }

    match from_history {
        Some(prev) => {
            let commit = history
                .iter()
                .find(|(v, _)| *v == prev.to_string())
                .map(|(_, c)| c.clone())
                .context("no commit for the previous manifest")?;
            ui::say(format!(
                "{file} goes back to {prev}, as of website commit {}",
                &commit[..8.min(commit.len())]
            ));
            let text = Cmd::new("git")
                .arg("-C")
                .arg(&site_dir)
                .args(["show", &format!("{commit}:{manifest_rel}")])
                .read()?;
            files::write(&manifest, &format!("{text}\n"))?;
            // An app that is behind installs from these, so they have to still be there.
            let urls: Vec<String> = site::read_json(&manifest)?["platforms"]
                .as_object()
                .into_iter()
                .flat_map(|p| {
                    p.values()
                        .filter_map(|v| v["url"].as_str().map(str::to_string))
                })
                .collect();
            if !dry_run() {
                urls.iter().try_for_each(|url| {
                    Cmd::new("curl")
                        .args(["-fsI", "-L", "--max-time", "30", url])
                        .read()
                        .map(drop)
                        .with_context(|| {
                            format!("{prev}'s asset is gone, so it cannot be served again: {url}")
                        })
                })?;
            }
        }
        None if version.is_rc() => {
            ui::say(format!(
                "there is no earlier release candidate: removing {file}"
            ));
            std::fs::remove_file(&manifest)?;
        }
        None => bail!("there is no earlier stable release to go back to"),
    }

    let updates = site_dir.join("public/updates");
    let read = |name: &str, missing: Value| -> Result<Value> {
        let path = updates.join(name);
        if path.exists() {
            site::read_json(&path)
        } else {
            Ok(missing)
        }
    };
    let mut gone: Vec<Value> = read("retracted.json", json!([]))?
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !gone
        .iter()
        .any(|v| v.as_str() == Some(version.to_string().as_str()))
    {
        gone.push(json!(version.to_string()));
    }
    site::write_json(&updates.join("retracted.json"), &Value::Array(gone))?;
    let mut changelog = read("changelog.json", json!({ "versions": [] }))?;
    if let Some(versions) = changelog["versions"].as_array_mut() {
        versions.retain(|e| e["version"].as_str() != Some(version.to_string().as_str()));
    }
    site::write_json(&updates.join("changelog.json"), &changelog)?;

    let git = |cmd: Cmd| {
        if dry_run() {
            cmd.args([
                "-c",
                "user.name=retract dry run",
                "-c",
                "user.email=dry-run@invalid",
            ])
        } else {
            cmd
        }
    };
    git(Cmd::new("git").arg("-C").arg(&site_dir))
        .args(["add", "-A", "public/updates"])
        .read()?;
    let prev_name = from_history.map_or("removed".to_string(), |v| v.to_string());
    git(Cmd::new("git").arg("-C").arg(&site_dir))
        .args([
            "commit",
            "-q",
            "-m",
            &format!("hyprlayer: retract {version}, {file} → {prev_name}"),
        ])
        .read()?;
    println!(
        "{}",
        Cmd::new("git")
            .arg("-C")
            .arg(&site_dir)
            .args(["show", "--stat", "--format=  %s", "HEAD"])
            .read()?
    );
    match (site_dir.join("package.json").exists(), crate::cmd::have("npm")) {
        (true, true) => build_retracted(&site_dir, config)?,
        (false, _) => ui::warn("the website clone has no package.json, so it is not built"),
        (true, false) => {
            ui::warn("no npm: the website is not built before the push. If its build fails, the live check below times out")
        }
    }
    if dry_run() {
        println!(
            "  \x1b[2mwould run: git -C {} push origin HEAD, then wait for {live_url}\x1b[0m",
            site_dir.display()
        );
        ui::ok(format!(
            "dry run done: nothing left this machine. The result is under {}",
            site_dir.display()
        ));
        remind();
        return Ok(());
    }
    if !opts.yes {
        print!("Push this to the website? [y/N] ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut reply = String::new();
        std::io::stdin().read_line(&mut reply)?;
        if !matches!(reply.trim(), "y" | "Y") {
            bail!("stopped: nothing was pushed");
        }
    }
    Cmd::new("git")
        .arg("-C")
        .arg(&site_dir)
        .args(["push", "-q", "origin", "HEAD"])
        .run()
        .context("the website push failed (it may have moved since it was cloned): re-run")?;
    site::wait_live(&live_url, &manifest)?;
    ui::ok(format!("retracted {version}"));
    println!("  Apps already on {version} stay on it until a higher version is published.");
    println!("  Still pointing at {version}, if it was published there:");
    println!("    GitHub: gh release edit v{version} --prerelease --latest=false");
    if let (false, Some(prev)) = (version.is_rc(), from_history) {
        println!("            gh release edit v{prev} --latest");
    }
    println!(
        "    AUR{}: see docs/RELEASING-desktop.md, \"Retracting a release\"",
        if version.is_rc() {
            ""
        } else {
            " and the Homebrew cask"
        }
    );
    remind();
    Ok(())
}

/// The site build runs even in a dry run: it is local, and it shows the retract leaves a site that builds.
fn build_retracted(site_dir: &Path, config: &Config) -> Result<()> {
    let was = dry_run();
    crate::cmd::set_dry_run(false);
    let result = site::build(site_dir, &config.cache);
    crate::cmd::set_dry_run(was);
    result
}

/// A candidate of a retracted stable may carry the same fault, and the Dev channel still offers it.
fn remind_candidate(site_dir: &Path, version: Version) {
    if version.is_rc() {
        return;
    }
    let Some(candidate) = site::manifest_version(&site_dir.join("public/updates/rc.json")) else {
        return;
    };
    if candidate.starts_with(&format!("{version}-rc.")) {
        ui::warn(format!("rc.json still offers {candidate}, a candidate for {version}: Dev channel users can still install it."));
        ui::warn(format!(
            "If it has the same fault, retract it too: cargo xtask retract {candidate}"
        ));
    }
}
