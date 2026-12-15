//! `cargo xtask dev-install`: builds "Hyprlayer Dev" from origin/main (or --ref) in a throwaway clone under the
//! cache dir and installs it beside the released app, under its own identifier. It is a build without the
//! packaged feature, so it never checks for updates. Every name comes from packaging/desktop/names.dev.env at the
//! built commit; a manifest lists what it installed, so --uninstall needs no checkout.

use crate::cmd::{Cmd, dry_run};
use crate::config::{env, home};
use crate::files;
use crate::names::Names;
use crate::ui;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

const ORIGIN_SLUG: &str = "BrightBlock/hyprlayer-app";
/// The dev install's profile, which names.dev.env must pin.
const APP_ID: &str = "ai.brightblock.hyprlayer.main";
const LINUX_TRIPLE: &str = "x86_64-unknown-linux-gnu";
const WINDOWS_TRIPLE: &str = "x86_64-pc-windows-msvc";

pub const HELP: &str = "\
cargo xtask dev-install [--ref <ref>] [--force] [--no-fetch] [--no-version-suffix] [--remote <ssh-host>]...
                        [--restart-when-idle] [--server-only] [--uninstall]

  Builds and installs \"Hyprlayer Dev\" (ai.brightblock.hyprlayer.main) from origin/main, beside the release.

  --ref <ref>           track something else (a branch, tag, SHA)
  --force               rebuild even if the ref has not moved
  --no-fetch            use what is already fetched (offline)
  --no-version-suffix   build a bare x.y.z instead of x.y.z+dev.<count>.<sha>
  --remote <ssh-host>   also build this commit's server (only the server) on a Linux host and share it
                        (repeatable; Linux and macOS; the host's ssh alias must pin this profile)
  --restart-when-idle   stop the running server once nothing runs on it, so the app reconnects to the new
                        one (waits in the background; Linux and macOS)
  --server-only         build and install only hyprlayer-server, in ~/.local/bin (Linux; what --remote runs)
  --uninstall           remove the install (keeps its data dir)

  It builds in <cache>/src, a clone of this checkout with its origin: HYPRLAYER_DEV_CACHE, else
  ~/.cache/hyprlayer-dev (%USERPROFILE%\\.hyprlayer-dev on Windows). HYPRLAYER_DEV_PREFIX moves the Linux and
  Windows install, HYPRLAYER_DEV_APPDIR the macOS one.";

pub struct Options {
    pub git_ref: String,
    pub force: bool,
    pub fetch: bool,
    pub version_suffix: bool,
    pub remotes: Vec<String>,
    pub restart_when_idle: bool,
    pub server_only: bool,
    pub uninstall: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Os {
    Linux,
    Mac,
    Windows,
}

fn os() -> Result<Os> {
    match std::env::consts::OS {
        "linux" => Ok(Os::Linux),
        "macos" => Ok(Os::Mac),
        "windows" => Ok(Os::Windows),
        other => bail!("no dev install for {other}"),
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    env(name).map(PathBuf::from)
}

/// Where everything lives on this machine, for this run.
struct Layout {
    cache: PathBuf,
    src: PathBuf,
    target: PathBuf,
    data: PathBuf,
    /// The commit the install was built from.
    stamp: PathBuf,
    manifest: PathBuf,
}

impl Layout {
    fn new(os: Os, server_only: bool) -> Self {
        let cache = env_path("HYPRLAYER_DEV_CACHE").unwrap_or_else(|| match os {
            Os::Windows => home().join(".hyprlayer-dev"),
            _ => env_path("XDG_CACHE_HOME")
                .unwrap_or_else(|| home().join(".cache"))
                .join("hyprlayer-dev"),
        });
        let data = match os {
            Os::Linux => home().join(".local/share").join(APP_ID),
            Os::Mac => home().join("Library/Application Support").join(APP_ID),
            Os::Windows => env_path("APPDATA").unwrap_or_default().join(APP_ID),
        };
        Self {
            src: cache.join("src"),
            target: cache.join("target"),
            // --server-only has its own stamp, so it never vouches for an app install.
            stamp: cache.join(match server_only {
                true => "installed-server",
                false => "installed-gpui",
            }),
            manifest: cache.join(match os {
                Os::Windows => "installed-gpui.json",
                _ => "installed-gpui.paths",
            }),
            data,
            cache,
        }
    }
}

fn linux_prefix() -> PathBuf {
    env_path("HYPRLAYER_DEV_PREFIX").unwrap_or_else(|| home().join(".local"))
}

fn windows_prefix() -> PathBuf {
    env_path("HYPRLAYER_DEV_PREFIX").unwrap_or_else(|| {
        env_path("LOCALAPPDATA")
            .unwrap_or_default()
            .join("Programs")
    })
}

fn mac_appdir() -> PathBuf {
    env_path("HYPRLAYER_DEV_APPDIR").unwrap_or_else(|| home().join("Applications"))
}

/// The commit being installed.
struct Commit {
    sha: String,
    short: String,
    count: String,
    subject: String,
}

fn host_triple() -> Result<String> {
    Cmd::new("rustc")
        .arg("-vV")
        .read()?
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_string))
        .context("could not read the host triple from `rustc -vV`")
}

/// Copies `from` to `to` as an executable, through a rename, so a running copy is never written into.
fn install_executable(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", to.display()));
    std::fs::copy(from, &tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, to).with_context(|| format!("cannot replace {}", to.display()))
}

fn git(src: &Path) -> Cmd {
    crate::git::git(src)
}

pub fn run(root: &Path, opts: &Options) -> Result<()> {
    let os = os()?;
    if opts.server_only && (opts.uninstall || !opts.remotes.is_empty()) {
        bail!("--server-only does not combine with --uninstall or --remote");
    }
    if opts.server_only && os != Os::Linux {
        bail!("--server-only installs a Linux host's server");
    }
    if os == Os::Windows && (!opts.remotes.is_empty() || opts.restart_when_idle) {
        bail!("--remote and --restart-when-idle run on Linux and macOS");
    }
    let layout = Layout::new(os, opts.server_only);
    if opts.uninstall {
        return uninstall(root, os, &layout);
    }
    let tools: &[&str] = match os {
        Os::Mac => &["git", "cargo", "rustc", "rustup"],
        _ => &["git", "cargo", "rustc"],
    };
    if let Some(tool) = tools.iter().find(|t| !crate::cmd::have(t)) {
        bail!("missing required tool: {tool}");
    }
    clone(root, &layout)?;
    if dry_run() && !layout.src.join(".git").exists() {
        println!(
            "  \x1b[2mwould fetch, check out {} and build and install it from {}\x1b[0m",
            opts.git_ref,
            layout.src.display()
        );
        return Ok(());
    }
    if opts.fetch {
        ui::say(format!("fetching {}", opts.git_ref));
        // --force: origin's tags win. A clone from before the repo's history rewrite holds tags of the same
        // names on old commits, and a plain fetch refuses to move them.
        git(&layout.src)
            .args(["fetch", "--quiet", "--force", "--prune", "--tags", "origin"])
            .run_always()
            .context("fetch failed (try --no-fetch to build what's already here)")?;
    }
    let sha = git(&layout.src)
        .args([
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", opts.git_ref),
        ])
        .read()
        .with_context(|| format!("no such ref in the build clone: {}", opts.git_ref))?;
    let commit = Commit {
        // Fixed width: --short varies by repo, and --remote compares versions across hosts.
        short: sha[..8].to_string(),
        count: git(&layout.src)
            .args(["rev-list", "--count", &sha])
            .read()?,
        subject: git(&layout.src)
            .args(["log", "-1", "--format=%s", &sha])
            .read()?,
        sha,
    };

    if !opts.force && installed(os, opts.server_only, &layout)? == Some(commit.sha.clone()) {
        ui::ok(format!(
            "already on {} ({} - {})",
            opts.git_ref, commit.short, commit.subject
        ));
        println!("    Nothing to build. Use --force to rebuild anyway.");
        restart_when_idle(os, opts, &layout)?;
        return install_remotes(opts, &layout, &commit);
    }

    ui::say(format!(
        "checking out {} - {}",
        commit.short, commit.subject
    ));
    // --force: a prior build leaves its +dev version stamp in Cargo.toml and Cargo.lock.
    git(&layout.src)
        .args(["checkout", "--quiet", "--force", "--detach", &commit.sha])
        .run()?;
    git(&layout.src)
        .args(["reset", "--hard", "--quiet", &commit.sha])
        .run()?;
    git(&layout.src).args(["clean", "-qfd"]).run()?;
    if dry_run() {
        println!(
            "  \x1b[2mwould build and install {} from {}\x1b[0m",
            commit.short,
            layout.src.display()
        );
        return Ok(());
    }
    crate::zig::setup(&layout.src)?;
    let version = match opts.version_suffix {
        true => Some(crate::version::stamp_dev(
            &layout.src,
            &format!("+dev.{}.{}", commit.count, commit.short),
        )?),
        false => None,
    };
    match (os, opts.server_only) {
        (Os::Linux, true) => install_server_only(&layout, &commit)?,
        (Os::Linux, false) => install_linux(&layout, &commit, version)?,
        (Os::Mac, _) => install_mac(&layout, &commit)?,
        (Os::Windows, _) => install_windows(&layout, &commit, version)?,
    }
    restart_when_idle(os, opts, &layout)?;
    install_remotes(opts, &layout, &commit)
}

/// The build clone: of this checkout, with its origin, so later fetches come from where this one's do.
fn clone(root: &Path, layout: &Layout) -> Result<()> {
    if layout.src.join(".git").exists() {
        return Ok(());
    }
    ui::say(format!("creating build clone at {}", layout.src.display()));
    if dry_run() {
        return Ok(());
    }
    std::fs::create_dir_all(&layout.cache)?;
    let _ = std::fs::remove_dir_all(&layout.src);
    Cmd::new("git")
        .args(["clone", "--quiet"])
        .arg(root)
        .arg(&layout.src)
        .run()?;
    let origin = crate::git::git(root)
        .args(["remote", "get-url", "origin"])
        .read()
        .unwrap_or_else(|_| format!("https://github.com/{ORIGIN_SLUG}.git"));
    git(&layout.src)
        .args(["remote", "set-url", "origin", &origin])
        .run()
}

/// The commit the current install came from, when its files are still there.
fn installed(os: Os, server_only: bool, layout: &Layout) -> Result<Option<String>> {
    let present = match (os, server_only) {
        (Os::Linux, true) => linux_prefix().join("bin/hyprlayer-server").is_file(),
        (Os::Linux, false) => linux_prefix()
            .join("lib/hyprlayer-dev/hyprlayer-native")
            .is_file(),
        (Os::Mac, _) => files::read(&layout.manifest)
            .and_then(|m| m.lines().next().map(PathBuf::from))
            .is_some_and(|bundle| bundle.is_dir()),
        (Os::Windows, _) => windows_manifest(layout)
            .and_then(|m| m.get("Exe").and_then(|e| e.as_str()).map(PathBuf::from))
            .is_some_and(|exe| exe.is_file()),
    };
    Ok(present
        .then(|| files::read(&layout.stamp))
        .flatten()
        .map(|s| s.trim().to_string()))
}

fn windows_manifest(layout: &Layout) -> Option<serde_json::Value> {
    files::read(&layout.manifest)
        .and_then(|m| serde_json::from_str(m.trim_start_matches('\u{feff}')).ok())
}

fn write_stamp(layout: &Layout, commit: &Commit) -> Result<()> {
    files::write(&layout.stamp, &format!("{}\n", commit.sha))
}

fn cargo_build(layout: &Layout, args: &[&str]) -> Cmd {
    Cmd::new("cargo")
        .args(["build", "--release"])
        .args(args)
        .dir(&layout.src)
        .env("CARGO_TARGET_DIR", &layout.target)
}

fn installed_version(layout: &Layout, version: Option<String>, manifest: &str) -> Result<String> {
    version.map_or_else(
        || {
            let toml = std::fs::read_to_string(layout.src.join(manifest))?;
            crate::version::version_line(&toml)
                .map(str::to_string)
                .with_context(|| format!("{manifest} has no version line"))
        },
        Ok,
    )
}

fn install_server_only(layout: &Layout, commit: &Commit) -> Result<()> {
    let version = crate::git::server_version(&layout.src)?;
    ui::say(format!(
        "building hyprlayer-server {version} (release profile) into {}",
        layout.target.display()
    ));
    cargo_build(layout, &["-p", "hyprlayer-server"]).run()?;
    let installed = linux_prefix().join("bin/hyprlayer-server");
    // Renamed over, not written into: the server is usually running from here.
    install_executable(&layout.target.join("release/hyprlayer-server"), &installed)?;
    write_stamp(layout, commit)?;
    ui::ok(format!("installed hyprlayer-server {version}"));
    println!("    commit    {} - {}", commit.short, commit.subject);
    println!("    path      {}", installed.display());
    Ok(())
}

/// names.dev.env's names, after checking the commit has a dev install and pins this profile.
fn dev_names(layout: &Layout, commit: &Commit) -> Result<Names> {
    if !layout.src.join("packaging/desktop/names.dev.env").is_file() {
        bail!(
            "{} predates the GPUI dev install (no packaging/desktop/names.dev.env)",
            commit.short
        );
    }
    let names = Names::load_with(&layout.src, true)?;
    if names.get("IDENTIFIER") != APP_ID {
        bail!(
            "names.dev.env's profile is {}, not {APP_ID}",
            names.get("IDENTIFIER")
        );
    }
    Ok(names)
}

/// The two release builds every desktop package ships, as scripts/desktop/compile.sh has them, with no features
/// and the dev profile baked in. The server builds on its own, so its dependencies resolve the features a
/// standalone server build gets.
fn compile_desktop(
    layout: &Layout,
    names: &Names,
    triple: &str,
    rustflags: Option<String>,
) -> Result<PathBuf> {
    let with_flags = |cmd: Cmd| match &rustflags {
        Some(flags) => cmd.env("RUSTFLAGS", flags),
        None => cmd,
    };
    with_flags(
        cargo_build(
            layout,
            &["--locked", "--target", triple, "-p", "hyprlayer-desktop"],
        )
        .args(["--features", ""])
        .env("HYPRLAYER_DESKTOP_IDENTIFIER", names.get("IDENTIFIER")),
    )
    .run()?;
    with_flags(cargo_build(
        layout,
        &["--locked", "--target", triple, "-p", "hyprlayer-server"],
    ))
    .run()?;
    Ok(layout.target.join(triple).join("release"))
}

fn install_linux(layout: &Layout, commit: &Commit, version: Option<String>) -> Result<()> {
    let names = dev_names(layout, commit)?;
    let version = installed_version(layout, version, "crates/hyprlayer-desktop/Cargo.toml")?;
    let product = names.get("PRODUCT_NAME");
    let linux_bin = names.get("LINUX_BIN");
    ui::say(format!(
        "building {product} {version} (release profile, no packaged feature) into {}",
        layout.target.display()
    ));
    let bin = compile_desktop(layout, &names, &host_triple()?, None)?;

    let prefix = linux_prefix();
    let lib = prefix.join("lib/hyprlayer-dev");
    let app = lib.join("hyprlayer-native");
    let link = prefix.join("bin").join(linux_bin);
    let desktop = prefix
        .join("share/applications")
        .join(format!("{linux_bin}.desktop"));
    ui::say(format!("installing to {}", prefix.display()));
    // Renamed over, not written into: the server is usually running from here.
    install_executable(&bin.join("hyprlayer-native"), &app)?;
    install_executable(&bin.join("hyprlayer-server"), &lib.join("hyprlayer-server"))?;
    std::fs::create_dir_all(prefix.join("bin"))?;
    let _ = std::fs::remove_file(&link);
    symlink(&app, &link)?;
    let icons: Vec<PathBuf> = [
        ("32x32", "32x32.png"),
        ("128x128", "128x128.png"),
        ("256x256", "128x128@2x.png"),
    ]
    .into_iter()
    .map(|(size, file)| {
        let to = prefix
            .join("share/icons/hicolor")
            .join(size)
            .join("apps")
            .join(format!("{linux_bin}.png"));
        std::fs::create_dir_all(to.parent().expect("an icon dir"))?;
        std::fs::copy(layout.src.join("packaging/desktop/icons").join(file), &to)?;
        Ok(to)
    })
    .collect::<Result<_>>()?;
    let entry = names.render(
        &layout
            .src
            .join("packaging/desktop/linux/hyprlayer-desktop.desktop"),
        &[],
    )?;
    files::write(&desktop, &format!("{entry}\n"))?;
    refresh_linux_caches(&prefix);
    let listed: Vec<PathBuf> = [app.clone(), lib.join("hyprlayer-server"), link, desktop]
        .into_iter()
        .chain(icons)
        .collect();
    files::write(
        &layout.manifest,
        &listed
            .iter()
            .map(|p| format!("{}\n", p.display()))
            .collect::<String>(),
    )?;
    write_stamp(layout, commit)?;

    ui::ok(format!("installed {product} {version}"));
    println!("    commit    {} - {}", commit.short, commit.subject);
    println!("    path      {}", app.display());
    println!(
        "    launch    {linux_bin}   (or \"{product}\" in the app launcher; window class {})",
        names.get("LINUX_WM_CLASS")
    );
    println!(
        "    data      {}  (separate from the released app)",
        layout.data.display()
    );
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)
        .with_context(|| format!("cannot link {}", link.display()))
}

