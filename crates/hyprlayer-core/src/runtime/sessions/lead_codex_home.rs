use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::service::{SessionService, blocking};
use crate::codex;
use crate::error::{CoreError, Result};
use crate::process::binaries::BinaryKind;
use crate::runtime::HyprlayerRuntime;
use crate::runtime::lead_dirs;
use crate::store::Session;
use crate::terminal::PtySession;
use hyprlayer_models::{Harness, LeadCodexSignIn};

const REFUSE_LINK_ENV: &str = "HYPRLAYER_REFUSE_LEAD_CODEX_LINK";

// WHY: a thread is stored in the home it began in, so a Lead stays there when links work later.
const OWN_SIGN_IN: &str = "own-sign-in";
const LAST_LAUNCH: &str = "last-launch";
const SETTLED_PRESS: &str = "settled-press.json";

// WHY: Linux coarse file timestamps can lag wall time by a tick, and whole-second filesystems round mtime.
const FINE_MTIME_MARGIN: Duration = Duration::from_millis(15);
const COARSE_MTIME_MARGIN: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AuthStamp {
    mtime_secs: u64,
    mtime_nanos: u32,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl AuthStamp {
    fn mtime(self) -> Option<SystemTime> {
        UNIX_EPOCH.checked_add(Duration::new(self.mtime_secs, self.mtime_nanos))
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PersistedPress {
    auth_stamp: Option<AuthStamp>,
    rejected_stamp: Option<AuthStamp>,
}

#[derive(Clone)]
pub(super) struct CodexLeadAuth {
    pub home: PathBuf,
    pub started_at: SystemTime,
    pub auth_mtime: Option<SystemTime>,
    pub launch_seq: u64,
}

#[derive(Clone, Copy)]
enum HomeRejection {
    ForAuth {
        auth_mtime: SystemTime,
        auth_stamp: AuthStamp,
        rejected_at: SystemTime,
    },
    AfterSettledPress {
        auth_stamp: AuthStamp,
    },
}

#[derive(Default)]
struct HomeGateState {
    rejection: Option<HomeRejection>,
    settled_press_seq: Option<u64>,
}

#[derive(Clone)]
struct CachedLogTail {
    rev: u64,
    latest_working: Option<SystemTime>,
    rejections: Vec<(SystemTime, SystemTime)>,
}

#[derive(Default)]
pub(crate) struct LeadCodexSignInGate {
    op: tokio::sync::Mutex<()>,
    state: StdMutex<SignInGateState>,
}

#[derive(Default)]
struct SignInGateState {
    seq: u64,
    attempt: Option<SignInAttempt>,
    stopping: Vec<StoppingAttempt>,
    homes: HashMap<PathBuf, HomeGateState>,
    log_cache: Option<CachedLogTail>,
}

struct SignInAttempt {
    terminal_id: String,
    home: PathBuf,
    auth_before: Option<AuthStamp>,
    session: Arc<PtySession>,
    lease: Weak<SignInLease>,
}

struct StoppingAttempt {
    home: PathBuf,
    auth_before: Option<AuthStamp>,
    session: Arc<PtySession>,
}

pub(crate) struct SignInLease {
    session: Arc<PtySession>,
    gate: Weak<LeadCodexSignInGate>,
}

impl Drop for SignInLease {
    fn drop(&mut self) {
        if self.session.exited().is_some() {
            if let Some(gate) = self.gate.upgrade() {
                let _ = gate.settle();
            }
            return;
        }
        let session = self.session.clone();
        let gate = self.gate.clone();
        let finish = move || {
            session.kill();
            if let Some(gate) = gate.upgrade() {
                let _ = gate.settle();
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(finish);
        } else {
            std::thread::spawn(finish);
        }
    }
}

pub(crate) enum ActiveSignIn {
    Running {
        terminal_id: String,
        session: Arc<PtySession>,
        lease: Arc<SignInLease>,
    },
    Stopping(Arc<PtySession>),
    None,
}

impl SignInGateState {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn clear_home(&mut self, home: &Path) {
        let entry = self.homes.entry(home_key(home)).or_default();
        entry.rejection = None;
        entry.settled_press_seq = None;
        clear_persisted_press(home);
    }

    fn settle_stopping(&mut self) {
        let mut still_running = Vec::new();
        for attempt in std::mem::take(&mut self.stopping) {
            if let Some(code) = attempt.session.exited() {
                let saved_new_auth = auth_stamp(&attempt.home)
                    .is_some_and(|after| Some(after) != attempt.auth_before);
                if code == Some(0) || saved_new_auth {
                    self.clear_home(&attempt.home);
                }
            } else {
                still_running.push(attempt);
            }
        }
        self.stopping = still_running;
    }

    fn settle_exited(&mut self) {
        self.settle_stopping();
        let Some(attempt) = self.attempt.as_ref() else {
            return;
        };
        let saved_new_auth =
            auth_stamp(&attempt.home).is_some_and(|after| Some(after) != attempt.auth_before);
        if let Some(code) = attempt.session.exited() {
            let home = attempt.home.clone();
            self.attempt = None;
            if code == Some(0) || saved_new_auth {
                self.clear_home(&home);
            }
            return;
        }
        if attempt.lease.strong_count() == 0 {
            let attempt = self.attempt.take().expect("checked above");
            if saved_new_auth {
                self.clear_home(&attempt.home);
            }
            self.stopping.push(StoppingAttempt {
                home: attempt.home,
                auth_before: attempt.auth_before,
                session: attempt.session,
            });
        }
    }

    fn settle(&mut self) -> ActiveSignIn {
        self.settle_exited();
        let Some(attempt) = self.attempt.as_ref() else {
            return ActiveSignIn::None;
        };
        if let Some(lease) = attempt.lease.upgrade() {
            return ActiveSignIn::Running {
                terminal_id: attempt.terminal_id.clone(),
                session: attempt.session.clone(),
                lease,
            };
        }
        let attempt = self.attempt.take().expect("checked above");
        let saved_new_auth =
            auth_stamp(&attempt.home).is_some_and(|after| Some(after) != attempt.auth_before);
        let session = attempt.session.clone();
        if saved_new_auth {
            self.clear_home(&attempt.home);
        }
        self.stopping.push(StoppingAttempt {
            home: attempt.home,
            auth_before: attempt.auth_before,
            session: attempt.session,
        });
        ActiveSignIn::Stopping(session)
    }
}

impl LeadCodexSignInGate {
    pub(crate) async fn lock_op(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.op.lock().await
    }

    pub(super) fn next_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_seq()
    }

    pub(crate) fn settle(&self) -> ActiveSignIn {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settle()
    }

    pub(crate) fn clear_attempt(&self, terminal_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.settle_stopping();
        if state
            .attempt
            .as_ref()
            .is_some_and(|a| a.terminal_id == terminal_id)
            && let Some(attempt) = state.attempt.take()
        {
            let saved_new_auth =
                auth_stamp(&attempt.home).is_some_and(|after| Some(after) != attempt.auth_before);
            match attempt.session.exited() {
                Some(code) => {
                    if code == Some(0) || saved_new_auth {
                        state.clear_home(&attempt.home);
                    }
                }
                None => {
                    if saved_new_auth {
                        state.clear_home(&attempt.home);
                    }
                    state.stopping.push(StoppingAttempt {
                        home: attempt.home,
                        auth_before: attempt.auth_before,
                        session: attempt.session,
                    });
                }
            }
        }
    }

    pub(crate) fn record_attempt(
        self: &Arc<Self>,
        terminal_id: String,
        home: PathBuf,
        auth_before: Option<AuthStamp>,
        session: Arc<PtySession>,
    ) -> Arc<SignInLease> {
        let lease = Arc::new(SignInLease {
            session: session.clone(),
            gate: Arc::downgrade(self),
        });
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.attempt = Some(SignInAttempt {
            terminal_id,
            home,
            auth_before,
            session: session.clone(),
            lease: Arc::downgrade(&lease),
        });
        drop(state);
        let gate = Arc::downgrade(self);
        tokio::spawn(async move {
            session.wait_exited().await;
            if let Some(gate) = gate.upgrade() {
                let _ = gate.settle();
            }
        });
        lease
    }

    pub(crate) fn note_settled_press(&self, home: &Path) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.settle_exited();
        let key = home_key(home);
        if state
            .homes
            .get(&key)
            .is_some_and(|entry| entry.settled_press_seq.is_some())
        {
            return;
        }
        let seq = state.next_seq();
        state.homes.entry(key).or_default().settled_press_seq = Some(seq);
        if read_persisted_press(home).is_none_or(|p| p.rejected_stamp.is_none()) {
            write_persisted_press(
                home,
                &PersistedPress {
                    auth_stamp: auth_stamp(home),
                    rejected_stamp: None,
                },
            );
        }
    }

    pub(super) fn mark_rejected(&self, auth: &CodexLeadAuth) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.settle_exited();
        let key = home_key(&auth.home);
        let in_mem_press = state
            .homes
            .get(&key)
            .and_then(|entry| entry.settled_press_seq);
        let after_press = match in_mem_press {
            Some(press_seq) => auth.launch_seq > press_seq,
            None => read_persisted_press(&auth.home).is_some_and(|press| {
                press.auth_stamp.is_some_and(|stamp| {
                    auth.auth_mtime.is_some() && auth.auth_mtime == stamp.mtime()
                })
            }),
        };
        if after_press {
            if let Some(stamp) = auth_stamp(&auth.home) {
                state.homes.entry(key).or_default().rejection =
                    Some(HomeRejection::AfterSettledPress { auth_stamp: stamp });
                write_persisted_press(
                    &auth.home,
                    &PersistedPress {
                        auth_stamp: Some(stamp),
                        rejected_stamp: Some(stamp),
                    },
                );
            }
            return;
        }
        let Some((current_mtime, current_stamp)) = auth_meta(&auth.home) else {
            return;
        };
        if auth.auth_mtime != Some(current_mtime) {
            return;
        }
        let now = SystemTime::now();
        let margin = mtime_margin(&auth.home, current_mtime);
        if !is_after(auth.started_at, current_mtime, now, margin)
            || !is_after(now, current_mtime, now, margin)
        {
            return;
        }
        state.homes.entry(key).or_default().rejection = Some(HomeRejection::ForAuth {
            auth_mtime: current_mtime,
            auth_stamp: current_stamp,
            rejected_at: now,
        });
    }

    pub(crate) fn mark_working(&self, home: &Path) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.settle_exited();
        state.clear_home(home);
    }

    fn is_rejected_for(
        &self,
        home: &Path,
        current_mtime: SystemTime,
        current_stamp: AuthStamp,
        now: SystemTime,
        margin: Duration,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.settle_exited();
        let key = home_key(home);
        match state.homes.get(&key).and_then(|entry| entry.rejection) {
            Some(HomeRejection::AfterSettledPress { auth_stamp }) => {
                if auth_stamp != current_stamp {
                    state.clear_home(home);
                    return false;
                }
                true
            }
            Some(HomeRejection::ForAuth {
                auth_mtime,
                auth_stamp,
                rejected_at,
            }) => {
                if auth_mtime != current_mtime || auth_stamp != current_stamp {
                    if let Some(entry) = state.homes.get_mut(&key) {
                        entry.rejection = None;
                    }
                    return false;
                }
                is_after(rejected_at, current_mtime, now, margin)
            }
            None => match read_persisted_press(home).and_then(|p| p.rejected_stamp) {
                Some(stamp) if stamp == current_stamp => true,
                Some(_) => {
                    state.clear_home(home);
                    false
                }
                None => false,
            },
        }
    }

    fn cached_log_tail(&self, rev: u64) -> Option<CachedLogTail> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .log_cache
            .as_ref()
            .filter(|cached| cached.rev == rev)
            .cloned()
    }

    fn store_log_tail(&self, tail: CachedLogTail) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.log_cache = Some(tail);
    }
}

