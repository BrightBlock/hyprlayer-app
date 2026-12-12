use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::env::RuntimePaths;
use crate::error::{CoreError, Result};

const LEDGER_FILE: &str = "runtime-migrations.json";
const CURRENT_VERSION: u64 = 1;
const OPENCODE_REMOVE_GITHUB_COPILOT_DEFAULT_V1: &str = "opencode_remove_github_copilot_default_v1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeMigrationRecord {
    #[serde(rename = "completedAt")]
    pub completed_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ledger {
    version: u64,
    completed: BTreeMap<String, RuntimeMigrationRecord>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            completed: BTreeMap::new(),
        }
    }
}

fn ledger_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(LEDGER_FILE)
}

fn load_ledger(path: &Path) -> Result<Ledger> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Ledger::default()),
        Err(e) => return Err(e.into()),
    };
    let invalid = |detail: String| CoreError::RuntimeMigrationLedgerInvalid {
        path: path.to_path_buf(),
        detail,
    };
    let value: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| invalid(e.to_string()))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| invalid("missing or non-numeric \"version\"".into()))?;
    if version > CURRENT_VERSION {
        return Err(CoreError::RuntimeMigrationLedgerTooNew {
            path: path.to_path_buf(),
            found: version,
            max: CURRENT_VERSION,
        });
    }
    serde_json::from_value(value).map_err(|e| invalid(e.to_string()))
}

fn write_ledger(path: &Path, ledger: &Ledger) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Stamp the version this build actually writes. Echoing back the version read
    // from disk would leave an older ledger claiming its original stamp forever,
    // so a future CURRENT_VERSION bump could never tell an upgraded profile from
    // one written by the newer build.
    let ledger = Ledger {
        version: CURRENT_VERSION,
        completed: ledger.completed.clone(),
    };
    let json = serde_json::to_string_pretty(&ledger).map_err(|e| CoreError::OutputParse {
        program: "runtime migration ledger".into(),
        detail: e.to_string(),
    })?;
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(json.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Runs every tracked runtime migration against the profile's own paths,
/// under the caller's `.runtime.lock`. A malformed or too-new ledger stops
/// here, before any provider config is touched. Each migration mutates its
/// target config atomically and idempotently before the ledger is updated,
/// so a crash between the two safely reruns the migration on the next open.
///
/// A migration whose own mutation fails is logged and left unrecorded — it
/// retries on the next open — rather than failing `open`. These migrations
/// tidy provider config; an unwritable `opencode.json` must not be the reason
/// the app will not launch, which is the resilience the pre-runtime background
/// scrub had. Only a corrupt ledger, which would make *every* later migration
/// decision unsound, is fatal.
pub(crate) fn apply_pending(paths: &RuntimePaths) -> Result<()> {
    let path = ledger_path(&paths.app_data_dir);
    let mut ledger = load_ledger(&path)?;

    if !ledger
        .completed
        .contains_key(OPENCODE_REMOVE_GITHUB_COPILOT_DEFAULT_V1)
    {
        match crate::opencode::support::opencode_remove_github_copilot_default_v1(
            &paths.opencode_config_file,
        ) {
            Ok(_) => {
                tracing::info!(
                    migration = OPENCODE_REMOVE_GITHUB_COPILOT_DEFAULT_V1,
                    "applied runtime migration"
                );
                ledger.completed.insert(
                    OPENCODE_REMOVE_GITHUB_COPILOT_DEFAULT_V1.to_string(),
                    RuntimeMigrationRecord {
                        completed_at: now_ms(),
                    },
                );
                write_ledger(&path, &ledger)?;
            }
            Err(error) => tracing::warn!(
                migration = OPENCODE_REMOVE_GITHUB_COPILOT_DEFAULT_V1,
                path = %paths.opencode_config_file.display(),
                "runtime migration did not apply; retrying on the next open: {error}"
            ),
        }
    }

    Ok(())
}
