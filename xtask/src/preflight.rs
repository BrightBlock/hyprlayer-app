//! Checks, in seconds and before anything long starts, everything a desktop release has failed on, and prints
//! the fix for each failure. A cut checks the publish's credentials too, so it never leaves a tag that cannot
//! be published.

use crate::cmd::Cmd;
use crate::config::{self, Config, Need, env};
use crate::files;
use crate::gate::{self, GateState};
use crate::git::{self, CUT_FILES, ServerState};
use crate::legs::{self, WindowsSigning};
use crate::names::Names;
use crate::site;
use crate::ui;
use crate::version::Version;
use anyhow::{Result, bail};
use std::io::IsTerminal;

#[derive(Clone)]
pub enum Mode {
    /// Before a cut of `bump`; without one, everything but the next version.
    Cut { bump: Option<String>, ungated: bool },
    /// The release tagged at HEAD.
    Publish,
}

pub struct Options {
    pub mode: Mode,
    pub dry_run: bool,
    /// This tree's Windows build is done already, so its host need not answer.
    pub windows_cached: bool,
    /// The website repo is checked by the release itself.
    pub website: Option<String>,
    /// Whether the release was given --yes; None for a preflight run on its own.
    pub yes: Option<bool>,
    /// The release runs the smoke tests.
    pub smoke: bool,
}

enum Status {
    Pass,
    Warn,
    Fail,
    Skip,
}

struct Check {
    status: Status,
    what: &'static str,
    detail: String,
    fix: String,
}

fn pass(what: &'static str, detail: impl Into<String>) -> Check {
    Check {
        status: Status::Pass,
        what,
        detail: detail.into(),
        fix: String::new(),
    }
}
fn fail(what: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        status: Status::Fail,
        what,
        detail: detail.into(),
        fix: fix.into(),
    }
}
fn warn(what: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        status: Status::Warn,
        what,
        detail: detail.into(),
        fix: fix.into(),
    }
}
fn skip(what: &'static str, detail: impl Into<String>) -> Check {
    Check {
        status: Status::Skip,
        what,
        detail: detail.into(),
        fix: String::new(),
    }
}

struct Ctx<'a> {
    config: &'a Config,
    opts: &'a Options,
    names: Names,
    real: bool,
    mac: bool,
}

impl Ctx<'_> {
    fn cut(&self) -> bool {
        matches!(self.opts.mode, Mode::Cut { .. })
    }

    /// The version this release ships: the cut's next one, or the tagged one a publish carries on.
    fn target(&self) -> Option<Version> {
        let root = &self.config.root;
        match &self.opts.mode {
            Mode::Cut {
                bump: Some(bump), ..
            } => git::newest_tag(root)
                .ok()
                .and_then(|newest| Version::next(bump, newest).ok()),
            Mode::Cut { bump: None, .. } => None,
            Mode::Publish => Version::current(root).ok(),
        }
    }
}

/// Runs every check and prints them; fails when any failed.
pub fn run(config: &Config, opts: &Options) -> Result<()> {
    let start = std::time::Instant::now();
    let ctx = Ctx {
        config,
        opts,
        names: Names::load(&config.root)?,
        real: !opts.dry_run,
        mac: cfg!(target_os = "macos"),
    };
    let label = match &opts.mode {
        Mode::Cut { bump: Some(b), .. } => format!("cut {b}"),
        Mode::Cut { bump: None, .. } => "cut".into(),
        Mode::Publish => "publish".into(),
    };
    ui::say(format!(
        "preflight: {label}{}",
        if opts.dry_run { ", dry run" } else { "" }
    ));
    let (tree, tree_ok) = check_tree(&ctx);
    let checks: Vec<fn(&Ctx) -> Check> = vec![
        check_config,
        check_version,
        check_changelog,
        check_server,
        check_gate,
        check_cache,
        check_disk,
        check_docker,
        check_gh,
        check_aur,
        check_signing,
        check_notary,
        check_updater_key,
        check_windows,
        check_tools,
    ];
    // The checks after the tree read the tags its fetch brought, and run at once: most wait on the network.
    let results: Vec<Check> = if tree_ok {
        std::thread::scope(|s| {
            let handles: Vec<_> = checks.iter().map(|check| s.spawn(|| check(&ctx))).collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| fail("internal", "a check panicked", ""))
                })
                .collect()
        })
    } else {
        Vec::new()
    };
    let all: Vec<&Check> = std::iter::once(&tree).chain(results.iter()).collect();
    all.iter().for_each(|c| print_check(c));
    if !tree_ok {
        println!("  (the other checks wait for a clean checkout)");
    }
    let failed = all
        .iter()
        .filter(|c| matches!(c.status, Status::Fail))
        .count();
    let secs = start.elapsed().as_secs();
    if failed > 0 {
        bail!("preflight: {failed} check(s) failed in {secs}s; nothing was started");
    }
    ui::ok(format!("preflight passed in {secs}s"));
    Ok(())
}