pub(super) struct LeadCodexHome {
    pub path: PathBuf,
    pub own_sign_in: bool,
}

pub(crate) struct LeadCodexHomes {
    app_data_dir: PathBuf,
    codex_home: PathBuf,
    default_codex_home: PathBuf,
    refuse_link: bool,
}

impl LeadCodexHomes {
    pub(crate) fn of(runtime: &HyprlayerRuntime) -> Self {
        Self {
            app_data_dir: runtime.paths.app_data_dir.clone(),
            codex_home: runtime.paths.codex_home.clone(),
            default_codex_home: runtime.environment.home_dir.join(".codex"),
            refuse_link: runtime
                .environment
                .var(REFUSE_LINK_ENV)
                .is_some_and(|v| v == "1"),
        }
    }

    fn auth(&self) -> PathBuf {
        self.codex_home.join("auth.json")
    }

    fn signs_in_itself(&self, session: &Session) -> bool {
        lead_dirs::codex_home(&self.app_data_dir, &session.id)
            .join(OWN_SIGN_IN)
            .is_file()
    }

    fn place(&self, session: &Session) -> Result<LeadCodexHome> {
        let has_thread = session.provider_session_id.is_some();
        if has_thread && self.signs_in_itself(session) {
            return self.own_sign_in();
        }
        let path = lead_dirs::codex_home(&self.app_data_dir, &session.id);
        let refusal = match self.link(&path) {
            Ok(()) => {
                let _ = std::fs::remove_file(path.join(OWN_SIGN_IN));
                return Ok(LeadCodexHome {
                    path,
                    own_sign_in: false,
                });
            }
            Err(refusal) => refusal,
        };
        if has_thread || !matches!(refusal, LinkFailure::NotAllowed) {
            return Err(refusal.into());
        }
        std::fs::write(path.join(OWN_SIGN_IN), "")?;
        self.own_sign_in()
    }

