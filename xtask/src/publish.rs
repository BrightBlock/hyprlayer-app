//! The publish's steps after the builds: the updater signatures, the website's manifest, the GitHub releases,
//! the website's deployment, and the cask, the formula and the AUR. Each leaves a target that is already
//! current alone, so a publish that stopped halfway is re-run as is.

use crate::cmd::{Cmd, dry_run};
use crate::config::{Config, env};
use crate::files;
use crate::git;
use crate::github;
use crate::macos::file_name;
use crate::names::Names;
use crate::preflight::{TAP_REPO, aur_ssh};
use crate::site;
use crate::ui;
use crate::version::{Asset, Version};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::{Path, PathBuf};

const SERVER_AUR: &str = "hyprlayer-server-bin";
const FORMULA_PATH: &str = "Formula/hyprlayer-server.rb";

/// Everything a publish knows about the release at HEAD.
pub struct Release {
    pub config: Config,
    pub names: Names,
    pub version: Version,
    pub tag: String,
    pub server_version: String,
    pub server_tag: String,
    pub ship_server: bool,
    pub website: String,
    pub out: PathBuf,
    pub work: PathBuf,
}

impl Release {
    pub fn tag_is_rc(&self) -> bool {
        self.version.is_rc()
    }

    fn asset(&self, kind: Asset) -> String {
        self.version.asset(kind, self.names.get("ASSET_PREFIX"))
    }

    pub fn dmg(&self) -> PathBuf {
        self.out.join("macos").join(self.asset(Asset::Dmg))
    }
    pub fn tarball(&self) -> PathBuf {
        self.out.join("macos").join(self.asset(Asset::AppTarball))
    }
    pub fn setup(&self) -> PathBuf {
        self.out.join("windows").join(self.asset(Asset::Setup))
    }
    pub fn deb(&self) -> PathBuf {
        self.out.join("linux").join(self.asset(Asset::Deb))
    }
    pub fn rpm(&self) -> PathBuf {
        self.out.join("linux").join(self.asset(Asset::Rpm))
    }
    pub fn server_bins(&self) -> [PathBuf; 3] {
        [
            self.out.join("macos/hyprlayer-server-aarch64-apple-darwin"),
            self.out
                .join("linux/hyprlayer-server-x86_64-unknown-linux-gnu"),
            self.out
                .join("windows/hyprlayer-server-x86_64-pc-windows-msvc.exe"),
        ]
    }
    fn aur_packages(&self) -> Vec<String> {
        // A stable release reaches both channels, so the rc package carries it too.
        let rc = self.names.get("AUR_RC").to_string();
        if self.tag_is_rc() {
            vec![rc]
        } else {
            vec![rc, self.names.get("AUR_STABLE").to_string()]
        }
    }
    fn manifest(&self) -> &'static str {
        if self.tag_is_rc() {
            "public/updates/rc.json"
        } else {
            "public/updates/latest.json"
        }
    }
    fn base(&self) -> String {
        format!(
            "https://github.com/{}/releases/download/{}",
            self.names.get("RELEASES_REPO"),
            self.tag
        )
    }
    fn server_base(&self) -> String {
        format!(
            "https://github.com/{}/releases/download/{}",
            self.names.get("RELEASES_REPO"),
            self.server_tag
        )
    }
    fn site(&self) -> PathBuf {
        self.work.join("site")
    }

    /// The published release assets, signatures included.
    pub fn assets(&self) -> Vec<PathBuf> {
        desktop_assets(self.version, self.names.get("ASSET_PREFIX"))
            .into_iter()
            .map(|(dir, name)| self.out.join(dir).join(name))
            .collect()
    }

    /// Fails unless every build left its files, and the AUR PKGBUILDs are for this deb.
    pub fn check_builds(&self) -> Result<()> {
        if dry_run() {
            return Ok(());
        }
        let missing: Vec<String> = [
            self.dmg(),
            self.tarball(),
            self.setup(),
            self.deb(),
            self.rpm(),
        ]
        .into_iter()
        .chain(self.server_bins())
        .filter(|f| std::fs::metadata(f).map(|m| m.len() == 0).unwrap_or(true))
        .map(|f| f.display().to_string())
        .collect();
        if !missing.is_empty() {
            bail!("the builds left no {}", missing.join(", "));
        }
        let deb_sha = files::sha256(&self.deb())?;
        self.aur_packages().iter().try_for_each(|pkg| {
            let pkgbuild =
                std::fs::read_to_string(self.out.join("linux/aur").join(pkg).join("PKGBUILD"))
                    .with_context(|| format!("the Linux build left no aur/{pkg}/PKGBUILD"))?;
            if !pkgbuild.contains(&deb_sha) {
                bail!("{pkg}'s PKGBUILD is not for {}", self.deb().display());
            }
            Ok(())
        })
    }
}