fn print_check(c: &Check) {
    let (mark, color) = match c.status {
        Status::Pass => ("✓", "32"),
        Status::Warn => ("!", "33"),
        Status::Fail => ("✗", "31"),
        Status::Skip => ("-", "2"),
    };
    println!("  \x1b[{color}m{mark}\x1b[0m {:<12} {}", c.what, c.detail);
    if !c.fix.is_empty() && !matches!(c.status, Status::Pass) {
        println!("    {:<12} fix: {}", "", c.fix);
    }
}

/// The tree's check, and whether the others can run: they read its version, tags and fetch.
fn check_tree(ctx: &Ctx) -> (Check, bool) {
    let root = &ctx.config.root;
    let except: &[&str] = if ctx.cut() { &["changelog.json"] } else { &[] };
    let (Ok(dirty), Ok(branch)) = (git::dirty(root, except), git::branch(root)) else {
        return (
            fail("tree", "this is not a git checkout", "run it from the repo"),
            false,
        );
    };
    if ctx.real && !dirty.is_empty() {
        let besides = if ctx.cut() {
            " besides changelog.json"
        } else {
            ""
        };
        return (
            fail(
                "tree",
                format!("{} uncommitted change(s){besides}", dirty.len()),
                "commit or stash them",
            ),
            false,
        );
    }
    if !git::git(root)
        .args(["fetch", "-q", "origin", "main", "--tags"])
        .timeout(60)
        .status()
    {
        return (
            fail(
                "tree",
                "could not fetch origin",
                "check the network and git's credentials (see the gh line)",
            ),
            false,
        );
    }
    let head = git::head(root).unwrap_or_default();
    let short = git::short(root, &head);
    let check = match (ctx.real, &ctx.opts.mode) {
        (false, _) => pass(
            "tree",
            format!(
                "dry run of {short} on {branch}{}",
                if dirty.is_empty() {
                    ""
                } else {
                    ", with uncommitted changes"
                }
            ),
        ),
        (true, Mode::Cut { .. }) if branch != "main" => fail(
            "tree",
            format!("on {branch}"),
            "releases come from main: git switch main",
        ),
        (true, Mode::Cut { .. })
            if git::rev(root, "origin/main").ok().as_deref() != Some(head.as_str()) =>
        {
            fail(
                "tree",
                "HEAD is not origin/main",
                "git pull --ff-only, or finish the release already cut at HEAD: cargo xtask release resume",
            )
        }
        // Once the release commit is on main, main may move on: the release still finishes.
        (true, Mode::Publish)
            if !git::is_ancestor(root, "origin/main", "HEAD")
                && !git::is_ancestor(root, "HEAD", "origin/main") =>
        {
            fail(
                "tree",
                "main moved since the cut, and the cut was never pushed",
                "cargo xtask release discard drops the unpushed cut (the changelog entry stays); then pull and cut again",
            )
        }
        _ => pass("tree", format!("clean {branch} at {short}")),
    };
    (check, true)
}

fn check_config(ctx: &Ctx) -> Check {
    if !ctx.real {
        return skip("config", "a dry run reads no release credentials");
    }
    let needs: Vec<Need> = if ctx.mac {
        vec![Need::Publish, Need::MacPublish]
    } else {
        vec![Need::Publish]
    };
    // GH_TOKEN has its own check below, which also accepts gh's keyring login.
    let missing: Vec<&str> = config::missing(&needs)
        .into_iter()
        .filter(|v| *v != "GH_TOKEN")
        .collect();
    let website = ctx
        .opts
        .website
        .clone()
        .or_else(|| env("HYPRLAYER_WEBSITE_REPO"));
    if let Some(repo) = website.filter(|r| {
        r.split('/').filter(|p| !p.trim().is_empty()).count() != 2
            || r.contains(char::is_whitespace)
    }) {
        return fail(
            "config",
            format!("HYPRLAYER_WEBSITE_REPO is '{repo}', not owner/name"),
            "set it to the website repo, as owner/name",
        );
    }
    if missing.is_empty() {
        pass(
            "config",
            format!(
                "every variable a publish needs is set ({})",
                ctx.config.dir.display()
            ),
        )
    } else {
        fail(
            "config",
            format!("unset: {}", missing.join(", ")),
            format!(
                "set them in {}/release.env or the environment; `cargo xtask help` says what each is",
                ctx.config.dir.display()
            ),
        )
    }
}