    fn new_lead_signs_in_itself(&self) -> Result<bool> {
        match self.try_link(&self.app_data_dir) {
            Ok(()) => Ok(false),
            Err(LinkFailure::NotAllowed) => Ok(true),
            Err(e) => Err(e.into()),
        }
    }

    fn check_own_dir(path: &Path) -> Result<()> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if is_link(&meta) => Err(CoreError::LeadCodexSignIn {
                detail: format!(
                    "{} leads to another folder. Move it away, then try again.",
                    path.display()
                ),
            }),
            Ok(meta) if !meta.is_dir() => Err(CoreError::LeadCodexSignIn {
                detail: format!(
                    "{} is not a folder. Move it away, then try again.",
                    path.display()
                ),
            }),
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn check_not_user_home(&self, path: &Path) -> Result<()> {
        for user_home in [&self.codex_home, &self.default_codex_home] {
            if same_resolved_path(path, user_home) {
                return Err(CoreError::LeadCodexSignIn {
                    detail: format!(
                        "{} is the same folder as your Codex home ({}). Change CODEX_HOME or move it, then try again.",
                        path.display(),
                        user_home.display()
                    ),
                });
            }
        }
        Ok(())
    }

    // WHY: `codex login` first revokes the login already in its home; through a link or shared folder that is the user's.
    pub(crate) fn own_home(&self) -> Result<PathBuf> {
        let path = lead_dirs::codex_sign_in_home(&self.app_data_dir);
        Self::check_own_dir(&path)?;
        self.check_not_user_home(&path)?;
        std::fs::create_dir_all(&path)?;
        Self::check_own_dir(&path)?;
        self.check_not_user_home(&path)?;
        let auth = path.join("auth.json");
        match std::fs::symlink_metadata(&auth) {
            Ok(meta) if is_link(&meta) || !meta.is_file() => Err(CoreError::LeadCodexSignIn {
                detail: format!(
                    "{} leads to another sign-in. Move it away, then send again.",
                    auth.display()
                ),
            }),
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(path),
        }
    }

