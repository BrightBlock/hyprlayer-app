//! GitHub owner avatars: the owner parsed from a project's origin, the image
//! fetched once per (owner, size) and cached in memory and under the data dir.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::env::RuntimeEnvironment;
use crate::error::Result;
use crate::runtime::ports::ProviderHttpRequest;

use super::HyprlayerRuntime;

/// An avatar at these sizes is single-digit KB; well above any real one, and
/// small enough that a body at the cap still costs nothing to refuse.
const MAX_AVATAR_BYTES: usize = 256 * 1024;

const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// An owner changes their picture rarely and a stale avatar is cosmetic, so a
/// week holds github.com to about one request per owner while still catching a
/// change within a week.
const FRESH_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// A miss is remembered in memory only: an offline server or a 404 must not be
/// retried on every repaint, and a transient outage must recover without a restart.
const RETRY_MISS_AFTER: Duration = Duration::from_secs(10 * 60);

/// The sizes the desktop asks for, so a request cannot name an arbitrary one.
const ALLOWED_SIZES: [u32; 4] = [32, 44, 64, 128];

/// Avatars kept, in memory and on disk. Far more owners than a sidebar lists,
/// and at the byte cap still a bounded few megabytes rather than a store that
/// grows with every owner ever asked for.
const MAX_CACHED: usize = 128;

const GITHUB_BASE: &str = "https://github.com";

/// What GitHub serves for an avatar: an owner's uploaded photo comes back as
/// JPEG, a generated identicon as PNG, so the format travels with the bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AvatarFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl AvatarFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    /// Trusts the bytes, not the `Content-Type`: a body that is not one of the
    /// four the desktop can draw is dropped rather than cached.
    fn sniff(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => Some(Self::Png),
            [0xff, 0xd8, 0xff, ..] => Some(Self::Jpeg),
            [b'G', b'I', b'F', b'8', ..] => Some(Self::Gif),
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(Self::Webp),
            _ => None,
        }
    }
}

const ALLOWED_FORMATS: [AvatarFormat; 4] = [
    AvatarFormat::Png,
    AvatarFormat::Jpeg,
    AvatarFormat::Gif,
    AvatarFormat::Webp,
];

#[derive(Debug, Clone)]
pub struct Avatar {
    pub format: AvatarFormat,
    pub bytes: Vec<u8>,
}

struct Entry {
    at: Instant,
    found: Option<Avatar>,
}

#[derive(Default)]
pub(crate) struct AvatarCache(std::sync::Mutex<HashMap<(String, u32), Entry>>);

/// `src/lib/github.ts`'s `URL_OWNER`: the `(?:^|[@/])` keeps `evilgithub.com`
/// from matching, and `[/:]` keeps `github.com.evil.com` from matching.
static URL_OWNER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|[@/])github\.com[/:]([\w.-]+)/[^/\s]+").unwrap());

/// `src/lib/github.ts`'s `BARE_REF`, for a source stored as `owner/name`.
static BARE_REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([\w.-]+)/([\w.-]+)$").unwrap());

/// A login GitHub could actually have, lowercased for the cache key and the
/// file name. The only gate on what reaches a URL, so both the parser below and
/// the RPC's own argument go through it.
pub fn valid_owner(owner: &str) -> Option<String> {
    let owner = owner.trim();
    let legal = (1..=39).contains(&owner.len())
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    legal.then(|| owner.to_ascii_lowercase())
}

/// The owner of a project's origin, as the webview's `githubOwner` reads it.
/// A source that merely contains `github.com` after a `/` parses the same way it
/// does in the webview; nothing is ever fetched from the source itself, only
/// `<base>/<owner>.png`.
pub fn github_owner(source: &str) -> Option<String> {
    let source = source.trim();
    let owner = URL_OWNER
        .captures(source)
        .or_else(|| BARE_REF.captures(source))?
        .get(1)?
        .as_str();
    valid_owner(owner)
}

