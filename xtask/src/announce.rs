//! `cargo xtask announce <version>`: posts a stable release to the Discord #announcements channel through its
//! webhook, once the website serves the release's page and its link-preview image, so Discord's embed shows the
//! card. The publish runs it last; it can be run again alone. A version is posted once: the message id is kept
//! under `${XDG_STATE_HOME:-~/.local/state}/hyprlayer-release/announced/<version>`. Whatever stops a post, the
//! text is printed to paste by hand. The webhook URL is a secret: it goes to curl on stdin, never in argv or
//! output.

use crate::cmd::{Cmd, dry_run};
use crate::config::{env, home};
use crate::files;
use crate::site;
use crate::ui;
use crate::version::Version;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const SITE: &str = "https://hyprlayer.dev";
pub const WEBHOOK_VAR: &str = "HYPRLAYER_DISCORD_WEBHOOK_URL";

pub fn page_url(version: &Version) -> String {
    format!("{SITE}/releases/{version}")
}

/// The post's text: the release, its summary and its page, whose preview Discord shows below it.
pub fn message(root: &Path, version: &Version) -> Result<String> {
    let changelog = site::read_json(&root.join("changelog.json"))?;
    let summary = changelog["versions"]
        .as_array()
        .and_then(|vs| {
            vs.iter()
                .find(|e| e["version"].as_str() == Some(version.to_string().as_str()))
        })
        .and_then(|e| e["summary"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("changelog.json has no summary for {version}"))?;
    Ok(format!(
        "Hyprlayer {version} has been released!\n\n{summary}\n\n{}",
        page_url(version)
    ))
}

fn record(version: &Version) -> PathBuf {
    env("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"))
        .join("hyprlayer-release/announced")
        .join(version.to_string())
}

/// Announces `version`, or says why it did not and prints the text to post by hand.
pub fn run(root: &Path, work: &Path, version: &Version) -> Result<()> {
    if version.is_rc() {
        bail!("{version} is a release candidate: only stable releases are announced");
    }
    let message = message(root, version)?;
    let kept = record(version);
    if let Some(id) = files::read(&kept) {
        ui::ok(format!(
            "{version} was announced already (Discord message {id}; {} records it)",
            kept.display()
        ));
        return Ok(());
    }
    if dry_run() {
        println!(
            "  \x1b[2mwould wait for {} and its preview image, then post to Discord:\x1b[0m",
            page_url(version)
        );
        println!("{message}");
        return Ok(());
    }
    let posted = env(WEBHOOK_VAR)
        .with_context(|| {
            format!("no {WEBHOOK_VAR} in the environment or release.env (`cargo xtask help`)")
        })
        .and_then(|webhook| {
            wait_page(version)?;
            post(&webhook, &message, work)
        });
    match posted {
        Ok(id) => {
            files::write(&kept, &format!("{id}\n"))?;
            ui::ok(format!("announced {version} on Discord (message {id})"));
            Ok(())
        }
        Err(e) => {
            ui::warn(format!(
                "{version} was not announced: post this in #announcements by hand, then record it with \
                 `echo <message id> > {}`",
                kept.display()
            ));
            println!("{message}");
            Err(e)
        }
    }
}

fn poll_settings() -> (u64, u64) {
    let read = |name: &str, default: u64| env(name).and_then(|t| t.parse().ok()).unwrap_or(default);
    (
        read("HYPRLAYER_DEPLOY_TIMEOUT", 300),
        read("HYPRLAYER_DEPLOY_POLL", 10),
    )
}

/// The status and body `url` answers with, uncached.
fn fetch(url: &str) -> (String, String) {
    Cmd::new("curl")
        .args(["-sSL", "--max-time", "20", "-H", "Cache-Control: no-cache"])
        .args(["-w", "\n%{http_code}", url])
        .read()
        .ok()
        .and_then(|out| {
            out.rsplit_once('\n')
                .map(|(body, code)| (code.to_string(), body.to_string()))
        })
        .unwrap_or_else(|| ("failed".into(), String::new()))
}

/// The page's `og:image`, the picture Discord's embed shows.
fn og_image(html: &str) -> Option<String> {
    regex::Regex::new(r#"<meta[^>]*property="og:image"[^>]*content="([^"]+)""#)
        .expect("a valid pattern")
        .captures(html)
        .map(|c| c[1].to_string())
}

/// Until the release's page and the image it previews with both answer 200, as wait_live waits on a manifest.
fn wait_page(version: &Version) -> Result<()> {
    let (timeout, poll) = poll_settings();
    let url = page_url(version);
    ui::say(format!("waiting for {url} and its preview image"));
    let start = std::time::Instant::now();
    loop {
        let (code, html) = fetch(&url);
        let image = (code == "200").then(|| og_image(&html)).flatten();
        let image_live = image.as_deref().is_some_and(|i| fetch(i).0 == "200");
        match (image, image_live) {
            (Some(image), true) => {
                ui::ok(format!("{url} serves its page, previewed with {image}"));
                return Ok(());
            }
            _ if start.elapsed().as_secs() >= timeout => bail!(
                "after {timeout}s {url} answers HTTP {code}{}",
                match code.as_str() {
                    "200" => ", without a preview image that loads",
                    _ => "",
                }
            ),
            _ => std::thread::sleep(std::time::Duration::from_secs(poll)),
        }
    }
}

/// curl's `--config` quoting.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Posts `message` and returns its message id. The webhook keeps its own name and avatar; no one is pinged.
fn post(webhook: &str, message: &str, work: &Path) -> Result<String> {
    if !webhook.starts_with("https://") {
        bail!("{WEBHOOK_VAR} is not an https:// URL");
    }
    let url = match webhook.contains('?') {
        true => format!("{webhook}&wait=true"),
        false => format!("{webhook}?wait=true"),
    };
    let payload = work.join("discord-announcement.json");
    files::write(
        &payload,
        &json!({ "content": message, "allowed_mentions": { "parse": [] } }).to_string(),
    )?;
    let out = Cmd::new("curl")
        .args(["-sS", "--max-time", "30", "-X", "POST"])
        .args(["-H", "Content-Type: application/json", "--data-binary"])
        .arg(format!("@{}", payload.display()))
        .args(["-w", "\n%{http_code}", "--config", "-"])
        .stdin(format!("url = {}\n", quoted(&url)))
        .secret(webhook)
        .read()
        .context("posting to the Discord webhook")?;
    let (body, code) = out.rsplit_once('\n').unwrap_or(("", out.as_str()));
    let reply: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    match (code, reply["id"].as_str()) {
        ("200", Some(id)) => Ok(id.to_string()),
        _ => bail!(
            "Discord answered HTTP {code}: {}",
            reply["message"]
                .as_str()
                .unwrap_or("no message id in its reply")
        ),
    }
}
