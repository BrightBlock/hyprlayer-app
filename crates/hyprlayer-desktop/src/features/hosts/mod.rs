//! Hosts (`features/hosts`): the server dialog, the ssh prompt, the status-bar server menu, the
//! Servers page, provisioning and server updates. `Hosts` is the one model they all read; ssh,
//! provisioning and `hosts.json` go through `hyprlayer-client`.

pub(crate) mod domain;
mod layer;
mod list;
pub(crate) mod menu;
mod servers;
mod update;
pub(crate) mod widgets;

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Task};
use hyprlayer_client::autostart;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::{AppError, SERVER_BUSY};
use hyprlayer_client::hosts::{self, Host, HostsFile, Target};
use hyprlayer_client::provision::{self, HostProvisioning, ProvisionStep, StopFor};
use hyprlayer_client::server_version::{self, SERVER_VERSION};
use hyprlayer_client::ssh::SshPrompt;
use hyprlayer_client::supervisor::{self, LocalServer};
use hyprlayer_models::PtyAgent;
use serde_json::{json, Value};
use tokio::sync::mpsc::unbounded_channel;

use crate::connection::{Connection, Halt, Notice, Status};
use crate::error::UiError;
use crate::io::Io;
use domain::{Check, Link, LinkState, NO_SERVER};

pub use layer::HostsLayer;
pub use servers::ServersPage;
pub use update::AutoUpdate;

/// A destructive or switching action waiting on the user.
#[derive(Clone, Debug, PartialEq)]
pub enum Confirm {
    /// The file a confirmed switch writes before relaunching.
    Switch(HostsFile),
    Remove(String),
    /// The dialog's update or restart.
    Update,
    /// The status bar's update, which then runs in the bar.
    BarUpdate,
}

/// The dialog's install offer (`ServerInstall`), alive while the host lacks a server.
#[derive(Default)]
pub struct Install {
    pub info: Option<Result<HostProvisioning, UiError>>,
    pub running: bool,
    pub done: bool,
    pub error: Option<UiError>,
    started: bool,
    reading: bool,
}

/// Why the server is swapped for this app's build: what the toasts say about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Swap {
    Update,
    /// Settings' Restart server, for a setting the server reads only at start.
    Restart,
}

impl Swap {
    fn done(self, where_: &str) -> String {
        match self {
            Self::Update => format!("Server updated. Updated the server on {where_}."),
            Self::Restart => format!("Server restarted on {where_}."),
        }
    }

    fn failed(self, why: &str) -> String {
        match self {
            Self::Update => format!("Server update failed. {why}"),
            Self::Restart => format!("Server restart failed. {why}"),
        }
    }

    /// The toast once the server answers again, and whether it is bad news. An update is done
    /// only when the server that answers is `target`: another desktop, or a rollback, can bring
    /// back a different one.
    fn landed(self, where_: &str, target: &str, answered: Option<&str>) -> (String, bool) {
        let is_target = answered
            .and_then(server_version::parse)
            .is_some_and(|v| server_version::parse(target) == Some(v));
        match self {
            Self::Update if !is_target => (
                format!(
                    "Server update didn't take. The server on {where_} came back as {}, not {target}.",
                    server_version::describe(answered)
                ),
                true,
            ),
            _ => (self.done(where_), false),
        }
    }
}