/// The desktop release's assets, each with the build dir it comes from: the five packages, then the updater
/// signatures of the two the updaters fetch.
fn desktop_assets(version: Version, prefix: &str) -> Vec<(&'static str, String)> {
    const PACKAGES: [(&str, Asset, bool); 5] = [
        ("macos", Asset::Dmg, false),
        ("macos", Asset::AppTarball, true),
        ("windows", Asset::Setup, true),
        ("linux", Asset::Deb, false),
        ("linux", Asset::Rpm, false),
    ];
    let packages = PACKAGES
        .iter()
        .map(|(dir, kind, _)| (*dir, version.asset(*kind, prefix)));
    let sigs = PACKAGES
        .iter()
        .filter(|(.., signed)| *signed)
        .map(|(dir, kind, _)| (*dir, format!("{}.sig", version.asset(*kind, prefix))));
    packages.chain(sigs).collect()
}

/// The file names a published release of `version` holds.
pub fn asset_names(version: Version, prefix: &str) -> Vec<String> {
    desktop_assets(version, prefix)
        .into_iter()
        .map(|(_, name)| name)
        .collect()
}

fn sig(file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.sig", file.display()))
}

pub fn updater_key_path(config_dir: &Path) -> PathBuf {
    env("HYPRLAYER_UPDATER_KEY_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| config_dir.join("hyprlayer_updater.key"))
}

/// The updater key's text, without the newline an editor adds: the file at HYPRLAYER_UPDATER_KEY_PATH
/// (default <config dir>/hyprlayer_updater.key), or HYPRLAYER_UPDATER_KEY, which holds the key or a path to it.
pub fn updater_key(config_dir: &Path) -> Result<String> {
    updater_key_text(config_dir).map(|k| k.trim().to_string())
}

fn updater_key_text(config_dir: &Path) -> Result<String> {
    match (
        env("HYPRLAYER_UPDATER_KEY_PATH"),
        env("HYPRLAYER_UPDATER_KEY"),
    ) {
        (None, Some(key)) if Path::new(&key).is_file() => Ok(std::fs::read_to_string(key)?),
        (None, Some(key)) => Ok(key),
        _ => {
            let path = updater_key_path(config_dir);
            std::fs::read_to_string(&path).with_context(|| {
                format!(
                    "no updater key at {} (move hyprlayer_updater.key into {}, or set HYPRLAYER_UPDATER_KEY_PATH)",
                    path.display(),
                    config_dir.display()
                )
            })
        }
    }
}

pub fn trusted_pubkey(root: &Path) -> Option<String> {
    std::fs::read_to_string(root.join("crates/hyprlayer-client/src/update/mod.rs"))
        .ok()?
        .lines()
        .find_map(|l| {
            l.strip_prefix("pub const PUBKEY: &str = \"")
                .and_then(|r| r.strip_suffix("\";"))
                .map(str::to_string)
        })
}

/// The minisign key id in a base64 minisign file: the apps' public key, or a signature.
pub fn key_id(base64_file: &str) -> Option<String> {
    let text = String::from_utf8(base64_decode(base64_file.trim())?).ok()?;
    let payload = base64_decode(text.lines().nth(1)?.trim())?;
    Some(
        payload
            .get(2..10)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()
}

/// Minisigns `file` over its BLAKE2b-512 hash and base64-encodes the minisign signature text.
/// `key` is the base64-encoded minisign secret key file's text.
pub fn minisign(key: &str, password: &str, file: &Path) -> Result<String> {
    use base64::Engine as _;
    let text = base64_decode(key.trim())
        .and_then(|b| String::from_utf8(b).ok())
        .context("the updater key is not base64 of a minisign secret key")?;
    let secret = minisign::SecretKeyBox::from_string(&text)
        .and_then(|b| b.into_secret_key(Some(password.to_string())))
        .map_err(|e| {
            anyhow::anyhow!("the updater key: {e} (check HYPRLAYER_UPDATER_KEY_PASSWORD)")
        })?;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let trusted = format!("timestamp:{seconds}\tfile:{}", file_name(file));
    let data = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    let signature = minisign::sign(
        None,
        &secret,
        std::io::BufReader::new(data),
        Some(&trusted),
        Some("signature from hyprlayer release key"),
    )
    .map_err(|e| anyhow::anyhow!("signing {}: {e}", file.display()))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(signature.to_string()))
}

/// Minisigns the updater tarball and the setup exe. A signature is kept beside its file, keyed by the file and
/// the key, so a re-run republishes the same one. Stops unless the key is the one the apps trust.
pub fn sign_updater(release: &Release) -> Result<(String, String)> {
    if dry_run() {
        [release.tarball(), release.setup()].iter().for_each(|f| {
            println!(
                "  \x1b[2mwould minisign {} with the updater key\x1b[0m",
                f.display()
            );
        });
        return Ok(("<signature>".into(), "<signature>".into()));
    }
    let key = updater_key(&release.config.dir)?;
    let password = env("HYPRLAYER_UPDATER_KEY_PASSWORD").unwrap_or_default();
    let sign = |file: &Path| -> Result<String> {
        let source = format!(
            "{} {}",
            files::sha256(file)?,
            files::sha256_text(&format!("{key}\n"))
        );
        let sig_file = sig(file);
        let source_file = PathBuf::from(format!("{}.source", sig_file.display()));
        if !sig_file.exists() || files::read(&source_file).as_deref() != Some(source.as_str()) {
            let _ = std::fs::remove_file(&sig_file);
            files::write(&sig_file, &minisign(&key, &password, file)?)?;
            files::write(&source_file, &source)?;
        }
        files::read(&sig_file).with_context(|| format!("signing made no {}", sig_file.display()))
    };
    let tarball = sign(&release.tarball())?;
    let setup = sign(&release.setup())?;
    let trusted = trusted_pubkey(&release.config.root).and_then(|k| key_id(&k));
    if trusted.is_none() || key_id(&tarball) != trusted || key_id(&setup) != trusted {
        bail!(
            "the updater key is not the one the apps trust, so none of them would install this: check HYPRLAYER_UPDATER_KEY(_PATH)"
        );
    }
    Ok((tarball, setup))
}

fn clone_site(release: &Release) -> Result<()> {
    site::clone(&release.website, &release.site(), false)
}

/// Refuses a retracted version before anything builds, from a clone of its own.
pub fn refuse_retracted(release: &Release) -> Result<()> {
    if dry_run() {
        return Ok(());
    }
    let dir = release.work.join("retracted-check");
    site::clone(&release.website, &dir, false)?;
    site::refuse_retracted(&dir, &release.version.to_string())
}

/// Writes the manifest and the changelog into a fresh clone of the website; nothing is pushed. Building it is
/// the site host's job.
/// Returns whether the website changed.
pub fn prepare_site(release: &Release, sigs: &(String, String)) -> Result<bool> {
    clone_site(release)?;
    let site_dir = release.site();
    let manifest = site_dir.join(release.manifest());
    let version = release.version.to_string();
    if dry_run() {
        println!(
            "  \x1b[2mwould write {} for {version}, and its changelog.json{}, then commit\x1b[0m",
            release.manifest(),
            if release.tag_is_rc() {
                ""
            } else {
                ", and render its card when its entry has a headline"
            }
        );
        return Ok(true);
    }
    // Again: it may have been retracted while the builds ran.
    site::refuse_retracted(&site_dir, &version)?;
    let mut pub_date = files::utc_now();
    if manifest.exists() {
        let live = site::read_json(&manifest)?;
        let live_version: Version = live["version"]
            .as_str()
            .unwrap_or_default()
            .parse()
            .with_context(|| {
                format!("the live {} serves no x.y.z[-rc.N[.M]]", release.manifest())
            })?;
        match live_version.cmp(&release.version) {
            std::cmp::Ordering::Greater => bail!(
                "the live {} serves {live_version}, above {version}: a manifest never goes down",
                release.manifest()
            ),
            // A re-run keeps the first publish's date, so it changes nothing.
            std::cmp::Ordering::Equal => {
                pub_date = live["pub_date"].as_str().unwrap_or_default().to_string()
            }
            std::cmp::Ordering::Less => {}
        }
    }
    let changelog = site::read_json(&release.config.root.join("changelog.json"))?;
    let entry = changelog["versions"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .find(|e| e["version"].as_str() == Some(version.as_str()))
        })
        .with_context(|| format!("changelog.json has no entry for {version}"))?;
    let bullets: Vec<String> = entry["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str())
        .filter(|n| !n.is_empty())
        .map(|n| format!("- {n}"))
        .collect();
    let notes: Vec<String> = [
        entry["summary"].as_str().unwrap_or_default().to_string(),
        bullets.join("\n"),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect();
    let base = release.base();
    // 0.9.x installs reading latest.json reject a manifest if any platform lacks a signature string;
    // the Linux keys are read for the notice and never self-installed.
    let body = json!({
        "version": version,
        "notes": notes.join("\n\n"),
        "pub_date": pub_date,
        "platforms": {
            "darwin-aarch64": { "signature": sigs.0, "url": format!("{base}/{}", file_name(&release.tarball())) },
            "windows-x86_64": { "signature": sigs.1, "url": format!("{base}/{}", file_name(&release.setup())) },
            "linux-x86_64-deb": { "signature": "", "url": format!("{base}/{}", file_name(&release.deb())) },
            "linux-x86_64-rpm": { "signature": "", "url": format!("{base}/{}", file_name(&release.rpm())) },
        },
    });
    site::write_json(&manifest, &body)?;
    site::write_changelog(&release.config.root.join("changelog.json"), &site_dir)?;
    let line = |key: &str| entry[key].as_str().map(str::trim).unwrap_or_default();
    match (release.tag_is_rc(), line("headline")) {
        (true, _) => {}
        (false, "") => ui::warn(format!(
            "changelog.json's {version} entry has no headline: its page previews with the default image"
        )),
        (false, headline) => site::release_card(&site_dir, &version, headline, line("accent")),
    }
    let manifest_name = release.manifest().rsplit('/').next().unwrap_or_default();
    let changed = commit(
        &site_dir,
        &format!("hyprlayer: {manifest_name} → {version}, and the changelog"),
    )?;
    Ok(changed)
}

/// Commits what changed in `dir`; false when nothing did.
fn commit(dir: &Path, message: &str) -> Result<bool> {
    if dry_run() {
        println!(
            "  \x1b[2mwould commit in {}: {message}\x1b[0m",
            dir.display()
        );
        return Ok(true);
    }
    Cmd::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "-A"])
        .read()?;
    if Cmd::new("git")
        .arg("-C")
        .arg(dir)
        .args(["diff", "--cached", "--quiet"])
        .status()
    {
        ui::ok(format!("{} is already current", file_name(dir)));
        return Ok(false);
    }
    author(Cmd::new("git").arg("-C").arg(dir))
        .args(["commit", "-q", "-m", message])
        .read()?;
    Ok(true)
}

