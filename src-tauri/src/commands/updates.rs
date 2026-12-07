//! This app's own updates. Stable reads `tauri.conf.json`'s endpoint; Dev (`rc`) also reads
//! `rc.json`, which carries the GPUI client's pre-releases, and takes the greater of the two. The
//! channel file is the GPUI client's, so the choice carries over when it replaces this app.
//!
//! `HYPRLAYER_UPDATE_BASE` points both manifests and the changelog at a staging server, in
//! release builds too, so a shipped build's upgrade path can be tested. Only the address moves:
//! the plugin still checks every download against `tauri.conf.json`'s minisign key, so a redirect
//! cannot make this app install anything we did not sign. A Linux package command is not covered,
//! as the user runs it and no signature is read.

use std::path::PathBuf;
use std::sync::Mutex;

use hyprlayer_core::models::ReleaseNotes;
use hyprlayer_core::runtime::release_notes;
use semver::Version;
use serde::Serialize;
use tauri::{AppHandle, Manager, State, Url};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{AppError, CmdResult};
use hyprlayer_client::update::{
    self, channel, names, Action, InstallSource, ReleaseChannel, UpdateConfig,
};

/// The update the last check found, held so the install is the version the user was shown.
#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

impl PendingUpdate {
    fn replace(&self, update: Option<Update>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = update;
    }

    fn matching(&self, version: &str) -> Option<Update> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|u| u.version == version)
    }
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AvailableUpdate {
    pub version: String,
    /// Linux only: the commands that install it. Elsewhere the app installs it itself.
    pub packages: Option<PackageCommands>,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PackageCommands {
    pub aur: String,
    pub deb: Option<String>,
    pub rpm: Option<String>,
}

fn config_dir(app: &AppHandle) -> CmdResult<PathBuf> {
    app.path()
        .app_config_dir()
        .map_err(|e| AppError::internal(format!("app config dir: {e}")))
}

fn failed(code: &str, error: impl std::fmt::Display) -> AppError {
    AppError {
        code: code.into(),
        message: error.to_string(),
        remedy: None,
        stale_transcript: None,
    }
}

#[tauri::command]
#[specta::specta]
pub fn get_release_channel(app: AppHandle) -> CmdResult<ReleaseChannel> {
    Ok(channel::load(&config_dir(&app)?, None))
}

#[tauri::command]
#[specta::specta]
pub fn set_release_channel(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
    channel: ReleaseChannel,
) -> CmdResult<()> {
    channel::save(&config_dir(&app)?, channel)
        .map_err(|e| failed("release_channel_not_saved", e))?;
    pending.replace(None);
    Ok(())
}

/// A Linux `None` also leaves Stable to the changelog, which is all a Tauri release reaches
/// Linux through.
#[tauri::command]
#[specta::specta]
pub async fn check_for_update(
    app: AppHandle,
    pending: State<'_, PendingUpdate>,
) -> CmdResult<Option<AvailableUpdate>> {
    let followed = get_release_channel(app.clone())?;
    if cfg!(target_os = "linux") {
        let cfg = updates_config(app.package_info().version.clone());
        return match (linux_packages(cfg, followed).await, followed) {
            (Err(e), ReleaseChannel::Stable) => {
                log::warn!("latest.json check failed: {}", e.message);
                Ok(None)
            }
            (found, _) => found,
        };
    }
    let found = newest(&app, followed)
        .await
        .map_err(|e| failed("update_check_failed", e))?;
    // A switch while the manifests were in flight makes this answer the wrong channel's.
    if get_release_channel(app)? != followed {
        return Ok(None);
    }
    let available = found.as_ref().map(|u| AvailableUpdate {
        version: u.version.clone(),
        packages: None,
    });
    pending.replace(found);
    Ok(available)
}

#[tauri::command]
#[specta::specta]
pub async fn install_update(pending: State<'_, PendingUpdate>, version: String) -> CmdResult<()> {
    let update = pending.matching(&version).ok_or_else(|| {
        failed(
            "update_not_found",
            format!("Version {version} is no longer on offer. Check for updates again."),
        )
    })?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| failed("update_install_failed", e))
}

