//! The desktop's own updates (`hyprlayer_client::update`): this device's channel, a check at launch
//! and every 3 h, the offer, and the self-update on macOS and Windows. Settings › About's Updates
//! card draws it, the shell toasts each newly offered version once, and Check for Updates answers
//! with a toast.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{App, Context, Entity, EventEmitter, Global, Task, WeakEntity, actions};
use hyprlayer_client::error::AppError;
use hyprlayer_client::update::{
    self, Action, Checked, InstallSource, Offer, ReleaseChannel, UpdateConfig, UpdateError,
    channel, install_macos, install_windows,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::APP_VERSION;
use crate::error::UiError;
use crate::format::now_ms;
use crate::io::Io;
use crate::navigation::toast::{After, Toast, Tone};
use crate::navigation::{Navigation, SettingsSection};

const EVERY: Duration = Duration::from_secs(3 * 60 * 60);
const LOG_FILE: &str = "hyprlayer-native.log";

actions!(hyprlayer, [CheckForUpdates]);

/// The live `Updates`, for the app-wide action.
struct Installed(WeakEntity<Updates>);

impl Global for Installed {}

pub fn register(cx: &mut App) {
    cx.on_action(|_: &CheckForUpdates, cx| {
        if let Some(updates) = cx.try_global::<Installed>().and_then(|i| i.0.upgrade()) {
            updates.update(cx, Updates::ask);
        }
    });
}

pub fn running() -> Version {
    Version::parse(APP_VERSION).expect("the crate's version is semver")
}

/// Only a packaged build reads its install source beside the binary. Any build may be pointed at a
/// test server with `HYPRLAYER_UPDATE_BASE`; `_PUBKEY` and `_SOURCE` need a debug or drive-bridge
/// build.
pub fn config_for_launch() -> UpdateConfig {
    let exe = cfg!(feature = "packaged")
        .then(|| std::env::current_exe().ok())
        .flatten();
    UpdateConfig::for_launch(
        running(),
        exe.as_deref(),
        cfg!(any(debug_assertions, feature = "drive-bridge")),
    )
}

/// At launch, before the window: a macOS update that crashed mid-swap, or the bundle it replaced.
pub fn recover(cfg: &UpdateConfig) {
    if cfg.source != Some(InstallSource::MacApp) {
        return;
    }
    let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|exe| install_macos::bundle_of(&exe))
    else {
        return;
    };
    match install_macos::recover(&bundle) {
        Ok(install_macos::Recovered::Nothing) => {}
        Ok(done) => log::info!("{}: {done:?} after an update", bundle.display()),
        Err(e) => log::warn!(
            "could not tidy up after an update at {}: {e}",
            bundle.display()
        ),
    }
}

