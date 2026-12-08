//! The GPUI desktop's own updates: which channel this device follows, what a check of the
//! published manifests offers, and the macOS and Windows installs. A Linux package is never
//! installed from here; its offer is the command to run.

pub mod channel;
mod fetch;
pub mod install_macos;
pub mod install_windows;
mod manifest;
pub mod names;
mod offer;
mod source;
mod verify;

use std::path::{Path, PathBuf};

use semver::Version;
use url::Url;

pub use channel::ReleaseChannel;
pub use manifest::{Asset, Manifest};
pub use offer::{offer, Action, Offer};
pub use source::InstallSource;

pub const DEFAULT_BASE: &str = "https://www.hyprlayer.dev/updates/";

/// `src-tauri/tauri.conf.json`'s `plugins.updater.pubkey`: one release key signs both clients.
pub const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEY0NzU2MkZENTE2QTQzQzEKUldUQlEycFIvV0oxOUVhR0pUVG9KamlFNENvcVpURi8yY2RZNWVLV2JZNmFneUp0VnlDZk84ZFgK";

const BASE_VAR: &str = "HYPRLAYER_UPDATE_BASE";
const PUBKEY_VAR: &str = "HYPRLAYER_UPDATE_PUBKEY";
const SOURCE_VAR: &str = "HYPRLAYER_UPDATE_SOURCE";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("Could not reach {url}: {detail}")]
    Fetch { url: String, detail: String },
    #[error("{url} is not a valid update manifest: {detail}")]
    Manifest { url: String, detail: String },
    #[error("The update is not signed.")]
    Unsigned,
    #[error("The update's signature does not check out ({0}).")]
    Signature(String),
    #[error("Hyprlayer is running from a disk image or a quarantined copy.")]
    NotInApplications,
    #[error("Cannot write to {0}.")]
    NotWritable(String),
    #[error("The new version's code signature does not check out: {0}")]
    CodeSign(String),
    #[error("The update could not be installed: {0}")]
    Install(String),
    #[error("{0} is not an update address: it must be https, or http to this machine.")]
    Base(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateConfig {
    /// Where `latest.json` and `rc.json` live; always ends in `/`.
    pub base: Url,
    pub pubkey: String,
    pub current: Version,
    /// `None` is a dev build, which never checks.
    pub source: Option<InstallSource>,
}

impl UpdateConfig {
    pub fn new(current: Version, source: Option<InstallSource>) -> Self {
        Self {
            base: Url::parse(DEFAULT_BASE).expect("the default base parses"),
            pubkey: PUBKEY.to_string(),
            current,
            source,
        }
    }

    /// The running build's, its source read beside `exe`. Every build takes [`base_override`].
    /// `test_build` is the caller's `cfg!(any(debug_assertions, feature = "drive-bridge"))`: only
    /// then are `HYPRLAYER_UPDATE_{PUBKEY,SOURCE}` read, so a shipped build keeps its own key.
    pub fn for_launch(current: Version, exe: Option<&Path>, test_build: bool) -> Self {
        let cfg = Self::new(current, exe.and_then(InstallSource::detect));
        let cfg = Self {
            base: base_override().unwrap_or_else(|| cfg.base.clone()),
            ..cfg
        };
        cfg.with_test_vars(test_build, |name| std::env::var(name).ok())
    }

    fn with_test_vars(self, test_build: bool, var: impl Fn(&str) -> Option<String>) -> Self {
        if !test_build {
            return self;
        }
        Self {
            pubkey: var(PUBKEY_VAR).unwrap_or(self.pubkey),
            source: var(SOURCE_VAR)
                .and_then(|raw| InstallSource::parse(&raw))
                .or(self.source),
            ..self
        }
    }

    pub fn manifest_url(&self, channel: ReleaseChannel) -> Url {
        let file = match channel {
            ReleaseChannel::Stable => "latest.json",
            ReleaseChannel::Rc => "rc.json",
        };
        self.base.join(file).expect("a file name joins any base")
    }
}

/// `HYPRLAYER_UPDATE_BASE`, when it is set to an address [`parse_base`] allows. It moves only the
/// address: downloads are still checked against the built-in minisign key, so a redirect cannot
/// install anything we did not sign. Two things that check does not cover, accepted because setting
/// the variable already takes local access:
/// - a Linux package command is run by the user, and no signature is read;
/// - the manifest's version is not signed, so a redirected one can pass an older signed build off
///   as newer.
pub fn base_override() -> Option<Url> {
    std::env::var(BASE_VAR).ok().and_then(|raw| {
        parse_base(&raw)
            .inspect_err(|e| log::warn!("{BASE_VAR}: {e} Using {DEFAULT_BASE}."))
            .ok()
    })
}

/// The `changelog.json` beside the manifests under `base`.
pub async fn changelog(base: &Url) -> Result<Vec<u8>, UpdateError> {
    let url = base
        .join("changelog.json")
        .expect("a file name joins any base");
    let failed = |detail| UpdateError::Fetch {
        url: url.to_string(),
        detail,
    };
    fetch::manifest(&url)
        .await
        .map_err(failed)?
        .ok_or_else(|| failed("HTTP 404".into()))
}

/// https anywhere, or http to this machine for a test server.
pub fn parse_base(raw: &str) -> Result<Url, UpdateError> {
    let dir = if raw.ends_with('/') {
        raw.to_string()
    } else {
        format!("{raw}/")
    };
    Url::parse(&dir)
        .ok()
        .filter(manifest::allowed)
        .ok_or_else(|| UpdateError::Base(raw.to_string()))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    pub offer: Option<Offer>,
    /// The newest stable release, for "Stable is 0.9.4" while this build is ahead of it.
    pub latest_stable: Option<Version>,
}

/// Fetches the manifests the channel reads, both on rc, and asks [`offer`] what to show. An AUR
/// install reads its package's channel whatever `channel` says.
pub async fn check(cfg: &UpdateConfig, channel: ReleaseChannel) -> Result<Checked, UpdateError> {
    let Some(source) = cfg.source else {
        return Ok(Checked::default());
    };
    let channel = source.package_channel().unwrap_or(channel);
    let (stable, rc) = match channel {
        ReleaseChannel::Stable => (fetch_manifest(cfg, ReleaseChannel::Stable).await?, None),
        ReleaseChannel::Rc => {
            let (stable, rc) = tokio::join!(
                fetch_manifest(cfg, ReleaseChannel::Stable),
                fetch_manifest(cfg, ReleaseChannel::Rc)
            );
            (stable?, rc?)
        }
    };
    if let Some(m) = stable.as_ref().filter(|m| !m.version.pre.is_empty()) {
        log::warn!(
            "{} carries the prerelease {}; ignoring it",
            cfg.manifest_url(ReleaseChannel::Stable),
            m.version
        );
    }
    Ok(Checked {
        offer: offer(channel, &cfg.current, stable.as_ref(), rc.as_ref(), source),
        latest_stable: stable
            .map(|m| m.version)
            .filter(|version| version.pre.is_empty()),
    })
}

async fn fetch_manifest(
    cfg: &UpdateConfig,
    channel: ReleaseChannel,
) -> Result<Option<Manifest>, UpdateError> {
    let url = cfg.manifest_url(channel);
    let bytes = fetch::manifest(&url)
        .await
        .map_err(|detail| UpdateError::Fetch {
            url: url.to_string(),
            detail,
        })?;
    bytes
        .map(|bytes| Manifest::parse(&bytes))
        .transpose()
        .map_err(|detail| UpdateError::Manifest {
            url: url.to_string(),
            detail,
        })
}

/// Downloads `asset` into `dir` and checks its signature against `cfg.pubkey`. A download that
/// fails either step is deleted, so `dir` never holds an unverified installer.
pub async fn download(
    cfg: &UpdateConfig,
    asset: &Asset,
    dir: &Path,
) -> Result<PathBuf, UpdateError> {
    let bad_url = || UpdateError::Manifest {
        url: asset.url.clone(),
        detail: "not a plain https file URL".into(),
    };
    let url = asset.parsed_url().ok_or_else(bad_url)?;
    let name = asset.file_name().ok_or_else(bad_url)?;
    let signature = asset.signature.as_deref().ok_or(UpdateError::Unsigned)?;
    let local = |e: std::io::Error| UpdateError::Install(format!("{}: {e}", dir.display()));
    tokio::fs::create_dir_all(dir).await.map_err(local)?;
    let part = dir.join(format!("{name}.part"));
    let verified = match fetch::download(&url, &part).await {
        Ok(()) => tokio::fs::read(&part)
            .await
            .map_err(local)
            .and_then(|bytes| verify::verify(&bytes, signature, &cfg.pubkey)),
        Err(detail) => Err(UpdateError::Fetch {
            url: asset.url.clone(),
            detail,
        }),
    };
    if let Err(e) = verified {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    let dest = dir.join(name);
    tokio::fs::rename(&part, &dest).await.map_err(local)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::verify::fixture;
    use super::*;

    #[test]
    fn the_base_override_refuses_http_off_this_machine() {
        for good in [
            "https://www.hyprlayer.dev/updates",
            "https://staging.example.com/updates/",
            "http://127.0.0.1:8123/updates",
            "http://localhost:8123/",
            "http://[::1]:8123/",
        ] {
            let base = parse_base(good).unwrap();
            assert!(base.as_str().ends_with('/'), "{good}");
        }
        for bad in [
            "http://example.com/updates",
            "http://192.168.1.5:8123/",
            "http://localhost.example.com/",
            "ftp://127.0.0.1/",
            "file:///tmp/updates/",
            "not a url",
        ] {
            assert!(
                matches!(parse_base(bad), Err(UpdateError::Base(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_shipped_build_keeps_its_own_key_and_source() {
        let shipped = UpdateConfig::new(Version::new(0, 10, 0), Some(InstallSource::Nsis));
        let var = |name: &str| match name {
            PUBKEY_VAR => Some("another key".to_string()),
            SOURCE_VAR => Some("deb".to_string()),
            _ => None,
        };
        assert_eq!(shipped.clone().with_test_vars(false, var), shipped);
        let test = shipped.with_test_vars(true, var);
        assert_eq!(test.pubkey, "another key");
        assert_eq!(test.source, Some(InstallSource::Deb));
    }

    #[test]
    fn the_default_manifests_are_tauris_stable_path_and_rc_beside_it() {
        let cfg = UpdateConfig::new(Version::new(0, 10, 0), None);
        assert_eq!(
            cfg.manifest_url(ReleaseChannel::Stable).as_str(),
            "https://www.hyprlayer.dev/updates/latest.json"
        );
        assert_eq!(
            cfg.manifest_url(ReleaseChannel::Rc).as_str(),
            "https://www.hyprlayer.dev/updates/rc.json"
        );
    }

    /// Answers each path in `routes` with its body and anything else with a 404.
    async fn serve(routes: BTreeMap<String, Vec<u8>>) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    let path = request.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = match routes.get(path) {
                        Some(body) => ("200 OK", body.clone()),
                        None => ("404 Not Found", Vec::new()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Url::parse(&format!("http://127.0.0.1:{port}/updates/")).unwrap()
    }

    fn manifest_json(version: &str) -> Vec<u8> {
        let release = format!("https://github.com/o/r/releases/download/v{version}");
        serde_json::json!({
            "version": version,
            "notes": format!("notes for {version}"),
            "platforms": {
                "windows-x86_64": {
                    "url": format!("{release}/hyprlayer-desktop_{version}_x64-setup.exe"),
                    "signature": fixture::SIGNATURE,
                },
                "linux-x86_64-deb": {
                    "url": format!("{release}/hyprlayer-desktop_{version}_amd64.deb"),
                },
            },
        })
        .to_string()
        .into_bytes()
    }

    fn config(base: Url, current: &str, source: InstallSource) -> UpdateConfig {
        UpdateConfig {
            base,
            pubkey: fixture::PUBKEY.to_string(),
            current: Version::parse(current).unwrap(),
            source: Some(source),
        }
    }

    #[tokio::test]
    async fn a_check_reads_the_manifests_its_channel_allows() {
        let routes = BTreeMap::from([
            ("/updates/latest.json".to_string(), manifest_json("0.9.4")),
            ("/updates/rc.json".to_string(), manifest_json("0.10.0-rc.2")),
        ]);
        let base = serve(routes).await;
        let cfg = config(base, "0.10.0-rc.1", InstallSource::Nsis);

        let stable = check(&cfg, ReleaseChannel::Stable).await.unwrap();
        assert_eq!(stable.offer, None);
        assert_eq!(stable.latest_stable, Some(Version::new(0, 9, 4)));

        let rc = check(&cfg, ReleaseChannel::Rc).await.unwrap();
        let offer = rc.offer.unwrap();
        assert_eq!(offer.version.to_string(), "0.10.0-rc.2");
        assert!(matches!(offer.action, Action::SelfUpdate(_)));
    }

    #[tokio::test]
    async fn nothing_published_yet_is_no_offer_not_a_failure() {
        let base = serve(BTreeMap::new()).await;
        let cfg = config(base, "0.10.0-rc.1", InstallSource::Deb);
        assert_eq!(
            check(&cfg, ReleaseChannel::Rc).await.unwrap(),
            Checked::default()
        );
    }

    #[tokio::test]
    async fn an_unreachable_or_garbled_manifest_fails_the_check() {
        let garbled = serve(BTreeMap::from([(
            "/updates/latest.json".to_string(),
            b"<html>".to_vec(),
        )]))
        .await;
        let cfg = config(garbled, "0.9.3", InstallSource::Deb);
        assert!(matches!(
            check(&cfg, ReleaseChannel::Stable).await,
            Err(UpdateError::Manifest { .. })
        ));

        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let cfg = config(
            Url::parse(&format!("http://127.0.0.1:{closed}/updates/")).unwrap(),
            "0.9.3",
            InstallSource::Deb,
        );
        assert!(matches!(
            check(&cfg, ReleaseChannel::Stable).await,
            Err(UpdateError::Fetch { .. })
        ));
    }

    #[tokio::test]
    async fn a_download_is_kept_only_when_its_signature_checks_out() {
        let mut tampered = fixture::ASSET.to_vec();
        tampered[0] ^= 1;
        let base = serve(BTreeMap::from([
            ("/updates/good.exe".to_string(), fixture::ASSET.to_vec()),
            ("/updates/tampered.exe".to_string(), tampered),
        ]))
        .await;
        let cfg = config(base.clone(), "0.9.3", InstallSource::Nsis);
        let dir = tempfile::tempdir().unwrap();
        let asset = |name: &str| Asset {
            url: base.join(name).unwrap().to_string(),
            signature: Some(fixture::SIGNATURE.to_string()),
        };

        let path = download(&cfg, &asset("good.exe"), dir.path())
            .await
            .unwrap();
        assert_eq!(path, dir.path().join("good.exe"));
        assert_eq!(std::fs::read(&path).unwrap(), fixture::ASSET);

        let err = download(&cfg, &asset("tampered.exe"), dir.path())
            .await
            .unwrap_err();
        assert!(matches!(err, UpdateError::Signature(_)), "{err:?}");
        let err = download(&cfg, &asset("missing.exe"), dir.path())
            .await
            .unwrap_err();
        assert!(matches!(err, UpdateError::Fetch { .. }), "{err:?}");
        let unsigned = Asset {
            signature: None,
            ..asset("good.exe")
        };
        assert_eq!(
            download(&cfg, &unsigned, dir.path()).await,
            Err(UpdateError::Unsigned)
        );

        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["good.exe"]);
    }
}
