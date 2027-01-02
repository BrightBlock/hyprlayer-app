//! The CLI's agent bundle, fetched once per CLI version and copied into each
//! sandbox, so the CLI's first call there has nothing to download.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const CLI_VERSION: &str = "1.6.7";

const RELEASES: &str = "https://api.github.com/repos/BrightBlock/hyprlayer-cli/releases/tags";
const TEST_RELEASES_ENV: &str = "HYPRLAYER_E2E_TEST_CLI_RELEASES_URL";
const KINDS: [&str; 2] = ["claude", "codex"];
const KEEP_VERSIONS: usize = 3;
const CURL_TIMEOUT_EXIT: i32 = 28;
const CURL: [&str; 9] = [
    "-sSL",
    "--connect-timeout",
    "15",
    "--speed-limit",
    "256",
    "--speed-time",
    "20",
    "--retry",
    "2",
];

struct CachedEntry {
    dir: PathBuf,
    _in_use: File,
}

struct TempDirGuard(Option<PathBuf>);

impl TempDirGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub(crate) fn cli_for(version: &str) -> PathBuf {
    static CLIS: OnceLock<Mutex<HashMap<String, CachedEntry>>> = OnceLock::new();
    let file = format!("hyprlayer{}", std::env::consts::EXE_SUFFIX);
    let mut map = CLIS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = map.entry(version.to_string()).or_insert_with(|| {
        cached(
            "cli",
            version,
            |dir| dir.join(&file).is_file(),
            |root, tmp| {
                let release = release(version, root, tmp);
                let name = release_binary();
                let downloaded = tmp.join(&name);
                let bytes = download(&release, &name, &downloaded, root);
                hyprlayer_core::process::write_executable(&tmp.join(&file), bytes)
                    .expect("stage the CLI");
                std::fs::remove_file(&downloaded).expect("remove the downloaded CLI");
            },
        )
    });
    entry.dir.join(file)
}

fn release_binary() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "linux" => format!("hyprlayer-{arch}-unknown-linux-gnu"),
        "macos" => format!("hyprlayer-{arch}-apple-darwin"),
        "windows" => format!("hyprlayer-{arch}-pc-windows-msvc.exe"),
        os => panic!("the CLI ships no release build for {os}"),
    }
}

/// Copies the bundle into a sandbox's agent store; the CLI links it into the
/// profile's home at startup without the network.
pub(crate) fn seed(version: &str, dest: &Path) {
    let cache = cache(version);
    std::fs::create_dir_all(dest.parent().expect("an agent store dir"))
        .expect("create the agent store");
    // A real copy: the CLI rejects a symlinked generation. `-c` clones on APFS.
    #[cfg(unix)]
    {
        let flags = if cfg!(target_os = "macos") {
            "-Rc"
        } else {
            "-R"
        };
        let status = Command::new("cp")
            .arg(flags)
            .arg(&cache)
            .arg(dest)
            .status()
            .expect("run cp");
        assert!(status.success(), "copying {} failed", cache.display());
    }
    #[cfg(windows)]
    copy_tree(&cache, dest);
}

/// The bundle is plain files and dirs; a symlink in it fails the copy rather than being followed.
#[cfg(windows)]
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create a bundle dir");
    for entry in std::fs::read_dir(from).expect("read the bundle") {
        let entry = entry.expect("read a bundle entry");
        let kind = entry.file_type().expect("stat a bundle entry");
        let target = to.join(entry.file_name());
        assert!(
            !kind.is_symlink(),
            "{} is a symlink",
            entry.path().display()
        );
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy a bundle file");
        }
    }
}