/// A swap waiting for its server to answer again.
struct Announce {
    swap: Swap,
    where_: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Restart {
    Requested,
    Dropped,
}

pub enum HostsEvent {
    Toast { message: String, bad: bool },
}

impl EventEmitter<HostsEvent> for Hosts {}

pub struct Hosts {
    pub connection: Entity<Connection>,
    io: Io,
    config_dir: PathBuf,
    data_dir: PathBuf,
    pub file: HostsFile,
    /// Last file confirmed on disk (from reload or a completed save), used to roll back a failed save.
    confirmed_file: HostsFile,
    /// Becomes true once the initial `reload` from disk finishes; saves before then are refused.
    loaded: bool,
    file_rev: u64,
    save_queue: VecDeque<PendingSave>,
    saving: bool,
    pub save_error: Option<UiError>,
    pub checks: HashMap<String, Check>,
    pub testing: Option<String>,
    pub testing_all: bool,
    pub installing: Option<(String, ProvisionStep)>,
    pub local_servers: Vec<LocalServer>,
    pub prompts: Vec<SshPrompt>,
    /// The prompt answered and waiting to leave the queue.
    pub answered: Option<String>,
    pub dialog_open: bool,
    was_blocking: bool,
    pub menu_open: bool,
    pub confirm: Option<Confirm>,
    pub install: Install,
    install_host: Option<String>,
    /// The dialog's install or update step.
    pub work: Option<String>,
    restart: Option<Restart>,
    pub updating: bool,
    pub update_error: Option<UiError>,
    /// Set before this app stops a server, so its drop reads as planned.
    pub planned_restart: bool,
    /// The toast once the reconnect lands, naming the server that was swapped.
    announce: Option<Announce>,
    settle: Option<Settle>,
    settle_gen: u64,
    /// The idle terminal agents the server being replaced ran.
    swapped: Vec<PtyAgent>,
    pub auto: AutoUpdate,
    /// The person leaves this machine's server, and each host's, to start at login.
    pub autostart_on: bool,
    /// Where the connected server's autostart stands, once a connect has applied it; `None`
    /// where this launch installs no service.
    pub autostart: Option<AutostartState>,
    _tasks: Vec<Task<()>>,
}

/// The connected server's autostart: `host` is its label, `None` for this machine.
#[derive(Clone, Debug, PartialEq)]
pub struct AutostartState {
    pub host: Option<String>,
    pub status: autostart::Status,
}

/// A queued `hosts.json` write waiting its turn so concurrent saves never race on disk.
struct PendingSave {
    file: HostsFile,
    rev: u64,
    done: tokio::sync::oneshot::Sender<bool>,
}

/// An update waiting for its drop to reconnect, or for `update::SETTLE`.
struct Settle {
    dropped: bool,
    generation: u64,
}

impl Hosts {
    pub fn new(connection: Entity<Connection>, io: Io, cx: &mut Context<Self>) -> Self {
        let (config_dir, data_dir, mut prompts) = {
            let c = connection.read(cx);
            let paths = &c.config().paths;
            (paths.config.clone(), paths.data.clone(), c.ssh().prompts())
        };
        let (tx, mut rx) = unbounded_channel();
        io.handle().spawn(async move {
            let _ = tx.send(prompts.borrow_and_update().clone());
            while prompts.changed().await.is_ok() {
                if tx.send(prompts.borrow_and_update().clone()).is_err() {
                    return;
                }
            }
        });
        let watch = cx.spawn(async move |this, cx| {
            while let Some(list) = rx.recv().await {
                let landed = this.update(cx, |this, cx| {
                    if !list.iter().any(|p| Some(&p.id) == this.answered.as_ref()) {
                        this.answered = None;
                    }
                    this.prompts = list;
                    cx.notify();
                });
                if landed.is_err() {
                    return;
                }
            }
        });
        cx.observe(&connection, |this, _, cx| this.follow(cx))
            .detach();
        cx.subscribe(&connection, |this, _, notice: &Notice, cx| {
            if matches!(notice, Notice::Connected) {
                this.reconnected(cx);
            }
        })
        .detach();
        let autostart_on = autostart::enabled(&config_dir);
        let mut this = Self {
            connection,
            io,
            file: HostsFile::default(),
            confirmed_file: HostsFile::default(),
            loaded: false,
            file_rev: 0,
            save_queue: VecDeque::new(),
            saving: false,
            config_dir,
            data_dir,
            save_error: None,
            checks: HashMap::new(),
            testing: None,
            testing_all: false,
            installing: None,
            local_servers: Vec::new(),
            prompts: Vec::new(),
            answered: None,
            dialog_open: false,
            was_blocking: false,
            menu_open: false,
            confirm: None,
            install: Install::default(),
            install_host: None,
            work: None,
            restart: None,
            updating: false,
            update_error: None,
            planned_restart: false,
            announce: None,
            settle: None,
            settle_gen: 0,
            swapped: Vec::new(),
            auto: AutoUpdate::default(),
            autostart_on,
            autostart: None,
            _tasks: vec![watch],
        };
        this.reload(cx);
        this.sync_auto_poll(cx);
        this
    }

    /// `None` until the launch attempt reports, as `connection_status` has no data yet.
    /// The label of the host whose server this client talks to; `None` for this machine's.
    pub fn connected_host(&self, cx: &App) -> Option<String> {
        match self.connection.read(cx).target() {
            Target::Remote(host) => Some(host.label.clone()),
            Target::Own | Target::LocalProfile(_) => None,
        }
    }

    pub fn link(&self, cx: &App) -> Option<Link> {
        let c = self.connection.read(cx);
        let (host, local_name) = match c.target() {
            Target::Own => (None, None),
            Target::LocalProfile(dir) => (None, Some(hosts::server_name(dir))),
            Target::Remote(host) => (Some(host.clone()), None),
        };
        let (state, outdated, error, key_changed) = match c.status() {
            Status::Connecting => return None,
            Status::Connected { outdated } => (LinkState::Connected, *outdated, None, None),
            // `server_disconnected` is what a drop can promise; the retry's own failure is shown
            // only when it is a changed key, which only the user can clear.
            Status::Lost { error } => (
                LinkState::Lost,
                false,
                Some(UiError::from(hyprlayer_proto::WireError::disconnected())),
                error.clone().filter(|e| e.code == domain::HOST_KEY_CHANGED),
            ),
            Status::Blocked { error, .. } => (LinkState::Failed, false, Some(error.clone()), None),
        };
        Some(Link {
            state,
            host,
            local_name,
            release: c
                .client()
                .and_then(|client| client.server_semver().map(str::to_string)),
            outdated,
            error,
            key_changed,
        })
    }

    /// A launch that never connected blocks behind the dialog; a drop is left to the toast.
    pub fn blocking(&self, cx: &App) -> bool {
        self.link(cx).is_some_and(|l| l.state == LinkState::Failed)
    }

    pub fn dialog_visible(&self, cx: &App) -> bool {
        self.dialog_open || self.blocking(cx)
    }

