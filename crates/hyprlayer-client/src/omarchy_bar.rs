use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;

pub const PLUGIN_ID: &str = "hyprlayer.status";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const MARKER_FILE: &str = ".hyprlayer-managed.json";
pub const RECORD_FILE: &str = "omarchy-bar.json";

const MARKER_FORMAT: u32 = 1;
const OUTPUT_CAP: usize = 64 * 1024;
const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PUT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_CONFIRM_OFF_DELAY: Duration = Duration::from_secs(3);
const RESCAN_RETRY_DELAY: Duration = Duration::from_millis(200);

const NOTE_MISSING_BIN: &str = "The omarchy command was not found.";
const NOTE_SHELL_NOT_RUNNING: &str = "The Omarchy bar is not running.";
const NOTE_SHELL_TIMEOUT: &str = "The Omarchy bar did not respond.";
const NOTE_SHELL_JSON_INVALID: &str = "Omarchy's shell.json is invalid.";
const NOTE_SHELL_JSON_UNREADABLE: &str = "Could not read Omarchy's shell.json.";
const NOTE_FOREIGN_PLUGIN: &str = "Another plugin already uses hyprlayer.status.";
const NOTE_EDITED_NOT_OVERWRITTEN: &str = "Plugin files were edited and are not overwritten.";
const NOTE_EDITED_KEPT: &str = "Plugin files were edited and were kept.";
const NOTE_WRITE_FAILED: &str = "Could not write to Omarchy's plugins folder.";
const NOTE_VALIDATE_FAILED: &str = "The Hyprlayer bar plugin failed Omarchy validation.";
const NOTE_PUT_FAILED: &str = "Omarchy did not place Hyprlayer on the bar.";

