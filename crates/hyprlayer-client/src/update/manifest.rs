//! Hyprlayer's update manifest format (`latest.json` and `rc.json`). The `linux-*` keys carry
//! only a URL: a package is never installed from here, only named in the command the card shows.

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
