use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};

use super::service::{SessionService, blocking};
use crate::claude::SessionEvent;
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

#[derive(Default)]
pub(crate) struct LeadCodexSignInGate {
    op: tokio::sync::Mutex<()>,
    state: StdMutex<SignInGateState>,
}

#[derive(Default)]
struct SignInGateState {
    attempt: Option<SignInAttempt>,
    rejected: bool,
    signed_in_this_run: bool,
}

struct SignInAttempt {
    terminal_id: String,
    session: Arc<PtySession>,
    lease: Weak<SignInLease>,
}

pub(crate) struct SignInLease {
    session: Arc<PtySession>,
}

impl Drop for SignInLease {
    fn drop(&mut self) {
        if self.session.exited().is_none() {
            let session = self.session.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || session.kill());
            } else {
                std::thread::spawn(move || session.kill());
            }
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
    fn settle(&mut self) -> ActiveSignIn {
        let Some(attempt) = self.attempt.as_ref() else {
            return ActiveSignIn::None;
        };
        if let Some(code) = attempt.session.exited() {
            if code == Some(0) {
                self.signed_in_this_run = true;
                self.rejected = false;
            }
            self.attempt = None;
            return ActiveSignIn::None;
        }
        if let Some(lease) = attempt.lease.upgrade() {
            return ActiveSignIn::Running {
                terminal_id: attempt.terminal_id.clone(),
                session: attempt.session.clone(),
                lease,
            };
        }
        let session = attempt.session.clone();
        self.attempt = None;
        ActiveSignIn::Stopping(session)
    }
}

impl LeadCodexSignInGate {
    pub(crate) async fn lock_op(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.op.lock().await
    }

    pub(crate) fn settle(&self) -> ActiveSignIn {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settle()
    }

    pub(crate) fn clear_attempt(&self, terminal_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .attempt
            .as_ref()
            .is_some_and(|a| a.terminal_id == terminal_id)
        {
            state.attempt = None;
        }
    }

    pub(crate) fn record_attempt(
        &self,
        terminal_id: String,
        session: Arc<PtySession>,
    ) -> Arc<SignInLease> {
        let lease = Arc::new(SignInLease {
            session: session.clone(),
        });
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.attempt = Some(SignInAttempt {
            terminal_id,
            session,
            lease: Arc::downgrade(&lease),
        });
        lease
    }

    pub(crate) fn mark_rejected(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = state.settle();
        state.rejected = true;
    }

    pub(crate) fn mark_working(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = state.settle();
        state.rejected = false;
    }

    pub(crate) fn status(&self) -> (bool, bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = state.settle();
        (state.rejected, state.signed_in_this_run)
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

fn same_resolved_path(a: &Path, b: &Path) -> bool {
    let (a, b) = (resolve_path(a), resolve_path(b));
    #[cfg(windows)]
    {
        let norm = |p: &Path| {
            dunce::simplified(p)
                .to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase()
        };
        norm(&a) == norm(&b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

// WHY: one Windows path has several spellings, and remaking a good link needs Developer Mode again.
fn leads_to(link: &Path, auth: &Path) -> bool {
    std::fs::read_link(link).is_ok_and(|target| target == auth)
        || std::fs::canonicalize(link)
            .and_then(|login| Ok(login == std::fs::canonicalize(auth)?))
            .unwrap_or(false)
}

fn log_needs_auth(entries: &[crate::store::SessionLogEntry]) -> bool {
    for entry in entries.iter().rev() {
        match &entry.event {
            SessionEvent::UserMessage { .. } => return false,
            SessionEvent::TurnDone {
                turn_status: Some(status),
                ..
            } if status == "completed" => return false,
            SessionEvent::AssistantText {
                auth_required: true,
                ..
            } => return true,
            _ => {}
        }
    }
    false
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
        if harness != Harness::Codex
            || self
                .runtime
                .binaries
                .resolve(BinaryKind::Codex)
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
            Some(session) if session.lead && session.harness == Harness::Codex => {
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
        let (rejected, _) = self.runtime.lead_codex_sign_in.status();
        Ok(match own {
            Some(home) => {
                let signed_in = self.lead_codex_signed_in(&home).await?;
                LeadCodexSignIn {
                    own: true,
                    signed_in: !rejected && signed_in,
                }
            }
            None => LeadCodexSignIn::default(),
        })
    }

    pub(crate) async fn own_lead_needs_auth(&self) -> Result<bool> {
        let dir = self.runtime.paths.app_data_dir.join("codex-lead");
        let db = self.runtime.db.clone();
        blocking(move || {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Ok(false);
            };
            for entry in entries.flatten() {
                if !entry.path().join(OWN_SIGN_IN).is_file() {
                    continue;
                }
                let Some(id) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if db.get_session(&id)?.is_some_and(|s| {
                    s.lead && s.harness == Harness::Codex && s.archived_at.is_none()
                }) && log_needs_auth(&db.session_log(&id)?)
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
    }
}
