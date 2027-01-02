//! Which profile this process is: its identifier, dirs, announced identity and server target.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use hyprlayer_client::autostart::Autostart;
use hyprlayer_client::client_identity::{self, ClientIdentity};
use hyprlayer_client::editors::{EditorTarget, Registry};
use hyprlayer_client::hosts::{self, Target};
use hyprlayer_client::paths::AppPaths;
use hyprlayer_client::ssh::{Ssh, SshSetup};
use hyprlayer_client::update::UpdateConfig;
use hyprlayer_core::runtime::release_notes::parse as parse_release_notes;
use hyprlayer_core::system::{self, FullDiskAccess};
use hyprlayer_models::ReleaseNotes;
use hyprlayer_server::APP_IDENTIFIER;

/// The product version the tour and updater compare against, as the webview's `getVersion()`.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

static BUNDLED_NOTES: LazyLock<Option<ReleaseNotes>> = LazyLock::new(|| {
    parse_release_notes(include_str!("../../../changelog.json"))
        .ok()?
        .into_iter()
        .find(|e| e.version == APP_VERSION)
});

/// The running build's version and its changelog entry. `main` takes the bundled one; a test
/// brings its own, so What's New never depends on this crate's version having an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes: Option<ReleaseNotes>,
}

impl Release {
    pub fn bundled() -> Self {
        Self {
            version: APP_VERSION.to_string(),
            notes: BUNDLED_NOTES.clone(),
        }
    }
}

pub fn default_identifier() -> String {
    match option_env!("HYPRLAYER_DESKTOP_IDENTIFIER") {
        _ if cfg!(feature = "packaged") => APP_IDENTIFIER.to_string(),
        Some(baked) if !baked.is_empty() => baked.to_string(),
        _ => format!("{APP_IDENTIFIER}.dev"),
    }
}

/// How this process was launched. `HYPRLAYER_APP_*_DIR` are not read: a shell may export the
/// release profile's, and the supervisor would then evict that profile's server.
#[derive(Debug, Default)]
pub struct Launch {
    pub identifier: Option<String>,
    pub profile_dir: Option<PathBuf>,
    pub attach: Option<PathBuf>,
    pub open: Option<crate::notify::Target>,
}

pub const USAGE: &str = "usage: hyprlayer-native [--identifier <id>] [--profile-dir <dir>] [--attach <server-data-dir>] [--open <target>] | watch --json [--identifier <id>] [--profile-dir <dir>]
  --identifier   profile identifier (default ai.brightblock.hyprlayer when packaged, else ai.brightblock.hyprlayer.dev
                 or the identifier the build baked in)
  --profile-dir  keep config, data and logs under <dir>/{config,data,logs} instead of the identifier's dirs
  --attach       attach to the server already running on that data dir; never spawn or replace one
  --open         open a specific session, terminal, queue, workstream, or server target (JSON)
  watch --json   stream merged live status for this machine and configured remote hosts as newline JSON";

impl Launch {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut launch = Self::default();
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "--identifier" => launch.identifier = Some(value()?),
                "--profile-dir" => launch.profile_dir = Some(value()?.into()),
                "--attach" => launch.attach = Some(value()?.into()),
                "--open" => {
                    let raw = value()?;
                    launch.open = Some(
                        crate::notify::parse_open_target(&raw)
                            .map_err(|e| format!("invalid --open target: {e}"))?,
                    );
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(launch)
    }

