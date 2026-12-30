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
pub use offer::{Action, Offer, offer};
pub use source::{InstallSource, RpmManager};
pub use verify::verify;

pub const DEFAULT_BASE: &str = "https://www.hyprlayer.dev/updates/";

// WHY: 0.9.x installs verify updates with this key; changing it strands them.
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
    pub rpm_manager: RpmManager,
}

impl UpdateConfig {
    pub fn new(current: Version, source: Option<InstallSource>) -> Self {
        Self {
            base: Url::parse(DEFAULT_BASE).expect("the default base parses"),
            pubkey: PUBKEY.to_string(),
            current,
            source,
            rpm_manager: RpmManager::Dnf,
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
        let cfg = cfg.with_test_vars(test_build, |name| std::env::var(name).ok());
        let rpm_manager = match cfg.source {
            Some(InstallSource::Rpm) => RpmManager::detect(),
            _ => RpmManager::Dnf,
        };
        Self { rpm_manager, ..cfg }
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
        offer: offer(
            channel,
            &cfg.current,
            stable.as_ref(),
            rc.as_ref(),
            source,
            cfg.rpm_manager,
        ),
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