    fn own_sign_in(&self) -> Result<LeadCodexHome> {
        Ok(LeadCodexHome {
            path: self.own_home()?,
            own_sign_in: true,
        })
    }

    fn link(&self, home: &Path) -> std::result::Result<(), LinkFailure> {
        std::fs::create_dir_all(home)?;
        let link = home.join("auth.json");
        let auth = self.auth();
        match std::fs::symlink_metadata(&link) {
            Ok(meta) if !meta.file_type().is_symlink() => return Err(LinkFailure::Occupied(link)),
            Ok(_) if leads_to(&link, &auth) => return Ok(()),
            Ok(_) => std::fs::remove_file(&link)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        match auth.is_file() {
            true => self.make_link(&link),
            false => self.try_link(home),
        }
    }

    fn try_link(&self, dir: &Path) -> std::result::Result<(), LinkFailure> {
        let probe = dir.join(format!(".link-{}", uuid::Uuid::new_v4()));
        self.make_link(&probe)?;
        Ok(std::fs::remove_file(&probe)?)
    }

    // WHY: never a hard link: codex spends the refresh token, then refuses to save a hard-linked
    // auth.json, which signs the user out.
    fn make_link(&self, link: &Path) -> std::result::Result<(), LinkFailure> {
        if self.refuse_link {
            return Err(LinkFailure::NotAllowed);
        }
        let auth = self.auth();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&auth, link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&auth, link);
        linked.map_err(|e| match crate::skill_sources::repair::refused(&e) {
            true => LinkFailure::NotAllowed,
            false => LinkFailure::Io(e),
        })
    }
}