fn cache(version: &str) -> PathBuf {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedEntry>>> = OnceLock::new();
    let mut map = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = map.entry(version.to_string()).or_insert_with(|| {
        cached(
            "cli-assets",
            version,
            |dir| KINDS.iter().all(|kind| dir.join(kind).is_dir()),
            |root, tmp| {
                let release = release(version, root, tmp);
                for kind in KINDS {
                    let name = format!("hyprlayer-assets-{kind}-{version}.tar.gz");
                    let tarball = tmp.join(&name);
                    download(&release, &name, &tarball, root);
                    let unpacked = tmp.join(kind);
                    std::fs::create_dir_all(&unpacked).expect("create a bundle dir");
                    run(
                        Command::new("tar")
                            .arg("-xzf")
                            .arg(&tarball)
                            .arg("-C")
                            .arg(&unpacked),
                        root,
                        &format!("extracting {name}"),
                    );
                    std::fs::remove_file(&tarball).expect("remove a downloaded bundle");
                }
            },
        )
    });
    entry.dir.clone()
}

fn non_empty_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn non_empty_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.as_encoded_bytes().iter().all(u8::is_ascii_whitespace))
        .map(PathBuf::from)
}

fn is_sandbox_path(path: &Path) -> bool {
    path.components().any(|component| match component {
        Component::Normal(name) => name.to_string_lossy().starts_with("hl-e2e-"),
        _ => false,
    })
}

fn cache_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(resolve_cache_root)
}

fn resolve_cache_root() -> PathBuf {
    let shared = non_empty_path("XDG_CACHE_HOME")
        .or_else(|| {
            non_empty_path("HOME")
                .or_else(|| non_empty_path("USERPROFILE"))
                .map(|home| home.join(".cache"))
        })
        .filter(|dir| dir.is_absolute() && !is_sandbox_path(dir))
        .map(|dir| dir.join("hyprlayer-e2e"));
    match shared {
        Some(dir) if std::fs::create_dir_all(&dir).is_ok() => dir,
        _ => crate::journey::target_dir().join("e2e"),
    }
}

fn used_marker(root: &Path, version: &str) -> PathBuf {
    root.join(format!(".used-{version}"))
}

fn hold_version(root: &Path, version: &str) -> File {
    let marker = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(used_marker(root, version))
        .expect("open the CLI cache usage marker");
    let _ = marker.set_modified(SystemTime::now());
    marker.lock_shared().expect("lock the CLI cache version");
    marker
}

fn cached(
    kind: &str,
    version: &str,
    ready: impl Fn(&Path) -> bool,
    fill: impl FnOnce(&Path, &Path),
) -> CachedEntry {
    let root = cache_root().join(kind);
    let dir = root.join(version);
    std::fs::create_dir_all(&root).expect("create the CLI cache");
    let in_use = hold_version(&root, version);
    if ready(&dir) {
        return CachedEntry {
            dir,
            _in_use: in_use,
        };
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".lock"))
        .expect("open the CLI cache lock");
    lock.lock().expect("lock the CLI cache");
    if ready(&dir) {
        return CachedEntry {
            dir,
            _in_use: in_use,
        };
    }
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    // Under the lock no other fill runs, so any temp dir is a failed fill's.
    for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().contains(".tmp-") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let tmp = root.join(format!("{version}.tmp-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("create the CLI cache temp dir");
    let mut guard = TempDirGuard(Some(tmp.clone()));
    fill(&root, &tmp);
    std::fs::rename(&tmp, &dir).expect("publish the CLI cache");
    guard.disarm();
    prune_old_versions(&root, version);
    CachedEntry {
        dir,
        _in_use: in_use,
    }
}

fn prune_old_versions(root: &Path, current: &str) {
    let sweep = non_empty_var("HYPRLAYER_SWEEP");
    if sweep.as_deref() == Some("off") {
        return;
    }
    let list_only = sweep.as_deref() == Some("list");
    let mut versions: Vec<(SystemTime, String)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.contains(".tmp-") {
                return None;
            }
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let touched = std::fs::metadata(used_marker(root, &name))
                .or_else(|_| entry.metadata())
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((touched, name))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, name) in versions.into_iter().skip(KEEP_VERSIONS) {
        if name == current {
            continue;
        }
        let marker_path = used_marker(root, &name);
        let Ok(marker) = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&marker_path)
        else {
            continue;
        };
        if marker.try_lock().is_err() {
            continue;
        }
        let target = root.join(&name);
        if list_only {
            eprintln!("cli_assets: would prune {}", target.display());
            continue;
        }
        let trash = root.join(format!("{name}.tmp-prune-{}", std::process::id()));
        if std::fs::rename(&target, &trash).is_ok() {
            let _ = std::fs::remove_dir_all(&trash);
        }
    }
}

