//! The CLI's agent bundle, fetched once per CLI version and copied into each
//! sandbox, so the CLI's first call there has nothing to download.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) const CLI_VERSION: &str = "1.6.5";

const RELEASES: &str = "https://api.github.com/repos/BrightBlock/hyprlayer-cli/releases/tags";
const KINDS: [&str; 2] = ["claude", "codex"];
/// Bounded, because a stalled fetch would hold the cache lock for every test process.
const CURL: [&str; 7] = [
    "-sSL",
    "--connect-timeout",
    "10",
    "--max-time",
    "120",
    "--retry",
    "2",
];

pub(crate) fn cli() -> &'static Path {
    static CLI: OnceLock<PathBuf> = OnceLock::new();
    CLI.get_or_init(|| {
        let file = format!("hyprlayer{}", std::env::consts::EXE_SUFFIX);
        cached("cli", CLI_VERSION, |root, tmp| {
            let release = release(CLI_VERSION, root, tmp);
            let name = release_binary();
            let downloaded = tmp.join(&name);
            let bytes = download(&release, &name, &downloaded, root);
            hyprlayer_core::process::write_executable(&tmp.join(&file), bytes)
                .expect("stage the CLI");
            std::fs::remove_file(&downloaded).expect("remove the downloaded CLI");
        })
        .join(file)
    })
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
            .arg(cache)
            .arg(dest)
            .status()
            .expect("run cp");
        assert!(status.success(), "copying {} failed", cache.display());
    }
    #[cfg(windows)]
    copy_tree(cache, dest);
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

fn cache(version: &str) -> &'static Path {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(|| {
        cached("cli-assets", version, |root, tmp| {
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
                );
                std::fs::remove_file(&tarball).expect("remove a downloaded bundle");
            }
        })
    })
}

fn cached(kind: &str, version: &str, fill: impl FnOnce(&Path, &Path)) -> PathBuf {
    let root = crate::journey::target_dir().join("e2e").join(kind);
    let dir = root.join(version);
    if dir.is_dir() {
        return dir;
    }
    std::fs::create_dir_all(&root).expect("create the CLI cache");
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".lock"))
        .expect("open the CLI cache lock");
    lock.lock().expect("lock the CLI cache");
    if dir.is_dir() {
        return dir;
    }
    // Under the lock no other fill runs, so any temp dir is a failed fill's.
    for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().contains(".tmp-") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    let tmp = root.join(format!("{version}.tmp-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("create the CLI cache temp dir");
    fill(&root, &tmp);
    std::fs::rename(&tmp, &dir).expect("publish the CLI cache");
    dir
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
    run(
        Command::new("curl")
            .args(CURL)
            .args(["-f", "-o"])
            .arg(dest)
            .arg(url),
        root,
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
    let status = run(
        Command::new("curl")
            .args(CURL)
            .args(["-w", "%{http_code}", "-o"])
            .arg(&file)
            .args(["-H", "Accept: application/vnd.github+json"])
            .arg(format!("{RELEASES}/v{version}")),
        root,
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

fn run(command: &mut Command, root: &Path) -> String {
    let output = command
        .output()
        .unwrap_or_else(|e| fail(root, &format!("{command:?}: {e}")));
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        fail(root, &format!("{command:?} failed: {}", stderr.trim()));
    }
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn fail(root: &Path, what: &str) -> ! {
    panic!(
        "{what}\nfilling {} needs the network once per CLI version; re-run to retry",
        root.display()
    )
}