/// HYPRLAYER_RELEASE_AUTHOR_NAME/EMAIL when set; git's own identity otherwise.
fn author(cmd: Cmd) -> Cmd {
    let cmd = match env("HYPRLAYER_RELEASE_AUTHOR_NAME") {
        Some(name) => cmd.arg("-c").arg(format!("user.name={name}")),
        None => cmd,
    };
    match env("HYPRLAYER_RELEASE_AUTHOR_EMAIL") {
        Some(email) => cmd.arg("-c").arg(format!("user.email={email}")),
        None => cmd,
    }
}

fn commit_push(dir: &Path, message: &str, branch: &str) -> Result<()> {
    if commit(dir, message)? {
        Cmd::new("git")
            .arg("-C")
            .arg(dir)
            .args(["push", "-q", "origin", branch])
            .run()?;
    }
    Ok(())
}

/// Pushes the release commit to main and its tags, all or nothing (`--atomic`), after checking main again:
/// the builds take an hour, and main may have moved meanwhile. Once the commit is on main, only the tags go.
fn push_release(release: &Release) -> Result<()> {
    let root = &release.config.root;
    git::git(root)
        .args(["fetch", "-q", "origin", "main"])
        .timeout(120)
        .run_always()?;
    // A dry run has no release commit yet: it would be HEAD, off main.
    let (commit, on_main) = match git::commit_of(root, &format!("refs/tags/{}", release.tag)) {
        Some(commit) => {
            let on_main = git::is_ancestor(root, &commit, "origin/main");
            (commit, on_main)
        }
        None => ("HEAD".to_string(), false),
    };
    if !on_main && !git::is_ancestor(root, "origin/main", &commit) {
        bail!(
            "main moved since {} was cut, so the release commit cannot be pushed: nothing was pushed. \
             `cargo xtask release discard` drops the cut (the changelog entry stays); then pull and cut again",
            release.tag
        );
    }
    let refs: Vec<String> = (!on_main)
        .then(|| format!("{commit}:refs/heads/main"))
        .into_iter()
        .chain(std::iter::once(format!("refs/tags/{}", release.tag)))
        .chain(
            release
                .ship_server
                .then(|| format!("refs/tags/{}", release.server_tag)),
        )
        .collect();
    git::git(root)
        .args(["push", "--atomic", "origin"])
        .args(&refs)
        .run()
}