#[cfg(not(unix))]
fn symlink(_: &Path, _: &Path) -> Result<()> {
    bail!("the Linux install links its launcher on a Unix host")
}

fn refresh_linux_caches(prefix: &Path) {
    let _ = Cmd::new("update-desktop-database")
        .arg("-q")
        .arg(prefix.join("share/applications"))
        .status();
    let _ = Cmd::new("gtk-update-icon-cache")
        .arg("-qtf")
        .arg(prefix.join("share/icons/hicolor"))
        .status();
}

/// Built by the commit's own `cargo xtask build-macos --dev`: ad hoc signed, never notarized.
fn install_mac(layout: &Layout, commit: &Commit) -> Result<()> {
    let names = dev_names(layout, commit)?;
    let product = names.get("PRODUCT_NAME");
    let out = layout.cache.join("gpui-out");
    ui::say(format!(
        "building {product} (release profile, no packaged feature, ad hoc) into {}",
        layout.target.display()
    ));
    let (built, log) = [
        "APPLE_SIGNING_IDENTITY",
        "APPLE_API_KEY",
        "APPLE_API_ISSUER",
        "APPLE_API_KEY_PATH",
    ]
    .iter()
    .fold(
        Cmd::new("cargo")
            .args(["xtask", "build-macos", "--dev", "--out"])
            .arg(&out)
            .dir(&layout.src)
            .env("CARGO_TARGET_DIR", &layout.target),
        |cmd, var| cmd.env_remove(*var),
    )
    .run_tee(None);
    built?;
    let line = |key: &str| {
        log.lines()
            .find_map(|l| l.strip_prefix(key).map(str::to_string))
            .with_context(|| format!("build-macos printed no {key}"))
    };
    let (built, version) = (PathBuf::from(line("APP=")?), line("VERSION=")?);
    if !built.is_dir() {
        bail!("expected bundle not found: {}", built.display());
    }

    let appdir = mac_appdir();
    let bundle = appdir.join(names.get("MAC_APP"));
    ui::say(format!("installing to {}", appdir.display()));
    if Cmd::new("pgrep")
        .args(["-f", &format!("{}/Contents/MacOS/", bundle.display())])
        .status()
    {
        ui::warn(format!(
            "{product} is running: quit it and rerun for a clean swap"
        ));
    }
    std::fs::create_dir_all(&appdir)?;
    let stage = appdir.join(format!(".{}.new", names.get("MAC_APP")));
    let _ = std::fs::remove_dir_all(&stage);
    Cmd::new("ditto").arg(&built).arg(&stage).run()?;
    let _ = std::fs::remove_dir_all(&bundle);
    std::fs::rename(&stage, &bundle)?;
    Cmd::new("touch").arg(&bundle).run()?;
    files::write(&layout.manifest, &format!("{}\n", bundle.display()))?;
    write_stamp(layout, commit)?;

    ui::ok(format!("installed {product} {version}"));
    println!("    commit    {} - {}", commit.short, commit.subject);
    println!("    path      {}", bundle.display());
    println!("    launch    open -a \"{product}\"   (or \"{product}\" in Spotlight)");
    println!(
        "    data      {}  (separate from the released app)",
        layout.data.display()
    );
    Ok(())
}