fn check_version(ctx: &Ctx) -> Check {
    let root = &ctx.config.root;
    let current = match Version::current(root) {
        Ok(v) => v,
        Err(e) => {
            return fail(
                "version",
                format!("{e:#}"),
                "fix crates/hyprlayer-desktop/Cargo.toml's version",
            );
        }
    };
    match &ctx.opts.mode {
        Mode::Cut { bump: None, .. } => pass("version", format!("{current} (no bump named)")),
        Mode::Cut {
            bump: Some(bump),
            ungated,
        } => {
            let Ok(newest) = git::newest_tag(root) else {
                return fail("version", "no v<version> tag", "fetch the tags");
            };
            let new = match Version::next(bump, newest) {
                Ok(v) => v,
                Err(e) => {
                    return fail(
                        "version",
                        format!("cannot cut '{bump}' after v{newest}: {e:#}"),
                        "after an rc use rc or promote; name a point release as x.y.z-rc.N.M",
                    );
                }
            };
            if current != newest && current != new {
                return fail(
                    "version",
                    format!("Cargo.toml says {current}, the newest tag is v{newest}"),
                    "fix crates/hyprlayer-desktop/Cargo.toml's version by hand first",
                );
            }
            if bump == "promote" {
                let changed = git::git(root)
                    .args(["diff", "--name-only", &format!("v{newest}"), "HEAD"])
                    .read()
                    .unwrap_or_default();
                let code: Vec<&str> = changed.lines().filter(|f| !CUT_FILES.contains(f)).collect();
                if let Some(first) = code.first() {
                    return fail(
                        "version",
                        format!(
                            "promote ships v{newest}'s code, but {} file(s) changed since, such as {first}",
                            code.len()
                        ),
                        "cut another rc",
                    );
                }
            }
            if *ungated && !new.is_rc() {
                return fail(
                    "version",
                    format!("--ungated cuts only a release candidate, and {new} is stable"),
                    "drop --ungated: a stable release is gated",
                );
            }
            pass("version", format!("v{newest} → v{new}"))
        }
        Mode::Publish => {
            let tagged = git::commit_of(root, &format!("refs/tags/v{current}"));
            if ctx.real && tagged != git::head(root).ok() {
                return fail(
                    "version",
                    format!("HEAD is not tagged v{current}"),
                    "cut it first: cargo xtask release <bump>",
                );
            }
            let top = site::read_json(&root.join("changelog.json"))
                .ok()
                .and_then(|j| j["versions"][0]["version"].as_str().map(str::to_string))
                .unwrap_or_default();
            if top != current.to_string() {
                return fail(
                    "version",
                    format!("changelog.json's top entry is '{top}', not {current}"),
                    "add the entry and cut again",
                );
            }
            pass(
                "version",
                format!(
                    "v{current}{}",
                    if current.is_rc() {
                        " (release candidate)"
                    } else {
                        ""
                    }
                ),
            )
        }
    }
}

fn check_changelog(ctx: &Ctx) -> Check {
    let root = &ctx.config.root;
    let Mode::Cut {
        bump: Some(bump), ..
    } = &ctx.opts.mode
    else {
        return skip("changelog", "checked with the version");
    };
    let Some(new) = git::newest_tag(root)
        .ok()
        .and_then(|n| Version::next(bump, n).ok())
    else {
        return skip("changelog", "no next version");
    };
    let has = site::read_json(&root.join("changelog.json"))
        .ok()
        .is_some_and(|log| {
            log["versions"].as_array().into_iter().flatten().any(|e| {
                e["version"].as_str() == Some(new.to_string().as_str())
                    && e["summary"].as_str().is_some_and(|s| !s.trim().is_empty())
                    && e["notes"].as_array().is_some_and(|n| {
                        n.iter().any(|n| n.as_str().is_some_and(|s| !s.is_empty()))
                    })
            })
        });
    let version = new.to_string();
    let kept = crate::changelog::Draft::kept(root, &version);
    let head = git::head(root).unwrap_or_default();
    let draft_path = crate::changelog::draft_path(root, &version);
    let claude = crate::changelog::claude();
    match (has, kept, &claude) {
        (true, _, _) => pass("changelog", format!("{new} has its entry")),
        (false, Some(kept), _) if kept.commit == head && kept.complete() => pass(
            "changelog",
            format!(
                "{new}'s draft from an earlier run, kept at {}, is for HEAD: the cut reuses it",
                draft_path.display()
            ),
        ),
        (false, Some(kept), Some(_)) if kept.commit != head => warn(
            "changelog",
            format!(
                "{new}'s kept draft is from {}, and main moved since: claude -p drafts it again",
                git::short(root, &kept.commit)
            ),
            format!(
                "to ship the kept one, copy it from {} into changelog.json",
                draft_path.display()
            ),
        ),
        (false, Some(kept), None) if kept.commit != head => fail(
            "changelog",
            format!(
                "{new}'s kept draft is from {}, main moved since, and claude is not found to draft again",
                git::short(root, &kept.commit)
            ),
            claude_fix(),
        ),
        (false, Some(_), _) => fail(
            "changelog",
            format!("{new}'s draft at {} is incomplete", draft_path.display()),
            "fill in its \"summary\", \"headline\", \"accent\", \"improvements\", \"fixes\" and \"notes\", or delete it to draft again",
        ),
        (false, None, Some(at)) => warn(
            "changelog",
            format!(
                "{new} has no entry yet: claude -p{} drafts it",
                match at.is_absolute() {
                    true => format!(" (at {}, off PATH)", at.display()),
                    false => String::new(),
                }
            ),
            "write it in changelog.json to ship your own words",
        ),
        (false, None, None) => fail(
            "changelog",
            format!("{new} has no entry, and claude is not found to draft one"),
            claude_fix(),
        ),
    }
}

