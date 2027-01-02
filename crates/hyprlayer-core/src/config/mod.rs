mod profiles;
mod types;

pub use profiles::*;
pub use types::*;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tokio::sync::RwLock;

use crate::error::{CoreError, Result};

pub fn parse_config(raw: &str, path: &Path) -> Result<HyprlayerConfig> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|source| CoreError::ConfigParse {
            path: path.to_path_buf(),
            source,
        })?;

    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    if version > MAX_SUPPORTED_CONFIG_VERSION {
        return Err(CoreError::ConfigVersionTooNew {
            found: version,
            max: MAX_SUPPORTED_CONFIG_VERSION,
        });
    }
    if version < MAX_SUPPORTED_CONFIG_VERSION {
        return Err(CoreError::ConfigNeedsMigration {
            found: version,
            required: MAX_SUPPORTED_CONFIG_VERSION,
        });
    }

    serde_json::from_value(value).map_err(|source| CoreError::ConfigParse {
        path: path.to_path_buf(),
        source,
    })
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Arc<HyprlayerConfig>,
    pub path: PathBuf,
    pub mtime: Option<SystemTime>,
    pub len: u64,
}

pub fn write_bootstrap_config(path: &Path, user: &str, home: &Path) -> Result<()> {
    let repo = crate::repos::expand_user_path(DEFAULT_THOUGHTS_REPO, Some(home))?;
    ensure_thoughts_config(path, user, &repo.to_string_lossy())
}

static CONFIG_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_cli_config_file(config_path: &Path) -> Option<std::fs::File> {
    if let Some(parent) = config_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut name = std::ffi::OsString::from(".");
    name.push(config_path.file_name().unwrap_or("config.json".as_ref()));
    name.push(".lock");
    let lock_path = config_path.with_file_name(name);
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let file = opts.open(&lock_path).ok()?;
    file.lock().ok()?;
    Some(file)
}

pub fn ensure_thoughts_config(path: &Path, user: &str, thoughts_repo: &str) -> Result<()> {
    let _write = CONFIG_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = lock_cli_config_file(path);
    let user = user.trim();
    if user.is_empty() {
        return Err(CoreError::Io(std::io::Error::other(
            "a username is required to write the hyprlayer config",
        )));
    }

    let git_backend = serde_json::json!({
        "kind": "git",
        "thoughtsRepo": thoughts_repo,
        "reposDir": DEFAULT_REPOS_DIR,
        "globalDir": DEFAULT_GLOBAL_DIR
    });

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let value = if path.exists() {
        let raw = std::fs::read_to_string(path)?;
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&raw).map_err(|e| CoreError::ConfigParse {
                path: path.to_path_buf(),
                source: e,
            })?;
        let mut v = serde_json::Value::Object(map);

        let version = v.get("version").and_then(|x| x.as_u64()).unwrap_or(0);
        if version > MAX_SUPPORTED_CONFIG_VERSION {
            return Err(CoreError::ConfigVersionTooNew {
                found: version,
                max: MAX_SUPPORTED_CONFIG_VERSION,
            });
        }
        let has_thoughts = v.get("thoughts").is_some_and(|t| t.is_object());
        if has_thoughts && version < MAX_SUPPORTED_CONFIG_VERSION {
            return Err(CoreError::ConfigNeedsMigration {
                found: version,
                required: MAX_SUPPORTED_CONFIG_VERSION,
            });
        }

        if has_thoughts {
            let t = &mut v["thoughts"];
            t["user"] = user.into();
            if t["backend"]["kind"] == "git" {
                let b = &mut t["backend"];
                b["thoughtsRepo"] = thoughts_repo.into();
                for (key, default) in [
                    ("reposDir", DEFAULT_REPOS_DIR),
                    ("globalDir", DEFAULT_GLOBAL_DIR),
                ] {
                    if b[key].as_str().is_none_or(str::is_empty) {
                        b[key] = default.into();
                    }
                }
            } else {
                t["backend"] = git_backend;
            }
            for key in ["repoMappings", "profiles"] {
                if !t[key].is_object() {
                    t[key] = serde_json::json!({});
                }
            }
        } else {
            v["thoughts"] = serde_json::json!({
                "user": user,
                "backend": git_backend,
                "repoMappings": {},
                "profiles": {}
            });
        }
        if version < MAX_SUPPORTED_CONFIG_VERSION {
            v["version"] = serde_json::json!(MAX_SUPPORTED_CONFIG_VERSION);
        }
        v
    } else {
        serde_json::json!({
            "version": MAX_SUPPORTED_CONFIG_VERSION,
            "thoughts": {
                "user": user,
                "backend": git_backend,
                "repoMappings": {},
                "profiles": {}
            }
        })
    };

    write_config_atomic(path, &value)
}

fn write_config_atomic(path: &Path, value: &serde_json::Value) -> Result<()> {
    let mut name = std::ffi::OsString::from(path.file_name().unwrap_or("config.json".as_ref()));
    name.push(format!(".tmp.{}", std::process::id()));
    let tmp = path.with_file_name(name);
    if let Err(e) = std::fs::write(
        &tmp,
        serde_json::to_string_pretty(value).expect("json value"),
    ) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

pub(crate) fn edit_config(
    path: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> Result<()>,
) -> Result<()> {
    let _write = CONFIG_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let _file_lock = lock_cli_config_file(path);
    let raw = std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CoreError::ConfigMissing {
                path: path.to_path_buf(),
            }
        } else {
            CoreError::Io(e)
        }
    })?;
    let mut value: serde_json::Value =
        serde_json::from_str(&raw).map_err(|source| CoreError::ConfigParse {
            path: path.to_path_buf(),
            source,
        })?;

    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    if version > MAX_SUPPORTED_CONFIG_VERSION {
        return Err(CoreError::ConfigVersionTooNew {
            found: version,
            max: MAX_SUPPORTED_CONFIG_VERSION,
        });
    }
    if version < MAX_SUPPORTED_CONFIG_VERSION {
        return Err(CoreError::ConfigNeedsMigration {
            found: version,
            required: MAX_SUPPORTED_CONFIG_VERSION,
        });
    }

    let root = value
        .as_object_mut()
        .ok_or_else(|| CoreError::OutputParse {
            program: "config edit".into(),
            detail: "config root is not an object".into(),
        })?;
    edit(root)?;

    write_config_atomic(path, &value)
}

pub struct ConfigService {
    path: PathBuf,
    home: PathBuf,
    cache: RwLock<Option<LoadedConfig>>,
}

impl ConfigService {
    pub fn new(path: PathBuf, home: PathBuf) -> Self {
        Self {
            path,
            home,
            cache: RwLock::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    pub async fn load(&self) -> Result<LoadedConfig> {
        let meta = tokio::fs::metadata(&self.path).await.ok();
        let mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);

        if let Some(cached) = self.cache.read().await.as_ref()
            && cached.mtime.is_some()
            && cached.mtime == mtime
            && cached.len == len
        {
            return Ok(cached.clone());
        }

        let raw = tokio::fs::read_to_string(&self.path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::ConfigMissing {
                    path: self.path.clone(),
                }
            } else {
                CoreError::Io(e)
            }
        })?;

        let config = parse_config(&raw, &self.path)?;
        let loaded = LoadedConfig {
            config: Arc::new(config),
            path: self.path.clone(),
            mtime,
            len,
        };
        *self.cache.write().await = Some(loaded.clone());
        Ok(loaded)
    }

    pub async fn invalidate(&self) {
        *self.cache.write().await = None;
    }
}