fn updates_config(current: Version) -> UpdateConfig {
    let cfg = UpdateConfig::new(current, None);
    match update::base_override() {
        Some(base) => UpdateConfig { base, ..cfg },
        None => cfg,
    }
}

/// The plugin refuses a plain-http endpoint in release builds. `base_override` allows http only
/// to this machine, so the plugin's flag is set for a loopback staging server and nothing else.
pub(crate) fn allow_loopback_staging(config: &mut tauri::Config, staging: Option<&Url>) {
    if staging.is_none_or(|base| base.scheme() != "http") {
        return;
    }
    if let Some(updater) = config
        .plugins
        .0
        .get_mut("updater")
        .and_then(|v| v.as_object_mut())
    {
        updater.insert("dangerousInsecureTransportProtocol".into(), true.into());
    }
}

/// The staging changelog, read here because the server fetches only the published one.
pub(crate) async fn staging_notes(base: &Url) -> CmdResult<Vec<ReleaseNotes>> {
    let unreachable = |e: String| failed("update_staging_unreachable", e);
    let body = update::changelog(base)
        .await
        .map_err(|e| unreachable(e.to_string()))?;
    release_notes::parse(&String::from_utf8_lossy(&body)).map_err(unreachable)
}

/// `endpoint` of `None` is `tauri.conf.json`'s.
async fn read(
    app: &AppHandle,
    endpoint: Option<Url>,
) -> Result<Option<Update>, tauri_plugin_updater::Error> {
    let mut builder = app.updater_builder();
    if let Some(endpoint) = endpoint {
        builder = builder.endpoints(vec![endpoint])?;
    }
    builder.build()?.check().await
}

async fn newest(
    app: &AppHandle,
    followed: ReleaseChannel,
) -> Result<Option<Update>, tauri_plugin_updater::Error> {
    let cfg = updates_config(app.package_info().version.clone());
    let staging = update::base_override().map(|_| cfg.manifest_url(ReleaseChannel::Stable));
    let stable = read(app, staging).await?;
    if followed == ReleaseChannel::Stable {
        return Ok(stable);
    }
    let rc = match read(app, Some(cfg.manifest_url(followed))).await {
        // No `rc.json` yet: the plugin reports any non-success status this way.
        Err(tauri_plugin_updater::Error::ReleaseNotFound) => None,
        found => found?,
    };
    Ok([stable, rc]
        .into_iter()
        .flatten()
        .max_by_key(|u| Version::parse(&u.version).ok()))
}