fn claude_fix() -> String {
    "write the entry in changelog.json, or install claude (the cut looks on PATH and in ~/.local/bin/claude)".into()
}

fn check_server(ctx: &Ctx) -> Check {
    let root = &ctx.config.root;
    let version = git::server_version(root).unwrap_or_default();
    match git::server_state(root) {
        Err(e) => fail(
            "server",
            format!("{e:#}"),
            "bump crates/hyprlayer-server's version",
        ),
        Ok(_)
            if !ctx.cut()
                && ctx.real
                && git::commit_of(root, &format!("refs/tags/server-v{version}")).is_none() =>
        {
            fail(
                "server",
                format!("no server-v{version} tag"),
                "cut the release with cargo xtask release <bump>",
            )
        }
        Ok(ServerState::New) => pass(
            "server",
            format!("hyprlayer-server {version} is new: this release ships it"),
        ),
        Ok(ServerState::Unchanged) => {
            let repo = ctx.names.get("RELEASES_REPO");
            match crate::github::server_released(repo, &format!("server-v{version}")) {
                Ok(true) => pass(
                    "server",
                    format!("hyprlayer-server {version} shipped before"),
                ),
                Ok(false) => pass(
                    "server",
                    format!(
                        "server-v{version} is tagged but was never released: this release ships it"
                    ),
                ),
                Err(_) if !ctx.real => pass(
                    "server",
                    format!(
                        "hyprlayer-server {version} is tagged (gh could not say if it was released)"
                    ),
                ),
                Err(e) => fail(
                    "server",
                    format!("cannot tell whether server-v{version} was released: {e:#}"),
                    "check gh's token (see the gh line)",
                ),
            }
        }
    }
}

/// A staged dev server in the release profile's cache for a server version that has not shipped is what the
/// release app would push to remote hosts instead of the published one.
fn check_cache(ctx: &Ctx) -> Check {
    let root = &ctx.config.root;
    let version = git::server_version(root).unwrap_or_default();
    let identifier = ctx.names.get("IDENTIFIER");
    let home = std::path::PathBuf::from(env("HOME").unwrap_or_default());
    let data = if ctx.mac {
        home.join("Library/Application Support").join(identifier)
    } else {
        env("XDG_DATA_HOME")
            .map(Into::into)
            .unwrap_or_else(|| home.join(".local/share"))
            .join(identifier)
    };
    let dir = data.join("server-cache").join(&version);
    if !dir.exists() {
        return pass(
            "cache",
            format!("no staged server {version} in the release profile"),
        );
    }
    let published = Cmd::new("gh")
        .args([
            "release",
            "view",
            &format!("server-v{version}"),
            "--repo",
            ctx.names.get("RELEASES_REPO"),
        ])
        .timeout(20)
        .status();
    if published {
        pass(
            "cache",
            format!("the release profile's server {version} is a published one"),
        )
    } else {
        fail(
            "cache",
            format!(
                "{} holds a server {version} before it shipped: a staged dev build",
                dir.display()
            ),
            format!(
                "remove that dir, a local build that would shadow the release's server: rm -rf '{}'",
                dir.display()
            ),
        )
    }
}

