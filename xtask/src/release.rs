//! A desktop release as a sequence of phases: preflight → changelog → gate → cut → the three builds (macOS
//! signs and notarizes) → updater signatures → [smoke] → website build → GitHub → website deploy → packages.
//!
//! Each phase is idempotent and timed. The phases a run finished are recorded in
//! target/desktop-release/release-state.json for the tag and commit they belong to, so `release resume`
//! skips them and carries on with the first one that has not finished.

use crate::cmd::dry_run;
use crate::config::{Config, env};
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
use anyhow::{Context, Result, bail};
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
    /// Posts a stable release to Discord once the website serves its page.
    pub announce: bool,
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
            Phase::Website => "website manifest",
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
    /// Each asset the GitHub phase uploaded, by file name, with its SHA-256: what the website and the
    /// packages that follow must describe.
    #[serde(default)]
    published: BTreeMap<String, String>,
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
                ..State::default()
            });
        Self { path, state }
    }

    fn done(&self, phase: Phase) -> bool {
        self.state.done.contains_key(phase.name())
    }

    fn finish(&mut self, phase: Phase, secs: u64) -> Result<()> {
        self.state.done.insert(phase.name().into(), secs);
        self.save()
    }

    fn save(&self) -> Result<()> {
        if dry_run() {
            return Ok(());
        }
        files::write(&self.path, &serde_json::to_string_pretty(&self.state)?)
    }

    /// Once the GitHub release is up, the builds it serves are the release: a rebuild would leave the website's
    /// signatures and the packages' checksums describing bytes GitHub does not serve.
    fn frozen(&self) -> bool {
        self.done(Phase::GitHub)
    }
}

/// `files`' SHA-256s by file name.
fn fingerprint(files: &[PathBuf]) -> Result<BTreeMap<String, String>> {
    files
        .iter()
        .map(|f| {
            Ok((
                f.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                files::sha256(f)?,
            ))
        })
        .collect()
}

/// Fails when a frozen release's `leg` would be rebuilt: its kept build is not `source`.
fn refuse_rebuild(tag: &str, leg: &str, dir: &Path, source: &str) -> Result<()> {
    if legs::built(dir, source) {
        return Ok(());
    }
    bail!(
        "{tag} is on GitHub already, and this run would rebuild its {leg} build, which would publish a website and packages for other bytes than GitHub serves.\n  kept build: {}\n  this run:   {source}\n  Resume with the same variables the release was built with (the Windows signing, APPLE_SIGNING_IDENTITY), or retract it and release a new version",
        files::read(&dir.join(".source")).unwrap_or_else(|| "none".into())
    )
}

pub fn run(config: &Config, opts: &Options) -> Result<()> {
    let mut timer = Timer::default();
    let mut cut_done = false;
    let result = run_phases(config, opts, &mut timer, &mut cut_done);
    timer.summary(result.is_err());
    if result.is_err() && !dry_run() && cut_done && resumable(config) {
        eprintln!(
            "  Re-run with `cargo xtask release resume`: finished phases are reused, nothing is rebuilt or re-uploaded."
        );
    }
    result
}

/// Whether HEAD carries the tag of the version it sets: a cut that went through, so resume has work to do.
/// A cut that failed undoes itself, and `release <bump>` is then the command to run again; a run that stopped
/// before its cut (a promote's preflight on the rc's tagged commit) leaves an earlier release's tag at HEAD,
/// which says nothing about this one.
fn resumable(config: &Config) -> bool {
    Version::current(&config.root).is_ok_and(|v| {
        git::commit_of(&config.root, &format!("refs/tags/v{v}")) == git::head(&config.root).ok()
    })
}