enum LinkFailure {
    NotAllowed,
    Occupied(PathBuf),
    Io(std::io::Error),
}

impl From<std::io::Error> for LinkFailure {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<LinkFailure> for CoreError {
    fn from(failure: LinkFailure) -> Self {
        Self::LeadCodexSignIn {
            detail: match failure {
                LinkFailure::NotAllowed => {
                    "Windows refused to make a symlink to it, and this Lead's conversation needs \
                     one. Turn on Developer Mode (Settings > System > For developers), then send \
                     again."
                        .into()
                }
                LinkFailure::Occupied(link) => format!(
                    "{} is a separate sign-in, not a link to yours. Move it away, then send again.",
                    link.display()
                ),
                LinkFailure::Io(e) => format!("Linking to it failed: {e}"),
            },
        }
    }
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn resolve_path(path: &Path) -> PathBuf {
    if let Ok(real) = dunce::canonicalize(path) {
        return real;
    }
    let mut tail = Vec::new();
    let mut cursor = path;
    while let Some(name) = cursor.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        if let Ok(real) = dunce::canonicalize(parent) {
            return tail.into_iter().rev().fold(real, |p, part| p.join(part));
        }
        cursor = parent;
    }
    path.to_path_buf()
}

fn home_key(path: &Path) -> PathBuf {
    let resolved = resolve_path(path);
    #[cfg(windows)]
    {
        PathBuf::from(
            dunce::simplified(&resolved)
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase(),
        )
    }
    #[cfg(not(windows))]
    {
        resolved
    }
}

fn same_resolved_path(a: &Path, b: &Path) -> bool {
    home_key(a) == home_key(b)
}

// WHY: one Windows path has several spellings, and remaking a good link needs Developer Mode again.
fn leads_to(link: &Path, auth: &Path) -> bool {
    std::fs::read_link(link).is_ok_and(|target| target == auth)
        || std::fs::canonicalize(link)
            .and_then(|login| Ok(login == std::fs::canonicalize(auth)?))
            .unwrap_or(false)
}

fn auth_meta(home: &Path) -> Option<(SystemTime, AuthStamp)> {
    let meta = std::fs::symlink_metadata(home.join("auth.json"))
        .ok()
        .filter(|meta| !is_link(meta) && meta.is_file())?;
    let mtime = meta.modified().ok()?;
    let since = mtime.duration_since(UNIX_EPOCH).unwrap_or_default();
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    Some((
        mtime,
        AuthStamp {
            mtime_secs: since.as_secs(),
            mtime_nanos: since.subsec_nanos(),
            len: meta.len(),
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
        },
    ))
}

pub(crate) fn auth_stamp(home: &Path) -> Option<AuthStamp> {
    auth_meta(home).map(|(_, stamp)| stamp)
}

pub(crate) fn auth_mtime(home: &Path) -> Option<SystemTime> {
    auth_meta(home).map(|(mtime, _)| mtime)
}

fn read_persisted_press(home: &Path) -> Option<PersistedPress> {
    let bytes = std::fs::read(home.join(SETTLED_PRESS)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_persisted_press(home: &Path, press: &PersistedPress) {
    let Ok(bytes) = serde_json::to_vec(press) else {
        return;
    };
    let path = home.join(SETTLED_PRESS);
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &path));
}

fn clear_persisted_press(home: &Path) {
    let _ = std::fs::remove_file(home.join(SETTLED_PRESS));
}

pub(super) fn record_last_launch(lead_dir: &Path, started_at: SystemTime) {
    let Ok(since) = started_at.duration_since(UNIX_EPOCH) else {
        return;
    };
    let _ = std::fs::write(lead_dir.join(LAST_LAUNCH), since.as_millis().to_string());
}

fn read_last_launch(lead_dir: &Path) -> Option<SystemTime> {
    let ms = std::fs::read_to_string(lead_dir.join(LAST_LAUNCH))
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

fn whole_second(time: SystemTime) -> bool {
    time.duration_since(UNIX_EPOCH)
        .is_ok_and(|since| since.subsec_nanos() == 0)
}

fn mtime_margin(home: &Path, auth_mtime: SystemTime) -> Duration {
    let dir_mtime = std::fs::symlink_metadata(home)
        .ok()
        .and_then(|meta| meta.modified().ok());
    match whole_second(auth_mtime) && dir_mtime.is_some_and(whole_second) {
        true => COARSE_MTIME_MARGIN,
        false => FINE_MTIME_MARGIN,
    }
}

fn is_after(event: SystemTime, auth_mtime: SystemTime, now: SystemTime, margin: Duration) -> bool {
    event <= now
        && auth_mtime <= now
        && event
            .duration_since(auth_mtime)
            .is_ok_and(|elapsed| elapsed > margin)
}

fn ms_to_system_time(ms: f64) -> Option<SystemTime> {
    (ms.is_finite() && ms >= 0.0)
        .then(|| UNIX_EPOCH.checked_add(Duration::from_millis(ms as u64)))
        .flatten()
}

fn tail_has_rejection(
    tail: &CachedLogTail,
    current_mtime: SystemTime,
    now: SystemTime,
    margin: Duration,
) -> bool {
    tail.rejections.iter().any(|&(started_at, rejected_at)| {
        is_after(started_at, current_mtime, now, margin)
            && is_after(rejected_at, current_mtime, now, margin)
            && tail
                .latest_working
                .is_none_or(|worked| rejected_at > worked)
    })
}

impl SessionService<'_> {
    pub(super) async fn place_lead_codex_home(&self, session: &Session) -> Result<LeadCodexHome> {
        let (homes, session) = (LeadCodexHomes::of(self.runtime), session.clone());
        blocking(move || homes.place(&session)).await
    }

    pub(super) async fn require_lead_codex_sign_in(&self, home: &Path) -> Result<()> {
        match self.lead_codex_signed_in(home).await? {
            true => Ok(()),
            false => Err(CoreError::LeadCodexSignedOut),
        }
    }

    async fn lead_codex_signed_in(&self, home: &Path) -> Result<bool> {
        let bin = self.runtime.binaries.require(BinaryKind::Codex).await?;
        let path = self.runtime.binaries.augmented_path().await;
        codex::probe::signed_in_at(&bin, &path, home).await
    }

    pub(crate) async fn check_new_lead_sign_in(&self, harness: Harness) -> Result<()> {
        if crate::agent::lead_support(harness).sign_in != crate::agent::LeadSignIn::InAppFlow
            || self
                .runtime
                .binaries
                .resolve(crate::agent::binary_kind(harness))
                .await
                .is_none()
        {
            return Ok(());
        }
        let homes = LeadCodexHomes::of(self.runtime);
        let own = blocking(move || {
            homes
                .new_lead_signs_in_itself()?
                .then(|| homes.own_home())
                .transpose()
        })
        .await?;
        match own {
            Some(home) => {
                self.require_lead_codex_version().await?;
                self.sync_lead_codex_config(&home).await?;
                self.require_lead_codex_sign_in(&home).await
            }
            None => Ok(()),
        }
    }

    pub async fn lead_codex_sign_in(&self, session_id: &str) -> Result<LeadCodexSignIn> {
        let homes = LeadCodexHomes::of(self.runtime);
        let own = match self.get(session_id).await? {
            Some(session)
                if session.lead
                    && crate::agent::lead_support(session.harness).sign_in
                        == crate::agent::LeadSignIn::InAppFlow =>
            {
                blocking(move || {
                    homes
                        .signs_in_itself(&session)
                        .then(|| homes.own_home())
                        .transpose()
                })
                .await?
            }
            _ => None,
        };
        Ok(match own {
            Some(home) => {
                let signed_in = self.lead_codex_signed_in(&home).await?;
                let rejected = self.own_lead_login_rejected(&home).await?;
                LeadCodexSignIn {
                    own: true,
                    signed_in: !rejected && signed_in,
                }
            }
            None => LeadCodexSignIn::default(),
        })
    }

    pub(crate) async fn own_lead_login_rejected(&self, home: &Path) -> Result<bool> {
        let home = home.to_path_buf();
        let dir = self.runtime.paths.app_data_dir.join("codex-lead");
        let db = self.runtime.db.clone();
        let gate = self.runtime.lead_codex_sign_in.clone();
        blocking(move || {
            let Some((current_mtime, current_stamp)) = auth_meta(&home) else {
                return Ok(false);
            };
            let now = SystemTime::now();
            let margin = mtime_margin(&home, current_mtime);
            if gate.is_rejected_for(&home, current_mtime, current_stamp, now, margin) {
                return Ok(true);
            }
            let rev = db.session_events_rev();
            if let Some(cached) = gate.cached_log_tail(rev) {
                return Ok(tail_has_rejection(&cached, current_mtime, now, margin));
            }
            let rows = db.codex_lead_auth_tails(|id| dir.join(id).join(OWN_SIGN_IN).is_file())?;
            let (latest_working, rejections) = rows.into_iter().fold(
                (None::<SystemTime>, Vec::new()),
                |(mut latest_working, mut rejections), (id, tail)| {
                    if let Some(worked) = tail.latest_working_ms.and_then(ms_to_system_time) {
                        latest_working =
                            Some(latest_working.map_or(worked, |prev| prev.max(worked)));
                    }
                    if let Some((init_at, rejected_at)) = tail
                        .open_rejection
                        .and_then(|(init, rej)| ms_to_system_time(init).zip(ms_to_system_time(rej)))
                    {
                        let started_at = read_last_launch(&dir.join(&id))
                            .map_or(init_at, |pre| pre.min(init_at));
                        rejections.push((started_at, rejected_at));
                    }
                    (latest_working, rejections)
                },
            );
            let cached = CachedLogTail {
                rev,
                latest_working,
                rejections,
            };
            let rejected = tail_has_rejection(&cached, current_mtime, now, margin);
            gate.store_log_tail(cached);
            Ok(rejected)
        })
        .await
    }
}
