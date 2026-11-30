//! `serverAutoUpdate.ts`: an outdated server updates once nothing runs on it, at launch before
//! anyone starts working, or later once the user has stepped away.

use gpui::AppContext as _;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use hyprlayer_client::hosts::Target;
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::{Session, SessionState};

use super::domain::{LinkState, SERVER_OUTDATED};
use super::Hosts;
use crate::error::UiError;

pub const IDLE: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(60);
/// Untouched since launch, a lull need only outlast a gap between turns. Local only.
const LAUNCH_SETTLE: Duration = Duration::from_secs(2);
/// A server that comes back still outdated must not be restarted every poll.
pub const RETRY: Duration = Duration::from_secs(30 * 60);
/// A server not back by then is an outage.
pub const SETTLE: Duration = Duration::from_secs(30);
/// Opt-in until the client ships (G13): a dev build reads every rebuild as outdated, and a
/// drive-bridge release exe would restart whatever server it was pointed at.
const OPT_IN: &str = "HYPRLAYER_AUTO_UPDATE_SERVER";

pub struct AutoUpdate {
    pub enabled: bool,
    pub idle_since: Option<Instant>,
    pub retry_after: Option<Instant>,
    last_tick: Instant,
    last_activity: Instant,
    active_since_launch: bool,
    checking: bool,
}

impl Default for AutoUpdate {
    fn default() -> Self {
        Self {
            enabled: std::env::var_os(OPT_IN).is_some(),
            idle_since: None,
            retry_after: None,
            last_tick: Instant::now(),
            last_activity: Instant::now(),
            active_since_launch: false,
            checking: false,
        }
    }
}

impl AutoUpdate {
    /// User input: the only signal for a command running in a plain terminal.
    pub fn note_activity(&mut self) {
        self.last_activity = Instant::now();
        self.active_since_launch = true;
    }
}

/// `serverOutdated` also flags a different dev build; only a released server is a real update.
pub fn is_release_pair(server_release: Option<&str>) -> bool {
    server_release.is_some_and(|r| !r.contains('+'))
}

/// The awaiting states hold a prompt the restart would drop.
fn held(session: &Session) -> bool {
    session.working
        || matches!(
            session.state,
            SessionState::Starting
                | SessionState::AwaitingPermission
                | SessionState::AwaitingQuestion
        )
}

pub fn is_idle<'a>(
    sessions: impl IntoIterator<Item = &'a Session>,
    running_scripts: usize,
    quiet: Duration,
) -> bool {
    quiet >= IDLE && running_scripts == 0 && !sessions.into_iter().any(held)
}

pub fn start(cx: &mut Context<Hosts>) -> Task<()> {
    cx.observe_keystrokes(|this, _, _, _| this.auto.note_activity())
        .detach();
    cx.spawn(async move |this, cx| loop {
        if this.update(cx, |this, cx| this.tick(cx)).is_err() {
            return;
        }
        cx.background_executor().timer(POLL).await;
    })
}

impl Hosts {
    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        // Timers stall while the machine sleeps; a lull spanning that gap was never observed.
        if now.duration_since(self.auto.last_tick) > POLL * 2 {
            self.auto.idle_since = None;
        }
        self.auto.last_tick = now;
        if !self.auto.enabled
            || self.updating
            || self.auto.checking
            || self.auto.retry_after.is_some_and(|t| now < t)
        {
            return;
        }
        let Some(link) = self.link(cx) else {
            return;
        };
        // Another profile's server belongs to whoever started it, and nothing here respawns it.
        if matches!(self.connection.read(cx).target(), Target::LocalProfile(_)) {
            return;
        }
        if self.connection.read(cx).attempting() || link.state == LinkState::Lost {
            self.auto.idle_since = None;
            return;
        }
        if link.state == LinkState::Failed {
            self.update_refused_host(cx);
            return;
        }
        let fresh = !self.auto.active_since_launch && link.host.is_none();
        if !link.outdated || !is_release_pair(link.release.as_deref()) {
            self.auto.idle_since = None;
            return;
        }
        let quiet = if fresh {
            IDLE
        } else {
            now.duration_since(self.auto.last_activity)
        };
        self.auto.checking = true;
        let read = self.read_activity(cx);
        cx.spawn(async move |this, cx| {
            let activity = read.await;
            let _ = this.update(cx, |this, cx| {
                this.auto.checking = false;
                let idle = matches!(&activity, Ok((sessions, scripts))
                    if is_idle(sessions.iter().map(|a| &a.session), *scripts, quiet));
                if !idle {
                    this.auto.idle_since = None;
                    return;
                }
                let since = *this.auto.idle_since.get_or_insert_with(Instant::now);
                // A session between turns reads idle for a moment; only a sustained lull counts.
                let settle = if fresh { LAUNCH_SETTLE } else { POLL / 2 };
                if since.elapsed() < settle {
                    if fresh {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(settle).await;
                            let _ = this.update(cx, |this, cx| this.tick(cx));
                        })
                        .detach();
                    }
                    return;
                }
                log::info!(
                    "the server is idle{}; updating it",
                    if fresh { " at launch" } else { "" }
                );
                this.update_server(false, cx);
            });
        })
        .detach();
    }

    fn read_activity(
        &self,
        cx: &mut Context<Self>,
    ) -> Task<Result<(Vec<ActiveSession>, usize), UiError>> {
        let client = self.connection.read(cx).client();
        let read = self.io.spawn(async move {
            let client = client.ok_or_else(UiError::disconnected)?;
            let sessions = client.list_active_sessions().await?;
            let scripts = client.list_running_scripts().await?;
            Ok((sessions, scripts.len()))
        });
        cx.background_spawn(async move { read.await.unwrap_or_else(|_| Err(UiError::cancelled())) })
    }

    /// A host below the minimum leaves the app unusable, so it updates as soon as it idles.
    fn update_refused_host(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.link(cx) else {
            return;
        };
        let Some(host) = link.host.filter(|_| {
            link.error
                .as_ref()
                .is_some_and(|e| e.code == SERVER_OUTDATED)
        }) else {
            return;
        };
        self.auto.checking = true;
        let (data, ssh) = (
            self.data_dir.clone(),
            self.connection.read(cx).ssh().batch(),
        );
        let read = self.io.spawn(async move {
            hyprlayer_client::supervisor::outdated_host_activity(&host, &data, &ssh).await
        });
        cx.spawn(async move |this, cx| {
            let activity = read.await;
            let _ = this.update(cx, |this, cx| {
                this.auto.checking = false;
                let Ok(Ok(activity)) = activity else {
                    return;
                };
                // Never connected, so nothing on this client can be busy.
                if is_release_pair(activity.server_release.as_deref())
                    && is_idle(&activity.sessions, activity.running_scripts.len(), IDLE)
                {
                    this.update_server(false, cx);
                }
            });
        })
        .detach();
    }
}