/// What `native-client-state.json` keeps between launches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Memory {
    /// Epoch ms of the last check that finished.
    pub last_checked: Option<u64>,
    /// The newest version a toast announced, so each shows once.
    pub announced: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastCheck {
    pub at: u64,
    pub channel: ReleaseChannel,
    pub result: Result<(), UiError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Install {
    Idle,
    Downloading,
    Installing,
    Failed(UiError),
}

/// What the shell toasts: a version offered for the first time, a Windows install that failed
/// before this launch, or what Check for Updates found.
pub enum UpdateEvent {
    Offered(Offer),
    InstallFailed,
    Answered(Answer),
}

pub enum Answer {
    /// A dev build, which never checks.
    NoSource,
    UpToDate,
    Available(Offer),
    /// An install is already under way.
    Installing,
    Failed(UiError),
}

pub struct Updates {
    pub cfg: UpdateConfig,
    config_dir: PathBuf,
    downloads: PathBuf,
    pub log: PathBuf,
    io: Io,
    pub channel: ReleaseChannel,
    pub last_check: Option<LastCheck>,
    /// The channel of the check in flight.
    checking: Option<ReleaseChannel>,
    /// Check for Updates is waiting on the next result for this device's channel.
    asked: bool,
    pub offer: Option<Offer>,
    pub latest_stable: Option<Version>,
    pub install: Install,
    pub memory: Memory,
    _poll: Option<Task<()>>,
}

impl EventEmitter<UpdateEvent> for Updates {}

impl Updates {
    pub fn new(
        cfg: UpdateConfig,
        paths: &hyprlayer_client::paths::AppPaths,
        memory: Memory,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let install = match cfg.source {
            Some(InstallSource::Nsis) => installer_result(),
            _ => Install::Idle,
        };
        let poll = cfg.source.is_some().then(|| {
            cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |this, cx| {
                    if matches!(this.install, Install::Failed(_)) {
                        cx.emit(UpdateEvent::InstallFailed);
                    }
                });
                loop {
                    if this.update(cx, |this, cx| this.check(cx)).is_err() {
                        return;
                    }
                    cx.background_executor().timer(EVERY).await;
                }
            })
        });
        let this = cx.weak_entity();
        cx.set_global(Installed(this));
        Self {
            channel: cfg
                .source
                .and_then(InstallSource::package_channel)
                .unwrap_or_else(|| channel::load(&paths.config, cfg.source)),
            cfg,
            config_dir: paths.config.clone(),
            downloads: paths.data.join("updates"),
            log: paths.log.join(LOG_FILE),
            io,
            last_check: None,
            checking: None,
            asked: false,
            offer: None,
            latest_stable: None,
            install,
            memory,
            _poll: poll,
        }
    }

    pub fn checking(&self) -> bool {
        self.checking.is_some()
    }

    /// On stable while this build is newer than stable: it stays until stable passes it.
    pub fn ahead(&self) -> Option<String> {
        let current = &self.cfg.current;
        let stable = self.latest_stable.as_ref().filter(|s| {
            self.channel == ReleaseChannel::Stable && s.cmp_precedence(current).is_lt()
        })?;
        Some(format!(
            "Stable is {stable}. You’ll move to stable at the first stable release above {current}. Nothing was uninstalled."
        ))
    }

    pub fn busy(&self) -> bool {
        matches!(self.install, Install::Downloading | Install::Installing)
    }

    /// An AUR install follows its package, so it has no channel to pick.
    pub fn picks_channel(&self) -> bool {
        self.cfg
            .source
            .is_some_and(|source| source.package_channel().is_none())
    }

    pub fn check(&mut self, cx: &mut Context<Self>) {
        let channel = self.channel;
        if self.cfg.source.is_none() || self.checking == Some(channel) {
            return;
        }
        self.checking = Some(channel);
        let cfg = self.cfg.clone();
        let read = self
            .io
            .spawn(async move { update::check(&cfg, channel).await });
        // The io runtime drops a check only as the app quits.
        cx.spawn(async move |this, cx| {
            if let Ok(result) = read.await {
                let _ = this.update(cx, |this, cx| this.checked(channel, result, cx));
            }
        })
        .detach();
        cx.notify();
    }

    /// Check for Updates: every call ends in an `Answered`. An install already under way is the
    /// answer, since a new check could replace its offer.
    fn ask(&mut self, cx: &mut Context<Self>) {
        let now = match self.cfg.source {
            None => Some(Answer::NoSource),
            Some(_) => self.busy().then_some(Answer::Installing),
        };
        match now {
            Some(answer) => cx.emit(UpdateEvent::Answered(answer)),
            None => {
                self.asked = true;
                self.check(cx);
            }
        }
    }

    /// A result for a channel the user has since left is dropped.
    fn checked(
        &mut self,
        channel: ReleaseChannel,
        result: Result<Checked, UpdateError>,
        cx: &mut Context<Self>,
    ) {
        if self.checking == Some(channel) {
            self.checking = None;
        }
        if channel != self.channel {
            return;
        }
        let at = now_ms() as u64;
        let result = match result {
            Ok(checked) => {
                self.offer = checked.offer;
                self.latest_stable = checked.latest_stable;
                Ok(())
            }
            Err(e) => {
                log::warn!("the update check failed: {e}");
                Err(UiError::from(AppError::from(e)))
            }
        };
        let answer = std::mem::take(&mut self.asked).then(|| match (&result, &self.offer) {
            _ if self.busy() => Answer::Installing,
            (Err(e), _) => Answer::Failed(e.clone()),
            (Ok(()), Some(offer)) => Answer::Available(offer.clone()),
            (Ok(()), None) => Answer::UpToDate,
        });
        self.last_check = Some(LastCheck {
            at,
            channel,
            result,
        });
        self.memory.last_checked = Some(at);
        let fresh = self
            .offer
            .clone()
            .filter(|o| self.memory.announced.as_deref() != Some(&o.version.to_string()));
        if let Some(offer) = &fresh {
            self.memory.announced = Some(offer.version.to_string());
        }
        match answer {
            Some(answer) => cx.emit(UpdateEvent::Answered(answer)),
            None => {
                if let Some(offer) = fresh {
                    cx.emit(UpdateEvent::Offered(offer));
                }
            }
        }
        cx.notify();
    }

    /// Saved per device, and checked at once; leaving rc keeps the running build.
    pub fn set_channel(&mut self, channel: ReleaseChannel, cx: &mut Context<Self>) {
        if channel == self.channel || self.busy() || !self.picks_channel() {
            return;
        }
        let dir = self.config_dir.clone();
        let saved = self.io.spawn(async move { channel::save(&dir, channel) });
        cx.background_executor()
            .spawn(async move {
                if let Ok(Err(e)) = saved.await {
                    log::warn!("could not save the release channel: {e}");
                }
            })
            .detach();
        self.channel = channel;
        self.offer = None;
        self.latest_stable = None;
        self.check(cx);
        cx.notify();
    }

    /// Update & restart: download and verify, then the platform's install, then a relaunch.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        self.start_install(cx).detach();
    }

    /// The task ends once the install has failed or the app is on its way out.
    fn start_install(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let Some(Action::SelfUpdate(asset)) = self.offer.as_ref().map(|o| o.action.clone()) else {
            return Task::ready(());
        };
        let Some(source) = self.cfg.source.filter(|_| !self.busy()) else {
            return Task::ready(());
        };
        self.install = Install::Downloading;
        let (cfg, dir) = (self.cfg.clone(), self.downloads.clone());
        let downloaded = self.io.spawn(async move {
            prepare(source)?;
            let _ = tokio::fs::remove_dir_all(&dir).await;
            update::download(&cfg, &asset, &dir).await
        });
        let io = self.io.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let file = match downloaded.await {
                Ok(Ok(file)) => file,
                Ok(Err(e)) => {
                    let _ = this.update(cx, |this, cx| this.failed(e, cx));
                    return;
                }
                Err(_) => return,
            };
            let _ = this.update(cx, |this, cx| {
                this.install = Install::Installing;
                cx.notify();
            });
            let installed = io.spawn(async move { apply(source, &file) }).await;
            let _ = this.update(cx, |this, cx| match installed {
                Ok(Ok(())) => finish(source, cx),
                Ok(Err(e)) => this.failed(e, cx),
                Err(_) => {}
            });
        })
    }

    fn failed(&mut self, e: UpdateError, cx: &mut Context<Self>) {
        log::warn!("the update failed: {e}");
        self.install = Install::Failed(UiError::from(AppError::from(e)));
        cx.notify();
    }

    pub fn dump(&self) -> Value {
        let offer = self.offer.as_ref().map(|o| {
            let action = match &o.action {
                Action::SelfUpdate(asset) => json!({ "kind": "selfUpdate", "url": asset.url }),
                Action::Command { line, url } => {
                    json!({ "kind": "command", "line": line, "url": url })
                }
            };
            json!({ "version": o.version.to_string(), "notes": o.notes, "action": action })
        });
        json!({
            "running": self.cfg.current.to_string(),
            "source": self.cfg.source.map(source_id),
            "channel": self.channel,
            "picksChannel": self.picks_channel(),
            "checking": self.checking(),
            "lastCheck": self.last_check.as_ref().map(|c| json!({
                "channel": c.channel,
                "ok": c.result.is_ok(),
                "error": c.result.as_ref().err().map(|e| &e.code),
            })),
            "offer": offer,
            "latestStable": self.latest_stable.as_ref().map(Version::to_string),
            "install": match &self.install {
                Install::Idle => json!("idle"),
                Install::Downloading => json!("downloading"),
                Install::Installing => json!("installing"),
                Install::Failed(e) => json!({ "failed": e.code }),
            },
            "announced": self.memory.announced,
        })
    }
}