fn check_gate(ctx: &Ctx) -> Check {
    let config = ctx.config;
    let root = &config.root;
    let head = git::head(root).unwrap_or_default();
    let short = git::short(root, &head);
    match &ctx.opts.mode {
        Mode::Cut { ungated, .. } => {
            let state = gate::state(config, &head);
            if state == GateState::Pass {
                return pass(
                    "gate",
                    format!("passed on {short} already: the cut reuses it"),
                );
            }
            if *ungated {
                return warn(
                    "gate",
                    "skipped (--ungated): the release candidate ships untested",
                    "drop --ungated to run it",
                );
            }
            if !gate::remote() {
                return fail(
                    "gate",
                    "GATE_HOST=local runs the gate only on this host, and a release needs a pass on every platform",
                    "drop GATE_HOST=local (the environment or release.env) for the three-platform gate",
                );
            }
            let probe = gate::TestHost::from_env()
                .and_then(|host| host.probe())
                .and_then(|_| match gate::local_free()? {
                    true => Ok(()),
                    false => Err(anyhow::anyhow!(
                        "another release gate or full E2E run holds this Mac's gate lock"
                    )),
                })
                .and_then(|_| crate::windows::idle_check(&crate::windows::test_host()?));
            match probe {
                Ok(_) => warn(
                    "gate",
                    format!(
                        "{}: the release runs the gate, and every platform's host is free to run it",
                        match &state {
                            GateState::Partial { ran, .. } => format!(
                                "the pass recorded for {short} skipped {}, and a release needs every platform",
                                gate::not_run(ran)
                            ),
                            _ => format!("no pass recorded for {short} on this machine"),
                        }
                    ),
                    format!(
                        "to have the release skip it, run `cargo xtask gate` here at {short} first: only a pass it records counts (`gate --here` and `cargo xtask e2e` record none)"
                    ),
                ),
                Err(e) => fail(
                    "gate",
                    format!("the gate cannot start: {e:#}"),
                    "wait for the running gate, or check the test hosts are up",
                ),
            }
        }
        Mode::Publish => {
            let rc = Version::current(root).is_ok_and(|v| v.is_rc());
            match (gate::state_for_release(config, &head), rc, ctx.real) {
                (GateState::Pass, _, _) => pass("gate", "passed on the release's commit"),
                (GateState::Ungated, true, _) => warn(
                    "gate",
                    "cut --ungated: this release candidate ships untested",
                    "cargo xtask gate on the cut's commit, to record a pass",
                ),
                (GateState::Ungated, false, _) => fail(
                    "gate",
                    "cut --ungated, and a stable release ships only gated",
                    "cargo xtask gate, then cargo xtask release resume",
                ),
                (GateState::Partial { ran, .. }, _, _) => fail(
                    "gate",
                    format!(
                        "the recorded gate pass skipped {}, and a release needs every platform",
                        gate::not_run(&ran)
                    ),
                    "cargo xtask gate (runs every platform), then cargo xtask release resume",
                ),
                (GateState::None, _, true) => fail(
                    "gate",
                    format!("no passing gate recorded for {short} on this machine"),
                    "cargo xtask gate (records a pass for HEAD), then cargo xtask release resume",
                ),
                (GateState::None, _, false) => skip("gate", "a dry run publishes nothing"),
            }
        }
    }
}

fn check_disk(ctx: &Ctx) -> Check {
    let need = 40;
    match files::free_gb(&ctx.config.root) {
        Some(free) if free < need => fail(
            "disk",
            format!("{free} GB free here; the release needs about {need} GB"),
            "free space: cargo clean, docker system prune",
        ),
        Some(free) => pass("disk", format!("{free} GB free")),
        None => warn("disk", "could not read the free space", "check df works"),
    }
}

fn check_docker(_: &Ctx) -> Check {
    match Cmd::new("docker")
        .args(["info", "--format", "{{.MemTotal}}"])
        .timeout(20)
        .read()
    {
        Ok(mem) => pass(
            "docker",
            format!(
                "running, {} GiB",
                mem.trim().parse::<u64>().unwrap_or(0) / (1 << 30)
            ),
        ),
        Err(_) => fail(
            "docker",
            "Docker is not answering",
            if cfg!(target_os = "macos") {
                "start Docker Desktop"
            } else {
                "start the Docker daemon"
            },
        ),
    }
}

/// gh and git through GH_TOKEN, where the keyring may be out of reach (ssh), and push access to every repo a
/// publish writes.
fn check_gh(ctx: &Ctx) -> Check {
    if !ctx.real {
        return skip("gh", "a dry run pushes nothing");
    }
    let source = if env("GH_TOKEN").is_some() {
        "GH_TOKEN"
    } else {
        "gh's keyring login"
    };
    let Ok(login) = Cmd::new("gh")
        .args(["api", "user", "--jq", ".login"])
        .timeout(20)
        .read()
    else {
        return fail(
            "gh",
            format!("no working GitHub token ({source})"),
            format!(
                "put a token for the publishing account in {}/gh-token, mode 600 (cargo xtask setup-mac-signing does)",
                ctx.config.dir.display()
            ),
        );
    };
    let website = ctx
        .opts
        .website
        .clone()
        .or_else(|| env("HYPRLAYER_WEBSITE_REPO"));
    let repos: Vec<String> = [
        Some(ctx.names.get("RELEASES_REPO").to_string()),
        website,
        Some(TAP_REPO.to_string()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let denied: Vec<&String> = repos
        .iter()
        .filter(|repo| {
            Cmd::new("gh")
                .args(["api", &format!("repos/{repo}"), "--jq", ".permissions.push"])
                .timeout(20)
                .read()
                .ok()
                .as_deref()
                != Some("true")
        })
        .collect();
    if !denied.is_empty() {
        let list: Vec<&str> = denied.iter().map(|s| s.as_str()).collect();
        let token_file = ctx.config.dir.join("gh-token");
        let overridden = std::fs::read_to_string(&token_file)
            .is_ok_and(|file| env("GH_TOKEN").is_some_and(|set| set != file.trim()));
        return match overridden {
            true => fail(
                "gh",
                format!(
                    "{login} (GH_TOKEN from this shell, which wins over gh-token) cannot push to {}",
                    list.join(", ")
                ),
                format!(
                    "run without it to use {}: env -u GH_TOKEN cargo xtask …",
                    token_file.display()
                ),
            ),
            false => fail(
                "gh",
                format!("{login} ({source}) cannot push to {}", list.join(", ")),
                format!(
                    "put a token for an account that can in {}",
                    token_file.display()
                ),
            ),
        };
    }
    if cfg!(target_os = "macos") && source != "GH_TOKEN" && env("SSH_CONNECTION").is_some() {
        return warn(
            "gh",
            format!("{login} via the keyring in an ssh session: git cannot read osxkeychain here"),
            format!("write {}/gh-token", ctx.config.dir.display()),
        );
    }
    pass(
        "gh",
        format!("{login} ({source}) can push to {}", repos.join(", ")),
    )
}

pub const TAP_REPO: &str = "BrightBlock/homebrew-tap";
pub fn aur_ssh() -> String {
    env("HYPRLAYER_AUR_SSH").unwrap_or_else(|| "aur@aur.archlinux.org".into())
}

fn check_aur(ctx: &Ctx) -> Check {
    if !ctx.real {
        return skip("aur", "a dry run pushes nothing");
    }
    let target = aur_ssh();
    if Cmd::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=accept-new",
            &target,
            "help",
        ])
        .timeout(25)
        .status()
    {
        pass("aur", format!("ssh as {target} works"))
    } else {
        fail(
            "aur",
            format!("no AUR ssh access as {target}"),
            "an on-disk key with `IdentityAgent none` for aur.archlinux.org in ~/.ssh/config, so no agent prompt can block it",
        )
    }
}

