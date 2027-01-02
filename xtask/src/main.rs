//! `cargo xtask`: the desktop release. `cargo xtask help` lists the commands and every variable they read.

mod announce;
mod builders;
mod changelog;
mod cleanup;
mod cmd;
mod comments;
mod compat;
mod config;
mod contrast;
mod dev_install;
mod diff;
mod e2e;
mod files;
mod fn_length;
mod gate;
mod gates;
mod git;
mod github;
mod keychain;
mod legs;
mod lint;
mod macos;
mod names;
mod notes;
mod platforms;
mod preflight;
mod processes;
mod provider_deps;
mod providers;
mod prune;
mod publish;
mod release;
mod retract;
mod setup;
mod site;
mod smoke;
mod sweep;
mod ui;
mod unit_tests;
mod verify;
mod version;
mod volumes;
mod windows;
mod zig;

use anyhow::{Context, Result, bail};
use config::Config;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
cargo xtask [--dry-run] <command>

  release <rc|promote|patch|x.y.z|x.y.z-rc.N[.M]> [--ungated] [--yes] [--smoke] [--rebuild] [--no-announce]
      Preflight, cut (changelog, version, tag), gate, build Linux, Windows and macOS, sign and notarize,
      publish GitHub, the website and the packages, then announce a stable release on Discord.
      --ungated: an rc only, records the gate as skipped. --no-announce: skips the Discord post.
  release resume [--yes] [--smoke] [--rebuild] [--no-announce]
      Carries on the release tagged at HEAD from the phase that stopped; finished phases are skipped.
  release discard
      Drops a cut that was never pushed (its tags and commit), keeping the changelog entry: for when main
      moved during the release.
  preflight [<bump>] [--ungated] [--publish] [--smoke]
      Every check a release runs first, in seconds, each failure with its fix. --publish: for the tag at HEAD.
  gate [--force] [--here] [--skip-platform <linux|windows|macos>]... [--allow-skipped]
      Runs the release gate on HEAD and records the pass for its commit. From macOS it runs on three hosts at
      once: `gate --here` on the Linux test host, the E2E tiers on the Windows test host and here. It records
      a pass only when all three ran and passed; a skipped platform, or GATE_HOST=local, needs --allow-skipped,
      and the record names the platforms that ran. A release accepts only a pass on all three.
      --here: only runs the gate in this tree, recording nothing; what the Linux test host runs.
  gate --probe [--here | --test-host]
      Exits 0 when the host the gate would run on has its one-per-host gate lock free, 75 when a gate holds it.
  retract <version> [--skip <version>]... [--yes] [--fixtures <dir>]
      Takes a published release off its update manifest, back to the one before (docs/RELEASING-desktop.md).
  build-macos [--features <list>] [--out <dir>] [--adhoc] [--no-notarize] [--dev]
      Builds, signs and notarizes the macOS app, tarball and dmg; prints VERSION=, APP=, TARBALL=, DMG=, SERVER_BIN=.
  build <linux|windows> [--features <list>] [--out <dir>]
      Builds that platform's desktop packages from HEAD in its builder container; Windows compiles on the
      Windows build host over ssh first.
  smoke-linux <packages-dir> [--out <dir>]
      Installs a Linux build's packages on clean distro containers and checks each.
  smoke-windows <setup.exe> <hyprlayer-server.exe> [--publisher <name>] [--out <dir>], or smoke-windows --check
      Installs, launches and uninstalls the desktop on the Windows test host, then puts back what was there.
  dev-install [--ref <ref>] [--force] [--no-fetch] [--no-version-suffix] [--remote <ssh-host>]...
              [--restart-when-idle] [--server-only] [--uninstall]
      Builds and installs Hyprlayer Dev from origin/main beside the release (`cargo xtask dev-install --help`).
  e2e <affected|full|list|containers|check|server|prune-windows> [nextest args…]
      The E2E scenarios this branch reaches (affected), all of them (full, from macOS on Linux, Windows and
      here at once), the choice without running it (list), the container tier, the affected.toml check, and
      the shared server, and the Windows test host's prune (`cargo xtask e2e help`).
  e2e smoke <claude|codex|opencode|prompts> [name…] [--exact] [--skip name] [--test-threads n] [--nocapture] [-q]
      The real-CLI driver and PTY prompt smokes, from macOS on the Linux test host: real model calls.
  verify <affected|all|list|diff|check> [args…]
      The klaw models this branch reaches (affected), every one (all), the choice without running it (list), an
      area's code since a commit (diff), and the affected.toml and model review checks (`cargo xtask verify help`).
  setup-mac-signing [--help] ...
      One-time setup of headless signing on the releasing Mac.
  lint [--root <repo>]
      The checks no compiler makes: no private names, signing values or key files in tracked files
      (from ~/.config/hyprlayer-dev/hosts.env), check-comments, the klaw model reviews, then check-server-compat.
  check-comments [--base <rev>] [--root <repo>]
      Fails on each comment line the branch adds to a Rust file since its merge-base with origin/main (or
      since <rev>) that no `// WHY:`, `// SAFETY:` or tool-directive marker justifies (AGENTS.md \"Comments\").
  check-providers [--base <rev>] [--head <rev>] [--root <repo>]
      Fails when shared crates/ Rust files add provider-specific imports or code references since origin/$GITHUB_BASE_REF or origin/main.
  check-provider-deps [--base <rev>] [--head <rev>] [--root <repo>]
      Fails when a provider folder adds uses of crate::{runtime,store,settings,index,skills,chat_agent} (including lib.rs re-exports) or another provider.
  check-fn-length [--base <rev>] [--head <rev>] [--root <repo>]
      Fails when a Rust function outside E2E and klaw models is added over 100 lines (brace-to-brace) or grows past 100 lines.
  prune-target [--target-dir <dir>]
      Removes from the cargo build dir (default: the one cargo resolves here) each unit no recorded step uses any
      more, each crate's incremental dirs past the newest max(4, its units in use) and an hour old, and each
      unit's .rcgu.o files none of its artifacts names. The gate and `cargo xtask e2e` run it after their steps.
  prune-target --run -- cargo <args…>
      Runs one cargo step with its JSON messages on and records the units they name, pass or fail, in
      <build-dir>/hl-prune.json; exits with the step's code.
  sweep [--list] [--under <dir> | --now <dir>]
      What the gate and `cargo xtask e2e` end with: this run's copied servers, a throwaway copy's own build output,
      then what is finished on this host: builds of this repo that sat idle and that nothing uses, and old labelled
      Docker target volumes (AGENTS.md \"What cleans up when\"). --list only prints what would go and what stays,
      and why; --under looks only below <dir>, --now does not wait for it to be idle. HYPRLAYER_SWEEP=list only
      prints for this, prune-target and the E2E commands too, and HYPRLAYER_SWEEP=off removes nothing.
  check-server-compat [--root <repo>]
      Fails when the app calls an RPC that MIN_SERVER_VERSION's server lacks or has with another signature.
  changelog-entry <version> --since <tag> [--promote] [--headless] [--root <repo>]
      Checks changelog.json's entry for a release, else drafts one with `claude -p` into
      target/desktop-release/changelog/<version>.json, which the cut inserts when it commits (the cut runs it);
      with --dry-run it prints a draft and writes nothing.
  release-notes <version> [--windows-signed] [asset]...
      Prints the GitHub release body: changelog.json's summary, how to upgrade and install each asset, then
      its improvements and fixes.
  announce <version>
      Posts a stable release to Discord #announcements once hyprlayer.dev serves its page and preview image,
      once per version (the publish runs it); with --dry-run it prints the message and sends nothing.
  sign-updater <file>...
      Minisigns each file with the updater key into <file>.sig.
  help
      This, and the variables below.

--dry-run prints what each step that changes something would run, and changes nothing.

Variables (set in the environment, or in <config dir>/release.env):
";

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let dry = raw.first().is_some_and(|a| a == "--dry-run");
    let rest = &raw[usize::from(dry)..];
    let result = match rest.first().map(String::as_str) {
        Some("e2e") => repo_root()
            .and_then(|root| {
                cmd::set_dry_run(dry);
                e2e::run(&root, &rest[1..])
            })
            .or_else(|err| {
                e2e::select::say(format!("{err:#}"));
                Ok(1)
            }),
        Some("verify") => repo_root().and_then(|root| {
            cmd::set_dry_run(dry);
            verify::run(&root, &rest[1..])
        }),
        Some("prune-target") => repo_root().and_then(|root| {
            cmd::set_dry_run(dry);
            prune::cli(&root, &rest[1..])
        }),
        Some("sweep") => repo_root().and_then(|root| {
            cmd::set_dry_run(dry);
            sweep::cli(&root, &rest[1..])
        }),
        _ => run(raw).map(|()| 0),
    };
    cleanup::yield_to_signal();
    match result {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            ui::fail(format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

/// The command line, as flags with their values and the words left over.
struct Args {
    words: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

/// Flags that take a value.
const VALUED: &[&str] = &[
    "--features",
    "--out",
    "--skip",
    "--skip-platform",
    "--fixtures",
    "--p12",
    "--notary-key",
    "--issuer",
    "--website-repo",
    "--gh-account",
    "--identity",
    "--root",
    "--base",
    "--head",
    "--since",
    "--publisher",
    "--ref",
    "--remote",
];

impl Args {
    fn parse(raw: Vec<String>) -> Result<Self> {
        let mut words = Vec::new();
        let mut flags = Vec::new();
        let mut it = raw.into_iter();
        while let Some(arg) = it.next() {
            match arg.split_once('=') {
                Some((name, value)) if name.starts_with("--") => {
                    flags.push((name.to_string(), Some(value.to_string())))
                }
                _ if VALUED.contains(&arg.as_str()) => {
                    let value = it.next().with_context(|| format!("{arg} needs a value"))?;
                    flags.push((arg, Some(value)));
                }
                _ if arg.starts_with("--") || arg == "-h" => flags.push((arg, None)),
                _ => words.push(arg),
            }
        }
        Ok(Self { words, flags })
    }

    fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(n, _)| n == name)
    }

    fn value(&self, name: &str) -> Option<String> {
        self.flags
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.clone())
    }

    fn values(&self, name: &str) -> Vec<String> {
        self.flags
            .iter()
            .filter(|(n, _)| n == name)
            .filter_map(|(_, v)| v.clone())
            .collect()
    }

    /// Fails on a flag the command does not take, so a typo never runs a release the wrong way.
    fn only(&self, allowed: &[&str]) -> Result<()> {
        match self
            .flags
            .iter()
            .find(|(n, _)| n != "--dry-run" && !allowed.contains(&n.as_str()))
        {
            Some((name, _)) => bail!("unknown option {name} (cargo xtask help)"),
            None => Ok(()),
        }
    }

    fn word(&self, index: usize) -> Option<&str> {
        self.words.get(index).map(String::as_str)
    }

    fn at_most(&self, count: usize) -> Result<()> {
        match self.words.get(count) {
            Some(extra) => bail!("unexpected argument {extra} (cargo xtask help)"),
            None => Ok(()),
        }
    }
}

fn repo_root() -> Result<PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    match manifest.parent() {
        Some(root) if root.join("Cargo.toml").exists() => Ok(root.to_path_buf()),
        _ => Ok(PathBuf::from(
            cmd::Cmd::new("git")
                .args(["rev-parse", "--show-toplevel"])
                .read()?,
        )),
    }
}

fn run(raw: Vec<String>) -> Result<()> {
    let args = Args::parse(raw)?;
    cmd::set_dry_run(args.has("--dry-run"));
    let command = args.word(0).unwrap_or("help").to_string();
    if command == "help" || args.has("--help") || args.has("-h") {
        if command == "setup-mac-signing" {
            println!("{}", setup::HELP);
        } else if command == "dev-install" {
            println!("{}", dev_install::HELP);
        } else {
            println!("{HELP}{}", config::vars_help());
        }
        return Ok(());
    }
    let root = repo_root()?;
    if let Some(done) = run_lint_command(&command, &args, &root) {
        return done;
    }
    if command == "dev-install" {
        args.only(&[
            "--ref",
            "--force",
            "--no-fetch",
            "--no-version-suffix",
            "--remote",
            "--restart-when-idle",
            "--server-only",
            "--uninstall",
            "--gpui",
        ])?;
        args.at_most(1)?;
        return dev_install::run(
            &root,
            &dev_install::Options {
                git_ref: args.value("--ref").unwrap_or_else(|| "origin/main".into()),
                force: args.has("--force"),
                fetch: !args.has("--no-fetch"),
                version_suffix: !args.has("--no-version-suffix"),
                remotes: args.values("--remote"),
                restart_when_idle: args.has("--restart-when-idle"),
                server_only: args.has("--server-only"),
                uninstall: args.has("--uninstall"),
            },
        );
    }
    let config = Config::new(&root);
    config.load_env()?;

    match command.as_str() {
        "release" => {
            args.only(&[
                "--ungated",
                "--yes",
                "--smoke",
                "--rebuild",
                "--no-announce",
            ])?;
            args.at_most(2)?;
            let bump = args.word(1).context(
                "release needs a bump or a version, resume or discard (cargo xtask help)",
            )?;
            if bump == "discard" {
                return release::discard(&config);
            }
            release::run(
                &config,
                &release::Options {
                    bump: (bump != "resume").then(|| bump.to_string()),
                    ungated: args.has("--ungated"),
                    yes: args.has("--yes"),
                    smoke: args.has("--smoke"),
                    rebuild: args.has("--rebuild"),
                    announce: !args.has("--no-announce"),
                },
            )
        }
        "preflight" => {
            args.only(&["--ungated", "--publish", "--smoke"])?;
            args.at_most(2)?;
            let mode = if args.has("--publish") {
                preflight::Mode::Publish
            } else {
                preflight::Mode::Cut {
                    bump: args.word(1).map(str::to_string),
                    ungated: args.has("--ungated"),
                }
            };
            preflight::run(
                &config,
                &preflight::Options {
                    mode,
                    dry_run: cmd::dry_run(),
                    windows_cached: false,
                    website: None,
                    yes: None,
                    smoke: args.has("--smoke"),
                },
            )
        }
        "changelog-entry" => {
            args.only(&["--since", "--promote", "--headless", "--root"])?;
            args.at_most(2)?;
            let root = args.value("--root").map(PathBuf::from).unwrap_or(root);
            let version = args.word(1).context("changelog-entry needs the version")?;
            let since = args
                .value("--since")
                .context("changelog-entry needs --since <tag>")?;
            changelog::ensure(
                &root,
                &changelog::Options {
                    version,
                    since: &since,
                    promote: args.has("--promote"),
                    headless: args.has("--headless"),
                    rerun: "cargo xtask changelog-entry",
                    dry_run: cmd::dry_run(),
                },
            )
            .map(drop)
        }
        "release-notes" => {
            args.only(&["--windows-signed"])?;
            let version = args.word(1).context("release-notes needs the version")?;
            let assets: Vec<PathBuf> = args.words[2..].iter().map(PathBuf::from).collect();
            let names = names::Names::load(&root)?;
            println!(
                "{}",
                notes::render(
                    &root,
                    &names,
                    version,
                    args.has("--windows-signed"),
                    &assets
                )?
            );
            Ok(())
        }
        "announce" => {
            args.only(&[])?;
            args.at_most(2)?;
            let version: version::Version = args
                .word(1)
                .context("announce needs the version")?
                .trim_prefix('v')
                .parse()?;
            let work = config.out().join("announce");
            announce::run(&root, &work, &version)
        }
        "sign-updater" => {
            args.only(&[])?;
            let key = publish::updater_key(&config.dir)?;
            let password = config::env("HYPRLAYER_UPDATER_KEY_PASSWORD").unwrap_or_default();
            args.words[1..].iter().try_for_each(|f| {
                let file = Path::new(f);
                files::write(
                    &PathBuf::from(format!("{f}.sig")),
                    &publish::minisign(&key, &password, file)?,
                )?;
                ui::ok(format!("{f}.sig"));
                Ok(())
            })
        }
        "gate" if args.has("--probe") => {
            args.only(&["--probe", "--here", "--test-host"])?;
            args.at_most(1)?;
            let test_host = match (args.has("--here"), args.has("--test-host")) {
                (true, true) => bail!("--here and --test-host name different hosts"),
                (here, test_host) => test_host || (!here && gate::remote()),
            };
            match test_host {
                true => {
                    let host = gate::TestHost::from_env()?;
                    host.probe()?;
                    println!("gate-lock: free on {}", host.host);
                    Ok(())
                }
                false => gate::probe_here(),
            }
        }
        "gate" => {
            args.only(&["--force", "--here", platforms::SKIP, "--allow-skipped"])?;
            args.at_most(1)?;
            match args.has("--here") {
                true => gate::here(&root),
                false => gate::run(
                    &config,
                    &gate::Options {
                        force: args.has("--force"),
                        skips: platforms::parse_skips(&args.values(platforms::SKIP))?,
                        allow_skipped: args.has("--allow-skipped"),
                    },
                ),
            }
        }
        "retract" => {
            args.only(&["--skip", "--yes", "--fixtures"])?;
            args.at_most(2)?;
            let parse = |v: &str| v.trim_prefix('v').parse::<version::Version>();
            let version = parse(
                args.word(1)
                    .context("retract needs the version to retract")?,
            )?;
            let skip = args
                .values("--skip")
                .iter()
                .map(|v| parse(v))
                .collect::<Result<Vec<_>>>()?;
            retract::run(
                &config,
                &retract::Options {
                    version,
                    skip,
                    yes: args.has("--yes"),
                    fixtures: args.value("--fixtures").map(PathBuf::from),
                },
            )
        }
        "build" => {
            args.only(&["--features", "--out"])?;
            args.at_most(2)?;
            let platform =
                builders::Platform::parse(args.word(1).context("build needs linux or windows")?)?;
            let out = absolute(
                args.value("--out")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| config.out().join(platform.name())),
            )?;
            let features = args
                .value("--features")
                .unwrap_or_else(|| "packaged".into());
            let source = format!("{} (cargo xtask build)", git::head(&root)?);
            legs::leg(&root, platform.name(), &out, &source, &features, true)
        }
        "smoke-linux" => {
            args.only(&["--out"])?;
            args.at_most(2)?;
            let pkgs = args.word(1).context("smoke-linux needs the packages dir")?;
            let out = args
                .value("--out")
                .unwrap_or_else(|| "target/smoke/desktop-linux".into());
            smoke::linux(
                &root,
                &absolute(PathBuf::from(pkgs))?,
                &absolute(PathBuf::from(out))?,
            )
        }
        "smoke-windows" => {
            args.only(&["--publisher", "--out", "--check"])?;
            if args.has("--check") {
                args.at_most(1)?;
                return windows::smoke_check();
            }
            args.at_most(3)?;
            let setup = args.word(1).context("smoke-windows needs the setup.exe")?;
            let server = args
                .word(2)
                .context("smoke-windows needs the hyprlayer-server.exe")?;
            let out = args
                .value("--out")
                .unwrap_or_else(|| "target/smoke/desktop-windows".into());
            windows::smoke(
                &root,
                &absolute(PathBuf::from(setup))?,
                &absolute(PathBuf::from(server))?,
                args.value("--publisher").as_deref(),
                &absolute(PathBuf::from(out))?,
            )
        }
        "build-macos" => {
            args.only(&["--features", "--out", "--adhoc", "--no-notarize", "--dev"])?;
            args.at_most(1)?;
            build_macos(&config, &args)
        }
        "setup-mac-signing" => {
            args.only(&[
                "--p12",
                "--notary-key",
                "--issuer",
                "--website-repo",
                "--gh-account",
                "--identity",
                "--recreate",
            ])?;
            args.at_most(1)?;
            setup::run(
                &config,
                &setup::Options {
                    p12: args.value("--p12").map(PathBuf::from),
                    notary_key: args.value("--notary-key").map(PathBuf::from),
                    issuer: args.value("--issuer"),
                    website_repo: args.value("--website-repo"),
                    gh_account: args.value("--gh-account"),
                    identity: args.value("--identity"),
                    recreate: args.has("--recreate"),
                },
            )
        }
        other => bail!("unknown command {other} (cargo xtask help)"),
    }
}

