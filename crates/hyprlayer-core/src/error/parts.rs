use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unconfined {
    NoCodex,
    Windows,
    NoBubblewrap { detail: String },
    DoesNotConfine { detail: String },
    Failed { detail: String },
}

impl std::fmt::Display for Unconfined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoCodex => f.write_str("codex is not installed"),
            Self::Windows => f.write_str("there is none on Windows"),
            Self::NoBubblewrap { detail } => write!(
                f,
                "`codex sandbox` failed its check and bubblewrap (`bwrap`) is not installed: {detail}"
            ),
            Self::DoesNotConfine { detail } => {
                write!(f, "`codex sandbox` does not confine here: {detail}")
            }
            Self::Failed { detail } => f.write_str(detail),
        }
    }
}

impl Unconfined {
    pub fn remedy(&self) -> String {
        let ask = "or ask the user to run the script";
        match self {
            Self::NoCodex => {
                format!("Install codex on this machine so the script runs in its sandbox, {ask}.")
            }
            Self::Windows => {
                "Windows has no sandbox for a Lead's scripts; ask the user to run the script."
                    .into()
            }
            Self::NoBubblewrap { .. } => {
                format!("Install bubblewrap (`bwrap`) on this machine, {ask}.")
            }
            Self::DoesNotConfine { .. } => format!(
                "codex's sandbox does not work on this machine; update codex or fix what the error names, {ask}."
            ),
            Self::Failed { .. } => format!("Fix what the error names, {ask}."),
        }
    }
}

pub(crate) const LOCK_TEXT: &str = "Hyprlayer keeps this file here on purpose. It stops Git from deleting your notes. Please don't remove it.\n";
pub(crate) const LEAVE_LOCK: &str = "Leave that file there: it keeps Git away from your notes. Run the sync from the project's folder instead.";
const DEVELOPER_MODE: &str = "turn on Developer Mode (Settings > System > For developers)";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unprotected {
    #[error("Git {found} can delete your notes when it removes a worktree.")]
    GitTooOld { found: String },

    #[error("Git tracks files under `thoughts/` here, so it can delete your notes.")]
    Tracked,

    #[error(
        "`{branch}` has files under `thoughts/`. Checking it out or merging it here can overwrite or delete your notes."
    )]
    Branch { branch: String },

    #[error(
        "Older commits on `{branch}` have files under `thoughts/`. Checking one out here can overwrite or delete your notes."
    )]
    History { branch: String },

    #[error("An ignore rule in this project brings `thoughts/` back, so Git can reach your notes.")]
    Reincluded,

    #[error(
        "`thoughts/` here is a repository or notes folder of its own, so links in it can't be protected from Git."
    )]
    OwnRepo,

    #[error("`thoughts/` here is a link or a file, so links in it can't be protected from Git.")]
    NotAFolder,

    #[error("{} is not on a local drive, and Windows only allows real links there.", .path.display())]
    NotLocal { path: PathBuf },

    #[error(
        "This is a partial clone, so Hyprlayer can't tell whether a branch holds files under `thoughts/`."
    )]
    PartialClone,

    #[error(
        "This folder isn't the top of its repository, so links in it can't be protected from Git."
    )]
    NotTheTop,

    #[error(
        "This worktree is inside another Git checkout. Once it is removed, Git there can delete your notes."
    )]
    InsideAnother,

    #[error(
        "An ignore rule in {} brings this worktree's notes back. Once the worktree is removed, Git there can delete them.",
        .folder.display()
    )]
    BroughtBack { folder: PathBuf },

    #[error(
        "Hyprlayer couldn't check whether an ignore rule in {} brings this worktree's notes back. If one does, Git there can delete them once the worktree is removed.",
        .folder.display()
    )]
    Unchecked { folder: PathBuf },

    #[error("{} keeps Git away from your notes, and it couldn't be written: {detail}", .path.display())]
    Unwritable { path: PathBuf, detail: String },

    #[error("Hyprlayer couldn't check this project's Git data for notes: {detail}")]
    Unreadable { detail: String },
}