const BUNDLED_FILES: &[(&str, &[u8])] = &[
    (
        "FeedService.qml",
        include_bytes!("../../../packaging/omarchy/hyprlayer.status/FeedService.qml"),
    ),
    (
        "Mark.qml",
        include_bytes!("../../../packaging/omarchy/hyprlayer.status/Mark.qml"),
    ),
    (
        "Panel.qml",
        include_bytes!("../../../packaging/omarchy/hyprlayer.status/Panel.qml"),
    ),
    (
        "manifest.json",
        include_bytes!("../../../packaging/omarchy/hyprlayer.status/manifest.json"),
    ),
    (
        "qmldir",
        include_bytes!("../../../packaging/omarchy/hyprlayer.status/qmldir"),
    ),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordState {
    #[default]
    NeverPlaced,
    Placed,
    Off,
}

impl RecordState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NeverPlaced => "neverPlaced",
            Self::Placed => "placed",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RecordFile {
    state: RecordState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkerFile {
    pub format: u32,
    pub app_version: String,
    pub plugin_version: String,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BarStatus {
    pub on: bool,
    pub can_toggle: bool,
    pub record: RecordState,
    pub note: Option<String>,
    pub note_is_error: bool,
    #[serde(skip)]
    pub transient_failure: bool,
}

impl BarStatus {
    pub fn dev_build() -> Self {
        Self {
            on: false,
            can_toggle: false,
            record: RecordState::NeverPlaced,
            note: Some("Development builds do not manage the Omarchy bar.".into()),
            note_is_error: false,
            transient_failure: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PluginAssets {
    pub app_version: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

impl PluginAssets {
    pub fn bundled(app_version: impl Into<String>) -> Self {
        let files = BTreeMap::from_iter(
            BUNDLED_FILES
                .iter()
                .map(|(name, bytes)| ((*name).to_string(), bytes.to_vec())),
        );
        Self {
            app_version: app_version.into(),
            files,
        }
    }

    pub fn hashes(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .map(|(name, bytes)| (name.clone(), sha256_hex(bytes)))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct ManagerConfig {
    pub omarchy_config_dir: PathBuf,
    pub app_data_dir: PathBuf,
    pub omarchy_bin: PathBuf,
    pub assets: PluginAssets,
    pub command_timeout: Duration,
    pub put_timeout: Duration,
    pub confirm_off_delay: Duration,
}

impl ManagerConfig {
    pub fn new(
        omarchy_config_dir: PathBuf,
        app_data_dir: PathBuf,
        omarchy_bin: PathBuf,
        app_version: impl Into<String>,
    ) -> Self {
        Self {
            omarchy_config_dir,
            app_data_dir,
            omarchy_bin,
            assets: PluginAssets::bundled(app_version),
            command_timeout: DEFAULT_CMD_TIMEOUT,
            put_timeout: DEFAULT_PUT_TIMEOUT,
            confirm_off_delay: DEFAULT_CONFIRM_OFF_DELAY,
        }
    }

    pub fn plugins_dir(&self) -> PathBuf {
        self.omarchy_config_dir.join("plugins")
    }

    pub fn plugin_dir(&self) -> PathBuf {
        self.plugins_dir().join(PLUGIN_ID)
    }

    pub fn shell_json_path(&self) -> PathBuf {
        self.omarchy_config_dir.join("shell.json")
    }

    pub fn record_path(&self) -> PathBuf {
        self.app_data_dir.join(RECORD_FILE)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FolderState {
    Absent,
    ManagedUnmodified { up_to_date: bool },
    ManagedEdited,
    Foreign,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedPlugin {
    id: String,
    #[serde(default)]
    enabled: bool,
}

struct CmdOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

enum CmdError {
    NotFound,
    Timeout,
    Spawn(String),
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn load_record(app_data_dir: &Path) -> Result<RecordState, String> {
    let path = app_data_dir.join(RECORD_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RecordState::NeverPlaced),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    let parsed: RecordFile = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    Ok(parsed.state)
}

fn save_record(app_data_dir: &Path, state: RecordState) -> Result<(), String> {
    std::fs::create_dir_all(app_data_dir)
        .map_err(|e| format!("could not create {}: {e}", app_data_dir.display()))?;
    let path = app_data_dir.join(RECORD_FILE);
    let tmp = app_data_dir.join(format!(
        "{RECORD_FILE}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let json = serde_json::to_string_pretty(&RecordFile { state })
        .map_err(|e| format!("could not encode record: {e}"))?;
    let write = (|| -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.write_all(b"\n")?;
        let _ = file.sync_all();
        Ok(())
    })();
    if let Err(e) = write.and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("could not write {}: {e}", path.display()));
    }
    Ok(())
}

pub fn validate_shell_json(path: &Path) -> Result<(), &'static str> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(NOTE_SHELL_JSON_UNREADABLE),
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Err(NOTE_SHELL_JSON_INVALID);
    };
    let Some(obj) = value.as_object() else {
        return Err(NOTE_SHELL_JSON_INVALID);
    };
    if obj.get("version").and_then(|v| v.as_i64()) != Some(1) {
        return Err(NOTE_SHELL_JSON_INVALID);
    }
    let Some(bar) = obj.get("bar").and_then(|v| v.as_object()) else {
        return Err(NOTE_SHELL_JSON_INVALID);
    };
    if !bar.get("layout").is_some_and(|v| v.is_object()) {
        return Err(NOTE_SHELL_JSON_INVALID);
    }
    Ok(())
}

pub fn shell_json_contains_plugin(path: &Path) -> Option<bool> {
    let bytes = std::fs::read(path).ok()?;
    let value = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
    let obj = value.as_object()?;
    if obj.get("version").and_then(|v| v.as_i64()) != Some(1) {
        return None;
    }
    let layout = obj.get("bar")?.as_object()?.get("layout")?.as_object()?;
    let mut saw_array = false;
    for section in layout.values() {
        let Some(entries) = section.as_array() else {
            continue;
        };
        saw_array = true;
        for entry in entries {
            let id = entry
                .as_str()
                .or_else(|| entry.as_object().and_then(|m| m.get("id")?.as_str()));
            if id == Some(PLUGIN_ID) {
                return Some(true);
            }
        }
    }
    saw_array.then_some(false)
}

fn parse_leftover_pid(name: &str, prefix: &str) -> Option<u32> {
    name.strip_prefix(prefix)?
        .split('.')
        .next()?
        .parse::<u32>()
        .ok()
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid == std::process::id() {
        return true;
    }
    if pid == 0 {
        return false;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: kill(pid, 0) sends no signal and only checks whether the process exists.
    let rc = unsafe { kill(pid, 0) };
    rc == 0 || io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
}

#[cfg(not(unix))]
fn process_alive(pid: u32) -> bool {
    pid == std::process::id()
}

fn recover_leftovers(cfg: &ManagerConfig) {
    let plugins_dir = cfg.plugins_dir();
    let Ok(entries) = std::fs::read_dir(&plugins_dir) else {
        return;
    };
    let old_prefix = format!(".{PLUGIN_ID}.old.");
    let tmp_prefix = format!(".{PLUGIN_ID}.tmp.");
    let mut old_candidates = Vec::new();
    let mut tmp_candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if let Some(pid) = parse_leftover_pid(name, &old_prefix) {
            if !process_alive(pid) {
                let modified = entry.metadata().ok().and_then(|m| m.modified().ok());
                old_candidates.push((modified, name.to_string(), entry.path()));
            }
        } else if let Some(pid) = parse_leftover_pid(name, &tmp_prefix)
            && !process_alive(pid)
        {
            tmp_candidates.push(entry.path());
        }
    }
    old_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let plugin_dir = cfg.plugin_dir();
    let missing = matches!(
        std::fs::symlink_metadata(&plugin_dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    );
    let mut restored_path: Option<PathBuf> = None;
    if missing {
        for (_, _, path) in &old_candidates {
            if matches!(
                inspect_folder(path, &cfg.assets),
                FolderState::ManagedUnmodified { .. }
            ) {
                if std::fs::rename(path, &plugin_dir).is_ok() {
                    restored_path = Some(path.clone());
                }
                break;
            }
        }
    }

    for (_, _, path) in old_candidates {
        if restored_path.as_ref() == Some(&path) {
            continue;
        }
        if matches!(
            inspect_folder(&path, &cfg.assets),
            FolderState::ManagedUnmodified { .. }
        ) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
    for path in tmp_candidates {
        if matches!(
            inspect_folder(&path, &cfg.assets),
            FolderState::ManagedUnmodified { .. }
        ) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn inspect_folder(plugin_dir: &Path, assets: &PluginAssets) -> FolderState {
    let meta = match std::fs::symlink_metadata(plugin_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FolderState::Absent,
        Err(_) => return FolderState::Foreign,
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return FolderState::Foreign;
    }
    let marker_path = plugin_dir.join(MARKER_FILE);
    let Ok(marker_meta) = std::fs::symlink_metadata(&marker_path) else {
        return FolderState::Foreign;
    };
    if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
        return FolderState::Foreign;
    }
    let Ok(marker_bytes) = std::fs::read(&marker_path) else {
        return FolderState::Foreign;
    };
    let Ok(marker) = serde_json::from_slice::<MarkerFile>(&marker_bytes) else {
        return FolderState::Foreign;
    };
    if marker.format != MARKER_FORMAT {
        return FolderState::Foreign;
    }

    let Ok(entries) = std::fs::read_dir(plugin_dir) else {
        return FolderState::ManagedEdited;
    };
    let mut seen = BTreeSet::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return FolderState::ManagedEdited;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == MARKER_FILE {
            continue;
        }
        let Ok(file_meta) = std::fs::symlink_metadata(entry.path()) else {
            return FolderState::ManagedEdited;
        };
        if file_meta.file_type().is_symlink() || !file_meta.is_file() {
            return FolderState::ManagedEdited;
        }
        let Some(expected_hash) = marker.files.get(&name) else {
            return FolderState::ManagedEdited;
        };
        let Ok(bytes) = std::fs::read(entry.path()) else {
            return FolderState::ManagedEdited;
        };
        if sha256_hex(&bytes) != *expected_hash {
            return FolderState::ManagedEdited;
        }
        seen.insert(name);
    }
    if seen.len() != marker.files.len() {
        return FolderState::ManagedEdited;
    }
    let up_to_date = marker.app_version == assets.app_version && marker.files == assets.hashes();
    FolderState::ManagedUnmodified { up_to_date }
}

async fn read_capped(mut reader: impl tokio::io::AsyncRead + Unpin, cap: usize) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let take = n.min(cap.saturating_sub(buf.len()));
                if take > 0 {
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn run_omarchy(
    cfg: &ManagerConfig,
    args: &[&str],
    timeout: Duration,
) -> Result<CmdOutput, CmdError> {
    let mut cmd = Command::new(&cfg.omarchy_bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(CmdError::NotFound),
        Err(e) => return Err(CmdError::Spawn(e.to_string())),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_task = tokio::spawn(async move {
        match stdout {
            Some(s) => read_capped(s, OUTPUT_CAP).await,
            None => String::new(),
        }
    });
    let err_task = tokio::spawn(async move {
        match stderr {
            Some(s) => read_capped(s, OUTPUT_CAP).await,
            None => String::new(),
        }
    });
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = out_task.await.unwrap_or_default();
            let stderr = err_task.await.unwrap_or_default();
            Ok(CmdOutput {
                success: status.success(),
                stdout,
                stderr,
            })
        }
        Ok(Err(e)) => {
            out_task.abort();
            err_task.abort();
            Err(CmdError::Spawn(e.to_string()))
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(250), child.wait()).await;
            out_task.abort();
            err_task.abort();
            Err(CmdError::Timeout)
        }
    }
}

fn classify_cmd_error(err: CmdError) -> String {
    match err {
        CmdError::NotFound => NOTE_MISSING_BIN.to_string(),
        CmdError::Timeout => NOTE_SHELL_TIMEOUT.to_string(),
        CmdError::Spawn(msg) => format!("Could not run omarchy: {msg}"),
    }
}

fn classify_shell_stderr(stderr: &str, fallback: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("not running") || lower.contains("not ready") {
        return NOTE_SHELL_NOT_RUNNING.to_string();
    }
    if lower.contains("not responding") {
        return NOTE_SHELL_TIMEOUT.to_string();
    }
    stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| fallback.to_string(), str::to_string)
}

async fn query_bar_enabled(cfg: &ManagerConfig) -> Result<bool, String> {
    let output = run_omarchy(cfg, &["plugin", "list", "--json"], cfg.command_timeout)
        .await
        .map_err(classify_cmd_error)?;
    if !output.success {
        return Err(classify_shell_stderr(
            &output.stderr,
            NOTE_SHELL_NOT_RUNNING,
        ));
    }
    let plugins: Vec<ListedPlugin> = serde_json::from_str(output.stdout.trim())
        .map_err(|_| "Could not read the Omarchy plugin list.".to_string())?;
    Ok(plugins.iter().any(|p| p.id == PLUGIN_ID && p.enabled))
}

async fn validate_plugin_dir(cfg: &ManagerConfig, dir: &Path) -> Result<(), String> {
    let dir_str = dir
        .to_str()
        .ok_or_else(|| "Plugin path is not valid UTF-8.".to_string())?;
    let output = run_omarchy(cfg, &["plugin", "validate", dir_str], cfg.command_timeout)
        .await
        .map_err(classify_cmd_error)?;
    if !output.success {
        return Err(NOTE_VALIDATE_FAILED.to_string());
    }
    Ok(())
}

async fn rescan_plugins(cfg: &ManagerConfig) -> Result<(), String> {
    let output = run_omarchy(
        cfg,
        &["shell", "shell", "rescanPlugins"],
        cfg.command_timeout,
    )
    .await
    .map_err(classify_cmd_error)?;
    if !output.success {
        return Err(classify_shell_stderr(
            &output.stderr,
            "Could not rescan Omarchy plugins.",
        ));
    }
    Ok(())
}

fn write_staging_dir(plugins_dir: &Path, assets: &PluginAssets) -> Result<PathBuf, String> {
    std::fs::create_dir_all(plugins_dir).map_err(|_| NOTE_WRITE_FAILED.to_string())?;
    // WHY: leading dot makes Omarchy's plugin watcher ignore the staging folder until renamed.
    let staging = plugins_dir.join(format!(
        ".{PLUGIN_ID}.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&staging).map_err(|_| NOTE_WRITE_FAILED.to_string())?;
    let write_all = (|| -> io::Result<()> {
        for (name, bytes) in &assets.files {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staging.join(name))?;
            file.write_all(bytes)?;
        }
        let marker = MarkerFile {
            format: MARKER_FORMAT,
            app_version: assets.app_version.clone(),
            plugin_version: PLUGIN_VERSION.to_string(),
            files: assets.hashes(),
        };
        let marker_json = serde_json::to_string_pretty(&marker).map_err(io::Error::other)?;
        let mut marker_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staging.join(MARKER_FILE))?;
        marker_file.write_all(marker_json.as_bytes())?;
        marker_file.write_all(b"\n")?;
        Ok(())
    })();
    if write_all.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(NOTE_WRITE_FAILED.to_string());
    }
    Ok(staging)
}

enum SwapError {
    WriteFailed,
    Edited,
    Foreign,
}

enum InstallError {
    Message(String),
    Edited,
    Foreign,
}

fn swap_staging_dir(
    plugins_dir: &Path,
    staging: &Path,
    target: &Path,
    assets: &PluginAssets,
    replace_existing: bool,
) -> Result<(), SwapError> {
    if !replace_existing {
        if std::fs::rename(staging, target).is_err() {
            let _ = std::fs::remove_dir_all(staging);
            return Err(SwapError::WriteFailed);
        }
        return Ok(());
    }
    let backup = plugins_dir.join(format!(
        ".{PLUGIN_ID}.old.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    if std::fs::rename(target, &backup).is_err() {
        let _ = std::fs::remove_dir_all(staging);
        return Err(SwapError::WriteFailed);
    }
    match inspect_folder(&backup, assets) {
        FolderState::ManagedUnmodified { .. } => {}
        FolderState::ManagedEdited => {
            let _ = std::fs::rename(&backup, target);
            let _ = std::fs::remove_dir_all(staging);
            return Err(SwapError::Edited);
        }
        FolderState::Foreign | FolderState::Absent => {
            let _ = std::fs::rename(&backup, target);
            let _ = std::fs::remove_dir_all(staging);
            return Err(SwapError::Foreign);
        }
    }
    if std::fs::rename(staging, target).is_err() {
        let _ = std::fs::rename(&backup, target);
        let _ = std::fs::remove_dir_all(staging);
        return Err(SwapError::WriteFailed);
    }
    let _ = std::fs::remove_dir_all(&backup);
    Ok(())
}

async fn install_or_refresh_files(
    cfg: &ManagerConfig,
    replace_existing: bool,
) -> Result<(), InstallError> {
    let plugins_dir = cfg.plugins_dir();
    let staging = write_staging_dir(&plugins_dir, &cfg.assets).map_err(InstallError::Message)?;
    if let Err(err) = validate_plugin_dir(cfg, &staging).await {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(InstallError::Message(err));
    }
    match swap_staging_dir(
        &plugins_dir,
        &staging,
        &cfg.plugin_dir(),
        &cfg.assets,
        replace_existing,
    ) {
        Ok(()) => {}
        Err(SwapError::WriteFailed) => {
            return Err(InstallError::Message(NOTE_WRITE_FAILED.to_string()));
        }
        Err(SwapError::Edited) => return Err(InstallError::Edited),
        Err(SwapError::Foreign) => return Err(InstallError::Foreign),
    }
    rescan_plugins(cfg).await.map_err(InstallError::Message)?;
    Ok(())
}

async fn put_on_bar(cfg: &ManagerConfig) -> Result<(), String> {
    let mut output = run_omarchy(cfg, &["bar", "put", PLUGIN_ID], cfg.put_timeout)
        .await
        .map_err(classify_cmd_error)?;
    if !output.success && output.stderr.contains("is not a known widget") {
        rescan_plugins(cfg).await?;
        tokio::time::sleep(RESCAN_RETRY_DELAY).await;
        output = run_omarchy(cfg, &["bar", "put", PLUGIN_ID], cfg.put_timeout)
            .await
            .map_err(classify_cmd_error)?;
    }
    // WHY: omarchy-bar `cmd_put` exits 0 with a stderr notice when the shell is absent or not ready.
    if !output.success || output.stderr.contains("was not put on the bar") {
        return Err(classify_shell_stderr(&output.stderr, NOTE_PUT_FAILED));
    }
    if !query_bar_enabled(cfg).await? {
        return Err(NOTE_PUT_FAILED.to_string());
    }
    Ok(())
}

async fn disable_on_bar(cfg: &ManagerConfig) -> Result<(), String> {
    let output = run_omarchy(cfg, &["plugin", "disable", PLUGIN_ID], cfg.command_timeout)
        .await
        .map_err(classify_cmd_error)?;
    if !output.success {
        if output.stderr.contains("is not known") && !query_bar_enabled(cfg).await? {
            return Ok(());
        }
        return Err(classify_shell_stderr(
            &output.stderr,
            "Could not remove Hyprlayer from the Omarchy bar.",
        ));
    }
    Ok(())
}

fn is_transient_reason(reason: &str) -> bool {
    reason == NOTE_SHELL_NOT_RUNNING || reason == NOTE_SHELL_TIMEOUT
}

fn blocked_status(on: bool, record: RecordState, reason: String) -> BarStatus {
    let transient_failure = is_transient_reason(&reason);
    BarStatus {
        on,
        can_toggle: false,
        record,
        note: Some(reason),
        note_is_error: true,
        transient_failure,
    }
}

fn install_error_status(on: bool, record: RecordState, err: InstallError) -> BarStatus {
    match err {
        InstallError::Message(reason) => blocked_status(on, record, reason),
        InstallError::Edited => BarStatus {
            on,
            can_toggle: true,
            record,
            note: Some(NOTE_EDITED_NOT_OVERWRITTEN.to_string()),
            note_is_error: false,
            transient_failure: false,
        },
        InstallError::Foreign => blocked_status(on, record, NOTE_FOREIGN_PLUGIN.to_string()),
    }
}

async fn confirm_removed_from_bar(cfg: &ManagerConfig) -> Result<bool, String> {
    match shell_json_contains_plugin(&cfg.shell_json_path()) {
        Some(true) => Ok(false),
        Some(false) => Ok(true),
        None => {
            tokio::time::sleep(cfg.confirm_off_delay).await;
            Ok(!query_bar_enabled(cfg).await?)
        }
    }
}

fn persist_record_or_warn(cfg: &ManagerConfig, state: RecordState) {
    if let Err(e) = save_record(&cfg.app_data_dir, state) {
        log::warn!("omarchy bar: {e}");
    }
}

pub async fn sync_on_startup(cfg: &ManagerConfig) -> BarStatus {
    recover_leftovers(cfg);
    let record = match load_record(&cfg.app_data_dir) {
        Ok(state) => state,
        Err(e) => {
            log::warn!("omarchy bar: {e}");
            return blocked_status(
                false,
                RecordState::Off,
                "Could not read bar preference.".into(),
            );
        }
    };
    if let Err(reason) = validate_shell_json(&cfg.shell_json_path()) {
        return blocked_status(record == RecordState::Placed, record, reason.to_string());
    }
    let on_bar = match query_bar_enabled(cfg).await {
        Ok(on) => on,
        Err(reason) => return blocked_status(record == RecordState::Placed, record, reason),
    };
    match inspect_folder(&cfg.plugin_dir(), &cfg.assets) {
        FolderState::Foreign => blocked_status(on_bar, record, NOTE_FOREIGN_PLUGIN.to_string()),
        FolderState::ManagedEdited => {
            let (effective_on, next_record) = match (record, on_bar) {
                (RecordState::Placed, false) => match confirm_removed_from_bar(cfg).await {
                    Ok(true) => {
                        persist_record_or_warn(cfg, RecordState::Off);
                        (false, RecordState::Off)
                    }
                    Ok(false) => (true, RecordState::Placed),
                    Err(reason) => return blocked_status(true, record, reason),
                },
                (RecordState::Off, true) => {
                    persist_record_or_warn(cfg, RecordState::Placed);
                    (true, RecordState::Placed)
                }
                _ => (on_bar, record),
            };
            BarStatus {
                on: effective_on,
                can_toggle: true,
                record: next_record,
                note: Some(NOTE_EDITED_NOT_OVERWRITTEN.to_string()),
                note_is_error: false,
                transient_failure: false,
            }
        }
        FolderState::Absent => match record {
            RecordState::NeverPlaced => {
                if let Err(err) = install_or_refresh_files(cfg, false).await {
                    return install_error_status(false, record, err);
                }
                if !on_bar && let Err(reason) = put_on_bar(cfg).await {
                    return blocked_status(false, record, reason);
                }
                persist_record_or_warn(cfg, RecordState::Placed);
                BarStatus {
                    on: true,
                    can_toggle: true,
                    record: RecordState::Placed,
                    note: None,
                    note_is_error: false,
                    transient_failure: false,
                }
            }
            RecordState::Placed => {
                if !on_bar {
                    match confirm_removed_from_bar(cfg).await {
                        Ok(true) => {
                            persist_record_or_warn(cfg, RecordState::Off);
                            return BarStatus {
                                on: false,
                                can_toggle: true,
                                record: RecordState::Off,
                                note: None,
                                note_is_error: false,
                                transient_failure: false,
                            };
                        }
                        Ok(false) => {}
                        Err(reason) => return blocked_status(true, record, reason),
                    }
                }
                if let Err(err) = install_or_refresh_files(cfg, false).await {
                    return install_error_status(true, record, err);
                }
                BarStatus {
                    on: true,
                    can_toggle: true,
                    record: RecordState::Placed,
                    note: None,
                    note_is_error: false,
                    transient_failure: false,
                }
            }
            RecordState::Off => BarStatus {
                on: false,
                can_toggle: true,
                record: RecordState::Off,
                note: None,
                note_is_error: false,
                transient_failure: false,
            },
        },
        FolderState::ManagedUnmodified { up_to_date } => match record {
            RecordState::NeverPlaced => {
                if !up_to_date && let Err(err) = install_or_refresh_files(cfg, true).await {
                    return install_error_status(on_bar, record, err);
                }
                if !on_bar {
                    if up_to_date && let Err(reason) = rescan_plugins(cfg).await {
                        return blocked_status(false, record, reason);
                    }
                    if let Err(reason) = put_on_bar(cfg).await {
                        return blocked_status(false, record, reason);
                    }
                }
                persist_record_or_warn(cfg, RecordState::Placed);
                BarStatus {
                    on: true,
                    can_toggle: true,
                    record: RecordState::Placed,
                    note: None,
                    note_is_error: false,
                    transient_failure: false,
                }
            }
            RecordState::Placed => {
                if !on_bar {
                    match confirm_removed_from_bar(cfg).await {
                        Ok(true) => {
                            persist_record_or_warn(cfg, RecordState::Off);
                            return BarStatus {
                                on: false,
                                can_toggle: true,
                                record: RecordState::Off,
                                note: None,
                                note_is_error: false,
                                transient_failure: false,
                            };
                        }
                        Ok(false) => {}
                        Err(reason) => return blocked_status(true, record, reason),
                    }
                }
                if !up_to_date && let Err(err) = install_or_refresh_files(cfg, true).await {
                    return install_error_status(true, record, err);
                }
                BarStatus {
                    on: true,
                    can_toggle: true,
                    record: RecordState::Placed,
                    note: None,
                    note_is_error: false,
                    transient_failure: false,
                }
            }
            RecordState::Off => {
                if on_bar {
                    if !up_to_date && let Err(err) = install_or_refresh_files(cfg, true).await {
                        return install_error_status(true, RecordState::Placed, err);
                    }
                    persist_record_or_warn(cfg, RecordState::Placed);
                    return BarStatus {
                        on: true,
                        can_toggle: true,
                        record: RecordState::Placed,
                        note: None,
                        note_is_error: false,
                        transient_failure: false,
                    };
                }
                BarStatus {
                    on: false,
                    can_toggle: true,
                    record: RecordState::Off,
                    note: None,
                    note_is_error: false,
                    transient_failure: false,
                }
            }
        },
    }
}

pub async fn refresh_status(cfg: &ManagerConfig) -> BarStatus {
    let record = match load_record(&cfg.app_data_dir) {
        Ok(state) => state,
        Err(e) => {
            log::warn!("omarchy bar: {e}");
            return blocked_status(
                false,
                RecordState::Off,
                "Could not read bar preference.".into(),
            );
        }
    };
    if let Err(reason) = validate_shell_json(&cfg.shell_json_path()) {
        return blocked_status(record == RecordState::Placed, record, reason.to_string());
    }
    let on_bar = match query_bar_enabled(cfg).await {
        Ok(on) => on,
        Err(reason) => return blocked_status(record == RecordState::Placed, record, reason),
    };
    let (effective_on, next_record) = match (record, on_bar) {
        (RecordState::Placed, false) => match confirm_removed_from_bar(cfg).await {
            Ok(true) => {
                persist_record_or_warn(cfg, RecordState::Off);
                (false, RecordState::Off)
            }
            Ok(false) => (true, RecordState::Placed),
            Err(reason) => return blocked_status(true, record, reason),
        },
        (RecordState::Off, true) => {
            persist_record_or_warn(cfg, RecordState::Placed);
            (true, RecordState::Placed)
        }
        _ => (on_bar, record),
    };
    match inspect_folder(&cfg.plugin_dir(), &cfg.assets) {
        FolderState::Foreign => {
            blocked_status(effective_on, next_record, NOTE_FOREIGN_PLUGIN.to_string())
        }
        FolderState::ManagedEdited => BarStatus {
            on: effective_on,
            can_toggle: true,
            record: next_record,
            note: Some(NOTE_EDITED_NOT_OVERWRITTEN.to_string()),
            note_is_error: false,
            transient_failure: false,
        },
        FolderState::Absent | FolderState::ManagedUnmodified { .. } => BarStatus {
            on: effective_on,
            can_toggle: true,
            record: next_record,
            note: None,
            note_is_error: false,
            transient_failure: false,
        },
    }
}

pub async fn set_enabled(cfg: &ManagerConfig, enabled: bool) -> BarStatus {
    let record = load_record(&cfg.app_data_dir).unwrap_or(RecordState::Off);
    if let Err(reason) = validate_shell_json(&cfg.shell_json_path()) {
        return blocked_status(record == RecordState::Placed, record, reason.to_string());
    }
    let on_bar = match query_bar_enabled(cfg).await {
        Ok(on) => on,
        Err(reason) => return blocked_status(record == RecordState::Placed, record, reason),
    };
    let folder = inspect_folder(&cfg.plugin_dir(), &cfg.assets);
    if folder == FolderState::Foreign {
        return blocked_status(on_bar, record, NOTE_FOREIGN_PLUGIN.to_string());
    }
    if !enabled {
        if on_bar && let Err(reason) = disable_on_bar(cfg).await {
            return blocked_status(true, record, reason);
        }
        let note = match inspect_folder(&cfg.plugin_dir(), &cfg.assets) {
            FolderState::ManagedUnmodified { .. } => {
                let backup = cfg.plugins_dir().join(format!(
                    ".{PLUGIN_ID}.old.{}.{}",
                    std::process::id(),
                    uuid::Uuid::new_v4()
                ));
                if std::fs::rename(cfg.plugin_dir(), &backup).is_err() {
                    return blocked_status(false, RecordState::Off, NOTE_WRITE_FAILED.to_string());
                }
                match inspect_folder(&backup, &cfg.assets) {
                    FolderState::ManagedUnmodified { .. } => {
                        if std::fs::remove_dir_all(&backup).is_err() {
                            let _ = std::fs::rename(&backup, cfg.plugin_dir());
                            return blocked_status(
                                false,
                                RecordState::Off,
                                NOTE_WRITE_FAILED.to_string(),
                            );
                        }
                        let _ = rescan_plugins(cfg).await;
                        None
                    }
                    FolderState::ManagedEdited => {
                        let _ = std::fs::rename(&backup, cfg.plugin_dir());
                        Some(NOTE_EDITED_KEPT.to_string())
                    }
                    FolderState::Foreign | FolderState::Absent => {
                        let _ = std::fs::rename(&backup, cfg.plugin_dir());
                        return blocked_status(
                            false,
                            RecordState::Off,
                            NOTE_FOREIGN_PLUGIN.to_string(),
                        );
                    }
                }
            }
            FolderState::ManagedEdited => Some(NOTE_EDITED_KEPT.to_string()),
            FolderState::Absent | FolderState::Foreign => None,
        };
        persist_record_or_warn(cfg, RecordState::Off);
        return BarStatus {
            on: false,
            can_toggle: true,
            record: RecordState::Off,
            note,
            note_is_error: false,
            transient_failure: false,
        };
    }

    let (note, replace_existing, write_files) = match folder {
        FolderState::Absent => (None, false, true),
        FolderState::ManagedUnmodified { up_to_date } => (None, true, !up_to_date),
        FolderState::ManagedEdited => (Some(NOTE_EDITED_NOT_OVERWRITTEN.to_string()), false, false),
        FolderState::Foreign => {
            return blocked_status(on_bar, record, NOTE_FOREIGN_PLUGIN.to_string());
        }
    };
    let mut final_note = note;
    if write_files {
        match install_or_refresh_files(cfg, replace_existing).await {
            Ok(()) => {}
            Err(InstallError::Edited) => {
                final_note = Some(NOTE_EDITED_NOT_OVERWRITTEN.to_string());
            }
            Err(err) => return install_error_status(on_bar, record, err),
        }
    } else {
        if let Err(reason) = validate_plugin_dir(cfg, &cfg.plugin_dir()).await {
            return blocked_status(on_bar, record, reason);
        }
        if let Err(reason) = rescan_plugins(cfg).await {
            return blocked_status(on_bar, record, reason);
        }
    }
    if !on_bar && let Err(reason) = put_on_bar(cfg).await {
        return blocked_status(false, record, reason);
    }
    persist_record_or_warn(cfg, RecordState::Placed);
    BarStatus {
        on: true,
        can_toggle: true,
        record: RecordState::Placed,
        note: final_note,
        note_is_error: false,
        transient_failure: false,
    }
}