#[cfg(debug_assertions)]
fn base_url(env: &RuntimeEnvironment) -> String {
    use std::sync::Once;
    static WARNED: Once = Once::new();
    let Some(raw) = env
        .var("HYPRLAYER_AVATAR_BASE_URL")
        .and_then(|v| v.to_str())
    else {
        return GITHUB_BASE.to_string();
    };
    WARNED
        .call_once(|| tracing::warn!("HYPRLAYER_AVATAR_BASE_URL is set; avatars come from {raw}"));
    if crate::env::https_or_loopback_http(raw) {
        return raw.trim_end_matches('/').to_string();
    }
    tracing::warn!("HYPRLAYER_AVATAR_BASE_URL must be https:// or loopback http://; ignoring it");
    GITHUB_BASE.to_string()
}

/// Release builds fetch github.com and nothing else.
#[cfg(not(debug_assertions))]
fn base_url(_env: &RuntimeEnvironment) -> String {
    GITHUB_BASE.to_string()
}

pub struct AvatarService<'a> {
    runtime: &'a HyprlayerRuntime,
}

impl HyprlayerRuntime {
    pub fn avatars(&self) -> AvatarService<'_> {
        AvatarService { runtime: self }
    }
}

impl AvatarService<'_> {
    /// `None` where the owner is not one GitHub could have, the size is not one
    /// the desktop draws, or no image came back.
    pub async fn get(&self, owner: &str, size: u32) -> Result<Option<Avatar>> {
        let Some(owner) = valid_owner(owner) else {
            return Ok(None);
        };
        if !ALLOWED_SIZES.contains(&size) {
            return Ok(None);
        }
        let key = (owner, size);
        if let Some(cached) = self.remembered(&key) {
            return Ok(cached);
        }
        let found = match self.on_disk(&key) {
            Some(avatar) => Some(avatar),
            None => self.fetch(&key).await,
        };
        self.remember(key, found.clone());
        Ok(found)
    }

    /// A hit still inside its window; a miss still inside its retry window.
    fn remembered(&self, key: &(String, u32)) -> Option<Option<Avatar>> {
        let cache = self.runtime.avatars.0.lock().ok()?;
        let entry = cache.get(key)?;
        let window = match entry.found {
            Some(_) => FRESH_FOR,
            None => RETRY_MISS_AFTER,
        };
        (entry.at.elapsed() < window).then(|| entry.found.clone())
    }

    fn remember(&self, key: (String, u32), found: Option<Avatar>) {
        let Ok(mut cache) = self.runtime.avatars.0.lock() else {
            return;
        };
        if cache.len() >= MAX_CACHED && !cache.contains_key(&key) {
            if let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.at)
                .map(|(key, _)| key.clone())
            {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            Entry {
                at: Instant::now(),
                found,
            },
        );
    }

    fn dir(&self) -> PathBuf {
        self.runtime.paths.app_data_dir.join("avatars")
    }

    fn on_disk(&self, (owner, size): &(String, u32)) -> Option<Avatar> {
        let dir = self.dir();
        ALLOWED_FORMATS.iter().find_map(|format| {
            let path = dir.join(format!("{owner}-{size}.{}", format.ext()));
            let meta = std::fs::metadata(&path).ok()?;
            let aged = meta
                .modified()
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_none_or(|age| age >= FRESH_FOR);
            if aged {
                return None;
            }
            let bytes = std::fs::read(&path).ok()?;
            // The extension says what it is, but only its bytes prove it.
            (AvatarFormat::sniff(&bytes)? == *format).then_some(Avatar {
                format: *format,
                bytes,
            })
        })
    }

    async fn fetch(&self, (owner, size): &(String, u32)) -> Option<Avatar> {
        let url = format!(
            "{}/{owner}.png?size={size}",
            base_url(&self.runtime.environment)
        );
        let request = ProviderHttpRequest::new(url)
            .timeout(FETCH_TIMEOUT)
            .max_bytes(MAX_AVATAR_BYTES);
        let response = self.runtime.provider_http.get_bytes(request).await.ok()?;
        if response.status != 200 {
            return None;
        }
        let format = AvatarFormat::sniff(&response.body)?;
        let avatar = Avatar {
            format,
            bytes: response.body,
        };
        self.to_disk(owner, *size, &avatar);
        Some(avatar)
    }

    /// Written beside the name it will be read under and renamed over it, so a
    /// reader never sees a half-written image. The staged name carries a counter:
    /// two fetches of one owner racing must not write the same partial file.
    fn to_disk(&self, owner: &str, size: u32, avatar: &Avatar) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = self.dir();
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let ext = avatar.format.ext();
        let path = dir.join(format!("{owner}-{size}.{ext}"));
        let nth = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let staged = dir.join(format!("{owner}-{size}.{ext}.{nth}.part"));
        if std::fs::write(&staged, &avatar.bytes).is_ok() {
            if std::fs::rename(&staged, &path).is_err() {
                let _ = std::fs::remove_file(&staged);
            } else {
                prune(&dir);
            }
        }
    }
}