pub fn toast(
    event: &UpdateEvent,
    updates: &Entity<Updates>,
    nav: WeakEntity<Navigation>,
    cx: &App,
) -> Toast {
    match event {
        UpdateEvent::Offered(offer) => open_settings(available(offer), nav),
        UpdateEvent::InstallFailed => {
            open_settings(Toast::new("The last update didn’t install", Tone::Bad), nav)
        }
        UpdateEvent::Answered(answer) => match answer {
            Answer::NoSource => Toast::new("This build doesn’t check for updates", Tone::Ok),
            Answer::UpToDate => {
                let u = updates.read(cx);
                let body = u.ahead().unwrap_or_else(|| {
                    format!(
                        "You’re running the latest version of Hyprlayer ({}).",
                        u.cfg.current
                    )
                });
                Toast::new("You’re up to date", Tone::Ok).body(body)
            }
            Answer::Available(offer) => match offer.action {
                Action::SelfUpdate(_) => restart_to_update(available(offer), updates.clone(), nav),
                Action::Command { .. } => open_settings(
                    available(offer).body("Settings has the command that installs it."),
                    nav,
                ),
            },
            Answer::Installing => open_settings(
                Toast::new("Hyprlayer is updating", Tone::Ok)
                    .body("It restarts when the update is installed."),
                nav,
            ),
            Answer::Failed(e) => open_settings(failure("Couldn’t check for updates", e), nav),
        },
    }
}