/// The shortcut with its AUMID, and the sweep of processes running from a dir, need COM and CIM, which stay in
/// scripts/dev-install/windows.ps1 under `root`.
fn windows_half(root: &Path, phase: &str, args: &[(&str, String)]) -> Result<()> {
    args.iter()
        .fold(
            Cmd::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(root.join("scripts/dev-install/windows.ps1"))
                .args(["-Phase", phase]),
            |cmd, (name, value)| cmd.arg(format!("-{name}")).arg(value),
        )
        .run()
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn install_windows(layout: &Layout, commit: &Commit, version: Option<String>) -> Result<()> {
    let names = dev_names(layout, commit)?;
    let version = installed_version(layout, version, "crates/hyprlayer-desktop/Cargo.toml")?;
    let product = names.get("PRODUCT_NAME");
    ui::say(format!(
        "building {product} {version} (release profile, no packaged feature) into {}",
        layout.target.display()
    ));
    // A static CRT, as scripts/desktop/compile.sh builds it, so neither exe needs the VC++ redistributable.
    let rustflags = format!(
        "{} -C target-feature=+crt-static",
        env("RUSTFLAGS").unwrap_or_default()
    );
    let bin = compile_desktop(
        layout,
        &names,
        WINDOWS_TRIPLE,
        Some(rustflags.trim().to_string()),
    )?;

    let exe_name = names.get("WINDOWS_EXE");
    let dir = windows_prefix().join(exe_name.trim_end_matches(".exe"));
    let exe = dir.join(exe_name);
    let icon = dir.join(format!("{product}.ico"));
    ui::say(format!("installing to {}", dir.display()));
    std::fs::create_dir_all(&dir)?;
    [
        ("hyprlayer-native.exe", exe.clone()),
        ("hyprlayer-server.exe", dir.join("hyprlayer-server.exe")),
    ]
    .iter()
    .try_for_each(|(from, to)| replace_running(&bin.join(from), to))?;
    std::fs::copy(layout.src.join("packaging/desktop/icons/icon.ico"), &icon)?;
    let shortcut = start_menu().join(format!("{product}.lnk"));
    let identifier = names.get("IDENTIFIER");
    windows_half(
        &layout.src,
        "shortcut",
        &[
            ("Exe", shown(&exe)),
            ("Icon", shown(&icon)),
            ("Shortcut", shown(&shortcut)),
            ("Id", identifier.to_string()),
            ("Name", product.to_string()),
            ("Description", names.get("DESCRIPTION").to_string()),
        ],
    )?;
    let manifest = serde_json::json!({
        "InstallDir": shown(&dir),
        "Exe": shown(&exe),
        "Shortcut": shown(&shortcut),
        "AumidKey": format!(r"HKCU:\Software\Classes\AppUserModelId\{identifier}"),
    });
    files::write(&layout.manifest, &serde_json::to_string_pretty(&manifest)?)?;
    write_stamp(layout, commit)?;

    ui::ok(format!("installed {product} {version}"));
    println!("    commit    {} - {}", commit.short, commit.subject);
    println!("    path      {}", exe.display());
    println!(
        "    launch    \"{product}\" in the Start menu (AUMID {})",
        names.get("IDENTIFIER")
    );
    println!(
        "    data      {}  (separate from the released app)",
        layout.data.display()
    );
    Ok(())
}

fn start_menu() -> PathBuf {
    env_path("APPDATA")
        .unwrap_or_default()
        .join(r"Microsoft\Windows\Start Menu\Programs")
}

/// Removes `path`, retrying while Windows still holds a killed process's exe, which it lets go a moment after the
/// process is gone.
fn remove_with_retry(path: &Path) -> Result<()> {
    for attempt in 1.. {
        let gone = match path.is_dir() {
            true => std::fs::remove_dir_all(path),
            false => std::fs::remove_file(path),
        };
        match gone {
            Ok(()) => break,
            Err(_) if !path.exists() => break,
            Err(e) if attempt >= 20 => {
                return Err(e).with_context(|| format!("cannot remove {}", path.display()));
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(500)),
        }
    }
    println!("    removed {}", path.display());
    Ok(())
}

fn uninstall_windows(root: &Path, layout: &Layout) -> Result<()> {
    let manifest = windows_manifest(layout);
    let field = |key: &str| {
        manifest
            .as_ref()
            .and_then(|m| m.get(key))
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
    };
    let old = windows_prefix().join("Hyprlayer-Dev-GPUI");
    // The GPUI-era dir and shortcut, from before names.dev.env.
    let dirs: Vec<PathBuf> = field("InstallDir")
        .into_iter()
        .chain([old])
        .filter(|d| d.exists())
        .collect();
    dirs.iter().try_for_each(|dir| {
        windows_half(root, "stop", &[("Dir", shown(dir))])?;
        remove_with_retry(dir)
    })?;
    field("Shortcut")
        .into_iter()
        .chain([start_menu().join("Hyprlayer Dev GPUI.lnk")])
        .filter(|p| p.exists())
        .try_for_each(|p| remove_with_retry(&p))?;
    if let Some(key) = field("AumidKey") {
        let key = key.to_string_lossy().replacen("HKCU:", "HKCU", 1);
        if Cmd::new("reg").args(["query", &key]).status() {
            Cmd::new("reg").args(["delete", &key, "/f"]).run_quiet()?;
            println!("    removed {key}");
        }
    }
    Ok(())
}

/// Windows renames a running exe but will not overwrite it, and the server outlives the app: the old one is
/// parked beside it and goes on the next run.
fn replace_running(from: &Path, to: &Path) -> Result<()> {
    let with = |ext: &str| PathBuf::from(format!("{}.{ext}", to.display()));
    let (new, old) = (with("new"), with("old"));
    let _ = std::fs::remove_file(&old);
    std::fs::copy(from, &new).with_context(|| format!("cannot write {}", new.display()))?;
    if to.exists() {
        std::fs::rename(to, &old)?;
    }
    std::fs::rename(&new, to)?;
    if std::fs::remove_file(&old).is_err() && old.exists() {
        ui::warn(format!(
            "{} is running; the old exe is parked at {} and clears on the next run",
            to.display(),
            old.display()
        ));
    }
    Ok(())
}

fn restart_when_idle(os: Os, opts: &Options, layout: &Layout) -> Result<()> {
    if !opts.restart_when_idle {
        return Ok(());
    }
    let (server, config, logs) = match os {
        Os::Linux => (
            match opts.server_only {
                true => linux_prefix().join("bin/hyprlayer-server"),
                false => linux_prefix().join("lib/hyprlayer-dev/hyprlayer-server"),
            },
            home().join(".config").join(APP_ID),
            layout.data.join("logs"),
        ),
        Os::Mac => (
            files::read(&layout.manifest)
                .and_then(|m| m.lines().next().map(PathBuf::from))
                .context("no dev install to restart")?
                .join("Contents/MacOS/hyprlayer-server"),
            layout.data.clone(),
            home().join("Library/Logs").join(APP_ID),
        ),
        Os::Windows => bail!("--restart-when-idle runs on Linux and macOS"),
    };
    let log = logs.join("restart-when-idle.log");
    ui::say(format!("stopping the {APP_ID} server once it is idle"));
    if dry_run() {
        return Ok(());
    }
    std::fs::create_dir_all(&logs)?;
    let out = std::fs::File::create(&log)?;
    // Its own session on Linux (setsid), so it outlives this run and the terminal; nohup on macOS.
    let mut command = match os {
        Os::Linux => {
            let mut c = std::process::Command::new("setsid");
            c.arg("-f").arg("nohup").arg(&server);
            c
        }
        _ => {
            let mut c = std::process::Command::new("nohup");
            c.arg(&server);
            c
        }
    };
    command
        .args(["stop", "--when-idle"])
        .env("HYPRLAYER_APP_CONFIG_DIR", &config)
        .env("HYPRLAYER_APP_DATA_DIR", &layout.data)
        .env("HYPRLAYER_APP_LOG_DIR", &logs)
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()
        .with_context(|| format!("could not start {} stop --when-idle", server.display()))?;
    println!(
        "    waits for 2 minutes with no working agent or script; log in {}",
        log.display()
    );
    Ok(())
}

fn uninstall(root: &Path, os: Os, layout: &Layout) -> Result<()> {
    ui::say("removing the dev install");
    if dry_run() {
        println!(
            "  \x1b[2mwould remove what {} lists\x1b[0m",
            layout.manifest.display()
        );
        return Ok(());
    }
    let remove = |path: &Path| {
        let gone = match path.is_dir() && !path.is_symlink() {
            true => std::fs::remove_dir_all(path),
            false => std::fs::remove_file(path),
        };
        if gone.is_ok() {
            println!("    removed {}", path.display());
        }
    };
    match os {
        Os::Linux => {
            let prefix = linux_prefix();
            files::read(&layout.manifest)
                .unwrap_or_default()
                .lines()
                .for_each(|p| remove(Path::new(p)));
            // The GPUI-era names, from before names.dev.env.
            [
                "lib/hyprlayer-dev-gpui",
                "bin/Hyprlayer-Dev-GPUI",
                "share/applications/Hyprlayer-Dev-GPUI.desktop",
                "share/icons/hicolor/32x32/apps/Hyprlayer-Dev-GPUI.png",
                "share/icons/hicolor/128x128/apps/Hyprlayer-Dev-GPUI.png",
                "share/icons/hicolor/256x256/apps/Hyprlayer-Dev-GPUI.png",
            ]
            .iter()
            .for_each(|p| remove(&prefix.join(p)));
            let _ = std::fs::remove_dir(prefix.join("lib/hyprlayer-dev"));
            refresh_linux_caches(&prefix);
        }
        Os::Mac => {
            let appdir = mac_appdir();
            files::read(&layout.manifest)
                .and_then(|m| m.lines().next().map(PathBuf::from))
                .into_iter()
                .chain([
                    appdir.join("Hyprlayer Dev.app"),
                    appdir.join("Hyprlayer Dev GPUI.app"),
                ])
                .filter(|b| b.exists())
                .for_each(|b| remove(&b));
        }
        Os::Windows => uninstall_windows(root, layout)?,
    }
    [
        layout.manifest.clone(),
        layout.stamp.clone(),
        layout.cache.join("installed"),
    ]
    .iter()
    .filter(|p| p.exists())
    .for_each(|p| remove(p));
    println!("    Kept (delete by hand if you want a clean slate):");
    println!("      build cache  {}", layout.cache.display());
    println!("      app data     {}", layout.data.display());
    if os == Os::Linux {
        println!(
            "      settings     {}",
            home().join(".config").join(APP_ID).display()
        );
    }
    Ok(())
}

/// Builds this commit's server (only the server: the host is usually headless, and an app there would start its
/// own) on each Linux host, makes it that host's version-keyed slot and this app's cached copy, so both apps
/// share one daemon. The host's alias must pin this profile (a forced command), or stopping its server would end
/// the release profile's sessions.
fn install_remotes(opts: &Options, layout: &Layout, commit: &Commit) -> Result<()> {
    opts.remotes.iter().try_for_each(|host| {
        install_remote(opts, layout, commit, host)
            .with_context(|| format!("--remote {host} failed"))
    })
}

fn ssh(host: &str) -> Cmd {
    Cmd::new("ssh").args(["-o", "BatchMode=yes"]).arg(host)
}

fn install_remote(opts: &Options, layout: &Layout, commit: &Commit, host: &str) -> Result<()> {
    // As this build stamped it: the host stamps its own build the same way, from the same commit.
    let version = crate::git::server_version(&layout.src)?;

    ui::say(format!("checking {host} pins the {APP_ID} profile"));
    let probe = ssh(host)
        .args(["-o", "ConnectTimeout=10"])
        .arg(r#"printf "%s\n%s\n" "${HYPRLAYER_APP_DATA_DIR:-}" "$(uname -sm)""#)
        .timeout(30)
        .read()
        .with_context(|| format!("{host} unreachable over SSH"))?;
    let mut lines = probe.lines();
    let (profile, uname) = (
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    );
    if profile.trim_end_matches('/').rsplit('/').next() != Some(APP_ID) {
        bail!(
            "{host} runs commands in the '{}' profile, not {APP_ID}: give it a key whose forced command exports \
             HYPRLAYER_APP_{{CONFIG,DATA,LOG}}_DIR for {APP_ID}",
            if profile.is_empty() {
                "default"
            } else {
                profile
            }
        );
    }
    if uname != "Linux x86_64" {
        bail!("{host} is '{uname}'; only {LINUX_TRIPLE} hosts are supported");
    }

    ui::say(format!(
        "running cargo xtask dev-install --server-only on {host} at {}",
        commit.short
    ));
    let pass: String = [
        (opts.force, " --force"),
        (!opts.version_suffix, " --no-version-suffix"),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, flag)| *flag)
    .collect();
    // The host's own build clone, fetched there from GitHub: this machine's commits reach it through origin.
    let build = format!(
        r#"set -e
src="${{HYPRLAYER_DEV_CACHE:-${{XDG_CACHE_HOME:-$HOME/.cache}}/hyprlayer-dev}}/src"
if [ ! -d "$src/.git" ]; then
  mkdir -p "$(dirname "$src")"; rm -rf "$src"
  if [ -z "${{HYPRLAYER_DEV_ORIGIN:-}}" ] && command -v gh >/dev/null; then gh repo clone {ORIGIN_SLUG} "$src" -- --quiet
  else git clone --quiet "${{HYPRLAYER_DEV_ORIGIN:-https://github.com/{ORIGIN_SLUG}.git}}" "$src"; fi
fi
git -C "$src" fetch --quiet --force --prune --tags origin
git -C "$src" checkout --quiet --force --detach {sha}
cd "$src" && cargo xtask dev-install --server-only --ref {sha} --no-fetch{pass} </dev/null
"#,
        sha = commit.sha
    );
    ssh(host)
        .arg(format!(
            "bash -lc \"$(echo {} | base64 -d)\"",
            base64_of(&build)
        ))
        .run()
        .with_context(|| {
            format!(
                "the server build failed on {host} (is {} pushed?)",
                commit.short
            )
        })?;

    ui::say(format!("installing its server as {host}'s {version} slot"));
    let slot = ssh(host)
        .arg(format!(
            r#"set -e; src="$HOME/.local/bin/hyprlayer-server"; v="$("$src" --version)"; [ "$v" = '{version}' ] || {{ echo "the host built $v, not {version}" >&2; exit 1; }}; d="$HOME/.hyprlayer/server/{version}"; new="$(sha256sum "$src" | awk '{{print $1}}')"; old="$(sha256sum "$d/hyprlayer-server" 2>/dev/null | awk '{{print $1}}')"; if [ "$new" != "$old" ]; then rm -rf "$d.tmp"; mkdir -p "$d.tmp"; cp "$src" "$d.tmp/hyprlayer-server"; chmod 755 "$d.tmp/hyprlayer-server"; rm -rf "$d"; mv "$d.tmp" "$d"; echo changed; fi; echo "sha $new""#
        ))
        .read()
        .with_context(|| format!("could not install the slot on {host}"))?;
    let sha = slot
        .lines()
        .find_map(|l| l.strip_prefix("sha "))
        .context("the host named no sha for its slot")?
        .to_string();

    // readiness() calls the slot Stale unless this cache holds the same bytes.
    ui::say("caching the same bytes for this app");
    let cached = layout
        .data
        .join("server-cache")
        .join(&version)
        .join(format!("hyprlayer-server-{LINUX_TRIPLE}"));
    let tmp = PathBuf::from(format!("{}.tmp", cached.display()));
    std::fs::create_dir_all(cached.parent().expect("a cache dir"))?;
    let bytes = ssh(host)
        .arg(format!(
            r#"cat "$HOME/.hyprlayer/server/{version}/hyprlayer-server""#
        ))
        .output()?;
    if !bytes.status.success() {
        bail!("could not copy the server down from {host}");
    }
    std::fs::write(&tmp, &bytes.stdout)?;
    if files::sha256(&tmp)? != sha {
        let _ = std::fs::remove_file(&tmp);
        bail!("the copied-down server does not match the host's sha");
    }
    install_executable(&tmp, &cached)?;
    let _ = std::fs::remove_file(&tmp);
    println!("    {}", cached.display());

    match slot.lines().any(|l| l == "changed") {
        true => {
            ui::say(format!(
                "stopping {host}'s {APP_ID} server so the next connect starts {version}"
            ));
            println!(
                "    this ends that profile's sessions and terminals, from every app attached to it"
            );
            ssh(host)
                .arg(format!(
                    r#"b="$HOME/.hyprlayer/server/{version}/hyprlayer-server"; "$b" status >/dev/null 2>&1 || exit 0; "$b" stop >&2; i=0; while "$b" status >/dev/null 2>&1; do [ $i -ge 50 ] && {{ echo 'the server did not stop within 10s' >&2; exit 1; }}; sleep 0.2; i=$((i+1)); done"#
                ))
                .run()
                .with_context(|| format!("the server on {host} did not stop"))
        }
        false => {
            println!("    {host} already had these bytes; its server was left running");
            Ok(())
        }
    }
}

fn base64_of(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}