    pub fn parse_watch(args: impl IntoIterator<Item = String>) -> Option<Result<Self, String>> {
        let collected: Vec<String> = args.into_iter().collect();
        let mut launch = Self::default();
        let mut saw_watch = false;
        let mut saw_json = false;
        let mut unexpected: Option<String> = None;
        let mut iter = collected.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "watch" if !saw_watch => saw_watch = true,
                "--json" if !saw_json => saw_json = true,
                "--identifier" => match iter.next() {
                    Some(v) => launch.identifier = Some(v),
                    None => {
                        unexpected.get_or_insert_with(|| "--identifier needs a value".into());
                    }
                },
                "--profile-dir" => match iter.next() {
                    Some(v) => launch.profile_dir = Some(v.into()),
                    None => {
                        unexpected.get_or_insert_with(|| "--profile-dir needs a value".into());
                    }
                },
                "--attach" => {
                    let _ = iter.next();
                    unexpected.get_or_insert_with(|| "unknown argument --attach".into());
                }
                other => {
                    unexpected.get_or_insert_with(|| format!("unknown argument {other}"));
                }
            }
        }
        if !saw_watch {
            return None;
        }
        if let Some(err) = unexpected {
            return Some(Err(err));
        }
        if !saw_json {
            return Some(Err("watch needs --json".to_string()));
        }
        Some(Ok(launch))
    }

    /// The profile flags a relaunch keeps. Not `--attach`, which would override the switch.
    pub fn relaunch_args(&self) -> Vec<String> {
        let identifier = self
            .identifier
            .iter()
            .flat_map(|id| ["--identifier".to_string(), id.clone()]);
        let profile = self
            .profile_dir
            .iter()
            .flat_map(|dir| ["--profile-dir".to_string(), dir.display().to_string()]);
        identifier.chain(profile).collect()
    }

    pub fn identifier(&self) -> String {
        self.identifier.clone().unwrap_or_else(default_identifier)
    }

    pub fn paths(&self) -> Option<AppPaths> {
        match &self.profile_dir {
            Some(dir) => Some(AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            }),
            None => AppPaths::resolve(&self.identifier()),
        }
    }

    pub fn cli_auto_update_enabled(&self, packaged: bool, opt_in: Option<&str>) -> bool {
        let isolated = self.profile_dir.is_some() || self.attach.is_some();
        (packaged && !isolated) || opt_in == Some("1")
    }
}

/// Where a list of apps comes from: the Open in menu's (`detect_editors`) or the Browser card's
/// (`detect_browsers`).
#[derive(Clone, Debug)]
pub enum Editors {
    Detect(Registry),
    Fixed(Vec<EditorTarget>),
}

impl Editors {
    /// A drive build takes `<var>=<json file>` (`HYPRLAYER_EDITORS`, `HYPRLAYER_BROWSERS`)
    /// instead, so a parity run shows one list on both clients.
    pub fn for_launch(var: &str) -> Self {
        let file = cfg!(any(debug_assertions, feature = "drive-bridge"))
            .then(|| std::env::var_os(var))
            .flatten();
        let Some(file) = file else {
            return Self::Detect(Registry::system());
        };
        std::fs::read(&file)
            .map_err(|e| e.to_string())
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
            .map(Self::Fixed)
            .unwrap_or_else(|e| {
                log::warn!("{var} {}: {e}; detecting instead", file.display());
                Self::Detect(Registry::system())
            })
    }
}

/// Where Full Disk Access's status comes from (`full_disk_access_status`).
#[derive(Clone, Copy, Debug)]
pub enum DiskAccess {
    /// This machine's, probed at launch; `Unknown` off macOS.
    Detect,
    Fixed(FullDiskAccess),
}

impl DiskAccess {
    /// A drive build takes `HYPRLAYER_FULL_DISK_ACCESS=granted|denied|unknown` instead.
    pub fn for_launch() -> Self {
        let fixed = cfg!(any(debug_assertions, feature = "drive-bridge"))
            .then(|| std::env::var("HYPRLAYER_FULL_DISK_ACCESS").ok())
            .flatten();
        let Some(fixed) = fixed else {
            return Self::Detect;
        };
        serde_json::from_value(serde_json::Value::String(fixed.clone()))
            .map(Self::Fixed)
            .unwrap_or_else(|e| {
                log::warn!("HYPRLAYER_FULL_DISK_ACCESS {fixed}: {e}; detecting instead");
                Self::Detect
            })
    }