/// Pushes main and the tags, makes the GitHub releases, and checks every asset URL.
pub fn publish_github(release: &Release) -> Result<()> {
    let root = &release.config.root;
    let repo = release.names.get("RELEASES_REPO");
    push_release(release)?;

    let assets = release.assets();
    let notes = release.work.join("release-notes.md");
    // What the kept build is, not what this run's variables say: a resume may hold an older build.
    let signed = if dry_run() {
        matches!(
            crate::legs::windows_signing(),
            crate::legs::WindowsSigning::Signed { .. }
        )
    } else {
        crate::legs::built_signed(&release.out.join("windows"))
    };
    if dry_run() {
        println!(
            "  \x1b[2mwould write the release notes from changelog.json (windows signed: {signed})\x1b[0m"
        );
    } else {
        let body = crate::notes::render(
            root,
            &release.names,
            &release.version.to_string(),
            signed,
            &assets,
        )?;
        files::write(&notes, &format!("{body}\n"))?;
    }
    let flags: &[&str] = if release.tag_is_rc() {
        &["--title", &release.tag, "--prerelease", "--latest=false"]
    } else {
        &["--title", &release.tag, "--latest"]
    };
    github::release(repo, &release.tag, &notes, flags, &assets)?;

    if release.ship_server {
        let sums = release.work.join("hyprlayer-server-sha256sums.txt");
        if !dry_run() {
            let lines: Result<Vec<String>> = release
                .server_bins()
                .iter()
                .map(|b| Ok(format!("{}  {}", files::sha256(b)?, file_name(b))))
                .collect();
            files::write(&sums, &format!("{}\n", lines?.join("\n")))?;
            let product = release.names.get("PRODUCT_NAME");
            files::write(
                &release.work.join("server-release-notes.md"),
                &format!(
                    "hyprlayer-server {}, first shipped with {product} {}. {product} installs it on remote hosts itself; these binaries are for headless and packaged installs.\n",
                    release.server_version, release.tag
                ),
            )?;
        }
        let title = format!("hyprlayer-server {}", release.server_version);
        let server_assets: Vec<PathBuf> = release.server_bins().into_iter().chain([sums]).collect();
        github::release(
            repo,
            &release.server_tag,
            &release.work.join("server-release-notes.md"),
            &["--latest=false", "--title", &title],
            &server_assets,
        )?;
    }

    ui::say("checking the published assets");
    let base = release.base();
    let urls: Vec<String> = assets
        .iter()
        .map(|a| format!("{base}/{}", file_name(a)))
        .chain(
            release
                .ship_server
                .then(|| format!("{}/hyprlayer-server-sha256sums.txt", release.server_base())),
        )
        .collect();
    urls.iter().try_for_each(|url| {
        if dry_run() {
            println!("  \x1b[2mwould check {url}\x1b[0m");
            return Ok(());
        }
        Cmd::new("curl")
            .args(["-fsI", "-L", "--max-time", "30", url])
            .read()
            .map(drop)
            .with_context(|| format!("not reachable: {url}"))
    })
}

