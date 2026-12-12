use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::error::Result;
use crate::process::Exec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "lowercase")]
pub enum BinaryKind {
    Hyprlayer,
    Claude,
    OpenCode,
    Codex,
    Gh,
    Git,
    Ollama,
}

impl BinaryKind {
    pub const ALL: [BinaryKind; 7] = [
        BinaryKind::Hyprlayer,
        BinaryKind::Claude,
        BinaryKind::OpenCode,
        BinaryKind::Codex,
        BinaryKind::Gh,
        BinaryKind::Git,
        BinaryKind::Ollama,
    ];

    pub fn command_name(self) -> &'static str {
        match self {
            BinaryKind::Hyprlayer => "hyprlayer",
            BinaryKind::Claude => "claude",
            BinaryKind::OpenCode => "opencode",
            BinaryKind::Codex => "codex",
            BinaryKind::Gh => "gh",
            BinaryKind::Git => "git",
            BinaryKind::Ollama => "ollama",
        }
    }

    fn min_version(self) -> Option<(&'static str, [u64; 3])> {
        match self {
            BinaryKind::Claude => Some(("2.1.0", [2, 1, 0])),
            // OpenCode 2's server API; 1.x (`opencode-ai`) speaks the retired v1 API.
            BinaryKind::OpenCode => Some(("2.4.0", [2, 4, 0])),
            BinaryKind::Codex => Some(("0.155.1", [0, 155, 1])),
            _ => None,
        }
    }

    fn requires_version(self) -> bool {
        matches!(self, BinaryKind::Hyprlayer)
    }

    /// A version that doesn't parse can't be told from an unsupported one, so it is refused.
    fn refuses_unknown_version(self) -> bool {
        matches!(self, BinaryKind::OpenCode)
    }

    pub fn optional(self) -> bool {
        matches!(
            self,
            BinaryKind::Gh | BinaryKind::OpenCode | BinaryKind::Codex | BinaryKind::Ollama
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum BinaryState {
    Ok,
    Missing,
    TooOld { min: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct BinaryStatus {
    pub kind: BinaryKind,
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
    pub state: BinaryState,
    pub optional: bool,
    pub overridden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryFingerprint {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
}

/// A probe's answer and the file it was asked of.
#[derive(Clone)]
struct Probed {
    status: BinaryStatus,
    file: Option<BinaryFingerprint>,
}

pub struct BinaryResolver {
    augmented_path: RwLock<OsString>,
    overrides: RwLock<HashMap<BinaryKind, PathBuf>>,
    cache: RwLock<HashMap<BinaryKind, Probed>>,
    generation: AtomicU64,
    cwd: PathBuf,
    #[cfg_attr(not(unix), allow(dead_code))]
    shell: Option<OsString>,
}

impl BinaryResolver {
    pub fn initialize(
        environment: &crate::env::RuntimeEnvironment,
        overrides: HashMap<BinaryKind, PathBuf>,
    ) -> Self {
        let mut segments: Vec<PathBuf> = Vec::new();
        if let Some(process_path) = environment.var("PATH") {
            segments.extend(
                env::split_paths(process_path).filter(|p| !super::appimage::is_appdir_path(p)),
            );
        }
        segments.extend(well_known_dirs(environment));

        Self {
            augmented_path: RwLock::new(join_deduped(segments)),
            overrides: RwLock::new(overrides),
            cache: RwLock::new(HashMap::new()),
            generation: AtomicU64::new(0),
            cwd: environment.process_cwd.clone(),
            shell: environment.var("SHELL").map(OsString::from),
        }
    }

    pub async fn enrich_with_login_shell(&self) -> bool {
        #[cfg(unix)]
        {
            let Some(shell_path) = capture_login_shell_path(self.shell.as_deref()).await else {
                return false;
            };
            let mut segments: Vec<PathBuf> =
                env::split_paths(&*self.augmented_path.read().await).collect();
            segments.extend(env::split_paths(&shell_path));
            let merged = join_deduped(segments);

            let mut current = self.augmented_path.write().await;
            if *current == merged {
                return false;
            }
            *current = merged;
            drop(current);
            self.generation.fetch_add(1, Ordering::SeqCst);
            self.cache.write().await.clear();
            true
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub async fn augmented_path(&self) -> OsString {
        self.augmented_path.read().await.clone()
    }

    /// What a child merges over the inherited env: the augmented `PATH`, then
    /// `overlay`. git needs it too: its filters, hooks and helpers resolve on it.
    pub async fn child_env(&self, overlay: Vec<(String, String)>) -> Vec<(String, String)> {
        let path = self.augmented_path().await.to_string_lossy().into_owned();
        std::iter::once(("PATH".to_string(), path))
            .chain(overlay)
            .collect()
    }

    pub async fn resolve(&self, kind: BinaryKind) -> Option<PathBuf> {
        if let Some(p) = self.overrides.read().await.get(&kind) {
            return Some(p.clone());
        }
        let path = self.augmented_path.read().await.clone();
        which_in_augmented(kind.command_name(), &path, &self.cwd)
    }

    /// Where `kind` resolves to a runnable file, and when that file last
    /// changed: enough to notice an install without running anything.
    pub async fn fingerprint(&self, kind: BinaryKind) -> Option<BinaryFingerprint> {
        let path = self.resolve(kind).await.filter(|p| is_runnable(p))?;
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        Some(BinaryFingerprint { path, modified })
    }

    pub async fn require(&self, kind: BinaryKind) -> Result<PathBuf> {
        let status = self.status(kind).await;
        match (&status.state, &status.path) {
            (BinaryState::Ok, Some(path)) => Ok(PathBuf::from(path)),
            (BinaryState::TooOld { .. }, _) if kind == BinaryKind::OpenCode => {
                Err(crate::CoreError::OpencodeUnsupported {
                    found: status
                        .version
                        .unwrap_or_else(|| "of an unknown version".into()),
                })
            }
            (BinaryState::TooOld { min }, _) => Err(crate::CoreError::BinaryTooOld {
                name: kind.command_name().into(),
                found: status.version.unwrap_or_else(|| "unknown".into()),
                min: min.clone(),
            }),
            _ => Err(crate::CoreError::BinaryMissing {
                name: kind.command_name().into(),
            }),
        }
    }

    pub async fn status(&self, kind: BinaryKind) -> BinaryStatus {
        let cached = self.cache.read().await.get(&kind).cloned();
        if let Some(hit) = cached {
            if self.still_holds(kind, &hit).await {
                return hit.status;
            }
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let file = self.fingerprint(kind).await;
        let status = self.probe(kind).await;
        if generation == self.generation.load(Ordering::SeqCst) {
            let probed = Probed {
                status: status.clone(),
                file,
            };
            self.cache.write().await.insert(kind, probed);
        }
        status
    }

    /// The rescan loop watches only required tools, so an optional one's answer holds only
    /// while the file it came from is unchanged, and a missing one is always looked for
    /// again. Neither look runs a process.
    async fn still_holds(&self, kind: BinaryKind, hit: &Probed) -> bool {
        !kind.optional() || (hit.file.is_some() && hit.file == self.fingerprint(kind).await)
    }

    pub async fn status_all(&self) -> Vec<BinaryStatus> {
        let [a, b, c, d, e, f, g] = BinaryKind::ALL;
        let (a, b, c, d, e, f, g) = tokio::join!(
            self.status(a),
            self.status(b),
            self.status(c),
            self.status(d),
            self.status(e),
            self.status(f),
            self.status(g)
        );
        vec![a, b, c, d, e, f, g]
    }

    pub async fn set_override(&self, kind: BinaryKind, path: Option<PathBuf>) {
        let mut overrides = self.overrides.write().await;
        match path {
            Some(p) => {
                overrides.insert(kind, p);
            }
            None => {
                overrides.remove(&kind);
            }
        }
        drop(overrides);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.write().await.remove(&kind);
    }

    pub async fn redetect(&self) {
        // A tool installed since startup may sit in a directory only the
        // shell's rc files add, which the `PATH` captured at startup lacks.
        self.enrich_with_login_shell().await;
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cache.write().await.clear();
    }

    async fn probe(&self, kind: BinaryKind) -> BinaryStatus {
        let overridden = self.overrides.read().await.contains_key(&kind);
        let Some(path) = self.resolve(kind).await else {
            return missing_status(kind, overridden);
        };
        // `resolve` takes an override on trust, so a directory, a deleted file, or a
        // non-executable can reach here. Only `hyprlayer` requires a version, so for
        // every other kind an unrunnable path would otherwise probe to `None` and
        // fall through `state_for` to `Ok` — reported as "Found" with no version.
        if !is_runnable(&path) {
            return missing_status(kind, overridden);
        }

        let version = probe_version(&path).await;
        let state = state_for(kind, version.as_deref());
        if state == BinaryState::Missing {
            return missing_status(kind, overridden);
        }

        BinaryStatus {
            kind,
            name: kind.command_name().into(),
            path: Some(path.display().to_string()),
            version,
            state,
            optional: kind.optional(),
            overridden,
        }
    }
}

#[cfg(unix)]
fn is_runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_runnable(path: &Path) -> bool {
    path.is_file()
}

fn missing_status(kind: BinaryKind, overridden: bool) -> BinaryStatus {
    BinaryStatus {
        kind,
        name: kind.command_name().into(),
        path: None,
        version: None,
        state: BinaryState::Missing,
        optional: kind.optional(),
        overridden,
    }
}

fn state_for(kind: BinaryKind, version: Option<&str>) -> BinaryState {
    match (version, kind.min_version()) {
        (Some(v), Some((min_str, min))) => {
            let parsed = parse_semver(v);
            if parsed.is_some_and(|found| found < min)
                || (parsed.is_none() && kind.refuses_unknown_version())
            {
                BinaryState::TooOld {
                    min: min_str.to_string(),
                }
            } else {
                BinaryState::Ok
            }
        }
        (None, _) if kind.requires_version() => BinaryState::Missing,
        (None, Some((min_str, _))) if kind.refuses_unknown_version() => BinaryState::TooOld {
            min: min_str.to_string(),
        },
        _ => BinaryState::Ok,
    }
}

fn join_deduped(mut segments: Vec<PathBuf>) -> OsString {
    let mut seen = std::collections::HashSet::new();
    segments.retain(|p| !p.as_os_str().is_empty() && seen.insert(p.clone()));
    env::join_paths(segments).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

fn is_cargo_build_dir(dir: &Path) -> bool {
    dir.join(".fingerprint").is_dir() || dir.join(".cargo-lock").is_file()
}

// Exclude Cargo output without blacklisting install dirs such as /usr/bin.
fn build_artifact_dirs(exe: Option<&Path>) -> Vec<PathBuf> {
    let Some(dir) = exe.and_then(Path::parent) else {
        return Vec::new();
    };
    let root = match dir.file_name() {
        Some(name) if name == "deps" => dir.parent().unwrap_or(dir),
        _ => dir,
    };
    if !is_cargo_build_dir(root) {
        return Vec::new();
    }
    [root.to_path_buf(), root.join("deps")]
        .into_iter()
        .filter_map(|d| d.canonicalize().ok())
        .collect()
}

fn which_in_augmented(name: &str, augmented_path: &OsString, cwd: &Path) -> Option<PathBuf> {
    let forbidden = build_artifact_dirs(env::current_exe().ok().as_deref());
    let is_build_artifact = |p: &PathBuf| {
        if forbidden.is_empty() {
            return false;
        }
        p.canonicalize()
            .ok()
            .and_then(|c| c.parent().map(PathBuf::from))
            .is_some_and(|parent| forbidden.contains(&parent))
    };

    #[cfg(windows)]
    {
        if let Ok(mut hits) = which::which_in_all(format!("{name}.exe"), Some(augmented_path), cwd)
        {
            if let Some(exe) = hits.find(|p| !is_build_artifact(p)) {
                return Some(exe);
            }
        }
    }

    let found = which::which_in_all(name, Some(augmented_path), cwd)
        .ok()?
        .find(|p| !is_build_artifact(p));
    found
}

// XDG_DATA_HOME/APPDATA/LOCALAPPDATA are read from the supplied `RuntimeEnvironment`
// rather than via `dirs::data_dir()`/`dirs::data_local_dir()`, which would read the
// process environment ambiently; the fallbacks below mirror what those functions
// compute from the same variables.
fn well_known_dirs(environment: &crate::env::RuntimeEnvironment) -> Vec<PathBuf> {
    let home = &environment.home_dir;
    let common = [
        ".local/bin",
        ".cargo/bin",
        ".claude/local",
        ".opencode/bin",
        ".bun/bin",
        ".volta/bin",
    ]
    .into_iter()
    .map(|seg| home.join(seg));

    #[cfg(target_os = "macos")]
    let platform = [
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    #[cfg(target_os = "windows")]
    let platform = [
        environment
            .var("LOCALAPPDATA")
            .map(|local| PathBuf::from(local).join("Programs")),
        Some(home.join("scoop").join("shims")),
        environment.var("LOCALAPPDATA").map(|local| {
            PathBuf::from(local)
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
        }),
        environment
            .var("APPDATA")
            .map(|appdata| PathBuf::from(appdata).join("npm")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let platform = [
        Some(PathBuf::from("/usr/local/bin")),
        Some(PathBuf::from("/home/linuxbrew/.linuxbrew/bin")),
        Some(home.join(".linuxbrew").join("bin")),
        Some(PathBuf::from("/var/lib/flatpak/exports/bin")),
        Some(PathBuf::from("/snap/bin")),
        Some(home.join(".nix-profile").join("bin")),
        Some(
            environment
                .var("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share"))
                .join("flatpak")
                .join("exports")
                .join("bin"),
        ),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();

    common.chain(platform).collect()
}

#[cfg(unix)]
async fn capture_login_shell_path(shell: Option<&std::ffi::OsStr>) -> Option<OsString> {
    use super::login_shell::{login_command, speaks_sh, LoginCommand};
    /// What a non-sh shell's profile prints comes before it, as sh prints it after the exec.
    const MARK: &str = "hyprlayer-login-path:";
    let shell = shell
        .map(PathBuf::from)
        .unwrap_or_else(|| "/bin/zsh".into());
    let sh = speaks_sh(&shell);
    let line = if sh {
        r#"printf %s "$PATH""#.to_string()
    } else {
        format!(r#"printf '%s%s' '{MARK}' "$PATH""#)
    };
    let LoginCommand { program, args } = login_command(&shell, &line, true);
    let output = Exec::new(program)
        .args(args)
        .timeout(Duration::from_secs(8))
        .run_unchecked()
        .await
        .ok()?;
    let path = if sh {
        Some(output.stdout.trim())
    } else {
        output.stdout.rsplit_once(MARK).map(|(_, path)| path.trim())
    };
    path.filter(|path| output.exit_code == Some(0) && !path.is_empty())
        .map(OsString::from)
}

async fn probe_version(path: &PathBuf) -> Option<String> {
    let output = Exec::new(path)
        .arg("--version")
        .timeout(Duration::from_secs(5))
        .run_unchecked()
        .await
        .ok()?;
    if output.exit_code != Some(0) {
        return None;
    }
    let line = output.stdout.lines().next()?.trim();
    line.split_whitespace()
        .find(|tok| parse_semver(tok).is_some())
        .map(|s| s.to_string())
}

pub(crate) fn parse_semver(s: &str) -> Option<[u64; 3]> {
    let core = s.trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    Some([major, minor, patch])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::RuntimeEnvironment;

    fn real_environment() -> RuntimeEnvironment {
        RuntimeEnvironment {
            home_dir: dirs::home_dir().unwrap_or_default(),
            process_cwd: std::env::current_dir().unwrap_or_default(),
            process_env: std::env::vars_os().collect(),
            env_overlay: Default::default(),
        }
    }

    #[test]
    fn parses_version_tokens() {
        assert_eq!(parse_semver("2.1.173"), Some([2, 1, 173]));
        assert_eq!(parse_semver("v2.62.0"), Some([2, 62, 0]));
        assert_eq!(parse_semver("2.49"), Some([2, 49, 0]));
        assert_eq!(parse_semver("1.5.6-beta+abc"), Some([1, 5, 6]));
        assert_eq!(parse_semver("version"), None);
    }

    #[test]
    fn versionless_hyprlayer_is_missing_but_third_party_stays_present() {
        assert_eq!(state_for(BinaryKind::Hyprlayer, None), BinaryState::Missing);
        assert_eq!(
            state_for(BinaryKind::Hyprlayer, Some("1.5.6")),
            BinaryState::Ok
        );
        assert_eq!(state_for(BinaryKind::Git, None), BinaryState::Ok);
        assert_eq!(state_for(BinaryKind::Gh, None), BinaryState::Ok);
    }

    #[test]
    fn an_installed_app_forbids_nothing() {
        assert!(build_artifact_dirs(Some(Path::new("/usr/bin/Hyprlayer"))).is_empty());
        assert!(build_artifact_dirs(Some(Path::new("/usr/local/bin/Hyprlayer"))).is_empty());
        assert!(build_artifact_dirs(None).is_empty());
    }

    #[test]
    fn a_cargo_profile_dir_is_still_forbidden() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("target").join("debug");
        std::fs::create_dir_all(profile.join(".fingerprint")).unwrap();
        std::fs::create_dir_all(profile.join("deps")).unwrap();

        for exe in [profile.join("Hyprlayer"), profile.join("deps/Hyprlayer")] {
            let forbidden = build_artifact_dirs(Some(&exe));
            assert!(
                forbidden.contains(&profile.canonicalize().unwrap()),
                "{exe:?} must forbid the profile dir"
            );
            assert!(
                forbidden.contains(&profile.join("deps").canonicalize().unwrap()),
                "{exe:?} must forbid the deps copy"
            );
        }
    }

    #[test]
    fn a_bin_dir_that_merely_looks_like_a_target_is_not_forbidden() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("target").join("release");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(build_artifact_dirs(Some(&dir.join("Hyprlayer"))).is_empty());
    }

    #[test]
    fn version_floor_still_flags_too_old() {
        assert_eq!(
            state_for(BinaryKind::Claude, Some("2.0.9")),
            BinaryState::TooOld {
                min: "2.1.0".into()
            }
        );
        assert_eq!(
            state_for(BinaryKind::Claude, Some("2.1.0")),
            BinaryState::Ok
        );
    }

    #[test]
    fn codex_version_floor_still_flags_too_old() {
        assert_eq!(
            state_for(BinaryKind::Codex, Some("0.155.0")),
            BinaryState::TooOld {
                min: "0.155.1".into()
            }
        );
        assert_eq!(
            state_for(BinaryKind::Codex, Some("0.155.1")),
            BinaryState::Ok
        );
    }

    #[test]
    fn opencode_below_2_4_unparseable_or_v1_is_unsupported() {
        let min = "2.4.0".to_string();
        for found in [
            Some("2.3.2"),
            Some("1.19.6"),
            Some("1.0.224"),
            Some("nightly"),
            None,
        ] {
            assert_eq!(
                state_for(BinaryKind::OpenCode, found),
                BinaryState::TooOld { min: min.clone() },
                "{found:?}"
            );
        }
        for found in ["2.4.0", "2.4.1", "v2.5.0", "3.0.0"] {
            assert_eq!(
                state_for(BinaryKind::OpenCode, Some(found)),
                BinaryState::Ok,
                "{found}"
            );
        }
        let error = crate::CoreError::OpencodeUnsupported {
            found: "1.19.6".into(),
        };
        assert_eq!(
            error.to_string(),
            "`opencode` 1.19.6 is not supported; hyprlayer runs OpenCode 2 (@opencode/cli 2.4 or later)."
        );
        assert_eq!(
            error.remedy().as_deref(),
            Some("Install @opencode/cli 2.4 or later.")
        );
    }

    #[tokio::test]
    async fn requiring_an_unsupported_opencode_fails_before_any_spawn() {
        let dir = std::env::temp_dir().join(format!("hl-oc-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let resolver = BinaryResolver::initialize(&real_environment(), HashMap::new());
        for (version, found) in [("1.19.6", "1.19.6"), ("garbled", "of an unknown version")] {
            let bin = dir.join(format!("opencode-{version}"));
            crate::process::write_executable(&bin, format!("#!/bin/sh\necho {version}\n")).unwrap();
            resolver.set_override(BinaryKind::OpenCode, Some(bin)).await;
            match resolver.require(BinaryKind::OpenCode).await {
                Err(crate::CoreError::OpencodeUnsupported { found: got }) => assert_eq!(got, found),
                other => panic!("{version}: expected OpencodeUnsupported, got {other:?}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_override_that_cannot_be_run_reports_missing_for_every_kind() {
        let dir = std::env::temp_dir();
        let absent = dir.join("hyprlayer-no-such-binary-9f3a");
        let not_executable = dir.join("hyprlayer-not-executable-9f3a");
        std::fs::write(&not_executable, b"#!/bin/sh\necho nope\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&not_executable, std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }

        for kind in BinaryKind::ALL {
            for bogus in [dir.clone(), absent.clone(), not_executable.clone()] {
                let resolver = BinaryResolver::initialize(&real_environment(), HashMap::new());
                resolver.set_override(kind, Some(bogus.clone())).await;
                let status = resolver.status(kind).await;
                assert_eq!(
                    status.state,
                    BinaryState::Missing,
                    "{kind:?} with override {bogus:?} must not report healthy"
                );
                assert!(status.overridden, "{kind:?} keeps its manual-path flag");
                assert_eq!(status.path, None, "{kind:?} reports no usable path");
                assert!(resolver.require(kind).await.is_err());
            }
        }

        let _ = std::fs::remove_file(&not_executable);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_optional_tool_upgraded_or_removed_outside_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("codex");
        let install = |version: &str| {
            crate::process::write_executable(&bin, format!("#!/bin/sh\necho {version}\n")).unwrap();
        };
        let resolver = BinaryResolver::initialize(&real_environment(), HashMap::new());
        resolver
            .set_override(BinaryKind::Codex, Some(bin.clone()))
            .await;
        let state = || async { resolver.status(BinaryKind::Codex).await.state };

        assert_eq!(state().await, BinaryState::Missing);
        install("0.1.0");
        assert!(matches!(state().await, BinaryState::TooOld { .. }));
        install("999.0.0");
        assert_eq!(state().await, BinaryState::Ok);
        std::fs::remove_file(&bin).unwrap();
        assert_eq!(state().await, BinaryState::Missing);
    }

    #[tokio::test]
    async fn resolves_git_on_dev_machines() {
        let resolver = BinaryResolver::initialize(&real_environment(), HashMap::new());
        let status = resolver.status(BinaryKind::Git).await;
        assert_eq!(
            status.state,
            BinaryState::Ok,
            "git should resolve: {status:?}"
        );
        #[cfg(not(windows))]
        assert!(status.version.is_some());
    }

    #[tokio::test]
    async fn an_override_beats_path() {
        let resolver = BinaryResolver::initialize(&real_environment(), HashMap::new());
        let fake = PathBuf::from("/nonexistent/fake-claude");
        resolver
            .set_override(BinaryKind::Claude, Some(fake.clone()))
            .await;
        assert_eq!(resolver.resolve(BinaryKind::Claude).await, Some(fake));
    }

    /// fish adds this entry only inside `status is-interactive`, which main's `fish -lic` read.
    /// `fish` here is a wrapper that pins HOME to a temp dir.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_path_capture_reads_a_non_sh_shells_interactive_config() {
        use std::os::unix::fs::PermissionsExt;
        let real = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".cache/pr432/shells/fish-dl/fish"))
            .filter(|fish| fish.is_file())
            .or_else(|| which::which("fish").ok());
        let Some(real) = real else {
            eprintln!("skipped: no fish here");
            return;
        };
        let home = tempfile::tempdir().unwrap();
        let only = home.path().join("onlyint");
        let conf = home.path().join(".config/fish");
        std::fs::create_dir_all(&only).unwrap();
        std::fs::create_dir_all(&conf).unwrap();
        std::fs::write(
            conf.join("config.fish"),
            "if status is-interactive\n  fish_add_path -g $HOME/onlyint\nend\n",
        )
        .unwrap();
        let wrapper = home.path().join("fish");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nHOME='{h}' XDG_CONFIG_HOME='{h}/.config' XDG_DATA_HOME='{h}/.local/share' exec '{r}' \"$@\"\n",
                h = home.path().display(),
                r = real.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let captured = capture_login_shell_path(Some(wrapper.as_os_str()))
            .await
            .expect("a PATH");
        assert!(
            env::split_paths(&captured).any(|dir| dir == only),
            "{captured:?}"
        );
    }

    /// tcsh sets `prompt` only when it reads commands from a terminal, never under `-c`, and an
    /// rc's `$<` would eat commands fed on stdin; `.login` holds csh's classic PATH.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_path_capture_reads_a_csh_shells_interactive_and_login_files() {
        use std::os::unix::fs::PermissionsExt;
        let Some(real) = ["tcsh", "csh"]
            .into_iter()
            .find_map(|s| which::which(s).ok())
        else {
            eprintln!("skipped: no tcsh or csh here");
            return;
        };
        let home = tempfile::tempdir().unwrap();
        let dir = |name: &str| home.path().join(name);
        let rc =
            "if ($?prompt) then\n  setenv PATH $HOME/onlyint:$PATH\n  set answer = $<\nendif\n";
        std::fs::write(dir(".tcshrc"), rc).unwrap();
        std::fs::write(dir(".cshrc"), rc).unwrap();
        std::fs::write(dir(".login"), "setenv PATH $HOME/onlylogin:$PATH\n").unwrap();
        let wrapper = dir("csh");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nHOME='{}' exec '{}' \"$@\"\n",
                home.path().display(),
                real.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let captured = capture_login_shell_path(Some(wrapper.as_os_str()))
            .await
            .expect("a PATH");
        let dirs: Vec<PathBuf> = env::split_paths(&captured).collect();
        assert!(
            dirs.contains(&dir("onlyint")) && dirs.contains(&dir("onlylogin")),
            "{captured:?}"
        );
    }

    #[cfg(unix)]
    fn bash_with(home: &std::path::Path, bashrc: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(home.join("onlyint")).unwrap();
        std::fs::write(home.join(".bash_profile"), ". ~/.bashrc\n").unwrap();
        std::fs::write(home.join(".bashrc"), bashrc).unwrap();
        let wrapper = home.join("bash");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nHOME='{}' exec /usr/bin/bash \"$@\"\n",
                home.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        wrapper
    }

    #[cfg(unix)]
    async fn mains_capture(shell: &std::path::Path) -> (Option<String>, Duration) {
        let started = std::time::Instant::now();
        let out = Exec::new(shell)
            .args(["-lic", r#"printf %s "$PATH""#])
            .timeout(Duration::from_secs(8))
            .run_unchecked()
            .await
            .ok()
            .filter(|out| out.exit_code == Some(0) && !out.stdout.trim().is_empty())
            .map(|out| out.stdout.trim().to_string());
        (out, started.elapsed())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_sh_shells_path_capture_is_mains() {
        for bashrc in [
            "case $- in *i*) PATH=$HOME/onlyint:$PATH;; esac\n",
            "case $- in *i*) PATH=$HOME/onlyint:$PATH; read -r answer; read -r x </dev/tty;; esac\n",
            "PATH=$HOME/onlyint:$PATH\ncase $- in *i*) exec /usr/bin/bash --norc --noprofile;; esac\n",
            "export PATH=\n",
        ] {
            let home = tempfile::tempdir().unwrap();
            let shell = bash_with(home.path(), bashrc);
            let (main, _) = mains_capture(&shell).await;
            let head = capture_login_shell_path(Some(shell.as_os_str()))
                .await
                .map(|path| path.to_string_lossy().into_owned());
            assert_eq!(head, main, "bashrc {bashrc:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_sh_shells_path_capture_gives_up_when_mains_does() {
        let home = tempfile::tempdir().unwrap();
        let shell = bash_with(home.path(), "sleep 41.432\n");
        let (_, main) = mains_capture(&shell).await;
        let started = std::time::Instant::now();
        let head = capture_login_shell_path(Some(shell.as_os_str())).await;
        let head_took = started.elapsed();
        let pids = std::process::Command::new("pgrep")
            .args(["-f", "^sleep 41.432$"])
            .output()
            .unwrap();
        for pid in String::from_utf8_lossy(&pids.stdout).split_whitespace() {
            let _ = std::process::Command::new("kill").arg(pid).status();
        }
        assert!(
            head.is_none() && head_took <= main + Duration::from_secs(1),
            "main gave up after {main:?}, head after {head_took:?}"
        );
    }
}
