use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::service::{SessionService, blocking};
use crate::codex;
use crate::error::{CoreError, Result};
use crate::process::binaries::BinaryKind;
use crate::runtime::HyprlayerRuntime;
use crate::runtime::lead_dirs;
use crate::store::Session;
use hyprlayer_models::{Harness, LeadCodexSignIn};

const REFUSE_LINK_ENV: &str = "HYPRLAYER_REFUSE_LEAD_CODEX_LINK";

// WHY: a thread is stored in the home it began in, so a Lead stays there when links work later.
const OWN_SIGN_IN: &str = "own-sign-in";

pub(super) struct LeadCodexHome {
    pub path: PathBuf,
    pub own_sign_in: bool,
}

pub(crate) struct LeadCodexHomes {
    app_data_dir: PathBuf,
    auth: PathBuf,
    refuse_link: bool,
}

impl LeadCodexHomes {
    pub(crate) fn of(runtime: &HyprlayerRuntime) -> Self {
        Self {
            app_data_dir: runtime.paths.app_data_dir.clone(),
            auth: runtime.paths.codex_home.join("auth.json"),
            refuse_link: runtime
                .environment
                .var(REFUSE_LINK_ENV)
                .is_some_and(|v| v == "1"),
        }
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

    // WHY: `codex login` first revokes the login already in its home; through a link that is the user's.
    pub(crate) fn own_home(&self) -> Result<PathBuf> {
        let path = lead_dirs::codex_sign_in_home(&self.app_data_dir);
        std::fs::create_dir_all(&path)?;
        let auth = path.join("auth.json");
        match std::fs::symlink_metadata(&auth) {
            Ok(meta) if !meta.is_file() => Err(CoreError::LeadCodexSignIn {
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
        match std::fs::symlink_metadata(&link) {
            Ok(meta) if !meta.file_type().is_symlink() => return Err(LinkFailure::Occupied(link)),
            Ok(_) if leads_to(&link, &self.auth) => return Ok(()),
            Ok(_) => std::fs::remove_file(&link)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        match self.auth.is_file() {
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
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&self.auth, link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&self.auth, link);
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

// WHY: one Windows path has several spellings, and remaking a good link needs Developer Mode again.
fn leads_to(link: &Path, auth: &Path) -> bool {
    std::fs::read_link(link).is_ok_and(|target| target == auth)
        || std::fs::canonicalize(link)
            .and_then(|login| Ok(login == std::fs::canonicalize(auth)?))
            .unwrap_or(false)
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

    // WHY: asked before the seat changes hands, so a refusal leaves no Lead behind and the message
    // stays with its sender.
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
        Ok(match own {
            Some(home) => LeadCodexSignIn {
                own: true,
                signed_in: self.lead_codex_signed_in(&home).await?,
            },
            None => LeadCodexSignIn::default(),
        })
    }
}