/// Pushes the website when it changed, then waits until the live manifest serves the pushed file.
pub fn deploy_site(release: &Release, changed: bool) -> Result<()> {
    let site_dir = release.site();
    if changed {
        Cmd::new("git")
            .arg("-C")
            .arg(&site_dir)
            .args(["push", "-q", "origin", "HEAD"])
            .run()
            .context("the website push failed (it may have moved since it was cloned): cargo xtask release resume")?;
    }
    let url = format!(
        "{}{}",
        site::update_base(&release.config.root)?,
        release.manifest().rsplit('/').next().unwrap_or_default()
    );
    site::wait_live(&url, &site_dir.join(release.manifest()))
}

/// The server's published sums: never this build's bytes, so a stable release whose server first shipped in
/// an rc points at the rc's binaries.
fn published_sums(release: &Release) -> Result<String> {
    if dry_run() {
        return Ok(String::new());
    }
    Cmd::new("curl")
        .args([
            "-fsSL",
            &format!("{}/hyprlayer-server-sha256sums.txt", release.server_base()),
        ])
        .read()
}

fn sum_of<'a>(sums: &'a str, name: &str) -> Option<&'a str> {
    sums.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let (sum, file) = (parts.next()?, parts.next()?);
        (file == name).then_some(sum)
    })
}