/// Keeps the newest `MAX_CACHED` images and drops any `.part` a crash left, so
/// the directory cannot grow with every owner the sidebar has ever shown.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kept: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        if path.extension().is_some_and(|ext| ext == "part") {
            let stale = meta
                .modified()
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age > FETCH_TIMEOUT * 2);
            if stale {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        kept.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
    }
    if kept.len() <= MAX_CACHED {
        return;
    }
    kept.sort_by_key(|(at, _)| *at);
    for (_, path) in kept.iter().take(kept.len() - MAX_CACHED) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_owner_refuses_a_host_that_only_ends_in_github_com() {
        assert_eq!(github_owner("https://evilgithub.com/acme/repo"), None);
        assert_eq!(github_owner("https://github.com.evil.test/acme/repo"), None);
    }

    #[test]
    fn github_owner_refuses_what_github_could_not_name() {
        // `_` and `.` are in the webview's character class but not in a login.
        assert_eq!(github_owner("https://github.com/bad_owner/repo"), None);
        assert_eq!(github_owner("https://github.com/bad.owner/repo"), None);
        assert_eq!(github_owner("https://github.com/../etc/repo"), None);
        assert_eq!(github_owner(&format!("{}/repo", "a".repeat(40))), None);
    }

    #[test]
    fn github_owner_refuses_a_source_with_no_owner() {
        assert_eq!(github_owner(""), None);
        assert_eq!(github_owner("   "), None);
        assert_eq!(github_owner("https://github.com/"), None);
        assert_eq!(github_owner("https://gitlab.com/acme/repo"), None);
        assert_eq!(github_owner("/srv/code/local-only"), None);
    }

    #[test]
    fn valid_owner_takes_the_bare_login_the_rpc_carries() {
        assert_eq!(valid_owner("acme-e2e"), Some("acme-e2e".to_string()));
        assert_eq!(valid_owner(" AcMe "), Some("acme".to_string()));
        assert_eq!(valid_owner("acme/demo"), None);
        assert_eq!(valid_owner("../etc"), None);
        assert_eq!(valid_owner("bad_owner"), None);
        assert_eq!(valid_owner(""), None);
        assert_eq!(valid_owner(&"a".repeat(40)), None);
    }

    #[test]
    fn github_owner_reads_the_forms_a_project_stores() {
        let owner = Some("acme".to_string());
        assert_eq!(github_owner("https://github.com/acme/repo.git"), owner);
        assert_eq!(github_owner("git@github.com:acme/repo.git"), owner);
        assert_eq!(github_owner("acme/repo"), owner);
        assert_eq!(github_owner("  https://github.com/AcMe/repo  "), owner);
    }

    #[test]
    fn sniff_names_the_format_from_the_bytes() {
        assert_eq!(
            AvatarFormat::sniff(b"\x89PNG\r\n\x1a\nrest"),
            Some(AvatarFormat::Png)
        );
        assert_eq!(
            AvatarFormat::sniff(b"\xff\xd8\xffrest"),
            Some(AvatarFormat::Jpeg)
        );
        assert_eq!(
            AvatarFormat::sniff(b"RIFF1234WEBPrest"),
            Some(AvatarFormat::Webp)
        );
        assert_eq!(AvatarFormat::sniff(b"<html>not an image"), None);
        assert_eq!(AvatarFormat::sniff(b""), None);
    }
}