/// `cut_done` is set once the release to publish is cut: from there a failed run is resumed.
fn run_phases(
    config: &Config,
    opts: &Options,
    timer: &mut Timer,
    cut_done: &mut bool,
) -> Result<()> {
    let root = &config.root;
    let current = Version::current(root)?;
    let head = git::head(root)?;
    let tagged =
        git::commit_of(root, &format!("refs/tags/v{current}")).as_deref() == Some(head.as_str());
    let version = match (&opts.bump, tagged) {
        // A promote cuts from the rc's own commit: fine once that rc is out.
        (Some(bump), true) if published(config, current)? => cut(config, opts, bump, timer)?,
        (Some(_), true) => bail!(
            "v{current} at HEAD was cut but is not published: finish it with `cargo xtask release resume`, or drop it with `cargo xtask release discard`"
        ),
        (None, false) => bail!("{}", nothing_to_resume(config, current)),
        (None, true) => {
            timer.begin("preflight");
            run_preflight(
                config,
                opts,
                Mode::Publish,
                windows_cached(config, opts, current)?,
            )?;
            current
        }
        (Some(bump), false) => {
            refuse_orphan_tag(config, current)?;
            cut(config, opts, bump, timer)?
        }
    };
    *cut_done = true;
    publish_phases(config, opts, version, timer)
}

/// Whether `version`'s GitHub release is out: it holds every asset a publish uploads, and the server release
/// when the cut tagged a new server on the same commit. A release a publish stopped in the middle of is not.
/// In a dry run, without gh, its tag on origin stands in.
fn published(config: &Config, version: Version) -> Result<bool> {
    let root = &config.root;
    let names = Names::load(root)?;
    let repo = names.get("RELEASES_REPO").to_string();
    let tag = format!("v{version}");
    match crate::github::release_assets(&repo, &tag) {
        Ok(live) => {
            let live = live.unwrap_or_default();
            let whole = publish::asset_names(version, names.get("ASSET_PREFIX"))
                .iter()
                .all(|name| live.contains(name));
            let server_tag = format!("server-v{}", git::server_version(root)?);
            let server_here = git::commit_of(root, &format!("refs/tags/{server_tag}"))
                .is_some_and(|at| Some(at) == git::commit_of(root, &format!("refs/tags/{tag}")));
            Ok(whole && (!server_here || crate::github::server_released(&repo, &server_tag)?))
        }
        Err(_) if dry_run() => Ok(git::git(&config.root)
            .args([
                "ls-remote",
                "--exit-code",
                "--tags",
                "origin",
                &format!("refs/tags/v{version}"),
            ])
            .status()),
        Err(e) => Err(e),
    }
}

/// Fails when `current`'s tag reached origin without its GitHub release (the push went through, then the release
/// failed) and main has moved on since: a new cut would leave that tag public with no release behind it.
fn refuse_orphan_tag(config: &Config, current: Version) -> Result<()> {
    let tag = format!("v{current}");
    let pushed = git::git(&config.root)
        .args([
            "ls-remote",
            "--exit-code",
            "--tags",
            "origin",
            &format!("refs/tags/{tag}"),
        ])
        .timeout(60)
        .status();
    if pushed && !published(config, current)? {
        bail!(
            "{tag} is on origin but has no GitHub release: finish it first: `git switch --detach {tag}`, then `cargo xtask release resume`. Cutting the next one would leave {tag} public with nothing behind it"
        );
    }
    Ok(())
}

/// Why a resume found nothing at HEAD, and where the unfinished release is if there is one.
fn nothing_to_resume(config: &Config, current: Version) -> String {
    let unfinished = files::read(&config.out().join("release-state.json"))
        .and_then(|t| serde_json::from_str::<State>(&t).ok())
        .filter(|s| !s.done.contains_key(Phase::Packages.name()));
    match unfinished {
        Some(state) => format!(
            "HEAD is not {}'s commit, where the unfinished release is: `git switch --detach {}`, then resume",
            state.tag, state.tag
        ),
        None => format!(
            "HEAD carries no v{current} tag, so there is nothing to resume: cargo xtask release <bump>"
        ),
    }
}

