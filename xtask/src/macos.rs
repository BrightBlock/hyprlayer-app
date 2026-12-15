//! The GPUI desktop's macOS arm64 build, on a Mac: the signed Hyprlayer.app, its dmg, the updater tarball and
//! the bundle's server. A Developer ID build signs from the release keychain and notarizes with the App Store
//! Connect API key, so it runs the same from a desktop shell, an ssh session or a CI runner.
//!
//! A re-run of a clean tree resumes: the signed app, the tarball and the dmg are kept while their source
//! matches, a notarization still in progress is waited on rather than sent again, and a stapled file is not
//! notarized twice.

use crate::cmd::{Cmd, dry_run};
use crate::config::{Config, Need, env, require};
use crate::files;
use crate::git;
use crate::keychain::Keychain;
use crate::names::Names;
use crate::ui::{self, Timer};
use crate::version::{Asset, Version};
use crate::zig;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub struct Options {
    pub features: String,
    pub out: PathBuf,
    pub adhoc: bool,
    pub notarize: bool,
    pub dev: bool,
    /// The version being built when it is not the tree's yet (a dry run of a cut).
    pub version: Option<Version>,
    /// Builds every stage again, whatever was kept: `release --rebuild`.
    pub rebuild: bool,
}

/// What a build made.
pub struct Built {
    pub version: String,
    pub app: PathBuf,
    pub tarball: PathBuf,
    pub dmg: PathBuf,
    pub server: PathBuf,
}

struct Signer {
    identity: String,
    keychain: PathBuf,
    notary: Vec<String>,
}

impl Signer {
    fn codesign(&self, path: &Path, runtime: bool) -> Cmd {
        let cmd = Cmd::new("codesign")
            .args(["--force", "--sign", &self.identity, "--keychain"])
            .arg(&self.keychain);
        let cmd = if runtime {
            cmd.args(["--options", "runtime"])
        } else {
            cmd
        };
        cmd.arg("--timestamp").arg(path)
    }
}

const TRIPLE: &str = "aarch64-apple-darwin";