impl Unprotected {
    pub fn remedy(&self) -> String {
        let or_real_links = |first: &str| format!("{first}, or {DEVELOPER_MODE}.");
        match self {
            Unprotected::GitTooOld { .. } => or_real_links("Update Git to 2.54 or newer"),
            Unprotected::Tracked => or_real_links("Run `git rm -r --cached thoughts`"),
            Unprotected::Branch { branch } => {
                or_real_links(&format!("Don't check out or merge `{branch}` here"))
            }
            Unprotected::History { .. } => or_real_links("Don't check those commits out here"),
            Unprotected::Reincluded => or_real_links("Remove that rule"),
            Unprotected::OwnRepo => or_real_links("Move it somewhere else"),
            Unprotected::NotAFolder => "Replace it with an empty folder.".into(),
            Unprotected::NotLocal { .. } => {
                "Turn on Developer Mode (Settings > System > For developers).".into()
            }
            Unprotected::PartialClone => {
                or_real_links("Run `git fetch --refetch --no-filter` to get the rest")
            }
            Unprotected::NotTheTop => or_real_links("Use the repository's top folder"),
            Unprotected::InsideAnother => or_real_links("Put the worktree outside that folder"),
            Unprotected::BroughtBack { .. } => {
                or_real_links("Remove that rule, put the worktree outside that folder")
            }
            Unprotected::Unchecked { .. } => {
                or_real_links("Remove any such rule, put the worktree outside that folder")
            }
            Unprotected::Unwritable { .. } => or_real_links("Make it writable"),
            Unprotected::Unreadable { .. } => {
                or_real_links("Fix what `git status` reports in the project")
            }
        }
    }
}

pub(crate) fn is_guard_lock(lock: &Path) -> bool {
    std::fs::read_to_string(lock).is_ok_and(|text| text == LOCK_TEXT)
}

// WHY: `gh` reports "you are not signed in" and "GitHub is unreachable" through the
// same non-zero exit, so the two have to be told apart by wording. Anything
// unmatched is treated as reachable-but-broken, because claiming the user is
// signed out is the answer that silently drops the GitHub half of a create.
pub fn is_github_auth_failure(stderr: &str) -> bool {
    let low = stderr.to_lowercase();
    low.contains("gh auth login")
        || low.contains("not logged in")
        || low.contains("no oauth token")
        || low.contains("authentication required")
        || low.contains("bad credentials")
        || low.contains("http 401")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubFailure {
    pub code: &'static str,
    pub message: String,
    pub remedy: Option<String>,
}

#[derive(thiserror::Error, Debug)]
pub enum FmError {
    #[error(
        "invalid frontmatter key `{0}` (keys must be non-empty, without whitespace, `:`, `#`, or quotes)"
    )]
    InvalidKey(String),
    #[error("failed to render YAML value for key `{key}`: {source}")]
    Render {
        key: String,
        #[source]
        source: serde_yaml::Error,
    },
    #[error("patched frontmatter failed validation: {0}")]
    Validation(String),
    #[error("frontmatter YAML is malformed; replace it as raw text")]
    Malformed,
    #[error("raw frontmatter is not a YAML mapping: {0}")]
    InvalidRaw(String),
}

// WHY: macOS SecTrust returns errSecNotTrusted (-67843) when an untrusted root or self-signed leaf
// is sent in the handshake; rustls-platform-verifier surfaces that as CertificateError::Other.
pub(crate) fn is_untrusted_certificate(detail: &str) -> bool {
    detail.contains("invalid peer certificate: UnknownIssuer")
        || (detail.contains("invalid peer certificate:") && detail.contains("-67843"))
}

pub(crate) fn unusable_cert_file_note(detail: &str) -> Option<&str> {
    detail
        .lines()
        .find(|line| line.starts_with("SSL_CERT_FILE is set to "))
}