    /// The dialog's install or restart step, if one runs.
    pub fn work_label(&self) -> Option<String> {
        self.work
            .clone()
            .or_else(|| self.restart.map(|_| "Restarting".to_string()))
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        // A blocking dialog opens on its own, so it reads this machine's other servers itself.
        let blocking = self.blocking(cx);
        if blocking && !self.was_blocking {
            self.refresh_local_servers(cx);
        }
        self.was_blocking = blocking;
        let link = self.link(cx);
        let connected = link
            .as_ref()
            .is_some_and(|l| l.state == LinkState::Connected);
        self.restart = match (self.restart, connected) {
            (Some(Restart::Requested), false) => Some(Restart::Dropped),
            (Some(Restart::Dropped), true) => None,
            (r, _) => r,
        };
        self.menu_open &= connected;
        let outdated = link.as_ref().is_some_and(|l| l.outdated);
        // The bar's update confirm closes once there is nothing left to update.
        self.confirm = self
            .confirm
            .take()
            .filter(|c| *c != Confirm::BarUpdate || (connected && outdated));
        let (up, halted) = {
            let c = self.connection.read(cx);
            (c.client().is_some(), c.halted().is_some())
        };
        // An update settles once its drop has reconnected, or the retries need the user.
        let settled = self.settle.as_mut().is_some_and(|settle| {
            let back = up && settle.dropped;
            settle.dropped |= !up;
            back || halted
        });
        if settled {
            self.settled(cx);
        }
        if !self.show_install(cx) && self.install_host.is_some() {
            self.install = Install::default();
            self.install_host = None;
        }
        self.read_install(cx);
        self.sync_auto_poll(cx);
        cx.notify();
    }

    fn reconnected(&mut self, cx: &mut Context<Self>) {
        self.planned_restart = false;
        if let Some(Announce { swap, where_ }) = self.announce.take() {
            let answered = self.link(cx).and_then(|l| l.release);
            let (message, bad) = swap.landed(&where_, SERVER_VERSION, answered.as_deref());
            cx.emit(HostsEvent::Toast { message, bad });
        }
        self.resume_agents(cx);
        self.apply_autostart(cx);
        cx.notify();
    }

    /// Settings' switch: installs or removes the service now, and the choice holds for every
    /// connect after.
    pub fn set_autostart(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Err(e) = autostart::set_enabled(&self.config_dir, on) {
            log::warn!("could not save the autostart choice: {e}");
            return;
        }
        self.autostart_on = on;
        self.apply_autostart(cx);
        cx.notify();
    }