pub fn build(config: &Config, opts: &Options, timer: &mut Timer) -> Result<Built> {
    let root = &config.root;
    if !cfg!(target_os = "macos") && !dry_run() {
        bail!("the macOS build runs on a Mac");
    }
    let names = Names::load_with(root, opts.dev)?;
    let (triple, version) = if opts.dev {
        let host = Cmd::new("rustc").arg("-vV").read()?;
        let host = host
            .lines()
            .find_map(|l| l.strip_prefix("host: "))
            .context("rustc -vV names no host")?
            .to_string();
        // A dev version carries build metadata (version::stamp_dev), which the release spellings refuse.
        let toml = std::fs::read_to_string(root.join("crates/hyprlayer-desktop/Cargo.toml"))?;
        (
            host,
            crate::version::version_line(&toml)
                .context("no desktop version")?
                .to_string(),
        )
    } else {
        (
            TRIPLE.to_string(),
            opts.version
                .map_or_else(|| Version::current(root), Ok)?
                .to_string(),
        )
    };

    // The keychain stays open while this lives, and closes however the build ends.
    let (_keychain, signer) = if opts.adhoc {
        (None, None)
    } else {
        if !dry_run() {
            require(&[Need::MacPublish], &config.dir)?;
        }
        let identity =
            env("APPLE_SIGNING_IDENTITY").unwrap_or_else(|| "<APPLE_SIGNING_IDENTITY>".into());
        let keychain = if dry_run() {
            None
        } else {
            Some(Keychain::open(config)?)
        };
        let notary = vec![
            "--key".into(),
            env("APPLE_API_KEY_PATH").unwrap_or_default(),
            "--key-id".into(),
            env("APPLE_API_KEY").unwrap_or_default(),
            "--issuer".into(),
            env("APPLE_API_ISSUER").unwrap_or_default(),
        ];
        if opts.notarize && !dry_run() && !Path::new(&notary[1]).exists() {
            bail!(
                "no notary key at {}: run `cargo xtask setup-mac-signing`, or pass --no-notarize",
                notary[1]
            );
        }
        (
            keychain,
            Some(Signer {
                identity,
                keychain: config.keychain.clone(),
                notary,
            }),
        )
    };

    std::fs::create_dir_all(&opts.out)?;
    let out = opts.out.canonicalize()?;
    let app = out.join(names.get("MAC_APP"));
    // What a kept stage must have been built from; a dirty tree, a tree that is no git checkout (a `git
    // archive`, as live-upgrade sends) or a dev build keeps nothing.
    let key = (!opts.dev && git::dirty(root, &[]).is_ok_and(|d| d.is_empty())).then(|| {
        format!(
            "{version} {} {} {} notarize={}",
            git::tree(root).unwrap_or_default(),
            if opts.features.is_empty() {
                "none"
            } else {
                &opts.features
            },
            signer.as_ref().map_or("ad-hoc", |s| s.identity.as_str()),
            opts.notarize
        )
    });
    let stage = Stage {
        out: &out,
        key: key.as_deref(),
        rebuild: opts.rebuild,
    };

    if stage.kept("app", &app)
        && Cmd::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app)
            .status()
    {
        ui::ok(format!(
            "reusing the signed {} built from this tree",
            names.get("MAC_APP")
        ));
    } else {
        stage.clear(&["app", "tarball", "dmg"]);
        build_app(
            config,
            opts,
            &names,
            &triple,
            &version,
            &app,
            signer.as_ref(),
            timer,
        )?;
        stage.made("app")?;
    }

    if let (true, Some(signer)) = (opts.notarize, &signer) {
        timer.begin(&format!("notarizing {}", names.get("MAC_APP")));
        notarize(&out, &app, signer)?;
    }
    let server = out.join(format!("hyprlayer-server-{triple}"));
    if opts.dev {
        return Ok(Built {
            version,
            tarball: PathBuf::new(),
            dmg: PathBuf::new(),
            server,
            app,
        });
    }

    let parsed: Version = version.parse()?;
    let prefix = names.get("ASSET_PREFIX");
    let tarball = out.join(parsed.asset(Asset::AppTarball, prefix));
    let dmg = out.join(parsed.asset(Asset::Dmg, prefix));
    if stage.kept("tarball", &tarball) {
        ui::ok(format!("reusing {}", file_name(&tarball)));
    } else {
        timer.begin("updater tarball");
        remove_matching(&out, prefix, "_aarch64.app.tar.gz")?;
        // The bundle at the tarball's root: the updaters strip the first component and rename the rest onto it.
        Cmd::new("tar")
            .args(["-czf"])
            .arg(&tarball)
            .arg("-C")
            .arg(&out)
            .arg(names.get("MAC_APP"))
            .env("COPYFILE_DISABLE", "1")
            .run()?;
        stage.made("tarball")?;
    }
    if stage.kept("dmg", &dmg) {
        ui::ok(format!("reusing {}", file_name(&dmg)));
    } else {
        timer.begin("disk image");
        remove_matching(&out, prefix, "_aarch64.dmg")?;
        make_dmg(&app, &dmg, &names)?;
        if let Some(signer) = &signer {
            signer.codesign(&dmg, false).run()?;
        }
        stage.made("dmg")?;
    }
    // The dmg needs a ticket of its own: the app's does not cover the file a user downloads.
    if let (true, Some(signer)) = (opts.notarize, &signer) {
        timer.begin("notarizing the dmg");
        notarize(&out, &dmg, signer)?;
        timer.begin("Gatekeeper checks");
        Cmd::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app)
            .run()?;
        Cmd::new("spctl")
            .args(["-a", "-vv", "-t", "exec"])
            .arg(&app)
            .run()?;
        Cmd::new("spctl")
            .args([
                "-a",
                "-vv",
                "-t",
                "open",
                "--context",
                "context:primary-signature",
            ])
            .arg(&dmg)
            .run()?;
        ui::ok(format!(
            "Gatekeeper accepts {} and {}",
            names.get("MAC_APP"),
            file_name(&dmg)
        ));
    }
    // The bundle's own signed copy is the published server asset: byte-identical to what the app runs.
    if !dry_run() {
        std::fs::copy(app.join("Contents/MacOS/hyprlayer-server"), &server)?;
    }
    Ok(Built {
        version,
        app,
        tarball,
        dmg,
        server,
    })
}