fn checkout(release: &Release, name: &str, url_or_repo: &str, aur: bool) -> Result<PathBuf> {
    let dir = release.work.join(name);
    let _ = std::fs::remove_dir_all(&dir);
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if aur {
        Cmd::new("git")
            .args(["clone", "-q", url_or_repo])
            .arg(&dir)
            .run()?;
        Cmd::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["checkout", "-q", "-B", "master"])
            .run()?;
    } else {
        Cmd::new("gh")
            .args(["repo", "clone", url_or_repo])
            .arg(&dir)
            .args(["--", "-q", "--depth", "1"])
            .run()?;
    }
    Ok(dir)
}

/// The AUR's `# Maintainer:` line, from HYPRLAYER_AUR_MAINTAINER; none without it.
fn with_maintainer(pkgbuild: &str) -> String {
    match env("HYPRLAYER_AUR_MAINTAINER") {
        Some(who) => format!("# Maintainer: {who}\n{pkgbuild}"),
        None => pkgbuild.to_string(),
    }
}

fn newer(a: &str, b: Option<&str>) -> bool {
    match (
        a.parse::<Version>(),
        b.and_then(|b| b.parse::<Version>().ok()),
    ) {
        (Ok(a), Some(b)) => a > b,
        _ => true,
    }
}