    /// Makes the connected server's service, on this machine or its host, match the person's
    /// choice, pointed at the server running. Another profile's server is left to its owner.
    fn apply_autostart(&mut self, cx: &mut Context<Self>) {
        let (service, config, running) = {
            let c = self.connection.read(cx);
            let config = c.config().clone();
            let Some(service) = config.autostart.clone() else {
                return;
            };
            let running = c
                .client()
                .and_then(|client| client.server_semver().map(str::to_string));
            (service, config, running)
        };
        let on = self.autostart_on;
        let applied = match config.target.clone() {
            Target::Own => {
                let paths = config.paths.clone();
                self.io.spawn(async move {
                    let status = tokio::task::spawn_blocking(move || {
                        service.apply(&paths, on, |data| {
                            supervisor::point_local_autostart(data, running.as_deref())
                        })
                    })
                    .await
                    .ok()?;
                    Some(AutostartState { host: None, status })
                })
            }
            Target::Remote(host) => {
                let ssh = config.ssh.batch();
                let paths = config.paths.clone();
                self.io.spawn(async move {
                    // Off is off everywhere: this machine's service goes too.
                    if !on {
                        let _ = tokio::task::spawn_blocking(move || {
                            service.apply(&paths, false, |_| {})
                        })
                        .await;
                    }
                    let status =
                        autostart::remote::apply(&host, &ssh, on, running.as_deref()).await;
                    Some(AutostartState {
                        host: Some(host.label),
                        status,
                    })
                })
            }
            Target::LocalProfile(_) => return,
        };
        cx.spawn(async move |this, cx| {
            let Ok(Some(state)) = applied.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.autostart = Some(state);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.saving || !self.save_queue.is_empty() {
            return;
        }
        self.file_rev += 1;
        let rev = self.file_rev;
        let dir = self.config_dir.clone();
        let read = self.io.spawn(async move {
            tokio::task::spawn_blocking(move || hosts::load(&dir))
                .await
                .unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let Ok(file) = read.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.loaded = true;
                if !this.saving && this.save_queue.is_empty() {
                    this.confirmed_file = file.clone();
                    if this.file_rev == rev {
                        this.file = file;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Updates `self.file` optimistically and serializes disk writes off the UI thread so rapid
    /// edits compose without racing. Refuses writes until the initial load has landed so an early
    /// caller cannot wipe an unread `hosts.json`.
    pub fn save(&mut self, file: HostsFile, cx: &mut Context<Self>) -> Task<bool> {
        if !self.loaded {
            log::warn!("refusing hosts.json save before initial load completes");
            self.save_error = Some(UiError {
                code: "hosts_not_loaded".into(),
                message: "Still loading hosts — try again in a moment.".into(),
                remedy: None,
            });
            cx.notify();
            return Task::ready(false);
        }
        self.file_rev += 1;
        let rev = self.file_rev;
        self.file = file.clone();
        self.save_error = None;
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.save_queue.push_back(PendingSave {
            file,
            rev,
            done: tx,
        });
        self.pump_saves(cx);
        cx.notify();
        cx.spawn(async move |_, _| rx.await.unwrap_or(false))
    }

    fn pump_saves(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(pending) = self.save_queue.pop_front() else {
            return;
        };
        self.saving = true;
        let dir = self.config_dir.clone();
        let to_write = pending.file.clone();
        let written = self.io.spawn(async move {
            tokio::task::spawn_blocking(move || hosts::save(&dir, &to_write))
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?
        });
        cx.spawn(async move |this, cx| {
            let outcome = written
                .await
                .map_err(|_| std::io::Error::other("hosts save cancelled"))
                .and_then(|res| res);
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match outcome {
                    Ok(()) => {
                        log::info!(
                            "saved {} host(s); active: {}",
                            pending.file.hosts.len(),
                            pending.file.active.as_deref().unwrap_or("this machine")
                        );
                        this.confirmed_file = pending.file;
                        this.save_error = None;
                        let _ = pending.done.send(true);
                    }
                    Err(e) => {
                        if this.file_rev == pending.rev {
                            this.file = this.confirmed_file.clone();
                        }
                        this.save_error = Some(UiError {
                            code: "internal".into(),
                            message: format!("could not write hosts.json: {e}"),
                            remedy: None,
                        });
                        let _ = pending.done.send(false);
                    }
                }
                this.pump_saves(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn request_switch(&mut self, file: HostsFile, cx: &mut Context<Self>) {
        self.menu_open = false;
        self.confirm = Some(Confirm::Switch(file));
        cx.notify();
    }

    /// Writes the switch, then restarts onto it; a failed write keeps the window.
    pub fn confirm_switch(&mut self, cx: &mut Context<Self>) {
        let Some(Confirm::Switch(file)) = self.confirm.take() else {
            return;
        };
        let saved = self.save(file, cx);
        cx.spawn(async move |_, cx| {
            if saved.await {
                cx.update(crate::relaunch::relaunch);
            }
        })
        .detach();
        cx.notify();
    }

    pub fn show_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog_open = true;
        self.menu_open = false;
        self.reload(cx);
        self.refresh_local_servers(cx);
        cx.notify();
    }

    pub fn close_dialog(&mut self, cx: &mut Context<Self>) {
        self.dialog_open = false;
        cx.notify();
    }

    pub fn toggle_menu(&mut self, cx: &mut Context<Self>) {
        self.menu_open = !self.menu_open;
        if self.menu_open {
            self.reload(cx);
        }
        cx.notify();
    }

    pub fn refresh_local_servers(&mut self, cx: &mut Context<Self>) {
        let data = self.data_dir.clone();
        let read = self
            .io
            .spawn(async move { supervisor::list_local_servers(&data).await });
        cx.spawn(async move |this, cx| {
            let servers = read.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.local_servers = servers;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn test(&mut self, host: Host, cx: &mut Context<Self>) -> Task<()> {
        if self.testing.is_some() {
            return Task::ready(());
        }
        self.testing = Some(host.destination.clone());
        cx.notify();
        let (data, ssh) = (
            self.data_dir.clone(),
            self.connection.read(cx).ssh().clone(),
        );
        let probing = host.clone();
        let probe = self
            .io
            .spawn(async move { supervisor::probe_remote(&probing, &data, &ssh).await });
        cx.spawn(async move |this, cx| {
            let probe = probe.await;
            let _ = this.update(cx, |this, cx| {
                this.testing = None;
                let check = match probe {
                    Ok(p) if p.ok => Check::passed(p.server_release),
                    Ok(p) => Check::failed(p.error.map(UiError::from).as_ref()),
                    Err(_) => Check::failed(Some(&UiError::cancelled())),
                };
                log::info!(
                    "connection test to {}: {}",
                    host.destination,
                    if check.ok { "passed" } else { &check.short }
                );
                let passed = check.ok;
                this.checks.insert(host.destination.clone(), check);
                // The dialog still reports the failure this test just disproved.
                if passed && domain::active(&this.file) == Some(host.destination.as_str()) {
                    this.connection.update(cx, |c, cx| c.retry(cx));
                }
                cx.notify();
            });
        })
    }

    pub fn test_all(&mut self, hosts: Vec<Host>, cx: &mut Context<Self>) {
        self.testing_all = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            for host in hosts {
                let Ok(run) = this.update(cx, |this, cx| this.test(host, cx)) else {
                    return;
                };
                run.await;
            }
            let _ = this.update(cx, |this, cx| {
                this.testing_all = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Provisions a host it has not switched to yet; the row's own test then says it worked.
    pub fn install_on(&mut self, host: Host, cx: &mut Context<Self>) {
        if self.installing.is_some() {
            return;
        }
        let destination = host.destination.clone();
        self.installing = Some((destination.clone(), ProvisionStep::Probe));
        cx.notify();
        let run = self.provision(host.clone(), None, cx);
        cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |this, cx| {
                this.installing = None;
                match result {
                    Ok(()) => this.test(host, cx).detach(),
                    Err(e) => {
                        // Still the code that offers Install, so a retry stays one click.
                        let check = Check {
                            code: Some(NO_SERVER.into()),
                            short: "Install failed".into(),
                            ..Check::failed(Some(&e))
                        };
                        this.checks.insert(destination, check);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `provision_host`, or with `stop` `update_host_server`, with each step reported as it lands.
    fn provision(
        &mut self,
        host: Host,
        stop: Option<StopFor>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), UiError>> {
        let (data, ssh) = (
            self.data_dir.clone(),
            self.connection.read(cx).ssh().clone(),
        );
        let (tx, mut rx) = unbounded_channel();
        let run = self.io.spawn(async move {
            let on_step = |step| {
                let _ = tx.send(step);
            };
            match stop {
                Some(stop) => provision::update(&host, &data, on_step, &ssh, stop).await,
                None => provision::provision(&host, &data, on_step, &ssh).await,
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(step) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    if let Some((_, current)) = &mut this.installing {
                        *current = step;
                    }
                    if this.work.is_some() {
                        this.work = Some(domain::step_label(step).to_string());
                    }
                    cx.notify();
                });
            }
            match run.await {
                Ok(result) => result.map_err(UiError::from),
                Err(_) => Err(UiError::cancelled()),
            }
        })
    }

    /// `remote_cli_missing` on the connected host is the one failure provisioning answers.
    pub fn show_install(&self, cx: &App) -> bool {
        self.link(cx)
            .is_some_and(|l| l.host.is_some() && l.code() == Some(NO_SERVER))
            && self.dialog_visible(cx)
    }

    fn read_install(&mut self, cx: &mut Context<Self>) {
        if !self.show_install(cx) || self.install.reading || self.install.info.is_some() {
            return;
        }
        let Some(host) = self.link(cx).and_then(|l| l.host) else {
            return;
        };
        self.install_host = Some(host.destination.clone());
        self.install.reading = true;
        let (data, ssh) = (
            self.data_dir.clone(),
            self.connection.read(cx).ssh().batch(),
        );
        let read = self
            .io
            .spawn(async move { provision::readiness(&host, &data, &ssh).await });
        cx.spawn(async move |this, cx| {
            let info = match read.await {
                Ok(r) => r.map_err(UiError::from),
                Err(_) => Err(UiError::cancelled()),
            };
            let _ = this.update(cx, |this, cx| {
                this.install.reading = false;
                // The first install is a trust decision; a host already carrying one of ours proceeds.
                let proceed = matches!(&info, Ok(i) if i.state != provision::HostServerState::Ready
                    && !i.installed_versions.is_empty());
                this.install.info = Some(info);
                if proceed && !this.install.started {
                    this.start_install(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The dialog's install: then a reconnect adopts the host, not a relaunch.
    pub fn start_install(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.link(cx).and_then(|l| l.host) else {
            return;
        };
        self.install.started = true;
        self.install.error = None;
        self.install.running = true;
        self.work = Some(domain::step_label(ProvisionStep::Probe).into());
        cx.notify();
        let run = self.provision(host, None, cx);
        cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |this, cx| {
                this.install.running = false;
                this.work = None;
                match result {
                    Ok(()) => {
                        this.install.done = true;
                        this.connection.update(cx, |c, cx| c.retry(cx));
                    }
                    Err(e) => this.install.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn request_update(&mut self, bar: bool, cx: &mut Context<Self>) {
        self.menu_open = false;
        self.confirm = Some(if bar {
            Confirm::BarUpdate
        } else {
            Confirm::Update
        });
        cx.notify();
    }

    /// Replaces the server with this app's build: locally a restart, a host may install first.
    /// `updating` holds through the reconnect, so the bar reads the drop as planned.
    pub fn update_server(&mut self, from_dialog: bool, cx: &mut Context<Self>) {
        self.swap_server(Swap::Update, from_dialog, None, cx);
    }

    /// The update's swap, so a restart keeps the idle terminal agents as an update does.
    pub fn restart_server(&mut self, cx: &mut Context<Self>) {
        self.swap_server(Swap::Restart, false, None, cx);
    }

    /// `agents` is what the auto-update read; it asks the server to stop only if it is still
    /// idle then. Without them the person confirmed, and the server stops whatever runs.
    fn swap_server(
        &mut self,
        swap: Swap,
        from_dialog: bool,
        agents: Option<Vec<PtyAgent>>,
        cx: &mut Context<Self>,
    ) {
        if self.updating {
            return;
        }
        let Some(link) = self.link(cx) else {
            return;
        };
        let connected = link.state == LinkState::Connected;
        let where_ = link.where_();
        log::info!(
            "{swap:?}: swapping the server on {where_} from {}",
            link.release.as_deref().unwrap_or("unknown")
        );
        self.updating = true;
        self.update_error = None;
        self.planned_restart = true;
        self.announce = Some(Announce {
            swap,
            where_: where_.clone(),
        });
        self.auto.retry_after = Some(Instant::now() + update::RETRY);
        if from_dialog && link.host.is_some() {
            self.work = Some(domain::step_label(ProvisionStep::Probe).into());
        }
        cx.notify();
        let stop = match swap {
            Swap::Restart => StopFor::Restart,
            Swap::Update => StopFor::Update {
                when_idle: agents.is_some(),
                running: link.release.clone(),
            },
        };
        let client = self.connection.read(cx).client();
        let listed = self.io.spawn(async move {
            match (agents, client) {
                (Some(agents), _) => agents,
                (None, Some(c)) => c.list_pty_agents(None).await.unwrap_or_default(),
                (None, None) => Vec::new(),
            }
        });
        let host = link.host;
        cx.spawn(async move |this, cx| {
            let agents = listed.await.unwrap_or_default();
            let Ok(run) = this.update(cx, |this, cx| {
                this.hold_agents(agents, cx);
                this.stop_server(host, stop, cx)
            }) else {
                return;
            };
            let result = run.await;
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                match result {
                    Ok(()) => {
                        if from_dialog {
                            this.restart = Some(Restart::Requested);
                        }
                        this.settle_gen += 1;
                        let generation = this.settle_gen;
                        if connected {
                            this.settle = Some(Settle {
                                dropped: this.connection.read(cx).client().is_none(),
                                generation,
                            });
                            cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(update::SETTLE).await;
                                let _ = this.update(cx, |this, cx| {
                                    if this
                                        .settle
                                        .as_ref()
                                        .is_some_and(|s| s.generation == generation)
                                    {
                                        this.settled(cx);
                                    }
                                });
                            })
                            .detach();
                        } else {
                            this.settled(cx);
                            this.connection.update(cx, |c, cx| c.retry(cx));
                        }
                        // A server not back by then resumes nothing; the tabs say they ended.
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(update::SETTLE).await;
                            let _ = this.update(cx, |this, cx| {
                                if this.settle_gen == generation {
                                    this.give_up_agents(cx);
                                }
                            });
                        })
                        .detach();
                    }
                    Err(e) if e.code == SERVER_BUSY => {
                        log::info!("{swap:?}: an agent started on the server; it keeps running");
                        this.give_up_agents(cx);
                        this.announce = None;
                        this.planned_restart = false;
                        this.updating = false;
                        this.auto.retry_after = Some(Instant::now() + update::BUSY_RETRY);
                        this.sync_auto_poll(cx);
                    }
                    Err(e) => {
                        log::warn!("{swap:?}: swapping the server failed: {}", e.message);
                        this.give_up_agents(cx);
                        this.announce = None;
                        this.planned_restart = false;
                        this.updating = false;
                        this.sync_auto_poll(cx);
                        if from_dialog {
                            this.update_error = Some(e);
                        } else {
                            cx.emit(HostsEvent::Toast {
                                message: swap.failed(&e.message),
                                bad: true,
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn stop_server(
        &mut self,
        host: Option<Host>,
        stop: StopFor,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), UiError>> {
        match host {
            Some(host) => self.provision(host, Some(stop), cx),
            None => {
                let client = self.connection.read(cx).client();
                let data = self.data_dir.clone();
                let stop = self.io.spawn(async move {
                    match client {
                        Some(c) => stop_local(&c, &data, stop).await,
                        None => Err(UiError::disconnected()),
                    }
                });
                cx.background_spawn(async move {
                    stop.await.unwrap_or_else(|_| Err(UiError::cancelled()))
                })
            }
        }
    }

    fn settled(&mut self, cx: &mut Context<Self>) {
        self.settle = None;
        self.updating = false;
        // A server not back by then is an outage; the bar and toast say so.
        if self.connection.read(cx).client().is_none() {
            self.planned_restart = false;
        }
        self.sync_auto_poll(cx);
        cx.notify();
    }

    /// `None` cancels, which stops that ssh run. The question leaves the queue at once.
    pub fn answer(&mut self, id: &str, answer: Option<String>, cx: &mut Context<Self>) {
        if self.answered.as_deref() == Some(id) {
            return;
        }
        self.answered = Some(id.to_string());
        if !self.connection.read(cx).ssh().answer(id, answer) {
            log::info!("ssh prompt {id} was already gone when it was answered");
        }
        cx.notify();
    }

    /// The first question still waiting, oldest first.
    pub fn prompt(&self) -> Option<&SshPrompt> {
        self.prompts
            .iter()
            .find(|p| Some(&p.id) != self.answered.as_ref())
    }

    pub fn dump(&self, cx: &App) -> Value {
        let link = self.link(cx);
        json!({
            "file": {
                "hosts": self.file.hosts.iter().map(|h| json!({ "destination": h.destination, "label": h.label })).collect::<Vec<_>>(),
                "active": self.file.active,
                "localProfile": self.file.local_profile,
            },
            "saveError": self.save_error.as_ref().map(|e| &e.message),
            "checks": self.checks.iter().map(|(k, c)| (k.clone(), json!({
                "ok": c.ok, "code": c.code, "short": c.short, "release": c.release,
            }))).collect::<serde_json::Map<_, _>>(),
            "testing": self.testing,
            "installing": self.installing.as_ref().map(|(d, s)| json!({ "destination": d, "step": domain::step_label(*s) })),
            "localServers": self.local_servers.iter().map(|s| json!({ "name": s.name, "error": s.error.as_ref().map(|e| &e.code) })).collect::<Vec<_>>(),
            "prompts": self.prompts.iter().map(|p| json!({
                "kind": p.kind, "host": p.host.destination, "retry": p.retry,
                "fingerprint": p.fingerprint, "keyType": p.key_type,
            })).collect::<Vec<_>>(),
            "dialog": self.dialog_visible(cx),
            "blocking": self.blocking(cx),
            "menu": self.menu_open,
            "confirm": self.confirm.as_ref().map(|c| match c {
                Confirm::Switch(f) => json!({ "kind": "switch", "active": f.active, "localProfile": f.local_profile }),
                Confirm::Remove(d) => json!({ "kind": "remove", "destination": d }),
                Confirm::Update => json!({ "kind": "update" }),
                Confirm::BarUpdate => json!({ "kind": "barUpdate" }),
            }),
            "install": {
                "shown": self.show_install(cx),
                "state": self.install.info.as_ref().map(|i| match i {
                    Ok(i) => json!({ "state": i.state, "version": i.version, "installed": i.installed_versions }),
                    Err(e) => json!({ "error": e.code }),
                }),
                "running": self.install.running,
                "done": self.install.done,
                "error": self.install.error.as_ref().map(|e| &e.code),
            },
            "work": self.work_label(),
            "updating": self.updating,
            "updateError": self.update_error.as_ref().map(|e| &e.code),
            "plannedRestart": self.planned_restart,
            "relaunched": crate::relaunch::requested(cx),
            "link": link.map(|l| json!({
                "state": format!("{:?}", l.state).to_lowercase(),
                "host": l.host.as_ref().map(|h| &h.destination),
                "outdated": l.outdated,
                "code": l.error.as_ref().map(|e| &e.code),
            })),
            "halted": self.connection.read(cx).halted().map(|h| match h {
                Halt::Protocol => "protocol",
                Halt::SignIn => "signIn",
            }),
        })
    }
}

/// An update records what replaces the server before it stops it, and puts the record back if
/// the server keeps running.
async fn stop_local(client: &RpcClient, data: &Path, stop: StopFor) -> Result<(), UiError> {
    let (when_idle, previous) = match &stop {
        StopFor::Restart => (false, None),
        StopFor::Update { when_idle, running } => {
            supervisor::preflight_local_swap(data, running.as_deref()).await?;
            (
                *when_idle,
                Some(supervisor::record_local_swap(data, running.as_deref())),
            )
        }
    };
    let stopped = shut_down(client, when_idle).await;
    if let (Err(_), Some(previous)) = (&stopped, previous) {
        supervisor::restore_local_swap(data, previous);
    }
    stopped
}

/// A server before `idle_shutdown` cannot check for agents as it stops, so it is stopped as
/// the person's update would stop it.
async fn shut_down(client: &RpcClient, when_idle: bool) -> Result<(), UiError> {
    if !(when_idle && client.server_features().idle_shutdown) {
        return client.request_shutdown().await.map_err(UiError::from);
    }
    // server-compat: gated on idle_shutdown
    match client.shutdown_when_idle().await.map_err(UiError::from)? {
        true => Ok(()),
        false => Err(UiError::from(AppError::server_busy())),
    }
}

/// The handle every hosts surface reads, made once per window.
pub fn new(connection: &Entity<Connection>, io: &Io, cx: &mut App) -> Entity<Hosts> {
    let (connection, io) = (connection.clone(), io.clone());
    cx.new(|cx| Hosts::new(connection, io, cx))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::TestAppContext;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_ui::theme::Mode;

    use super::*;

    #[test]
    fn an_update_is_announced_only_when_its_target_answers() {
        let toast = |answered| Swap::Update.landed("devbox", "0.9.9", answered);
        assert_eq!(
            toast(Some("0.9.9")),
            (
                "Server updated. Updated the server on devbox.".into(),
                false
            )
        );
        assert_eq!(
            toast(Some("0.9.2")),
            (
                "Server update didn't take. The server on devbox came back as 0.9.2, not 0.9.9."
                    .into(),
                true
            )
        );
        assert!(toast(None).1);
        assert!(!Swap::Restart.landed("devbox", "0.9.9", Some("0.9.2")).1);
    }
    use crate::appearance::{self, ThemeMode};
    use crate::config::Config;

    fn test_hosts(dir: &std::path::Path) -> (AppPaths, TestAppContext, Entity<Hosts>) {
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = Config::new(
            "ai.brightblock.hyprlayer.unit".into(),
            paths.clone(),
            Some(Target::LocalProfile(dir.join("absent"))),
        )
        .expect("prepare test profile");
        let io = Io::start();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        let terminal = appearance::look(ThemeMode::Dark, Mode::Dark, None).terminal;
        let connection = cx.new(|cx| Connection::new(config, io.clone(), terminal, cx));
        let hosts = cx.update(|cx| new(&connection, &io, cx));
        (paths, cx, hosts)
    }

    fn wait_until(cx: &mut TestAppContext, mut pred: impl FnMut(&mut TestAppContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pred(cx) {
            assert!(Instant::now() < deadline, "timed out waiting for condition");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn hosts_save_runs_off_the_ui_thread() {
        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-hosts-save-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (paths, mut cx, hosts) = test_hosts(&dir);
        wait_until(&mut cx, |cx| hosts.read_with(cx, |h, _| h.is_loaded()));

        // Hold the lock from another handle so a synchronous UI-thread save would deadlock here.
        std::fs::create_dir_all(&paths.config).unwrap();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.config.join("hosts.json.lock"))
            .unwrap();
        lock_file.lock().unwrap();

        let target_file = HostsFile {
            hosts: vec![Host {
                destination: "buildbox".into(),
                label: "Buildbox".into(),
            }],
            active: Some("buildbox".into()),
            ..Default::default()
        };
        let started = Instant::now();
        let save_task = hosts.update(&mut cx, |h, cx| h.save(target_file.clone(), cx));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "Hosts::save must return immediately without blocking on disk/lock"
        );
        // Optimistic update is visible immediately while the file is not yet written under the lock.
        assert_eq!(hosts.read_with(&cx, |h, _| h.file.clone()), target_file);
        assert!(!paths.config.join("hosts.json").exists());

        let result = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (result_bg, done_bg) = (result.clone(), done.clone());
        cx.spawn(async move |_| {
            result_bg.store(save_task.await, Ordering::SeqCst);
            done_bg.store(true, Ordering::SeqCst);
        })
        .detach();

        // Release the lock so the background save finishes.
        drop(lock_file);
        wait_until(&mut cx, |_| done.load(Ordering::SeqCst));
        assert!(
            result.load(Ordering::SeqCst),
            "expected async save to succeed once lock released"
        );
        assert_eq!(hosts::load(&paths.config), target_file);
        assert_eq!(hosts.read_with(&cx, |h, _| h.file.clone()), target_file);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rapid_saves_update_optimistically_and_serialize_in_order() {
        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-hosts-queue-test-{}",
            uuid::Uuid::new_v4()
        ));
        let (paths, mut cx, hosts) = test_hosts(&dir);
        wait_until(&mut cx, |cx| hosts.read_with(cx, |h, _| h.is_loaded()));

        std::fs::create_dir_all(&paths.config).unwrap();
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.config.join("hosts.json.lock"))
            .unwrap();
        lock_file.lock().unwrap();

        let first = HostsFile {
            hosts: vec![Host {
                destination: "box-1".into(),
                label: "Box 1".into(),
            }],
            ..Default::default()
        };
        let save1 = hosts.update(&mut cx, |h, cx| h.save(first, cx));

        // Second edit reads `h.file` while save1 is still blocked on the lock, and builds on it.
        let second = hosts.read_with(&cx, |h, _| HostsFile {
            hosts: h
                .file
                .hosts
                .iter()
                .cloned()
                .chain(std::iter::once(Host {
                    destination: "box-2".into(),
                    label: "Box 2".into(),
                }))
                .collect(),
            ..h.file.clone()
        });
        assert_eq!(
            second.hosts.len(),
            2,
            "second edit must see optimistic first edit"
        );
        let save2 = hosts.update(&mut cx, |h, cx| h.save(second.clone(), cx));

        let both_ok = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (both_ok_bg, done_bg) = (both_ok.clone(), done.clone());
        cx.spawn(async move |_| {
            let ok1 = save1.await;
            let ok2 = save2.await;
            both_ok_bg.store(ok1 && ok2, Ordering::SeqCst);
            done_bg.store(true, Ordering::SeqCst);
        })
        .detach();

        drop(lock_file);
        wait_until(&mut cx, |_| done.load(Ordering::SeqCst));
        assert!(both_ok.load(Ordering::SeqCst));
        assert_eq!(hosts::load(&paths.config), second);
        assert_eq!(hosts.read_with(&cx, |h, _| h.file.clone()), second);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_before_initial_load_is_refused_without_wiping_disk() {
        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-hosts-preload-test-{}",
            uuid::Uuid::new_v4()
        ));
        let existing = HostsFile {
            hosts: vec![Host {
                destination: "existing-box".into(),
                label: "Existing".into(),
            }],
            active: Some("existing-box".into()),
            ..Default::default()
        };
        let config_dir = dir.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        hosts::save(&config_dir, &existing).unwrap();

        let (paths, mut cx, hosts) = test_hosts(&dir);
        // Before `run_until_parked`, initial load has not landed on the UI thread yet.
        assert!(!hosts.read_with(&cx, |h, _| h.is_loaded()));
        let save_task = hosts.update(&mut cx, |h, cx| h.save(HostsFile::default(), cx));
        assert!(
            hosts.read_with(&cx, |h, _| h.save_error.is_some()),
            "refusing save before initial load must surface a user-facing save_error"
        );

        let result = Arc::new(AtomicBool::new(true));
        let done = Arc::new(AtomicBool::new(false));
        let (result_bg, done_bg) = (result.clone(), done.clone());
        cx.spawn(async move |_| {
            result_bg.store(save_task.await, Ordering::SeqCst);
            done_bg.store(true, Ordering::SeqCst);
        })
        .detach();

        wait_until(&mut cx, |cx| {
            done.load(Ordering::SeqCst) && hosts.read_with(cx, |h, _| h.is_loaded())
        });
        assert!(
            !result.load(Ordering::SeqCst),
            "save before initial load must be refused"
        );
        assert_eq!(hosts::load(&paths.config), existing);
        assert_eq!(hosts.read_with(&cx, |h, _| h.file.clone()), existing);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
