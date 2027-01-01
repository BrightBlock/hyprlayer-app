use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{Context, Task};
use hyprlayer_client::omarchy_bar::{self, BarStatus, ManagerConfig, RecordState};
use hyprlayer_server::APP_IDENTIFIER;
use serde_json::{Value, json};

use crate::config::Launch;
use crate::io::Io;

const DEFAULT_STARTUP_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
];

fn startup_retry_delays() -> Vec<Duration> {
    if cfg!(any(debug_assertions, feature = "drive-bridge"))
        && let Ok(raw) = std::env::var("HYPRLAYER_OMARCHY_RETRY_MS")
    {
        let parsed: Vec<Duration> = raw
            .split(',')
            .filter_map(|part| part.trim().parse::<u64>().ok())
            .map(Duration::from_millis)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    DEFAULT_STARTUP_RETRY_DELAYS.to_vec()
}

#[derive(Clone, Debug, Default)]
pub enum OmarchyBarConfig {
    #[default]
    Disabled,
    DevBuild,
    Managed(ManagerConfig),
}

impl OmarchyBarConfig {
    pub fn for_launch(
        launch: &Launch,
        identifier: &str,
        omarchy_dir: Option<&Path>,
        home: Option<&Path>,
        app_data_dir: &Path,
        app_version: &str,
    ) -> Self {
        if !cfg!(target_os = "linux") || omarchy_dir.is_none() {
            return Self::Disabled;
        }
        let packaged_release = cfg!(feature = "packaged")
            && launch.profile_dir.is_none()
            && launch.attach.is_none()
            && identifier == APP_IDENTIFIER;
        let test_opt_in = cfg!(any(debug_assertions, feature = "drive-bridge"))
            && std::env::var("HYPRLAYER_OMARCHY_BAR").ok().as_deref() == Some("1");
        if !packaged_release && !test_opt_in {
            return Self::DevBuild;
        }
        let omarchy_config_dir = cfg!(any(debug_assertions, feature = "drive-bridge"))
            .then(|| std::env::var_os("HYPRLAYER_OMARCHY_CONFIG_DIR").map(PathBuf::from))
            .flatten()
            .or_else(|| home.map(|h| h.join(".config").join("omarchy")));
        let Some(omarchy_config_dir) = omarchy_config_dir else {
            return Self::Disabled;
        };
        let omarchy_bin = cfg!(any(debug_assertions, feature = "drive-bridge"))
            .then(|| std::env::var_os("HYPRLAYER_OMARCHY_BIN").map(PathBuf::from))
            .flatten()
            .unwrap_or_else(|| PathBuf::from("omarchy"));
        Self::Managed(ManagerConfig::new(
            omarchy_config_dir,
            app_data_dir.to_path_buf(),
            omarchy_bin,
            app_version,
        ))
    }

    pub fn visible(&self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Startup,
    Refresh,
    SetEnabled(bool),
}

pub struct OmarchyBar {
    config: OmarchyBarConfig,
    io: Io,
    pub status: BarStatus,
    busy: bool,
    startup_done: bool,
    startup_retries: usize,
    retry_delays: Vec<Duration>,
    queue: VecDeque<Op>,
    last_logged: Option<String>,
    _task: Option<Task<()>>,
    _retry_task: Option<Task<()>>,
}

impl OmarchyBar {
    pub fn new(config: OmarchyBarConfig, io: Io, cx: &mut Context<Self>) -> Self {
        let (status, start_op, startup_done) = match &config {
            OmarchyBarConfig::Disabled => (
                BarStatus {
                    on: false,
                    can_toggle: false,
                    record: RecordState::NeverPlaced,
                    note: None,
                    note_is_error: false,
                    transient_failure: false,
                },
                None,
                true,
            ),
            OmarchyBarConfig::DevBuild => (BarStatus::dev_build(), None, true),
            OmarchyBarConfig::Managed(cfg) => {
                let record =
                    omarchy_bar::load_record(&cfg.app_data_dir).unwrap_or(RecordState::NeverPlaced);
                (
                    BarStatus {
                        on: record == RecordState::Placed,
                        can_toggle: false,
                        record,
                        note: None,
                        note_is_error: false,
                        transient_failure: false,
                    },
                    Some(Op::Startup),
                    false,
                )
            }
        };
        let mut this = Self {
            config,
            io,
            status,
            busy: false,
            startup_done,
            startup_retries: 0,
            retry_delays: startup_retry_delays(),
            queue: VecDeque::new(),
            last_logged: None,
            _task: None,
            _retry_task: None,
        };
        if let Some(op) = start_op {
            this.enqueue(op, cx);
        }
        this
    }

    pub fn visible(&self) -> bool {
        self.config.visible()
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if matches!(self.config, OmarchyBarConfig::Managed(_)) {
            let op = if self.startup_done {
                Op::Refresh
            } else {
                Op::Startup
            };
            self.enqueue(op, cx);
        }
    }

    pub fn retry_startup_if_needed(&mut self, cx: &mut Context<Self>) {
        if matches!(self.config, OmarchyBarConfig::Managed(_)) && !self.startup_done {
            self.enqueue(Op::Startup, cx);
        }
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.config, OmarchyBarConfig::Managed(_))
            || self.busy
            || !self.status.can_toggle
        {
            return;
        }
        let next = !self.status.on;
        self.enqueue(Op::SetEnabled(next), cx);
    }

    fn enqueue(&mut self, op: Op, cx: &mut Context<Self>) {
        if matches!(op, Op::Refresh | Op::Startup) && self.queue.contains(&op) {
            return;
        }
        self.queue.push_back(op);
        if !self.busy {
            self.pump(cx);
        }
    }

    fn schedule_startup_retry(&mut self, cx: &mut Context<Self>) {
        if self.startup_done || self.startup_retries >= self.retry_delays.len() {
            return;
        }
        let delay = self.retry_delays[self.startup_retries];
        self.startup_retries += 1;
        let wait = self.io.spawn(async move {
            tokio::time::sleep(delay).await;
        });
        self._retry_task = Some(cx.spawn(async move |this, cx| {
            let _ = wait.await;
            let _ = this.update(cx, |this, cx| {
                this._retry_task = None;
                this.retry_startup_if_needed(cx);
            });
        }));
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.queue.pop_front() else {
            self.busy = false;
            cx.notify();
            return;
        };
        let OmarchyBarConfig::Managed(cfg) = self.config.clone() else {
            self.busy = false;
            self.queue.clear();
            cx.notify();
            return;
        };
        self.busy = true;
        cx.notify();
        let fut = self.io.spawn(async move {
            match op {
                Op::Startup => omarchy_bar::sync_on_startup(&cfg).await,
                Op::Refresh => omarchy_bar::refresh_status(&cfg).await,
                Op::SetEnabled(on) => omarchy_bar::set_enabled(&cfg, on).await,
            }
        });
        self._task = Some(cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(status) = result {
                    let transient = status.transient_failure;
                    this.apply_status(status);
                    if matches!(op, Op::Startup | Op::SetEnabled(_)) {
                        if !transient {
                            this.startup_done = true;
                            this._retry_task = None;
                        } else if matches!(op, Op::Startup) && this._retry_task.is_none() {
                            this.schedule_startup_retry(cx);
                        }
                    }
                }
                this.busy = false;
                this.pump(cx);
            });
        }));
    }

    fn apply_status(&mut self, status: BarStatus) {
        if let Some(note) = &status.note
            && this_should_log(&self.last_logged, note)
        {
            if status.note_is_error {
                log::warn!("omarchy bar: {note}");
            } else {
                log::info!("omarchy bar: {note}");
            }
            self.last_logged = Some(note.clone());
        } else if status.note.is_none() {
            self.last_logged = None;
        }
        self.status = status;
    }

    pub fn dump(&self) -> Value {
        json!({
            "visible": self.visible(),
            "on": self.status.on,
            "busy": self.busy,
            "canToggle": self.status.can_toggle,
            "record": self.status.record.as_str(),
            "note": self.status.note,
            "noteIsError": self.status.note_is_error,
        })
    }
}

fn this_should_log(last: &Option<String>, current: &str) -> bool {
    last.as_deref() != Some(current)
}