fn line_value(text: &str, prefix: &str, suffix: &str) -> Option<String> {
    text.lines().find_map(|l| {
        l.strip_prefix(prefix)
            .and_then(|r| r.strip_suffix(suffix))
            .map(str::to_string)
    })
}

/// The cask and, when its server is newer, the formula and the server's AUR package (stable only), then the
/// desktop's AUR packages.
pub fn publish_packages(release: &Release) -> Result<()> {
    let root = &release.config.root;
    let aur = |pkg: &str| format!("ssh://{}/{pkg}.git", aur_ssh());
    if release.tag_is_rc() {
        ui::say(format!(
            "no cask, formula or {SERVER_AUR} move for a release candidate"
        ));
    } else {
        let sums = published_sums(release)?;
        let mac_sha = sum_of(&sums, "hyprlayer-server-aarch64-apple-darwin").map(str::to_string);
        let linux_sha =
            sum_of(&sums, "hyprlayer-server-x86_64-unknown-linux-gnu").map(str::to_string);
        if !dry_run() && (mac_sha.is_none() || linux_sha.is_none()) {
            bail!(
                "{}'s sums lack the macOS or Linux server",
                release.server_tag
            );
        }

        ui::say(format!("Homebrew tap {TAP_REPO}"));
        let tap = checkout(release, "tap", TAP_REPO, false)?;
        let version = release.version.to_string();
        let cask_name = format!("Casks/{}.rb", release.names.get("CASK"));
        if dry_run() {
            println!("  \x1b[2mwould render {cask_name} for {version}\x1b[0m");
        } else {
            let dmg_sha = files::sha256(&release.dmg())?;
            let cask = release.names.render(
                &root.join("packaging/desktop/homebrew/hyprlayer-desktop.rb"),
                &[("VERSION", &version), ("SHA256", &dmg_sha)],
            )?;
            files::write(&tap.join(&cask_name), &format!("{cask}\n"))?;
            ruby_check(&tap.join(&cask_name))?;
        }
        commit_push(
            &tap,
            &format!("{} {version}", release.names.get("CASK")),
            "HEAD",
        )?;

        let formula_version = std::fs::read_to_string(tap.join(FORMULA_PATH))
            .ok()
            .and_then(|f| line_value(&f, "  version \"", "\""));
        match (&mac_sha, &linux_sha) {
            (Some(mac), Some(linux))
                if newer(&release.server_version, formula_version.as_deref()) =>
            {
                ui::say(format!(
                    "formula hyprlayer-server {} → {}",
                    formula_version.as_deref().unwrap_or("(none)"),
                    release.server_version
                ));
                let template =
                    std::fs::read_to_string(root.join("packaging/homebrew/hyprlayer-server.rb"))?;
                // @PLIST@ takes the launchd plist indented into the formula's heredoc; @BIN@ is the formula's own.
                let plist: String = std::fs::read_to_string(
                    root.join("packaging/launchd/ai.brightblock.hyprlayer.server.plist"),
                )?
                .lines()
                .map(|l| {
                    if l.trim().is_empty() {
                        String::new()
                    } else {
                        format!("    {l}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
                let formula = template
                    .replace("@VERSION@", &release.server_version)
                    .replace("@SHA256_MACOS_ARM64@", mac)
                    .replace("@SHA256_LINUX_X86_64@", linux)
                    .replace("@PLIST@", plist.trim_end());
                if [
                    "@VERSION@",
                    "@SHA256_MACOS_ARM64@",
                    "@SHA256_LINUX_X86_64@",
                    "@PLIST@",
                ]
                .iter()
                .any(|p| formula.contains(p))
                {
                    bail!("the formula kept a placeholder");
                }
                files::write(
                    &tap.join(FORMULA_PATH),
                    &format!("{}\n", formula.trim_end()),
                )?;
                ruby_check(&tap.join(FORMULA_PATH))?;
                commit_push(
                    &tap,
                    &format!("hyprlayer-server {}", release.server_version),
                    "HEAD",
                )?;
            }
            _ => ui::say(format!(
                "formula hyprlayer-server stays at {}",
                formula_version.as_deref().unwrap_or("(none)")
            )),
        }

        let dir = checkout(
            release,
            &format!("aur/{SERVER_AUR}"),
            &aur(SERVER_AUR),
            true,
        )?;
        let aur_version = std::fs::read_to_string(dir.join("PKGBUILD"))
            .ok()
            .and_then(|p| line_value(&p, "pkgver=", ""));
        match &linux_sha {
            Some(linux) if newer(&release.server_version, aur_version.as_deref()) => {
                ui::say(format!(
                    "AUR {SERVER_AUR} {} → {}",
                    aur_version.as_deref().unwrap_or("(none)"),
                    release.server_version
                ));
                let unit = root.join("packaging/systemd/hyprlayer-server.service");
                let pkgbuild =
                    std::fs::read_to_string(root.join("packaging/aur/PKGBUILD-server.in"))?
                        .replace("@VERSION@", &release.server_version)
                        .replace("@SHA256_SERVER@", linux)
                        .replace("@SHA256_UNIT@", &files::sha256(&unit)?);
                files::write(&dir.join("PKGBUILD"), &with_maintainer(&pkgbuild))?;
                std::fs::copy(&unit, dir.join("hyprlayer-server.service"))?;
                srcinfo(root, &dir)?;
                commit_push(
                    &dir,
                    &format!("{SERVER_AUR} {}", release.server_version),
                    "master",
                )?;
            }
            _ => ui::say(format!(
                "AUR {SERVER_AUR} stays at {}",
                aur_version.as_deref().unwrap_or("(none)")
            )),
        }
    }

    release.aur_packages().iter().try_for_each(|pkg| {
        ui::say(format!("AUR {pkg}"));
        let dir = checkout(release, &format!("aur/{pkg}"), &aur(pkg), true)?;
        if dry_run() {
            println!("  \x1b[2mwould replace {pkg}'s files with the Linux build's PKGBUILD and .SRCINFO\x1b[0m");
        } else {
            Cmd::new("git").arg("-C").arg(&dir).args(["rm", "-rqf", "--ignore-unmatch", "."]).read()?;
            let built = release.out.join("linux/aur").join(pkg);
            files::write(&dir.join("PKGBUILD"), &with_maintainer(&std::fs::read_to_string(built.join("PKGBUILD"))?))?;
            std::fs::copy(built.join(".SRCINFO"), dir.join(".SRCINFO"))?;
        }
        commit_push(&dir, &format!("{pkg} {}", release.version.pkgver()), "master")
    })
}

fn ruby_check(file: &Path) -> Result<()> {
    if crate::cmd::have("ruby") {
        Cmd::new("ruby")
            .arg("-c")
            .arg(file)
            .read()
            .with_context(|| format!("{} is not valid Ruby", file.display()))?;
    }
    Ok(())
}

/// Renders .SRCINFO beside a PKGBUILD with Arch's makepkg, in its two-second amd64 container.
fn srcinfo(root: &Path, dir: &Path) -> Result<()> {
    Cmd::new("docker")
        .args([
            "build",
            "--quiet",
            "--platform",
            "linux/amd64",
            "--tag",
            "hyprlayer-builder/aur",
        ])
        .arg(root.join("scripts/builders/aur"))
        .run()?;
    Cmd::new("docker")
        .args([
            "run",
            "--rm",
            "--init",
            "--platform",
            "linux/amd64",
            "--volume",
        ])
        .arg(format!("{}:/pkg", dir.display()))
        .args(["hyprlayer-builder/aur", "/pkg"])
        .run()
}
