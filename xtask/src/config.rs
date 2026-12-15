//! Where the release's configuration and secrets live, and the variables it reads. Every signing or personal
//! value comes from the environment, which `release.env` in the config dir or a CI runner's variables set:
//! the repo holds no defaults, and the preflight names each one a run lacks.

use crate::names::parse_env;
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Who needs a variable.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// A real publish on macOS: signing and notarizing.
    MacPublish,
    /// Any real publish or retract: the pushes.
    Publish,
    Optional,
}

pub struct Var {
    pub name: &'static str,
    pub need: Need,
    pub what: &'static str,
}

pub const VARS: &[Var] = &[
    Var {
        name: "APPLE_SIGNING_IDENTITY",
        need: Need::MacPublish,
        what: "the Developer ID Application identity's full name, as `security find-identity -v -p codesigning` prints it",
    },
    Var {
        name: "APPLE_API_KEY",
        need: Need::MacPublish,
        what: "the App Store Connect API key id; its key file is <config dir>/AuthKey_<id>.p8",
    },
    Var {
        name: "APPLE_API_ISSUER",
        need: Need::MacPublish,
        what: "the App Store Connect issuer id (a UUID)",
    },
    Var {
        name: "HYPRLAYER_WEBSITE_REPO",
        need: Need::Publish,
        what: "owner/name of the website repo that serves updates/*.json",
    },
    Var {
        name: "GH_TOKEN",
        need: Need::Publish,
        what: "a GitHub token that can push to the releases, website and tap repos; <config dir>/gh-token sets it",
    },
    Var {
        name: "HYPRLAYER_AUR_MAINTAINER",
        need: Need::Optional,
        what: "the AUR packages' `# Maintainer:` line, as `Name <address>`; none without it",
    },
    Var {
        name: "HYPRLAYER_RELEASE_AUTHOR_NAME",
        need: Need::Optional,
        what: "the author of the website, tap and AUR commits; git's user.name without it",
    },
    Var {
        name: "HYPRLAYER_RELEASE_AUTHOR_EMAIL",
        need: Need::Optional,
        what: "that author's address; git's user.email without it",
    },
    Var {
        name: "HYPRLAYER_DISCORD_WEBHOOK_URL",
        need: Need::Optional,
        what: "the Discord #announcements webhook a stable release posts to (a secret: keep it in release.env, mode 600); without it the publish prints the post to paste",
    },
    Var {
        name: "HYPRLAYER_UPDATER_KEY_PATH",
        need: Need::Optional,
        what: "the updater's minisign key file (default <config dir>/hyprlayer_updater.key); or the key itself in HYPRLAYER_UPDATER_KEY (password in HYPRLAYER_UPDATER_KEY_PASSWORD)",
    },
    Var {
        name: "AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET, HYPRLAYER_SIGNING_ENDPOINT, HYPRLAYER_SIGNING_ACCOUNT, HYPRLAYER_SIGNING_PROFILE",
        need: Need::Optional,
        what: "all six Authenticode-sign the Windows build; a stable release needs them (docs/RELEASING.md)",
    },
    Var {
        name: "HYPRLAYER_RELEASE_CONFIG",
        need: Need::Optional,
        what: "the config dir itself (default ~/.config/hyprlayer-release)",
    },
    Var {
        name: "HYPRLAYER_RELEASE_KEYCHAIN",
        need: Need::Optional,
        what: "the release keychain (default ~/Library/Keychains/hyprlayer-release.keychain-db)",
    },
    Var {
        name: "HYPRLAYER_NOTARY_TIMEOUT",
        need: Need::Optional,
        what: "how long one run waits on Apple's notary (default 2h); a re-run resumes the same submission",
    },
];