/// The failure that needed the user's own terminal on the Mac: codesign in an ssh session against the login
/// keychain (errSecInternalComponent).
fn check_signing(ctx: &Ctx) -> Check {
    match (ctx.mac, ctx.real) {
        (false, true) => {
            return fail(
                "signing",
                "this is not a Mac",
                "a real publish runs on the Mac: it signs and notarizes the macOS leg",
            );
        }
        (false, false) => return skip("signing", "not a Mac"),
        (true, false) => return skip("signing", "a dry run signs nothing"),
        (true, true) => {}
    }
    let keychain = &ctx.config.keychain;
    let Some(identity) = env("APPLE_SIGNING_IDENTITY") else {
        return fail(
            "signing",
            "APPLE_SIGNING_IDENTITY is unset",
            "see the config line",
        );
    };
    if !keychain.exists() {
        return fail(
            "signing",
            format!("no release keychain at {}", keychain.display()),
            "run `cargo xtask setup-mac-signing` once on this Mac",
        );
    }
    let password = match ctx.config.keychain_password() {
        Ok(p) => p,
        Err(e) => return fail("signing", format!("{e:#}"), "cargo xtask setup-mac-signing"),
    };
    let stale = crate::keychain::unlist(keychain).unwrap_or(false);
    // Locked again however the check ends, a signal included, unless a run that signs has it open.
    let _relock = crate::keychain::relock_after(ctx.config);
    if let Err(e) = crate::keychain::unlock(keychain, &password) {
        return fail(
            "signing",
            format!("keychain-password does not unlock it: {e:#}"),
            "cargo xtask setup-mac-signing --recreate",
        );
    }
    let check = probe_signing(keychain, &identity);
    if stale && matches!(check.status, Status::Pass) {
        warn(
            "signing",
            format!(
                "{}; an earlier run had left it on the keychain search list, and it is off it now",
                check.detail
            ),
            "nothing: a release never puts it there",
        )
    } else {
        check
    }
}

fn probe_signing(keychain: &std::path::Path, identity: &str) -> Check {
    let valid = Cmd::new("security")
        .args(["find-identity", "-v", "-p", "codesigning"])
        .arg(keychain)
        .read()
        .unwrap_or_default();
    if !valid.contains(&format!("\"{identity}\"")) {
        return fail(
            "signing",
            format!(
                "'{identity}' is no valid identity in {}",
                keychain.display()
            ),
            "cargo xtask setup-mac-signing --recreate",
        );
    }
    // A real signature with the real identity, without a timestamp so it needs no network.
    let probe = std::env::temp_dir().join(format!("hl-sign-probe-{}", std::process::id()));
    let signed = std::fs::copy("/usr/bin/true", &probe)
        .map_err(anyhow::Error::from)
        .and_then(|_| {
            Cmd::new("codesign")
                .args(["--force", "--sign", identity, "--keychain"])
                .arg(keychain)
                .arg("--timestamp=none")
                .arg(&probe)
                .read()
        });
    let _ = std::fs::remove_file(&probe);
    match signed {
        Ok(_) => pass(
            "signing",
            format!(
                "codesign signs with '{identity}' from {}, no prompt",
                keychain.display()
            ),
        ),
        Err(e) => fail(
            "signing",
            format!("{e:#}"),
            "cargo xtask setup-mac-signing --recreate: it sets the key's partition list so codesign never prompts",
        ),
    }
}

