//! The release gate (scripts/desktop/gate.sh) and its record: one file per commit that passed, or that a
//! release candidate was cut without, under the release cache. A cut reuses a pass; publish requires one.

use crate::cmd::{dry_run, Cmd};
use crate::config::{env, Config};
use crate::files;
use crate::git::{self, CUT_FILES};
use crate::ui;
use anyhow::{bail, Result};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GateState {
    Pass,
    Ungated,
    None,
}

fn record_file(config: &Config, sha: &str) -> PathBuf {
    config.cache.join("gate").join(sha)
}

pub fn state(config: &Config, sha: &str) -> GateState {
    match files::read(&record_file(config, sha))
        .as_deref()
        .and_then(|t| t.split_whitespace().next())
    {
        Some("pass") => GateState::Pass,
        Some("ungated") => GateState::Ungated,
        _ => GateState::None,
    }
}

pub fn record(config: &Config, sha: &str, state: GateState) -> Result<()> {
    let word = match state {
        GateState::Pass => "pass",
        GateState::Ungated => "ungated",
        GateState::None => return Ok(()),
    };
    if dry_run() {
        println!("  \x1b[2mwould record the gate as {word} for {sha}\x1b[0m");
        return Ok(());
    }
    let host = Cmd::new("hostname").read().unwrap_or_default();
    files::write(
        &record_file(config, sha),
        &format!("{word} {} {host}\n", files::utc_now()),
    )
}

/// The state of the commit a release was gated on: the tagged commit, or its parent when the cut committed
/// only the version and the changelog.
pub fn state_for_release(config: &Config, sha: &str) -> GateState {
    let root = &config.root;
    match state(config, sha) {
        GateState::None => git::rev(root, &format!("{sha}^"))
            .ok()
            .filter(|parent| {
                git::git(root)
                    .args(["diff", "--name-only", parent, sha])
                    .read()
                    .is_ok_and(|names| names.lines().all(|n| CUT_FILES.contains(&n)))
            })
            .map(|parent| state(config, &parent))
            .unwrap_or(GateState::None),
        s => s,
    }
}

/// Where the gate runs: macOS sends it to the Linux test host, unless GATE_HOST=local.
pub fn remote() -> bool {
    cfg!(target_os = "macos") && env("GATE_HOST").as_deref() != Some("local")
}

/// Runs the gate on HEAD and records a pass, unless HEAD passed already (and not `force`).
pub fn run(config: &Config, force: bool) -> Result<()> {
    let root = &config.root;
    if !git::dirty(root, &["changelog.json"])?.is_empty() {
        bail!("the working tree has changes besides changelog.json: the gate's record names a commit, so commit them first");
    }
    let sha = git::head(root)?;
    if !force && state(config, &sha) == GateState::Pass {
        ui::ok(format!(
            "the gate passed on {} already; --force runs it again",
            git::short(root, &sha)
        ));
        return Ok(());
    }
    Cmd::new("node")
        .arg("scripts/check-server-compat.mjs")
        .dir(root)
        .run_always()?;
    if remote() {
        ui::say("gate on the Linux test host (GATE_HOST=local runs it here)");
        // Before the sync, which would rewrite the tree under a gate already running from this checkout.
        Cmd::new("scripts/remote-host.sh")
            .arg("gate-probe")
            .dir(root)
            .run()?;
        Cmd::new("scripts/remote-host.sh")
            .args(["run", "bash scripts/desktop/gate.sh"])
            .dir(root)
            .run()?;
    } else {
        Cmd::new("bash")
            .arg("scripts/desktop/gate.sh")
            .dir(root)
            .run()?;
    }
    // HEAD again: a gate that ran while someone committed would otherwise vouch for the wrong commit.
    if git::head(root)? != sha {
        bail!("HEAD moved while the gate ran: run it again");
    }
    record(config, &sha, GateState::Pass)
}