pub fn vars_help() -> String {
    VARS.iter()
        .map(|v| {
            let need = match v.need {
                Need::MacPublish => "publish (macOS)",
                Need::Publish => "publish, retract",
                Need::Optional => "optional",
            };
            format!("  {}\n      {need}: {}", v.name, v.what)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub struct Config {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub keychain: PathBuf,
    pub cache: PathBuf,
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Where a release keeps its builds, its state and its changelog draft: never committed.
pub fn out_dir(root: &Path) -> PathBuf {
    root.join("target/desktop-release")
}

/// What `load_env` and `zig::setup` add for xtask and every command it runs. It lives here and goes
/// to each child through `Command::envs`, so xtask never writes its own environment.
static OVERLAY: Mutex<BTreeMap<String, OsString>> = Mutex::new(BTreeMap::new());

fn overlay() -> MutexGuard<'static, BTreeMap<String, OsString>> {
    OVERLAY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets `name` for `env` and for every command started from here on.
pub fn set_env(name: &str, value: impl Into<OsString>) {
    overlay().insert(name.to_string(), value.into());
}

/// `name` as xtask's commands see it: the overlay first, then the process's environment.
pub fn env_os(name: &str) -> Option<OsString> {
    let set = overlay().get(name).cloned();
    set.or_else(|| std::env::var_os(name))
}

pub fn env(name: &str) -> Option<String> {
    env_os(name)
        .and_then(|v| v.into_string().ok())
        .filter(|v| !v.trim().is_empty())
}

/// The overlay, for a child's `Command::envs`.
pub fn child_env() -> Vec<(String, OsString)> {
    overlay()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

impl Config {
    pub fn new(root: &Path) -> Self {
        let xdg = |var: &str, fallback: &str| {
            env(var)
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join(fallback))
        };
        Self {
            root: root.to_path_buf(),
            dir: env("HYPRLAYER_RELEASE_CONFIG")
                .map(PathBuf::from)
                .unwrap_or_else(|| xdg("XDG_CONFIG_HOME", ".config").join("hyprlayer-release")),
            keychain: env("HYPRLAYER_RELEASE_KEYCHAIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join("Library/Keychains/hyprlayer-release.keychain-db")),
            cache: xdg("XDG_CACHE_HOME", ".cache").join("hyprlayer-release"),
        }
    }

    pub fn out(&self) -> PathBuf {
        out_dir(&self.root)
    }

    /// Loads release.env into the overlay (a variable already set wins), GH_TOKEN from gh-token, the
    /// notary key's path from its id, and git's GitHub credential from GH_TOKEN, so every child process
    /// sees them.
    pub fn load_env(&self) -> Result<()> {
        // The test hosts, as scripts/hosts.sh loads them, so the checks can name them.
        let hosts = env("HL_HOSTS_ENV").map(PathBuf::from).unwrap_or_else(|| {
            env("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join(".config"))
                .join("hyprlayer-dev/hosts.env")
        });
        if let Ok(text) = std::fs::read_to_string(hosts) {
            parse_env(&text)
                .into_iter()
                .filter(|(k, _)| k.starts_with("HL_") && env(k).is_none())
                .for_each(|(k, v)| set_env(&k, v));
        }
        let file = self.dir.join("release.env");
        if let Ok(text) = std::fs::read_to_string(&file) {
            check_private(&file)?;
            parse_env(&text)
                .into_iter()
                .filter(|(k, _)| env(k).is_none())
                .for_each(|(k, v)| set_env(&k, v));
        }
        if env("GH_TOKEN").is_none() {
            let token_file = self.dir.join("gh-token");
            if let Ok(token) = std::fs::read_to_string(&token_file) {
                check_private(&token_file)?;
                set_env("GH_TOKEN", token.trim());
            }
        }
        // An ssh session's PATH lacks Docker Desktop's bin, and docker then cannot find its credential helper.
        let docker_bin = Path::new("/Applications/Docker.app/Contents/Resources/bin");
        if cfg!(target_os = "macos")
            && docker_bin.is_dir()
            && !crate::cmd::have("docker-credential-desktop")
        {
            let path = env_os("PATH").unwrap_or_default();
            let paths =
                std::iter::once(docker_bin.to_path_buf()).chain(std::env::split_paths(&path));
            let joined = std::env::join_paths(paths)?;
            set_env("PATH", joined);
        }
        if let (None, Some(id)) = (env("APPLE_API_KEY_PATH"), env("APPLE_API_KEY")) {
            let key = self.notary_key_path(&id);
            set_env("APPLE_API_KEY_PATH", key);
        }
        if env("GH_TOKEN").is_some() {
            // For this process tree only: the empty helper drops osxkeychain, which an ssh session cannot open.
            [
                ("GIT_CONFIG_COUNT", "2"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_CONFIG_KEY_0", "credential.https://github.com.helper"),
                ("GIT_CONFIG_VALUE_0", ""),
                ("GIT_CONFIG_KEY_1", "credential.https://github.com.helper"),
                ("GIT_CONFIG_VALUE_1", "!gh auth git-credential"),
            ]
            .into_iter()
            .for_each(|(k, v)| set_env(k, v));
        }
        Ok(())
    }

    /// The notary key file, named after the configured key id, inside the config dir.
    pub fn notary_key_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("AuthKey_{id}.p8"))
    }

    pub fn keychain_password(&self) -> Result<String> {
        let file = self.dir.join("keychain-password");
        let text = std::fs::read_to_string(&file).map_err(|_| {
            anyhow::anyhow!("no {}: run `cargo xtask setup-mac-signing`", file.display())
        })?;
        check_private(&file)?;
        Ok(text.trim_end_matches('\n').to_string())
    }
}

/// The variables a run with `needs` lacks.
pub fn missing(needs: &[Need]) -> Vec<&'static str> {
    VARS.iter()
        .filter(|v| needs.contains(&v.need) && env(v.name).is_none())
        .map(|v| v.name)
        .collect()
}

pub fn require(needs: &[Need], dir: &Path) -> Result<()> {
    let missing = missing(needs);
    if !missing.is_empty() {
        bail!(
            "set {} in {}/release.env or the environment (`cargo xtask help` lists every variable)",
            missing.join(", "),
            dir.display()
        );
    }
    Ok(())
}

/// A secret file readable by its owner alone.
#[cfg(unix)]
pub fn check_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        bail!(
            "{} is mode {mode:o}: chmod 600 it, since it holds a secret",
            path.display()
        );
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn check_private(_: &Path) -> Result<()> {
    Ok(())
}

/// The file mode, for a warning about a key file others can read.
#[cfg(unix)]
pub fn mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
pub fn mode(_: &Path) -> Option<u32> {
    None
}
