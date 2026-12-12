//! The website side of a publish or retract: its manifests, its changelog, its build and its deployment.

use crate::cmd::{dry_run, Cmd};
use crate::config::env;
use crate::files;
use crate::ui;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::Path;

/// Where the apps read the manifests from, so a check of the live site asks the same address.
pub fn update_base(root: &Path) -> Result<String> {
    let text = std::fs::read_to_string(root.join("crates/hyprlayer-client/src/update/mod.rs"))?;
    text.lines()
        .find_map(|l| {
            l.strip_prefix("pub const DEFAULT_BASE: &str = \"")
                .and_then(|r| r.strip_suffix("\";"))
        })
        .filter(|base| base.starts_with("https://"))
        .map(str::to_string)
        .context("no https DEFAULT_BASE in crates/hyprlayer-client/src/update/mod.rs")
}

pub fn read_json(path: &Path) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))
}

pub fn write_json(path: &Path, value: &Value) -> Result<()> {
    files::write(path, &format!("{}\n", serde_json::to_string_pretty(value)?))
}

/// The version a manifest file serves, or None when it holds none.
pub fn manifest_version(path: &Path) -> Option<String> {
    read_json(path)
        .ok()?
        .get("version")?
        .as_str()
        .map(str::to_string)
}

/// The versions `cargo xtask retract` has taken back.
pub fn retracted(site: &Path) -> Result<Vec<String>> {
    let file = site.join("public/updates/retracted.json");
    if !file.exists() {
        return Ok(Vec::new());
    }
    Ok(read_json(&file)?
        .as_array()
        .context("updates/retracted.json is not a list")?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect())
}

pub fn refuse_retracted(site: &Path, version: &str) -> Result<()> {
    if retracted(site)?.iter().any(|v| v == version) {
        bail!("{version} was retracted: cut a new version instead");
    }
    Ok(())
}

/// Publishes the changelog, without the retracted releases.
pub fn write_changelog(changelog: &Path, site: &Path) -> Result<()> {
    let gone = retracted(site)?;
    let mut log = read_json(changelog)?;
    if let Some(versions) = log.get_mut("versions").and_then(Value::as_array_mut) {
        versions.retain(|e| {
            !e["version"]
                .as_str()
                .is_some_and(|v| gone.iter().any(|g| g == v))
        });
    }
    write_json(&site.join("public/updates/changelog.json"), &log)
}

/// Builds the clone's HEAD as the host will, before it is pushed, in a cache dir that keeps node_modules.
pub fn build(site: &Path, cache: &Path) -> Result<()> {
    if dry_run() {
        println!("  \x1b[2mwould build the website (npm ci when its lockfile changed, npm run build)\x1b[0m");
        return Ok(());
    }
    let dir = cache.join("site");
    std::fs::create_dir_all(&dir)?;
    std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            !matches!(
                p.file_name().and_then(|n| n.to_str()),
                Some("node_modules" | ".installed")
            )
        })
        .try_for_each(|p| {
            if p.is_dir() {
                std::fs::remove_dir_all(p)
            } else {
                std::fs::remove_file(p)
            }
        })?;
    let archive = cache.join("site.tar");
    Cmd::new("git")
        .arg("-C")
        .arg(site)
        .args(["archive", "-o"])
        .arg(&archive)
        .arg("HEAD")
        .read()?;
    Cmd::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&dir)
        .read()?;
    let _ = std::fs::remove_file(&archive);
    let lock = Cmd::new("git")
        .arg("-C")
        .arg(site)
        .args(["rev-parse", "-q", "--verify", "HEAD:package-lock.json"])
        .read()
        .context("the website has no package-lock.json")?;
    let node = Cmd::new("node").arg("-v").read()?;
    let stamp = format!("{lock} {node} {}", std::env::consts::OS);
    let log = dir.join("build.log");
    let logged = |cmd: Cmd, what: &str| -> Result<()> {
        cmd.read_tail(30).map(drop).map_err(|e| {
            let _ = files::write(&log, &format!("{e:#}"));
            anyhow::anyhow!("{what} failed, so the website was not pushed: {e:#}")
        })
    };
    if !dir.join("node_modules").is_dir()
        || files::read(&dir.join(".installed")).as_deref() != Some(stamp.as_str())
    {
        ui::say("installing the website's dependencies");
        let _ = std::fs::remove_file(dir.join(".installed"));
        logged(
            Cmd::new("npm")
                .args(["ci", "--no-audit", "--no-fund"])
                .dir(&dir),
            "npm ci",
        )?;
        files::write(&dir.join(".installed"), &stamp)?;
    }
    ui::say("building the website");
    logged(
        Cmd::new("npm")
            .args(["run", "build"])
            .dir(&dir)
            .env("ASTRO_TELEMETRY_DISABLED", "1"),
        "the website build",
    )?;
    ui::ok("the website builds");
    Ok(())
}

/// Until `url` serves `file` byte for byte (or, with no such file, answers 404). The version alone would
/// pass an older copy of the same release. HYPRLAYER_DEPLOY_TIMEOUT is in seconds.
pub fn wait_live(url: &str, file: &Path) -> Result<()> {
    if dry_run() {
        println!("  \x1b[2mwould wait for {url} to serve the pushed manifest\x1b[0m");
        return Ok(());
    }
    let timeout: u64 = env("HYPRLAYER_DEPLOY_TIMEOUT")
        .and_then(|t| t.parse().ok())
        .unwrap_or(300);
    let poll: u64 = env("HYPRLAYER_DEPLOY_POLL")
        .and_then(|t| t.parse().ok())
        .unwrap_or(10);
    let want = if file.exists() {
        manifest_version(file).unwrap_or_default()
    } else {
        "no manifest".into()
    };
    let wanted = std::fs::read(file).ok();
    let served = std::env::temp_dir().join(format!("hl-served-{}", std::process::id()));
    ui::say(format!("waiting for {url} to serve {want}"));
    let start = std::time::Instant::now();
    loop {
        let _ = std::fs::remove_file(&served);
        let code = Cmd::new("curl")
            .args(["-sSL", "--max-time", "20", "-o"])
            .arg(&served)
            .args(["-w", "%{http_code}", "-H", "Cache-Control: no-cache", url])
            .read()
            .unwrap_or_else(|_| "failed".into());
        let body = std::fs::read(&served).ok();
        let live = match &wanted {
            Some(bytes) => (code == "200" || code == "000") && body.as_ref() == Some(bytes),
            None => code == "404",
        };
        if live {
            let _ = std::fs::remove_file(&served);
            ui::ok(format!("{url} serves {want}"));
            return Ok(());
        }
        if start.elapsed().as_secs() >= timeout {
            let got = match code.as_str() {
                "200" | "000" => {
                    manifest_version(&served).unwrap_or_else(|| "nothing readable".into())
                }
                _ => format!("HTTP {code}"),
            };
            let _ = std::fs::remove_file(&served);
            bail!("the website didn't deploy: check its host. After {timeout}s {url} serves {got}, not {want}");
        }
        std::thread::sleep(std::time::Duration::from_secs(poll));
    }
}

/// A clone of the website repo, shallow unless `full` (a retract reads its history).
pub fn clone(repo: &str, dir: &Path, full: bool) -> Result<()> {
    let _ = std::fs::remove_dir_all(dir);
    let cmd = Cmd::new("gh")
        .args(["repo", "clone", repo])
        .arg(dir)
        .args(["--", "-q"]);
    let cmd = if full {
        cmd
    } else {
        cmd.args(["--depth", "1"])
    };
    cmd.run()
}