fn run_lint_command(command: &str, args: &Args, default_root: &Path) -> Option<Result<()>> {
    let target = |args: &Args| {
        args.value("--root")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_root.to_path_buf())
    };
    match command {
        "lint" => Some(
            args.only(&["--root"])
                .and_then(|()| args.at_most(1))
                .and_then(|()| lint::run(&target(args))),
        ),
        "check-comments" => Some(
            args.only(&["--root", "--base"])
                .and_then(|()| args.at_most(1))
                .and_then(|()| comments::check(&target(args), args.value("--base").as_deref())),
        ),
        "check-providers" => Some(
            args.only(&["--root", "--base", "--head"])
                .and_then(|()| args.at_most(1))
                .and_then(|()| {
                    providers::check(
                        &target(args),
                        args.value("--base").as_deref(),
                        args.value("--head").as_deref(),
                    )
                }),
        ),
        "check-provider-deps" => Some(
            args.only(&["--root", "--base", "--head"])
                .and_then(|()| args.at_most(1))
                .and_then(|()| {
                    provider_deps::check(
                        &target(args),
                        args.value("--base").as_deref(),
                        args.value("--head").as_deref(),
                    )
                }),
        ),
        "check-fn-length" => Some(
            args.only(&["--root", "--base", "--head"])
                .and_then(|()| args.at_most(1))
                .and_then(|()| {
                    fn_length::check(
                        &target(args),
                        args.value("--base").as_deref(),
                        args.value("--head").as_deref(),
                    )
                }),
        ),
        "check-server-compat" => Some(
            args.only(&["--root"])
                .and_then(|()| args.at_most(1))
                .and_then(|()| match compat::check(&target(args)) {
                    Ok(line) => {
                        println!("{line}");
                        Ok(())
                    }
                    Err(failures) => {
                        eprintln!("{}", compat::render(&failures));
                        std::process::exit(1)
                    }
                }),
        ),
        _ => None,
    }
}

fn absolute(path: PathBuf) -> Result<PathBuf> {
    Ok(std::path::absolute(path)?)
}

fn build_macos(config: &Config, args: &Args) -> Result<()> {
    let dev = args.has("--dev");
    let features = if dev {
        String::new()
    } else {
        args.value("--features")
            .unwrap_or_else(|| "packaged".into())
    };
    if dev && features.split(',').any(|f| f == "packaged") {
        bail!("--dev never builds the packaged feature");
    }
    let out = args
        .value("--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| config.out().join("macos"));
    let out = if out.is_absolute() {
        out
    } else {
        std::env::current_dir()?.join(out)
    };
    let mut timer = ui::Timer::default();
    let built = macos::build(
        config,
        &macos::Options {
            features,
            out,
            adhoc: dev || args.has("--adhoc"),
            notarize: !dev && !args.has("--no-notarize"),
            dev,
            version: None,
            rebuild: false,
        },
        &mut timer,
    );
    timer.summary(built.is_err());
    let built = built?;
    println!("VERSION={}", built.version);
    println!("APP={}", built.app.display());
    println!("TARBALL={}", built.tarball.display());
    println!("DMG={}", built.dmg.display());
    println!("SERVER_BIN={}", built.server.display());
    Ok(())
}