fn available(offer: &Offer) -> Toast {
    Toast::new(
        format!("Hyprlayer {} is available", offer.version),
        Tone::Ok,
    )
}

fn failure(title: &'static str, e: &UiError) -> Toast {
    let body = match &e.remedy {
        Some(remedy) => format!("{} {remedy}", e.message),
        None => e.message.clone(),
    };
    Toast::new(title, Tone::Bad).body(body)
}

/// Settings › About, where the Updates card is.
fn open_settings(toast: Toast, nav: WeakEntity<Navigation>) -> Toast {
    toast.action("Open Settings", move |_, cx| {
        let _ = nav.update(cx, |n, cx| {
            n.open_settings(SettingsSection::About, None, cx)
        });
    })
}

/// The button waits on the install; a failure replaces the toast with what went wrong.
fn restart_to_update(toast: Toast, updates: Entity<Updates>, nav: WeakEntity<Navigation>) -> Toast {
    toast
        .awaited_action("Restart to update", move |_, cx| {
            let installing = updates.update(cx, |u, cx| u.start_install(cx));
            let (updates, nav) = (updates.clone(), nav.clone());
            cx.spawn(async move |cx| {
                installing.await;
                cx.update(|cx| {
                    let Install::Failed(e) = &updates.read(cx).install else {
                        return;
                    };
                    let toast = open_settings(failure("The update didn’t install", e), nav.clone());
                    let _ = nav.update(cx, |n, cx| n.show_toast(toast, cx));
                });
                After::Keep
            })
        })
        .busy_label("Updating…")
}

pub fn source_id(source: InstallSource) -> &'static str {
    match source {
        InstallSource::MacApp => "macApp",
        InstallSource::Nsis => "nsis",
        InstallSource::Deb => "deb",
        InstallSource::Rpm => "rpm",
        InstallSource::Aur => "aur",
        InstallSource::AurRc => "aurRc",
    }
}

/// A failed Windows install leaves its step in the marker; it shows once, on the next launch.
fn installer_result() -> Install {
    let result = install_windows::marker_path().and_then(|m| install_windows::take_result(&m));
    match result {
        Some(install_windows::InstallerResult::Failed(step)) => {
            log::warn!("the last update failed at {step}");
            Install::Failed(UiError::from(AppError::from(UpdateError::Install(
                format!("the installer stopped at {step}"),
            ))))
        }
        Some(install_windows::InstallerResult::Installed(version)) => {
            log::info!("updated to {version}");
            Install::Idle
        }
        None => Install::Idle,
    }
}

/// Refuses before the download what the install would refuse after it.
fn prepare(source: InstallSource) -> Result<(), UpdateError> {
    match source {
        InstallSource::MacApp => install_macos::check_location(&running_bundle()?),
        _ => Ok(()),
    }
}

fn running_bundle() -> Result<PathBuf, UpdateError> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| install_macos::bundle_of(&exe))
        .ok_or_else(|| UpdateError::Install("this copy is not running from an app bundle".into()))
}

/// Runs on the io thread: the swap is blocking fs work, and the installer spawn needs tokio.
fn apply(source: InstallSource, file: &Path) -> Result<(), UpdateError> {
    match source {
        InstallSource::MacApp => {
            install_macos::install(file, &running_bundle()?, &install_macos::Codesign)?;
            let _ = std::fs::remove_file(file);
            Ok(())
        }
        InstallSource::Nsis => install_windows::spawn(file),
        other => Err(UpdateError::Install(format!(
            "a {} install updates through its package manager",
            source_id(other)
        ))),
    }
}

/// macOS relaunches the swapped bundle at the same path; the Windows installer relaunches the app
/// itself once this process has gone.
fn finish(source: InstallSource, cx: &mut App) {
    match source {
        InstallSource::MacApp => crate::relaunch::relaunch(cx),
        _ => cx.quit(),
    }
}