#[expect(clippy::too_many_arguments)] // One build's settings, each used once; a struct would only rename them.
fn build_app(
    config: &Config,
    opts: &Options,
    names: &Names,
    triple: &str,
    version: &str,
    app: &Path,
    signer: Option<&Signer>,
    timer: &mut Timer,
) -> Result<()> {
    let root = &config.root;
    let features = if opts.features.is_empty() {
        "none"
    } else {
        opts.features.as_str()
    };
    timer.begin(&format!(
        "compile {version} for {triple} (features: {features})"
    ));
    if !dry_run() {
        zig::setup(root)?;
    }
    let installed = Cmd::new("rustup")
        .args(["target", "list", "--installed"])
        .read()
        .unwrap_or_default();
    if !installed.lines().any(|t| t == triple) {
        Cmd::new("rustup").args(["target", "add", triple]).run()?;
    }
    let cargo = |package: &str| {
        let cmd = Cmd::new("cargo")
            .args([
                "build",
                "--release",
                "--locked",
                "--target",
                triple,
                "-p",
                package,
            ])
            .dir(root);
        if package == "hyprlayer-desktop" {
            let cmd = cmd.args(["--features", &opts.features]);
            if opts.dev {
                cmd.env("HYPRLAYER_DESKTOP_IDENTIFIER", names.get("IDENTIFIER"))
            } else {
                cmd
            }
        } else {
            cmd
        }
    };
    // Two builds, so the server's dependencies resolve the features a standalone server build gets.
    cargo("hyprlayer-desktop").run()?;
    cargo("hyprlayer-server").run()?;
    if dry_run() {
        println!(
            "  \x1b[2mwould assemble {}, sign its server and then the bundle\x1b[0m",
            app.display()
        );
        return Ok(());
    }
    let target = env("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let bin = target.join(triple).join("release");

    timer.begin(&format!("assembling {}", names.get("MAC_APP")));
    let executable = names.get("MAC_EXECUTABLE");
    let _ = std::fs::remove_dir_all(app);
    std::fs::create_dir_all(app.join("Contents/MacOS"))?;
    std::fs::create_dir_all(app.join("Contents/Resources"))?;
    std::fs::copy(
        bin.join("hyprlayer-native"),
        app.join("Contents/MacOS").join(executable),
    )?;
    std::fs::copy(
        bin.join("hyprlayer-server"),
        app.join("Contents/MacOS/hyprlayer-server"),
    )?;
    std::fs::copy(
        root.join("packaging/desktop/icons/icon.icns"),
        app.join("Contents/Resources/icon.icns"),
    )?;
    // The deployment target the compiler wrote into the binary, so Finder refuses an OS it cannot run on.
    let load = Cmd::new("otool")
        .arg("-l")
        .arg(app.join("Contents/MacOS").join(executable))
        .read()?;
    let min_macos = load
        .lines()
        .skip_while(|l| !l.contains("LC_BUILD_VERSION"))
        .find_map(|l| l.trim().strip_prefix("minos ").map(str::trim))
        .context("no LC_BUILD_VERSION minos in the binary")?
        .to_string();
    let plist = names.render(
        &root.join("packaging/desktop/macos/Info.plist"),
        &[("VERSION", version), ("MIN_MACOS", &min_macos)],
    )?;
    files::write(&app.join("Contents/Info.plist"), &format!("{plist}\n"))?;
    Cmd::new("plutil")
        .arg("-lint")
        .arg(app.join("Contents/Info.plist"))
        .read()?;

    timer.begin(if signer.is_some() {
        "signing"
    } else {
        "signing ad hoc"
    });
    let sign = |path: PathBuf| match signer {
        Some(s) => s.codesign(&path, true).run_always(),
        None => Cmd::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(path)
            .run_always(),
    };
    // Inside out: the server, then the bundle that seals it.
    sign(app.join("Contents/MacOS/hyprlayer-server"))?;
    sign(app.to_path_buf())?;
    Cmd::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(app)
        .run_always()?;
    // With a wrong name in Info.plist, codesign seals the bundle without its executable and verify still
    // passes; only Apple's notary then says so, minutes later.
    let named = Cmd::new("plutil")
        .args(["-extract", "CFBundleExecutable", "raw"])
        .arg(app.join("Contents/Info.plist"))
        .read()?;
    if named != executable || !app.join("Contents/MacOS").join(&named).is_file() {
        bail!("Info.plist names '{named}' as the executable, not the bundle's {executable}");
    }
    if signer.is_some() {
        let details = signature_details(&app.join("Contents/MacOS").join(executable))?;
        [
            (
                "Authority=Developer ID Application",
                "is not signed with a Developer ID",
            ),
            ("Timestamp=", "has no secure timestamp"),
        ]
        .iter()
        .try_for_each(|(line, why)| {
            if details.lines().any(|l| l.starts_with(line)) {
                Ok(())
            } else {
                Err(anyhow::anyhow!("{executable} {why}"))
            }
        })?;
        if !details
            .lines()
            .any(|l| l.starts_with("CodeDirectory") && l.contains("runtime"))
        {
            bail!("{executable} lacks the hardened runtime");
        }
    }
    Ok(())
}

/// codesign -dvvv's report, which it prints to stderr.
fn signature_details(path: &Path) -> Result<String> {
    let out = std::process::Command::new("codesign")
        .envs(crate::config::child_env())
        .arg("-dvvv")
        .arg(path)
        .output()?;
    if !out.status.success() {
        bail!(
            "`codesign -dvvv {}` failed: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stderr).to_string())
}

fn make_dmg(app: &Path, dmg: &Path, names: &Names) -> Result<()> {
    if dry_run() {
        println!(
            "  \x1b[2mwould make {} from {}\x1b[0m",
            dmg.display(),
            app.display()
        );
        return Ok(());
    }
    let stage = std::env::temp_dir().join(format!("hl-dmg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    let result = (|| {
        Cmd::new("ditto")
            .arg(app)
            .arg(stage.join(names.get("MAC_APP")))
            .read()?;
        Cmd::new("ln")
            .args(["-s", "/Applications"])
            .arg(stage.join("Applications"))
            .read()?;
        Cmd::new("hdiutil")
            .args([
                "create",
                "-quiet",
                "-volname",
                names.get("PRODUCT_NAME"),
                "-srcfolder",
            ])
            .arg(&stage)
            .args(["-ov", "-format", "UDZO"])
            .arg(dmg)
            .run_always()
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// Submits `file` (an app goes up zipped) and staples its ticket. The submission id is kept beside the build,
/// keyed by what was sent, so a re-run waits on that submission instead of sending it again.
fn notarize(out: &Path, file: &Path, signer: &Signer) -> Result<()> {
    let name = file_name(file);
    let notary = &signer.notary;
    if dry_run() {
        println!(
            "  \x1b[2mwould run: xcrun notarytool submit {name} --key … --no-wait, then wait, info, and on failure log\x1b[0m"
        );
        println!(
            "  \x1b[2mwould run: xcrun stapler staple {name}; xcrun stapler validate {name}\x1b[0m"
        );
        return Ok(());
    }
    if Cmd::new("xcrun")
        .args(["stapler", "validate", "-q"])
        .arg(file)
        .status()
    {
        println!("  {name} is notarized and stapled already");
        return Ok(());
    }
    let digest = if file.is_dir() {
        signature_details(file)?
            .lines()
            .find_map(|l| l.strip_prefix("CDHash="))
            .map(str::to_string)
            .context("no CDHash")?
    } else {
        files::sha256(file)?
    };
    let state = out.join(format!(".notary-{name}"));
    let kept = files::read(&state)
        .and_then(|s| {
            s.split_once(' ')
                .map(|(d, id)| (d.to_string(), id.to_string()))
        })
        .filter(|(d, _)| *d == digest)
        .map(|(_, id)| id);
    let id = match kept {
        Some(id) => {
            println!("  resuming Apple's notarization {id} of {name}");
            id
        }
        None => {
            let zip = file
                .is_dir()
                .then(|| std::env::temp_dir().join(format!("{name}-{}.zip", std::process::id())));
            if let Some(zip) = &zip {
                Cmd::new("ditto")
                    .args(["-c", "-k", "--keepParent"])
                    .arg(file)
                    .arg(zip)
                    .read()?;
            }
            let sent = Cmd::new("xcrun")
                .args(["notarytool", "submit"])
                .arg(zip.as_deref().unwrap_or(file))
                .args(notary)
                .args(["--no-wait", "--output-format", "json"])
                .read()
                .context("notarytool could not submit: re-run once Apple answers");
            if let Some(zip) = &zip {
                let _ = std::fs::remove_file(zip);
            }
            let id = json_field(&sent?, "id")?;
            files::write(&state, &format!("{digest} {id}\n"))?;
            println!("  submitted {name} to Apple's notary as {id}");
            id
        }
    };
    let timeout = env("HYPRLAYER_NOTARY_TIMEOUT").unwrap_or_else(|| "2h".into());
    let info = || -> Result<String> {
        json_field(
            &Cmd::new("xcrun")
                .args(["notarytool", "info", &id])
                .args(notary)
                .args(["--output-format", "json"])
                .read()?,
            "status",
        )
    };
    if !Cmd::new("xcrun")
        .args(["notarytool", "wait", &id])
        .args(notary)
        .args(["--timeout", &timeout])
        .status()
        && info()? == "In Progress"
    {
        bail!(
            "Apple is still notarizing {name} ({id}) after {timeout}: re-run to keep waiting on the same submission"
        );
    }
    let status = info()?;
    if status != "Accepted" {
        let log = out.join(format!("notary-{name}.json"));
        let _ = Cmd::new("xcrun")
            .args(["notarytool", "log", &id])
            .args(notary)
            .arg(&log)
            .read();
        let _ = std::fs::remove_file(&state);
        let issues = std::fs::read_to_string(&log)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("issues").and_then(|i| i.as_array()).cloned())
            .unwrap_or_default();
        issues
            .iter()
            .for_each(|i| eprintln!("  {}: {}: {}", i["severity"], i["path"], i["message"]));
        bail!(
            "Apple's notary says {status} for {name} ({id}); its log is {}. A re-run submits again.",
            log.display()
        );
    }
    Cmd::new("xcrun")
        .args(["stapler", "staple", "-q"])
        .arg(file)
        .read()?;
    Cmd::new("xcrun")
        .args(["stapler", "validate", "-q"])
        .arg(file)
        .read()
        .context(format!("{name}'s ticket did not staple"))?;
    println!("  {name} notarized ({id}) and stapled");
    Ok(())
}

fn json_field(json: &str, field: &str) -> Result<String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .with_context(|| format!("notarytool printed no JSON: {json}"))?;
    value[field]
        .as_str()
        .map(str::to_string)
        .with_context(|| format!("notarytool's answer has no {field}: {json}"))
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn remove_matching(dir: &Path, prefix: &str, suffix: &str) -> Result<()> {
    if dry_run() {
        return Ok(());
    }
    std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let n = file_name(p);
            n.starts_with(&format!("{prefix}_")) && n.ends_with(suffix)
        })
        .try_for_each(std::fs::remove_file)
        .map_err(Into::into)
}

/// The record of what each kept stage was made from.
struct Stage<'a> {
    out: &'a Path,
    key: Option<&'a str>,
    /// Keeps nothing, and marks what it makes for the next run.
    rebuild: bool,
}

impl Stage<'_> {
    fn file(&self, name: &str) -> PathBuf {
        self.out.join(format!(".stage-{name}"))
    }

    fn kept(&self, name: &str, made: &Path) -> bool {
        !self.rebuild
            && self.key.is_some_and(|key| {
                made.exists() && files::read(&self.file(name)).as_deref() == Some(key)
            })
    }

    fn made(&self, name: &str) -> Result<()> {
        match (self.key, dry_run()) {
            (Some(key), false) => files::write(&self.file(name), &format!("{key}\n")),
            _ => Ok(()),
        }
    }

    fn clear(&self, names: &[&str]) {
        if dry_run() {
            return;
        }
        names.iter().for_each(|n| {
            let _ = std::fs::remove_file(self.file(n));
        });
    }
}