/// Drops a cut that was never pushed: its tags, its commit and the resume state. The changelog entry stays in
/// the working tree for the next cut.
pub fn discard(config: &Config) -> Result<()> {
    let root = &config.root;
    let current = Version::current(root)?;
    let tag = format!("v{current}");
    let head = git::head(root)?;
    if git::commit_of(root, &format!("refs/tags/{tag}")).as_deref() != Some(head.as_str()) {
        bail!("HEAD is not tagged {tag}: there is no cut here to drop");
    }
    git::git(root)
        .args(["fetch", "-q", "origin", "main"])
        .timeout(60)
        .run_always()?;
    let pushed = |r: &str| {
        git::git(root)
            .args(["ls-remote", "--exit-code", "origin", r])
            .timeout(30)
            .status()
    };
    if pushed(&format!("refs/tags/{tag}")) {
        bail!("{tag} is on origin already: finish it with `cargo xtask release resume`");
    }
    let server_tag = format!("server-v{}", git::server_version(root)?);
    let tags: Vec<String> = std::iter::once(tag.clone())
        .chain(
            (git::commit_of(root, &format!("refs/tags/{server_tag}")).as_deref()
                == Some(head.as_str())
                && !pushed(&format!("refs/tags/{server_tag}")))
            .then(|| server_tag.clone()),
        )
        .collect();
    git::git(root).args(["tag", "-d"]).args(&tags).run()?;
    let subject = git::git(root).args(["log", "-1", "--format=%s"]).read()?;
    if subject == format!("release: {tag}") && !git::is_ancestor(root, "HEAD", "origin/main") {
        undo_cut_commit(root)?;
    }
    if !dry_run() {
        let _ = std::fs::remove_file(config.out().join("release-state.json"));
    }
    ui::ok(format!(
        "dropped the unpushed cut of {tag} ({}); changelog.json keeps its entry. Now git pull --ff-only and cut again",
        tags.join(", ")
    ));
    Ok(())
}

/// Takes back the cut's commit, restores the version files and leaves changelog.json as it was in it.
fn undo_cut_commit(root: &Path) -> Result<()> {
    git::git(root)
        .args(["reset", "-q", "--soft", "HEAD~1"])
        .run()?;
    git::git(root)
        .args([
            "restore",
            "--staged",
            "--worktree",
            "--",
            "crates/hyprlayer-desktop/Cargo.toml",
            "Cargo.lock",
        ])
        .run()?;
    git::git(root)
        .args(["restore", "--staged", "--", "changelog.json"])
        .run()
}