/// What the manifests offer this channel on Linux, as the commands that install it. Only the
/// GPUI client's releases list Linux packages, so a Tauri release offers nothing here.
async fn linux_packages(
    cfg: UpdateConfig,
    followed: ReleaseChannel,
) -> CmdResult<Option<AvailableUpdate>> {
    let offered = |source| {
        let cfg = UpdateConfig {
            source: Some(source),
            ..cfg.clone()
        };
        async move {
            let checked = update::check(&cfg, followed).await?;
            Ok::<_, AppError>(checked.offer.and_then(|offer| match offer.action {
                Action::Command { line, .. } => Some((offer.version.to_string(), line)),
                Action::SelfUpdate(_) => None,
            }))
        }
    };
    let deb = offered(InstallSource::Deb).await?;
    let rpm = offered(InstallSource::Rpm).await?;
    let version = deb.as_ref().or(rpm.as_ref()).map(|(v, _)| v.clone());
    let aur = match followed {
        ReleaseChannel::Stable => format!("paru -Syu {}", names::AUR_STABLE),
        ReleaseChannel::Rc => format!("paru -S {}", names::AUR_RC),
    };
    Ok(version.map(|version| AvailableUpdate {
        version,
        packages: Some(PackageCommands {
            aur,
            deb: deb.map(|(_, line)| line),
            rpm: rpm.map(|(_, line)| line),
        }),
    }))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use tauri_plugin_updater::RemoteRelease;

    use super::*;

    /// `scripts/desktop/publish.sh`'s manifest for `version`.
    fn manifest(version: &str) -> serde_json::Value {
        let base = format!("https://github.com/o/r/releases/download/v{version}");
        let asset = |name: String, signature: &str| serde_json::json!({ "signature": signature, "url": format!("{base}/{name}") });
        serde_json::json!({
            "version": version,
            "notes": "A summary.\n\n- A note.",
            "pub_date": "2026-12-08T12:00:00Z",
            "platforms": {
                "darwin-aarch64": asset(format!("hyprlayer-desktop_{version}_aarch64.app.tar.gz"), "c2ln"),
                "windows-x86_64": asset(format!("hyprlayer-desktop_{version}_x64-setup.exe"), "c2ln"),
                "linux-x86_64-deb": asset(format!("hyprlayer-desktop_{version}_amd64.deb"), ""),
                "linux-x86_64-rpm": asset(format!("hyprlayer-desktop-{version}.x86_64.rpm"), ""),
            },
        })
    }

    /// This app's updater has to read a GPUI manifest whole, empty Linux signatures and all.
    #[test]
    fn the_updater_reads_a_gpui_rc_manifest_as_newer() {
        let release: RemoteRelease = serde_json::from_value(manifest("0.10.0-rc.1")).unwrap();
        assert!(release.version > Version::new(0, 9, 4));
        assert!(release.version < Version::new(0, 10, 0));
        for platform in ["darwin-aarch64", "windows-x86_64"] {
            assert!(release.download_url(platform).is_ok(), "{platform}");
        }
    }

    fn serve(latest: &str, rc: &str) -> UpdateConfig {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (latest, rc) = (manifest(latest).to_string(), manifest(rc).to_string());
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut request = [0u8; 4096];
                let read = socket.read(&mut request).unwrap_or(0);
                let body = if request[..read].starts_with(b"GET /rc.json") {
                    &rc
                } else {
                    &latest
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        UpdateConfig {
            base: format!("http://127.0.0.1:{port}/").parse().unwrap(),
            ..UpdateConfig::new(Version::new(0, 9, 4), None)
        }
    }

    async fn offered(cfg: &UpdateConfig, channel: ReleaseChannel) -> Option<(String, String)> {
        linux_packages(cfg.clone(), channel)
            .await
            .unwrap()
            .map(|found| (found.version, found.packages.unwrap().deb.unwrap()))
    }

    #[test]
    fn only_a_loopback_staging_server_unlocks_plain_http() {
        let insecure = |staging: Option<&str>| {
            let mut config: tauri::Config =
                serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
            let staging = staging.map(|raw| update::parse_base(raw).unwrap());
            allow_loopback_staging(&mut config, staging.as_ref());
            config.plugins.0["updater"]["dangerousInsecureTransportProtocol"] == true
        };
        assert!(!insecure(None));
        assert!(!insecure(Some("https://staging.example.com/updates")));
        assert!(insecure(Some("http://127.0.0.1:8123/updates")));
        assert!(update::parse_base("http://staging.example.com/updates").is_err());
    }

    #[tokio::test]
    async fn dev_takes_the_greater_of_the_two_manifests() {
        let rc_ahead = serve("0.9.4", "0.10.0-rc.1");
        let (version, deb) = offered(&rc_ahead, ReleaseChannel::Rc).await.unwrap();
        assert_eq!(version, "0.10.0-rc.1");
        assert!(deb.ends_with("sudo apt install ./hyprlayer-desktop_0.10.0-rc.1_amd64.deb"));
        assert_eq!(offered(&rc_ahead, ReleaseChannel::Stable).await, None);

        let stable_ahead = serve("0.10.0", "0.10.0-rc.3");
        for channel in [ReleaseChannel::Rc, ReleaseChannel::Stable] {
            let (version, deb) = offered(&stable_ahead, channel).await.unwrap();
            assert_eq!(version, "0.10.0");
            assert!(deb.ends_with("./hyprlayer-desktop_0.10.0_amd64.deb"));
        }
    }
}