fn check_notary(ctx: &Ctx) -> Check {
    if !(ctx.mac && ctx.real) {
        return skip(
            "notary",
            if ctx.mac {
                "a dry run notarizes nothing"
            } else {
                "not a Mac"
            },
        );
    }
    let (Some(key), Some(id), Some(issuer)) = (
        env("APPLE_API_KEY_PATH"),
        env("APPLE_API_KEY"),
        env("APPLE_API_ISSUER"),
    ) else {
        return fail(
            "notary",
            "APPLE_API_KEY or APPLE_API_ISSUER is unset",
            "see the config line",
        );
    };
    if !std::path::Path::new(&key).exists() {
        return fail(
            "notary",
            format!("no API key at {key}"),
            format!(
                "copy AuthKey_{id}.p8 into {} (setup-mac-signing does)",
                ctx.config.dir.display()
            ),
        );
    }
    let history = Cmd::new("xcrun")
        .args([
            "notarytool",
            "history",
            "--key",
            &key,
            "--key-id",
            &id,
            "--issuer",
            &issuer,
            "--output-format",
            "json",
        ])
        .timeout(40)
        .read();
    let history = match history {
        Ok(h) => h,
        Err(e) => {
            return fail(
                "notary",
                format!("Apple refused the API key {id}: {e:#}"),
                "check APPLE_API_KEY and APPLE_API_ISSUER, and that the key is active in App Store Connect",
            );
        }
    };
    let pending = serde_json::from_str::<serde_json::Value>(&history)
        .ok()
        .and_then(|h| {
            h["history"]
                .as_array()
                .map(|a| a.iter().filter(|s| s["status"] == "In Progress").count())
        })
        .unwrap_or(0);
    let loose = config::mode(std::path::Path::new(&key)).is_some_and(|m| m & 0o077 != 0);
    match (loose, pending) {
        (true, _) => warn(
            "notary",
            format!("key {id} works, but others can read {key}"),
            format!(
                "chmod 600 it, or let setup-mac-signing copy it into {}",
                ctx.config.dir.display()
            ),
        ),
        (false, n) if n > 0 => warn(
            "notary",
            format!("key {id} works; Apple has {n} submission(s) still in progress"),
            "a slow queue: the build waits up to HYPRLAYER_NOTARY_TIMEOUT, and a re-run resumes the same submission",
        ),
        _ => pass("notary", format!("key {id} works")),
    }
}

fn legacy_updater_vars(config_dir: &std::path::Path) -> Vec<String> {
    let from_file = files::read(&config_dir.join("release.env"))
        .into_iter()
        .flat_map(|text| {
            text.lines()
                .filter_map(|line| {
                    let line = line.trim();
                    let line = line.trim_prefix("export ").trim_start();
                    let (key, _) = line.split_once('=')?;
                    let key = key.trim();
                    key.starts_with("TAURI_SIGNING_").then(|| key.to_string())
                })
                .collect::<Vec<_>>()
        });
    let from_env = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k.starts_with("TAURI_SIGNING_"));
    let mut found: Vec<String> = from_env.chain(from_file).collect();
    found.sort();
    found.dedup();
    found
}

fn replacement_for_legacy_var(name: &str) -> &'static str {
    match name {
        "TAURI_SIGNING_PRIVATE_KEY" => "HYPRLAYER_UPDATER_KEY",
        "TAURI_SIGNING_PRIVATE_KEY_PATH" => "HYPRLAYER_UPDATER_KEY_PATH",
        "TAURI_SIGNING_PRIVATE_KEY_PASSWORD" => "HYPRLAYER_UPDATER_KEY_PASSWORD",
        _ => "HYPRLAYER_UPDATER_KEY*",
    }
}

fn check_updater_key(ctx: &Ctx) -> Check {
    let legacy = legacy_updater_vars(&ctx.config.dir);
    if !legacy.is_empty() {
        let renames: Vec<String> = legacy
            .iter()
            .map(|k| format!("{k} -> {}", replacement_for_legacy_var(k)))
            .collect();
        return fail(
            "updater-key",
            format!("removed variable(s) set: {}", legacy.join(", ")),
            format!(
                "rename {} in {}/release.env or the environment",
                renames.join(", "),
                ctx.config.dir.display()
            ),
        );
    }
    if !ctx.real {
        return skip("updater-key", "a dry run signs nothing");
    }
    if env("HYPRLAYER_UPDATER_KEY_PATH").is_none() && env("HYPRLAYER_UPDATER_KEY").is_some() {
        return pass("updater-key", "from HYPRLAYER_UPDATER_KEY");
    }
    let path = crate::publish::updater_key_path(&ctx.config.dir);
    if !path.exists() {
        return fail(
            "updater-key",
            format!("no updater key at {}", path.display()),
            format!(
                "move hyprlayer_updater.key into {}, or set HYPRLAYER_UPDATER_KEY_PATH",
                ctx.config.dir.display()
            ),
        );
    }
    let Some(pub_key) = files::read(&path.with_extension("key.pub")) else {
        return pass(
            "updater-key",
            format!("{} (its key id is checked when it signs)", path.display()),
        );
    };
    let trusted = crate::publish::trusted_pubkey(&ctx.config.root).unwrap_or_default();
    if crate::publish::key_id(&pub_key).is_some()
        && crate::publish::key_id(&pub_key) == crate::publish::key_id(&trusted)
    {
        pass(
            "updater-key",
            format!("{} is the key the apps trust", path.display()),
        )
    } else {
        fail(
            "updater-key",
            format!("{}.pub is not the key the apps trust", path.display()),
            "point HYPRLAYER_UPDATER_KEY_PATH at the release's updater key",
        )
    }
}