/// Runs the preflight; in a dry run a failure is shown and the plan goes on.
fn run_preflight(config: &Config, opts: &Options, mode: Mode, windows_cached: bool) -> Result<()> {
    let result = preflight::run(
        config,
        &preflight::Options {
            mode,
            dry_run: dry_run(),
            windows_cached,
            website: env("HYPRLAYER_WEBSITE_REPO"),
            yes: Some(opts.yes),
            smoke: opts.smoke,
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
        opts,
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
    let prepared = if dry_run() {
        println!(
            "  \x1b[2mwould check changelog.json's v{new} entry, else reuse the draft kept at {} if HEAD is its commit, else draft one with claude (cargo xtask --dry-run changelog-entry {new} --since v{newest} shows a draft)\x1b[0m",
            crate::changelog::draft_path(root, &new.to_string()).display()
        );
        crate::changelog::Prepared::InTree
    } else {
        crate::changelog::ensure(
            root,
            &crate::changelog::Options {
                version: &new.to_string(),
                since: &format!("v{newest}"),
                promote: bump == "promote",
                headless,
                rerun: &rerun,
                dry_run: false,
            },
        )?
    };

    timer.begin("gate");
    let head = git::head(root)?;
    if opts.ungated && gate::state(config, &head) != GateState::Pass {
        if !new.is_rc() {
            bail!("--ungated cuts only a release candidate");
        }
        crate::lint::run(root)?;
        ui::warn(format!(
            "--ungated: v{new} is cut without the gate, and publishing it will say so"
        ));
        gate::record(config, &head, GateState::Ungated)?;
    } else {
        if gate::state(config, &head) != GateState::Pass {
            ui::say(format!(
                "no gate pass is recorded for {} on this machine, so the release runs the gate now; a pass that `cargo xtask gate` recorded at this commit would have skipped it",
                git::short(root, &head)
            ));
        }
        gate::run(config, false)?;
    }

    timer.begin("cut");
    let before = git::head(root)?;
    let drafted = match &prepared {
        crate::changelog::Prepared::Draft(entry) => Some(entry),
        crate::changelog::Prepared::InTree => None,
    };
    // A draft goes into changelog.json only here, so a run that stops earlier leaves the tree as it found it.
    let changelog_before = drafted
        .map(|_| std::fs::read(root.join("changelog.json")))
        .transpose()?;
    let tagged = tag_cut(root, new, server, drafted).inspect_err(|_| {
        if !dry_run() {
            undo_failed_cut(root, &before, new, server);
            if let Some(bytes) = &changelog_before {
                let _ = std::fs::write(root.join("changelog.json"), bytes);
            }
        }
    });
    tagged?;
    Ok(new)
}

/// Puts a cut that failed halfway back to where it started, so `release <bump>` can simply run again. The
/// server-v tag goes only when this cut made it: the server was new, so no such tag was there before, and the
/// tag is on the commit this cut made. One already there, as a shipped server's on the rc a promote cuts
/// from, stays.
fn undo_failed_cut(root: &Path, before: &str, new: Version, server: ServerState) {
    let head = git::head(root).unwrap_or_default();
    let server_tag = (server == ServerState::New && head != before)
        .then(|| git::server_version(root).ok())
        .flatten()
        .map(|v| format!("server-v{v}"));
    std::iter::once(format!("v{new}"))
        .chain(server_tag)
        .filter(|t| {
            git::commit_of(root, &format!("refs/tags/{t}")).as_deref() == Some(head.as_str())
        })
        .for_each(|t| {
            let _ = git::git(root).args(["tag", "-d", &t]).read();
        });
    if head != before {
        let _ = undo_cut_commit(root);
    } else {
        // `git add` staged the cut before the commit failed: the version goes from the index and the tree, and the
        // changelog entry only from the index, so the next run reuses one written in changelog.json; a draft the
        // cut inserted, the caller takes back out.
        let _ = git::git(root)
            .args([
                "restore",
                "--staged",
                "--worktree",
                "--",
                "crates/hyprlayer-desktop/Cargo.toml",
                "Cargo.lock",
            ])
            .read();
        let _ = git::git(root)
            .args(["restore", "--staged", "--", "changelog.json"])
            .read();
    }
    ui::warn("the cut failed and was undone: fix the cause and run the same command again");
}

/// The version commit and the tags.
fn tag_cut(
    root: &Path,
    new: Version,
    server: ServerState,
    drafted: Option<&crate::changelog::Entry>,
) -> Result<()> {
    if let Some(entry) = drafted {
        crate::changelog::insert(root, entry)?;
    }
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
    Ok(())
}

/// The desktop's version in its Cargo.toml (the [package] line, the first) and in Cargo.lock.
fn set_desktop_version(root: &Path, version: Version) -> Result<()> {
    if dry_run() {
        println!(
            "  \x1b[2mwould set crates/hyprlayer-desktop's version to {version} in its Cargo.toml and Cargo.lock\x1b[0m"
        );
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
    // The cut tags server-v<X> on the release commit when that server version is new. A server-v tag that an
    // earlier release pushed without its GitHub release does not count as shipped: this release ships it.
    let releases_repo = names.get("RELEASES_REPO").to_string();
    let ship_server = match git::commit_of(root, &format!("refs/tags/{server_tag}")) {
        Some(at) if Some(&at) == git::commit_of(root, &format!("refs/tags/{tag}")).as_ref() => true,
        Some(_) => match crate::github::server_released(&releases_repo, &server_tag) {
            Ok(released) => !released,
            Err(_) if dry_run() => false,
            Err(e) => {
                return Err(e.context(format!("cannot tell whether {server_tag} was released")));
            }
        },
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
        crate::windows::smoke_check()
            .context("the Windows smoke test cannot run: free its host, or drop --smoke")?;
    }

    let source = source_key(config, version)?;
    let signing = legs::windows_signing();
    let windows_source = format!("{source} {}", signing.describe());
    let mac_source = format!(
        "{source} {}, notarized",
        env("APPLE_SIGNING_IDENTITY").unwrap_or_default()
    );
    if tracker.frozen() {
        if opts.rebuild {
            bail!(
                "{tag} is on GitHub already: --rebuild would publish a website and packages for other bytes than GitHub serves. Drop --rebuild"
            );
        }
        // In a dry run too: it only reads the kept builds' stamps.
        refuse_rebuild(&tag, "Linux", &out.join("linux"), &source)?;
        refuse_rebuild(&tag, "Windows", &out.join("windows"), &windows_source)?;
        refuse_rebuild(&tag, "macOS", &out.join("macos"), &mac_source)?;
    }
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
            &windows_source,
            "packaged",
            opts.rebuild,
        )
    })?;
    step(t, Phase::BuildMacos, timer, |timer| {
        let mac_out = out.join("macos");
        if !opts.rebuild && legs::built(&mac_out, &mac_source) {
            ui::ok("reusing the macOS build");
            return Ok(());
        }
        // A rebuild that stops halfway must not leave the old build's stamp on what it replaced.
        if !dry_run() {
            let _ = std::fs::remove_file(mac_out.join(".source"));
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
                rebuild: opts.rebuild,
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
            crate::smoke::linux(
                root,
                &out.join("linux"),
                &root.join("target/smoke/desktop-linux"),
            )
            .context("the Linux smoke test failed: nothing was published")?;
            let publisher = match signing {
                legs::WindowsSigning::Signed { .. } => Some(
                    env("HYPRLAYER_SIGNING_PUBLISHER")
                        .context("the signed smoke test needs HYPRLAYER_SIGNING_PUBLISHER, the certificate's name")?,
                ),
                _ => None,
            };
            crate::windows::smoke(
                root,
                &release.setup(),
                &release.server_bins()[2],
                publisher.as_deref(),
                &root.join("target/smoke/desktop-windows"),
            )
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
    if t.done(Phase::GitHub) {
        ui::ok(format!("{}: finished earlier", Phase::GitHub.name()));
    } else {
        timer.begin(Phase::GitHub.name());
        publish::publish_github(&release)?;
        // Saved with the phase's mark, in one write: a run stopped between the two would leave a GitHub phase
        // done with nothing to hold the assets to.
        if !dry_run() {
            t.state.published = fingerprint(&release.assets())?;
        }
        let secs = timer.end().map_or(0, |(_, s)| s);
        t.finish(Phase::GitHub, secs)?;
    }
    if !dry_run() {
        let now = fingerprint(&release.assets())?;
        match t.state.published.is_empty() {
            // A state from before the two were saved together.
            true => {
                t.state.published = now;
                t.save()?;
            }
            false if t.state.published != now => {
                let changed: Vec<&str> = now
                    .iter()
                    .filter(|(name, sha)| t.state.published.get(*name) != Some(*sha))
                    .map(|(name, _)| name.as_str())
                    .collect();
                bail!(
                    "{tag}'s assets changed since GitHub got them ({}): the website and packages would describe other bytes. Put the uploaded files back, or retract it and release a new version",
                    changed.join(", ")
                );
            }
            false => {}
        }
    }
    step(t, Phase::SiteDeploy, timer, |_| {
        publish::deploy_site(&release, site_changed)
    })?;
    step(t, Phase::Packages, timer, |_| {
        publish::publish_packages(&release)
    })?;
    // Last, and never failing the publish: a post that did not go out prints its text to paste.
    if opts.announce && !version.is_rc() {
        timer.begin("Discord announcement");
        if let Err(e) = crate::announce::run(root, &release.work, &version) {
            ui::warn(format!(
                "{e:#}; `cargo xtask announce {version}` tries again"
            ));
        }
    }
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

/// Runs `body` as `phase` unless the release finished it earlier, and records it once it does. A build is never
/// skipped from the record: its own `.source` stamp decides, so --rebuild and changed signing take effect.
fn step(
    tracker: &mut Tracker,
    phase: Phase,
    timer: &mut Timer,
    body: impl FnOnce(&mut Timer) -> Result<()>,
) -> Result<()> {
    let build = matches!(
        phase,
        Phase::BuildLinux | Phase::BuildWindows | Phase::BuildMacos
    );
    if tracker.done(phase) && !build {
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
        if release.tag_is_rc() {
            "rc.json"
        } else {
            "latest.json, the cask"
        },
        if legs::built_signed(&release.out.join("windows")) {
            "Authenticode signed"
        } else {
            "unsigned"
        }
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
