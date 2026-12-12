//! A desktop release as a sequence of phases: preflight → changelog → gate → cut → the three builds (macOS
//! signs and notarizes) → updater signatures → [smoke] → website build → GitHub → website deploy → packages.
//!
//! Each phase is idempotent and timed. The phases a run finished are recorded in
//! target/desktop-release/release-state.json for the tag and commit they belong to, so `release resume`
//! skips them and carries on with the first one that has not finished.

use crate::cmd::{dry_run, Cmd};
use crate::config::{env, Config};
use crate::files;
use crate::gate::{self, GateState};
use crate::git::{self, ServerState};
use crate::legs;
use crate::macos;
use crate::names::Names;
use crate::preflight::{self, Mode};
use crate::publish::{self, Release};
use crate::ui::{self, Timer};
use crate::version::Version;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub struct Options {
    /// None resumes the release tagged at HEAD.
    pub bump: Option<String>,
    pub ungated: bool,
    pub yes: bool,
    pub smoke: bool,
    pub rebuild: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Phase {
    BuildLinux,
    BuildWindows,
    BuildMacos,
    UpdaterSignatures,
    Smoke,
    Website,
    GitHub,
    SiteDeploy,
    Packages,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::BuildLinux => "Linux build",
            Phase::BuildWindows => "Windows build",
            Phase::BuildMacos => "macOS build, signing, notarization",
            Phase::UpdaterSignatures => "updater signatures",
            Phase::Smoke => "smoke tests",
            Phase::Website => "website build",
            Phase::GitHub => "push and GitHub releases",
            Phase::SiteDeploy => "website deploy",
            Phase::Packages => "Homebrew and AUR",
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct State {
    tag: String,
    commit: String,
    /// Finished phases and their seconds.
    done: BTreeMap<String, u64>,
}

struct Tracker {
    path: PathBuf,
    state: State,
}

impl Tracker {
    fn load(out: &Path, tag: &str, commit: &str) -> Self {
        let path = out.join("release-state.json");
        let state = files::read(&path)
            .and_then(|t| serde_json::from_str::<State>(&t).ok())
            .filter(|s| s.tag == tag && s.commit == commit)
            .unwrap_or_else(|| State {
                tag: tag.into(),
                commit: commit.into(),
                done: BTreeMap::new(),
            });
        Self { path, state }
    }

    fn done(&self, phase: Phase) -> bool {
        self.state.done.contains_key(phase.name())
    }

    fn finish(&mut self, phase: Phase, secs: u64) -> Result<()> {
        self.state.done.insert(phase.name().into(), secs);
        if dry_run() {
            return Ok(());
        }
        files::write(&self.path, &serde_json::to_string_pretty(&self.state)?)
    }
}

pub fn run(config: &Config, opts: &Options) -> Result<()> {
    let mut timer = Timer::default();
    let result = run_phases(config, opts, &mut timer);
    timer.summary(result.is_err());
    if result.is_err() && !dry_run() {
        eprintln!("  Re-run with `cargo xtask release resume`: finished phases are reused, nothing is rebuilt or re-uploaded.");
    }
    result
}

fn run_phases(config: &Config, opts: &Options, timer: &mut Timer) -> Result<()> {
    let root = &config.root;
    let current = Version::current(root)?;
    let head = git::head(root)?;
    let tagged =
        git::commit_of(root, &format!("refs/tags/v{current}")).as_deref() == Some(head.as_str());
    let version = match (&opts.bump, tagged) {
        (Some(_), true) => bail!("HEAD is v{current} already: finish it with `cargo xtask release resume`"),
        (None, false) => bail!("HEAD carries no v{current} tag, so there is nothing to resume: cargo xtask release <bump>"),
        (None, true) => {
            timer.begin("preflight");
            run_preflight(config, Mode::Publish, windows_cached(config, opts, current)?)?;
            current
        }
        (Some(bump), false) => cut(config, opts, bump, timer)?,
    };
    publish_phases(config, opts, version, timer)
}

/// Runs the preflight; in a dry run a failure is shown and the plan goes on.
fn run_preflight(config: &Config, mode: Mode, windows_cached: bool) -> Result<()> {
    let result = preflight::run(
        config,
        &preflight::Options {
            mode,
            dry_run: dry_run(),
            windows_cached,
            website: env("HYPRLAYER_WEBSITE_REPO"),
        },
    );
    match (result, dry_run()) {
        (Err(e), true) => {
            ui::warn(format!(
                "{e:#}: a real run would stop here; the plan goes on"
            ));
            Ok(())
        }
        (r, _) => r,
    }
}

fn source_key(config: &Config, version: Version) -> Result<String> {
    Ok(format!("{version} {} packaged", git::tree(&config.root)?))
}

fn windows_cached(config: &Config, opts: &Options, version: Version) -> Result<bool> {
    let source = format!(
        "{} {}",
        source_key(config, version)?,
        legs::windows_signing().describe()
    );
    Ok(!opts.rebuild && legs::built(&config.out().join("windows"), &source))
}

/// The cut: the changelog entry, the gate (or its record), then the version commit and the tags.
fn cut(config: &Config, opts: &Options, bump: &str, timer: &mut Timer) -> Result<Version> {
    let root = &config.root;
    timer.begin("preflight");
    run_preflight(
        config,
        Mode::Cut {
            bump: Some(bump.into()),
            ungated: opts.ungated,
        },
        false,
    )?;
    let newest = git::newest_tag(root)?;
    let new = Version::next(bump, newest)?;
    let server = git::server_state(root)?;
    ui::say(format!("cutting v{new} (the newest tag is v{newest})"));

    timer.begin("changelog");
    let headless = opts.yes || !std::io::stdin().is_terminal();
    let rerun = format!("cargo xtask release {bump}");
    Cmd::new("node")
        .args([
            "scripts/changelog-entry.mjs",
            &new.to_string(),
            "--since",
            &format!("v{newest}"),
            "--rerun",
            &rerun,
        ])
        .args((bump == "promote").then_some("--promote"))
        .args(headless.then_some("--headless"))
        .dir(root)
        .run()?;

    timer.begin("gate");
    let head = git::head(root)?;
    if opts.ungated && gate::state(config, &head) != GateState::Pass {
        if !new.is_rc() {
            bail!("--ungated cuts only a release candidate");
        }
        Cmd::new("node")
            .arg("scripts/check-server-compat.mjs")
            .dir(root)
            .run_always()?;
        ui::warn(format!(
            "--ungated: v{new} is cut without the gate, and publishing it will say so"
        ));
        gate::record(config, &head, GateState::Ungated)?;
    } else {
        gate::run(config, false)?;
    }

    timer.begin("cut");
    set_desktop_version(root, new)?;
    let cut_files = [
        "changelog.json",
        "crates/hyprlayer-desktop/Cargo.toml",
        "Cargo.lock",
    ];
    git::git(root).arg("add").args(cut_files).run()?;
    // The version and changelog can already be on main (the first rc), so there may be nothing to commit.
    if dry_run()
        || !git::git(root)
            .args(["diff", "--cached", "--quiet"])
            .status()
    {
        git::git(root)
            .args(["commit", "-q", "-m", &format!("release: v{new}")])
            .run()?;
    } else {
        ui::say("the version and the changelog are on HEAD already: tagging it");
    }
    git::git(root).args(["tag", &format!("v{new}")]).run()?;
    if server == ServerState::New {
        git::git(root)
            .args(["tag", &format!("server-v{}", git::server_version(root)?)])
            .run()?;
    }
    ui::ok(format!(
        "tagged v{new}{}",
        if server == ServerState::New {
            " and the new server"
        } else {
            ""
        }
    ));
    if !new.is_rc() {
        ui::warn("from now on scripts/release.sh and scripts/release-local.sh must not run: they would put a Tauri build in updates/latest.json");
    }
    Ok(new)
}

/// The desktop's version in its Cargo.toml (the [package] line, the first) and in Cargo.lock.
fn set_desktop_version(root: &Path, version: Version) -> Result<()> {
    if dry_run() {
        println!("  \x1b[2mwould set crates/hyprlayer-desktop's version to {version} in its Cargo.toml and Cargo.lock\x1b[0m");
        return Ok(());
    }
    let line = format!("version = \"{version}\"");
    let toml_path = root.join("crates/hyprlayer-desktop/Cargo.toml");
    let toml = std::fs::read_to_string(&toml_path)?;
    let mut replaced = false;
    let toml: Vec<String> = toml
        .lines()
        .map(|l| match (replaced, l.starts_with("version = ")) {
            (false, true) => {
                replaced = true;
                line.clone()
            }
            _ => l.to_string(),
        })
        .collect();
    files::write(&toml_path, &format!("{}\n", toml.join("\n")))?;
    let lock_path = root.join("Cargo.lock");
    let lock = std::fs::read_to_string(&lock_path)?;
    let lines: Vec<&str> = lock.lines().collect();
    let lock: Vec<String> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let after_desktop = i > 0
                && lines[i - 1] == "name = \"hyprlayer-desktop\""
                && l.starts_with("version = ");
            if after_desktop {
                line.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    files::write(&lock_path, &format!("{}\n", lock.join("\n")))?;
    if Version::current(root)? != version
        || !lock
            .windows(2)
            .any(|w| w[0] == "name = \"hyprlayer-desktop\"" && w[1] == line)
    {
        bail!("crates/hyprlayer-desktop/Cargo.toml or Cargo.lock did not take {version}");
    }
    Ok(())
}

fn publish_phases(
    config: &Config,
    opts: &Options,
    version: Version,
    timer: &mut Timer,
) -> Result<()> {
    let root = &config.root;
    let names = Names::load(root)?;
    let out = config.out();
    let work = out.join("publish");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let server_version = git::server_version(root)?;
    let server_tag = format!("server-v{server_version}");
    let tag = format!("v{version}");
    // The cut tagged server-v<X> on the release commit only when that server version is new.
    let ship_server = match git::commit_of(root, &format!("refs/tags/{server_tag}")) {
        Some(at) => Some(at) == git::commit_of(root, &format!("refs/tags/{tag}")),
        None if dry_run() => git::server_state(root)? == ServerState::New,
        None => bail!("no {server_tag} tag: cut the release with cargo xtask release <bump>"),
    };
    let release = Release {
        config: Config::new(root),
        names,
        version,
        tag: tag.clone(),
        server_version,
        server_tag,
        ship_server,
        website: env("HYPRLAYER_WEBSITE_REPO").unwrap_or_else(|| "<HYPRLAYER_WEBSITE_REPO>".into()),
        out: out.clone(),
        work,
    };
    let commit = git::commit_of(root, &format!("refs/tags/{tag}"))
        .unwrap_or_else(|| "<release commit>".into());
    let mut tracker = Tracker::load(&out, &tag, &commit);
    ui::say(format!(
        "publishing {} {tag}{}{}",
        release.names.get("PRODUCT_NAME"),
        if version.is_rc() {
            " (release candidate)"
        } else {
            ""
        },
        if dry_run() {
            ", dry run: each phase prints what it would run"
        } else {
            ""
        }
    ));
    ui::say(if ship_server {
        format!(
            "hyprlayer-server {} is new in this release",
            release.server_version
        )
    } else {
        format!("hyprlayer-server {} shipped before", release.server_version)
    });
    publish::refuse_retracted(&release)?;
    if opts.smoke {
        Cmd::new("scripts/builders/smoke/windows.sh")
            .arg("--check")
            .dir(root)
            .run_always()
            .context("the Windows smoke test cannot run: free its host, or drop --smoke")?;
    }

    let source = source_key(config, version)?;
    let signing = legs::windows_signing();
    let t = &mut tracker;
    step(t, Phase::BuildLinux, timer, |_| {
        legs::leg(
            root,
            "linux",
            &out.join("linux"),
            &source,
            "packaged",
            opts.rebuild,
        )
    })?;
    step(t, Phase::BuildWindows, timer, |_| {
        legs::leg(
            root,
            "windows",
            &out.join("windows"),
            &format!("{source} {}", signing.describe()),
            "packaged",
            opts.rebuild,
        )
    })?;
    step(t, Phase::BuildMacos, timer, |timer| {
        let mac_out = out.join("macos");
        let mac_source = format!(
            "{source} {}, notarized",
            env("APPLE_SIGNING_IDENTITY").unwrap_or_default()
        );
        if !opts.rebuild && legs::built(&mac_out, &mac_source) {
            ui::ok("reusing the macOS build");
            return Ok(());
        }
        let built = macos::build(
            config,
            &macos::Options {
                features: "packaged".into(),
                out: mac_out.clone(),
                adhoc: false,
                notarize: true,
                dev: false,
                version: Some(version),
            },
            timer,
        )?;
        if !dry_run() {
            files::write(&mac_out.join(".source"), &format!("{mac_source}\n"))?;
        }
        ui::ok(format!("built {}", built.dmg.display()));
        Ok(())
    })?;
    release.check_builds()?;

    // Not skipped on a resume: the website needs the signatures, and a kept one is only read back.
    timer.begin(Phase::UpdaterSignatures.name());
    let sigs = publish::sign_updater(&release)?;
    if opts.smoke {
        step(t, Phase::Smoke, timer, |_| {
            Cmd::new("scripts/desktop/smoke-linux.sh")
                .arg(out.join("linux"))
                .dir(root)
                .run()
                .context("the Linux smoke test failed: nothing was published")?;
            Cmd::new("scripts/builders/smoke/windows.sh")
                .arg("--desktop")
                .args(matches!(signing, legs::WindowsSigning::Signed { .. }).then_some("--signed"))
                .arg(release.setup())
                .arg(&release.server_bins()[2])
                .arg("target/smoke/desktop-windows")
                .dir(root)
                .run()
                .context("the Windows smoke test failed, or its host was unreachable or busy: nothing was published")
        })?;
    }

    // The website is made and built before anything is public, and pushed once the assets it names are up.
    let site_changed = if t.done(Phase::SiteDeploy) {
        false
    } else {
        timer.begin(Phase::Website.name());
        publish::prepare_site(&release, &sigs)?
    };
    if !opts.yes && !dry_run() && !t.done(Phase::GitHub) {
        confirm(&release)?;
    }
    step(t, Phase::GitHub, timer, |_| {
        publish::publish_github(&release)
    })?;
    step(t, Phase::SiteDeploy, timer, |_| {
        publish::deploy_site(&release, site_changed)
    })?;
    step(t, Phase::Packages, timer, |_| {
        publish::publish_packages(&release)
    })?;
    timer.end();
    if dry_run() {
        ui::ok(format!(
            "dry run of {tag} done: nothing was built, pushed or uploaded"
        ));
    } else {
        ui::ok(format!(
            "published {} {tag}",
            release.names.get("PRODUCT_NAME")
        ));
        println!(
            "  Release: https://github.com/{}/releases/tag/{tag}",
            release.names.get("RELEASES_REPO")
        );
    }
    Ok(())
}

/// Runs `body` as `phase` unless the release finished it earlier, and records it once it does.
fn step(
    tracker: &mut Tracker,
    phase: Phase,
    timer: &mut Timer,
    body: impl FnOnce(&mut Timer) -> Result<()>,
) -> Result<()> {
    if tracker.done(phase) {
        ui::ok(format!("{}: finished earlier", phase.name()));
        return Ok(());
    }
    timer.begin(phase.name());
    body(timer)?;
    let secs = timer.end().map_or(0, |(_, s)| s);
    tracker.finish(phase, secs)
}

fn confirm(release: &Release) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("stdin is not a terminal, so nobody can confirm the push: pass --yes");
    }
    println!(
        "\nAbout to publish {}: push main and the tags, the GitHub release{}, updates/{}, and the AUR.\nWindows: {}.",
        release.tag,
        if release.ship_server { "s" } else { "" },
        if release.tag_is_rc() { "rc.json" } else { "latest.json, the cask" },
        legs::windows_signing().describe()
    );
    print!("Proceed? [y/N] ");
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut reply = String::new();
    std::io::stdin().read_line(&mut reply)?;
    if !matches!(reply.trim(), "y" | "Y") {
        bail!("stopped before publishing anything; the builds stay under target/desktop-release");
    }
    Ok(())
}