fn check_windows(ctx: &Ctx) -> Check {
    let stable = ctx.target().is_some_and(|v| !v.is_rc());
    let signing = legs::windows_signing();
    // Signing is checked first, so a kept build never lets a stable release skip it.
    match &signing {
        WindowsSigning::Half(missing) => {
            return fail(
                "windows",
                format!(
                    "Windows signing is half configured: {} unset",
                    missing.join(", ")
                ),
                "set all six or none (docs/RELEASING.md)",
            );
        }
        WindowsSigning::Unsigned
            if stable && env("HYPRLAYER_ALLOW_UNSIGNED_WINDOWS").as_deref() != Some("1") =>
        {
            return fail(
                "windows",
                "a stable release needs Authenticode signing, and none is configured",
                "set the six signing variables (docs/RELEASING.md), or HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1 to ship it unsigned on purpose",
            );
        }
        WindowsSigning::Signed { .. }
            if ctx.opts.smoke && env("HYPRLAYER_SIGNING_PUBLISHER").is_none() =>
        {
            return fail(
                "windows",
                "the signed smoke test checks the publisher, and HYPRLAYER_SIGNING_PUBLISHER is unset",
                "set it to the certificate's publisher name (docs/RELEASING.md), or drop --smoke",
            );
        }
        _ => {}
    }
    let signed = match signing {
        WindowsSigning::Signed { .. } => "Authenticode signing is configured",
        _ if stable => "ships without Authenticode: HYPRLAYER_ALLOW_UNSIGNED_WINDOWS=1",
        _ => "ships without Authenticode",
    };
    if ctx.opts.windows_cached && !ctx.opts.smoke {
        return pass(
            "windows",
            format!("this tree's Windows build is done already; {signed}"),
        );
    }
    if !crate::windows::build_host().is_ok_and(|host| crate::windows::reachable(&host)) {
        let host = env("HL_WIN_BUILD_HOST")
            .or_else(|| env("HL_WINDOWS_HOST"))
            .unwrap_or_else(|| {
                "the Windows build host (HL_WINDOWS_HOST, unset: see scripts/hosts.env.example)"
                    .into()
            });
        // Starting it is the user's call: the release never starts, stops or logs in to it.
        let hint = env("HL_WINDOWS_START_HINT")
            .unwrap_or_else(|| "start it yourself; the release never starts it".into());
        return fail(
            "windows",
            format!("{host} is down or unreachable over ssh"),
            format!("{hint}, then re-run"),
        );
    }
    match signing {
        WindowsSigning::Signed { .. } => {
            pass("windows", format!("the build host answers; {signed}"))
        }
        _ => warn(
            "windows",
            format!("the build host answers; Windows {signed}"),
            "set the six signing variables (docs/RELEASING.md)",
        ),
    }
}

/// What a release would otherwise find missing only after an hour of builds.
fn check_tools(ctx: &Ctx) -> Check {
    let stable = ctx.target().is_some_and(|v| !v.is_rc());
    let common = ["git", "gh", "curl", "tar", "ssh", "docker"];
    let mac = [
        "xcrun", "codesign", "security", "hdiutil", "ditto", "rustup", "cargo", "spctl",
    ];
    let missing: Vec<&str> = common
        .iter()
        .chain(mac.iter().filter(|_| ctx.mac))
        .chain(["ruby"].iter().filter(|_| stable))
        .copied()
        .filter(|tool| !crate::cmd::have(tool))
        .collect();
    let prompt = match ctx.opts.yes {
        Some(false) if !std::io::stdin().is_terminal() => {
            Some("stdin is not a terminal, so nobody can answer the confirmation")
        }
        _ => None,
    };
    match (missing.is_empty(), prompt) {
        (true, None) => pass("tools", "every tool a release runs is on PATH"),
        (false, _) => fail(
            "tools",
            format!("not on PATH: {}", missing.join(", ")),
            "install them, or fix PATH for this shell",
        ),
        (true, Some(why)) => fail("tools", why, "pass --yes, or run it in a terminal"),
    }
}
