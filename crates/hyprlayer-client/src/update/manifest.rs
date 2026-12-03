//! `latest.json` and `rc.json`, in Tauri's updater shape. The `linux-*` keys carry only a URL: a
//! package is never installed from here, only named in the command the card shows.

use std::collections::BTreeMap;

use semver::Version;
use serde::{Deserialize, Serialize};
use url::Url;

pub const DARWIN_AARCH64: &str = "darwin-aarch64";
pub const WINDOWS_X86_64: &str = "windows-x86_64";
pub const LINUX_DEB: &str = "linux-x86_64-deb";
pub const LINUX_RPM: &str = "linux-x86_64-rpm";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub version: Version,
    pub notes: String,
    pub pub_date: Option<String>,
    pub platforms: BTreeMap<String, Asset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub url: String,
    #[serde(default)]
    pub signature: Option<String>,
}

#[derive(Deserialize)]
struct Raw {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    pub_date: Option<String>,
    #[serde(default)]
    platforms: BTreeMap<String, Asset>,
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let raw: Raw = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let version = Version::parse(raw.version.trim_start_matches('v'))
            .map_err(|e| format!("version {:?}: {e}", raw.version))?;
        Ok(Self {
            version,
            notes: raw.notes.unwrap_or_default(),
            pub_date: raw.pub_date,
            platforms: raw.platforms,
        })
    }
}

impl Asset {
    /// https, or http to this machine for a test server; anything else is refused.
    pub fn parsed_url(&self) -> Option<Url> {
        Url::parse(&self.url).ok().filter(allowed)
    }

    /// The last path segment, when it is a plain ASCII name: it is pasted into a shell.
    pub fn file_name(&self) -> Option<String> {
        let url = self.parsed_url()?;
        let name = url.path_segments()?.next_back()?;
        (!name.is_empty() && !name.starts_with('.') && name.chars().all(shell_plain))
            .then(|| name.to_string())
    }

    /// The URL as a shell word: refused unless every character is one a shell leaves alone.
    pub fn shell_url(&self) -> Option<String> {
        self.parsed_url()?;
        self.url
            .chars()
            .all(|c| shell_plain(c) || matches!(c, ':' | '/' | '%'))
            .then(|| self.url.clone())
    }
}

fn shell_plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '~')
}

pub(super) fn allowed(url: &Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => is_loopback(url),
        _ => false,
    }
}

pub(super) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tauri_shaped_manifest_parses() {
        let manifest = Manifest::parse(
            br#"{
              "version": "0.10.0-rc.2",
              "notes": "Faster startup.",
              "pub_date": "2026-12-03T12:00:00Z",
              "platforms": {
                "darwin-aarch64": {"url": "https://example.com/a.app.tar.gz", "signature": "c2ln"},
                "linux-x86_64-deb": {"url": "https://example.com/a.deb"}
              }
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.version, Version::parse("0.10.0-rc.2").unwrap());
        assert_eq!(manifest.notes, "Faster startup.");
        assert_eq!(
            manifest.platforms[DARWIN_AARCH64].signature.as_deref(),
            Some("c2ln")
        );
        assert_eq!(manifest.platforms[LINUX_DEB].signature, None);
    }

    #[test]
    fn a_manifest_without_a_semver_version_is_refused() {
        assert!(Manifest::parse(br#"{"version":"latest"}"#).is_err());
        assert!(Manifest::parse(b"<html>").is_err());
        assert_eq!(
            Manifest::parse(br#"{"version":"v0.9.3"}"#).unwrap().version,
            Version::new(0, 9, 3)
        );
    }

    #[test]
    fn only_a_plain_https_or_loopback_url_names_a_file() {
        let asset = |url: &str| Asset {
            url: url.into(),
            signature: None,
        };
        let deb = "https://github.com/o/r/releases/download/v0.10.0-rc.1/hyprlayer-desktop_0.10.0-rc.1_amd64.deb";
        assert_eq!(
            asset(deb).file_name().as_deref(),
            Some("hyprlayer-desktop_0.10.0-rc.1_amd64.deb")
        );
        assert_eq!(asset(deb).shell_url().as_deref(), Some(deb));
        assert!(asset("http://127.0.0.1:8123/a.deb").file_name().is_some());
        assert!(asset("http://example.com/a.deb").file_name().is_none());
        assert!(asset("https://example.com/a;rm.deb").file_name().is_none());
        assert!(asset("https://example.com/a.deb?x=1&y=2")
            .shell_url()
            .is_none());
        assert!(asset("https://example.com/").file_name().is_none());
    }
}