fn releases_base_url() -> String {
    match non_empty_var(TEST_RELEASES_ENV) {
        Some(url) => {
            assert!(
                url.starts_with("http://127.0.0.1:") || url.starts_with("http://[::1]:"),
                "{TEST_RELEASES_ENV} only accepts a loopback http://127.0.0.1:<port> or http://[::1]:<port> URL"
            );
            url.trim_end_matches('/').to_string()
        }
        None => RELEASES.to_string(),
    }
}

fn download(release: &Value, name: &str, dest: &Path, root: &Path) -> Vec<u8> {
    let version = release["tag_name"].as_str().unwrap_or_default();
    let asset = release["assets"]
        .as_array()
        .and_then(|assets| assets.iter().find(|a| a["name"] == name))
        .unwrap_or_else(|| panic!("the {version} release has no {name}"));
    let Some(expected) = asset["digest"].as_str() else {
        panic!("the {version} release lists no digest for {name}, so it can't be verified");
    };
    let url = asset["browser_download_url"].as_str().unwrap_or_default();
    run_curl(
        Command::new("curl")
            .args(CURL)
            .args(["-f", "-o"])
            .arg(dest)
            .arg(url),
        root,
        &format!("downloading {name} for CLI {version} from {url}"),
    );
    let bytes = std::fs::read(dest).expect("read a downloaded asset");
    let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
    if digest != expected {
        fail(
            root,
            &format!("{name} is {digest}; the release says {expected}"),
        );
    }
    bytes
}

/// The release's JSON, or a failure naming why GitHub withheld it.
fn release(version: &str, root: &Path, tmp: &Path) -> Value {
    // A file, not stdout: curl rewrites it on a retry but would append a retried body to stdout.
    let file = tmp.join("release.json");
    let url = format!("{}/v{version}", releases_base_url());
    let status = run_curl(
        Command::new("curl")
            .args(CURL)
            .args(["-w", "%{http_code}", "-o"])
            .arg(&file)
            .args(["-H", "Accept: application/vnd.github+json"])
            .arg(&url),
        root,
        &format!("looking up CLI v{version} release metadata from {url}"),
    );
    let body = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    let body = body.as_str();
    let message = || {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or_default()
    };
    match status.trim() {
        "200" => serde_json::from_str(body)
            .unwrap_or_else(|e| fail(root, &format!("the v{version} release is not JSON: {e}"))),
        // Not transient, so not `fail`: a re-run never finds a release that doesn't exist.
        "404" => {
            panic!("hyprlayer {version} has no GitHub release; pin `CLI_VERSION` to a released CLI")
        }
        code @ ("403" | "429") => fail(
            root,
            &format!(
                "GitHub refused the v{version} lookup ({code}, likely its unauthenticated rate limit): {}",
                message()
            ),
        ),
        code => fail(
            root,
            &format!(
                "GitHub answered {code} for the v{version} release: {}",
                message()
            ),
        ),
    }
}

fn run_curl(command: &mut Command, root: &Path, what: &str) -> String {
    let output = command
        .output()
        .unwrap_or_else(|e| fail(root, &format!("{what}: failed to spawn curl: {e}")));
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if output.status.code() == Some(CURL_TIMEOUT_EXIT) {
            fail(
                root,
                &format!(
                    "{what} stalled ({detail}); check your network or GitHub status and re-run to retry"
                ),
            );
        }
        fail(root, &format!("{what} failed: {detail}"));
    }
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn run(command: &mut Command, root: &Path, what: &str) -> String {
    let output = command
        .output()
        .unwrap_or_else(|e| fail(root, &format!("{what}: {e}")));
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        fail(root, &format!("{what} failed: {}", stderr.trim()));
    }
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn fail(root: &Path, what: &str) -> ! {
    panic!(
        "{what}\nfilling the shared cache at {} needs the network once per CLI version; re-run to retry",
        root.display()
    )
}