    /// Reads a protected file, so call it off the foreground.
    pub fn status(self) -> FullDiskAccess {
        match self {
            Self::Detect => system::full_disk_access(std::env::home_dir().as_deref()),
            Self::Fixed(status) => status,
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub identifier: String,
    pub paths: AppPaths,
    pub identity: ClientIdentity,
    pub target: Target,
    /// May ask the user; a run nobody pressed a button for takes `ssh.batch()`.
    pub ssh: Ssh,
    /// The Omarchy state dir to follow; `main` sets it, so a test never reads the user's.
    pub omarchy: Option<PathBuf>,
    pub omarchy_bar: crate::omarchy_bar::OmarchyBarConfig,
    /// Setup opens on its own when the CLI has no config; a test of something else turns it off.
    pub setup_gate: bool,
    /// The Cloud sign-in's loopback candidates; a test takes `[0]` over the registered ports.
    pub loopback_ports: Vec<u16>,
    /// `main` sets it, so a test never probes the machine's apps.
    pub editors: Editors,
    pub browsers: Editors,
    /// This machine's home, where Claude's `settings.json` opens from; `main` sets it.
    pub home: Option<PathBuf>,
    /// `main` sets it, so a test never reads the machine's privacy database.
    pub disk_access: DiskAccess,
    /// Where updates come from; no install source, as a test or dev build has, never checks.
    pub updates: UpdateConfig,
    /// The running version and its release notes; a test brings its own.
    pub release: Release,
    /// The service manager that starts this machine's server at login; `main` sets it, so a test
    /// never installs a service.
    pub autostart: Option<Autostart>,
    pub cli_auto_update: bool,
}

impl Config {
    /// `target` overrides `hosts.json`, which is read once: a host switch relaunches.
    pub fn new(
        identifier: String,
        paths: AppPaths,
        target: Option<Target>,
    ) -> std::io::Result<Self> {
        for dir in [&paths.config, &paths.data, &paths.log] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(Self {
            identity: client_identity::load_or_create(
                &paths.config,
                client_identity::NATIVE_CLIENT_ID,
            ),
            target: target.unwrap_or_else(|| hosts::target(&paths.config)),
            ssh: Ssh::new(SshSetup::for_app(&paths.data)),
            omarchy: None,
            omarchy_bar: crate::omarchy_bar::OmarchyBarConfig::Disabled,
            setup_gate: true,
            loopback_ports: hyprlayer_client::account::LOOPBACK_PORTS.to_vec(),
            editors: Editors::Fixed(Vec::new()),
            browsers: Editors::Fixed(Vec::new()),
            home: None,
            disk_access: DiskAccess::Fixed(FullDiskAccess::Unknown),
            updates: UpdateConfig::new(crate::update::running(), None),
            release: Release::bundled(),
            autostart: None,
            cli_auto_update: false,
            identifier,
            paths,
        })
    }
}

/// The vars a daemonized server has none of on its own (ADR-0009 §7), as `attach_client` sends
/// them. A remote target omits the two that name this machine.
pub fn env_overlay(target: &Target, dark: bool) -> BTreeMap<String, String> {
    let local = !matches!(target, Target::Remote(_));
    ["SSH_AUTH_SOCK", "DISPLAY", "TERM", "LANG"]
        .into_iter()
        .filter(|key| local || !matches!(*key, "SSH_AUTH_SOCK" | "DISPLAY"))
        .filter_map(|key| {
            let value = std::env::var(key).ok()?;
            if key == "TERM" && (value.is_empty() || value == "dumb") {
                return None;
            }
            Some((key.to_string(), value))
        })
        .chain(std::env::vars().filter(|(key, _)| key.starts_with("LC_")))
        .chain([colorfgbg(dark)])
        .collect()
}

/// rxvt's "fg;bg" palette indices, which claude's "auto" theme and vim read before any OSC 11 reply.
pub fn colorfgbg(dark: bool) -> (String, String) {
    let value = if dark { "15;0" } else { "0;15" };
    ("COLORFGBG".to_string(), value.to_string())
}
